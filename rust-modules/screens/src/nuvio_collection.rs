//! A Nuvio account collection folder as a source-tabbed catalog.
//!
//! Home publishes one hub per account collection and one card per folder. Opening a folder mounts
//! this page: the folder header and its source tabs come from the durable account mirror, and each
//! source's items are fetched only when that tab is selected (or when a scrolled grid asks for its
//! next page). The screen is a machine: it starts no worker and reads no global; every shim call is
//! a typed [`AppFx::Nuvio`] addressed back to this instance.
//!
//! The item grid, focus, scroll, caption policy and card drawing are the shared systems — `Stack`,
//! `Grid`, `CardSource`, `TileFacts` and the Under-posters policy — so a folder behaves like every
//! other catalog grid. A source that is missing or cannot answer degrades to an inline status
//! read-out; the rest of the folder stays usable.

use std::borrow::Cow;
use std::ffi::CString;
use std::sync::Arc;

use plx_data::pms::{parse_item, PmsMovie};
use plx_machine::machine::{
    Canon, Cx, Effects, EntryId, FocusKey, Fx, GroupId, Handled, InputEvent, InputKind, Key,
    LogicalState, Machine, Measure, RequestId, Tick,
};
use plx_machine::present::{PresentEvent, Provenance};
use plx_plex::plex::nuvio::NuvioCollectionFolderInfo;
use plx_ui::a11y::A11y;
use plx_ui::cards::{
    self as ui_cards, CardEvent, CardSource, GridSpec, RowStyle, SectionSpec, Stack, StackEvent,
    StackMemory, StackPage, TileLabel,
};
use plx_ui::screen::{
    AxisMask, By, Dir, DrawFrame, EdgeRule, ElemKind, FocusSource, Focusable, GroupKind, GroupSpec,
    HitSource, RenderStrategy, Screen, ScreenEvent, Seat,
};
use plx_ui::icons::Icon;
use plx_ui::label::Label;
use plx_ui::theme;
use plx_ui::widgets::{
    self, CtlPop, PageGround, SelMark, StatusKind, StatusOverlay, TabGround, TabStrip,
};
use plx_ui::{Env, Painter, Rect, Spring};

use super::registry::{
    AppFx, AppMsg, ContentArg, ContentLike, ContentReq, NuvioReply, NuvioReq, NuvioResult,
    PageMemory,
};

const HEAD_GROUP: GroupId = GroupId(0);
const GRID_GROUP: GroupId = GroupId(1);
const STATUS_GROUP: GroupId = GroupId(2);
/// Layout of the custom header: eyebrow, title and the source tab row. The stack adds this height
/// above the grid, so the tab row and the first poster row never overlap at rest.
const HEAD_H: f32 = 312.0;
const EYEBROW_Y: f32 = 38.0;
const TITLE_Y: f32 = 78.0;
const TAB_Y: f32 = 226.0;
const TAB_H: f32 = 56.0;
const TAB_GAP: f32 = widgets::STRIP_GAP_WIDE;
const TAB_ELEM_BASE: u32 = 0x100;
const RETRY_ELEM: u32 = 0x0f00;
const FIRST_CARD_ELEM: u32 = 0x1000;
const PAGE_LIMIT: u32 = 24;
const GRID_EDGE: f32 = theme::space::LG;
const STATUS_FRAME: Rect = Rect { x: theme::space::LG, y: 360.0, w: plx_ui::consts::SCR_W - 2.0 * theme::space::LG, h: 500.0 };
/// The ROWS / FOLLOW_LAYOUT header: the folder hero (backdrop, optional wordmark, title).
const ROW_HEAD_H: f32 = 520.0;
/// One source shelf's heading band (the source's title, above its cards).
const SHELF_HEADING_H: f32 = 52.0;
/// Air between two source shelves in the rows layouts.
const SHELF_FOOT: f32 = theme::space::XL;
/// Focus groups for source shelves sit above the shared head/grid/status groups.
const SHELF_GROUP_BASE: u32 = 10;
const HERO_X: f32 = theme::space::LG;
const HERO_TOP: f32 = 32.0;
const HERO_H: f32 = 440.0;
const HERO_RAD: f32 = 24.0;

/// How the account folder presents its sources. `TABBED_GRID` is the original default: one
/// selected source in a portrait grid under a tab strip. `ROWS` and `FOLLOW_LAYOUT` show the
/// folder hero and one horizontal shelf per source, with no tab strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ViewMode {
    #[default]
    Tabs,
    Rows,
    FollowLayout,
}

impl ViewMode {
    fn parse(value: &str) -> Self {
        match value.trim().to_ascii_uppercase().as_str() {
            "ROWS" => Self::Rows,
            "FOLLOW_LAYOUT" => Self::FollowLayout,
            _ => Self::Tabs,
        }
    }
    fn is_rows(self) -> bool {
        !matches!(self, Self::Tabs)
    }
    fn code(self) -> u32 {
        match self {
            Self::Tabs => 0,
            Self::Rows => 1,
            Self::FollowLayout => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sec {
    Head,
    Items,
    Shelf(usize),
    /// One source shelf in rows mode that has no items and a provider/load notice to show
    /// inline, instead of vanishing without a trace.
    Notice(usize),
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhaseKind {
    Empty,
    Loading,
    Failed,
}

#[derive(Clone)]
struct Tab {
    /// Zero-based position in the folder's source array; `-1` is the synthetic All tab.
    source_index: i32,
    title: String,
    /// `title` as a NUL-terminated run for the shelf heading painter.
    title_c: CString,
    provider: String,
    available: bool,
    items: Vec<Arc<PmsMovie>>,
    elems: Vec<u32>,
    next_skip: u32,
    has_more: bool,
    loaded: bool,
    loading: bool,
    error: Option<String>,
    pending: Option<u32>,
    pending_append: bool,
    epoch: u32,
    revision: u64,
}

impl Tab {
    fn new(source_index: i32, title: String, provider: String, available: bool) -> Self {
        let error = (!available).then(|| unavailable_reason(&provider));
        let title_c = CString::new(title.as_str()).unwrap_or_default();
        Self {
            source_index,
            title,
            title_c,
            provider,
            available,
            items: Vec::new(),
            elems: Vec::new(),
            next_skip: 0,
            has_more: false,
            loaded: !available,
            loading: false,
            error,
            pending: None,
            pending_append: false,
            epoch: 0,
            revision: 0,
        }
    }

    fn set_label(&mut self, title: String) {
        self.title_c = CString::new(title.as_str()).unwrap_or_default();
        self.title = title;
    }
}

fn unavailable_reason(provider: &str) -> String {
    match provider {
        "tmdb" => "TMDB is not configured".into(),
        "trakt" => "Trakt is not configured".into(),
        "addon" => "The source addon is unavailable".into(),
        other => format!("Unsupported source provider: {other}"),
    }
}

/// What a pushed folder page leaves behind: its card interner, selected source and the stack's
/// scroll. Focus is the engine's remembered element key; the page keeps only this snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NuvioCollectionFolderMemory {
    pub cards: super::registry::CardKeys,
    pub selected_tab: usize,
    pub scroll: f32,
    /// Fork Nuvio: rows-mode source-shelf horizontal scrolls, keyed by tab index.
    pub shelves: Vec<(u32, f32)>,
    pub focus_elem: Option<u32>,
    pub focus_index: Option<usize>,
}

impl NuvioCollectionFolderMemory {
    pub(crate) fn write(&self, c: &mut Canon) {
        c.u32(self.cards.next).seq(self.cards.keys.len());
        for key in &self.cards.keys {
            c.u32(u32::from(key.sid.raw())).str(&key.rk).u32(key.elem);
        }
        c.u32(self.selected_tab as u32).f32(self.scroll);
        c.seq(self.shelves.len());
        for (index, scroll) in &self.shelves {
            c.u32(*index).f32(*scroll);
        }
        c.option(self.focus_elem, |c, elem| { c.u32(elem); });
        c.option(self.focus_index, |c, index| { c.u64(index as u64); });
    }
}

#[derive(Clone)]
struct TabCards<'a> {
    tab: &'a Tab,
    policy: plx_ui::caption_policy::CaptionPolicy,
}

impl<H: plx_machine::machine::Host<Elem = u32>> CardSource<H> for TabCards<'_> {
    fn len(&self) -> usize {
        self.tab.items.len()
    }
    fn elem(&self, i: usize) -> u32 {
        self.tab.elems.get(i).copied().unwrap_or(0)
    }
    fn index_of(&self, e: &u32) -> Option<usize> {
        self.tab.elems.iter().position(|elem| elem == e)
    }
    fn art(&self, i: usize) -> plx_ui::widgets::Art<'_> {
        self.tab
            .items
            .get(i)
            .map_or(plx_ui::widgets::Art::Poster(None), |item| {
                plx_ui::widgets::Art::Poster(Some(super::registry::tile_facts::of(item)))
            })
    }
    fn label(&self, i: usize) -> ui_cards::TileLabel {
        self.tab
            .items
            .get(i)
            .map_or_else(TileLabel::default, |item| {
                super::registry::captions::shelf_label(&self.policy, item, false)
            })
    }
    fn subject(&self, i: usize) -> Option<Cow<'_, str>> {
        self.tab.items.get(i).map(|item| Cow::Borrowed(item.rk.as_str()))
    }
    fn loaded(&self, i: usize) -> bool {
        i < self.tab.items.len()
    }
    fn more(&self) -> bool {
        self.tab.has_more && !self.tab.loading
    }
    /// A loading source shelf shows one screenful of card skeletons while its first page is in
    /// flight; the Shelf draws them from `more_after` without asking for another page.
    fn more_after(&self) -> bool {
        self.tab.loading && self.tab.items.is_empty()
    }
    fn page_epoch(&self) -> u32 {
        self.tab.epoch
    }
    fn revision(&self) -> Option<u64> {
        Some(self.tab.revision)
    }
    fn holdable(&self, _i: usize) -> bool {
        false
    }
}

struct Page {
    entry: EntryId,
    collection_id: String,
    folder_id: String,
    collection_title: String,
    folder_title: String,
    view_mode: ViewMode,
    cover_image_url: Option<String>,
    hero_backdrop_url: Option<String>,
    title_logo_url: Option<String>,
    info: Option<NuvioCollectionFolderInfo>,
    tabs: Vec<Tab>,
    selected: usize,
    info_pending: Option<u32>,
    info_error: Option<String>,
    next_req: u32,
    cards: super::registry::CardKeys,
    revision: u64,
    tabs_strip: TabStrip,
    tab_scroll: Spring,
    tab_pop: CtlPop<1>,
    eyebrow_c: CString,
    restore_focus: Option<u32>,
    restore_tab: Option<usize>,
    restore_index: Option<usize>,
}

impl Page {
    fn new(entry: EntryId, collection_id: String, folder_id: String) -> Self {
        Self {
            entry,
            collection_id,
            folder_id,
            collection_title: String::new(),
            folder_title: String::new(),
            view_mode: ViewMode::Tabs,
            cover_image_url: None,
            hero_backdrop_url: None,
            title_logo_url: None,
            info: None,
            tabs: Vec::new(),
            selected: 0,
            info_pending: None,
            info_error: None,
            next_req: 0,
            cards: super::registry::CardKeys::new(FIRST_CARD_ELEM),
            revision: 1,
            tabs_strip: TabStrip::new(),
            tab_scroll: Spring::at(0.0),
            tab_pop: CtlPop::new(),
            eyebrow_c: CString::default(),
            restore_focus: None,
            restore_tab: None,
            restore_index: None,
        }
    }

    fn next_req(&mut self) -> u32 {
        self.next_req = self.next_req.wrapping_add(1).max(1);
        self.next_req
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn selected_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.selected)
    }

    fn show_tabs(&self) -> bool {
        self.view_mode == ViewMode::Tabs && self.tabs.len() > 1
    }

    fn is_rows(&self) -> bool {
        self.view_mode.is_rows()
    }

    fn current_tab(&self, focus: Option<FocusKey<u32>>) -> Option<usize> {
        if !self.show_tabs() { return None; }
        let key = focus.filter(|key| key.entry == self.entry)?;
        let offset = key.elem.checked_sub(TAB_ELEM_BASE)? as usize;
        (offset < self.tabs.len()).then_some(offset)
    }

    fn item_index_in(&self, tab: usize, elem: u32) -> Option<usize> {
        self.tabs.get(tab)?.elems.iter().position(|e| *e == elem)
    }

    fn item_at_in(&self, tab: usize, elem: u32) -> Option<&Arc<PmsMovie>> {
        let index = self.item_index_in(tab, elem)?;
        self.tabs.get(tab)?.items.get(index)
    }

    /// The remembered card's position in whichever tab holds it. Rows mode has one source per
    /// shelf, so a remembered card's tab is not necessarily `selected`.
    fn item_index_any(&self, elem: u32) -> Option<usize> {
        self.tabs.iter().find_map(|tab| tab.elems.iter().position(|e| *e == elem))
    }

    fn focused_item(&self, sec: Sec, focus: Option<FocusKey<u32>>) -> Option<&Arc<PmsMovie>> {
        let key = focus.filter(|key| key.entry == self.entry)?;
        let tab = match sec {
            Sec::Shelf(index) => index,
            _ => self.selected,
        };
        self.item_at_in(tab, key.elem)
    }

    fn request_info<H: ContentLike>(&mut self, fx: &mut Effects<'_, H>) {
        if self.info_pending.is_some() {
            return;
        }
        let request = self.next_req();
        self.info_pending = Some(request);
        self.info_error = None;
        self.bump();
        fx.push(Fx::App(AppFx::Nuvio(NuvioReq::CollectionFolder {
            collection_id: self.collection_id.clone(),
            folder_id: self.folder_id.clone(),
            reply: NuvioReply { to: fx.from(), request },
        })));
    }

    fn request_items<H: ContentLike>(&mut self, index: usize, append: bool, fx: &mut Effects<'_, H>) {
        let Some(tab) = self.tabs.get(index) else { return };
        if !tab.available || tab.loading {
            return;
        }
        let source_index = tab.source_index;
        let skip = if append { tab.next_skip as usize } else { 0 };
        let request = self.next_req();
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.pending = Some(request);
            tab.pending_append = append;
            tab.loading = true;
            if !append {
                tab.error = None;
            }
        }
        self.bump();
        fx.push(Fx::App(AppFx::Nuvio(NuvioReq::CollectionFolderItems {
            collection_id: self.collection_id.clone(),
            folder_id: self.folder_id.clone(),
            source_index,
            skip,
            limit: PAGE_LIMIT as usize,
            reply: NuvioReply { to: fx.from(), request },
        })));
    }

    fn ensure_loaded<H: ContentLike>(&mut self, fx: &mut Effects<'_, H>) {
        if self.info.is_none() {
            if self.info_error.is_none() {
                self.request_info(fx);
            }
            return;
        }
        if self.is_rows() {
            // Every source is its own shelf, so open them together. Each request remains
            // on-demand relative to Home: nothing is fetched until this folder opens.
            let needs: Vec<usize> = self
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| tab.source_index >= 0 && tab.available && !tab.loaded && !tab.loading)
                .map(|(index, _)| index)
                .collect();
            for index in needs {
                self.request_items(index, false, fx);
            }
        } else if let Some(tab) = self.tabs.get(self.selected) {
            if tab.available && !tab.loaded && !tab.loading {
                self.request_items(self.selected, false, fx);
            }
        }
    }

    fn apply_info(&mut self, info: NuvioCollectionFolderInfo) {
        let first = self.info.is_none();
        self.collection_title = info.collection_title.clone();
        self.folder_title = info.folder_title.clone();
        self.eyebrow_c = CString::new(info.collection_title.as_str()).unwrap_or_default();
        self.view_mode = ViewMode::parse(&info.view_mode);
        self.cover_image_url = info.cover_image_url.clone();
        self.hero_backdrop_url = info.hero_backdrop_url.clone();
        self.title_logo_url = info.title_logo_url.clone();
        let previous: Vec<Tab> = std::mem::take(&mut self.tabs);
        let mut tabs = Vec::new();
        // The synthetic All tab belongs to the tabbed grid. Rows mode shows every source as its
        // own shelf, which is the original's non-tabbed layout.
        if self.view_mode == ViewMode::Tabs && info.show_all_tab && info.sources.len() > 1 {
            if let Some(mut all) = previous.iter().find(|tab| tab.source_index == -1).cloned() {
                all.set_label(plx_os::i18n::msg::browse_library_all().to_string());
                all.provider = "all".into();
                all.available = true;
                all.error = None;
                tabs.push(all);
            } else {
                tabs.push(Tab::new(
                    -1,
                    plx_os::i18n::msg::browse_library_all().to_string(),
                    "all".into(),
                    true,
                ));
            }
        }
        for source in &info.sources {
            let mut tab = previous
                .iter()
                .find(|tab| tab.source_index == i32::from(source.index.max(0)))
                .cloned()
                .unwrap_or_else(|| Tab::new(
                    i32::from(source.index.max(0)),
                    source.title.clone(),
                    source.provider.clone(),
                    source.available,
                ));
            tab.set_label(source.title.clone());
            tab.provider = source.provider.clone();
            tab.available = source.available;
            if !tab.available && tab.items.is_empty() {
                tab.error = Some(unavailable_reason(&tab.provider));
                tab.loaded = true;
                tab.loading = false;
            } else if tab.available {
                tab.error = None;
            }
            tab.pending = None;
            tab.loading = false;
            tabs.push(tab);
        }
        self.tabs = tabs;
        let restored = self.restore_tab.take();
        self.selected = if self.is_rows() {
            0
        } else {
            restored.unwrap_or(self.selected).min(self.tabs.len().saturating_sub(1))
        };
        self.info = Some(info);
        if first {
            self.revision = self.revision.wrapping_add(1);
        } else {
            self.bump();
        }
    }

    fn pick_tab<H: ContentLike>(&mut self, index: usize, fx: &mut Effects<'_, H>) {
        if index >= self.tabs.len() {
            return;
        }
        let changed = index != self.selected;
        if changed {
            self.selected = index;
            self.restore_focus = None;
            self.restore_index = None;
            self.bump();
            fx.invalidate(Provenance::Input);
        }
        let needs = self
            .tabs
            .get(index)
            .is_some_and(|tab| tab.available && !tab.loaded && !tab.loading);
        if needs {
            self.request_items(index, false, fx);
        }
    }

    fn retry<H: ContentLike>(&mut self, fx: &mut Effects<'_, H>) {
        if self.info_is_failed() {
            self.request_info(fx);
            return;
        }
        if self.is_rows() {
            let retryable: Vec<usize> = self
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| tab.available && tab.error.is_some() && tab.items.is_empty())
                .map(|(index, _)| index)
                .collect();
            for index in retryable {
                self.request_items(index, false, fx);
            }
        } else if self.selected_tab().is_some_and(|tab| tab.error.is_some() && tab.items.is_empty()) {
            self.request_items(self.selected, false, fx);
        }
    }

    fn info_is_failed(&self) -> bool {
        self.info_error.is_some()
    }

    fn status_visible(&self) -> bool {
        if self.info_error.is_some() || self.info.is_none() {
            return true;
        }
        if self.is_rows() {
            return self.tabs.iter().all(|tab| tab.items.is_empty());
        }
        self.selected_tab().is_none_or(|tab| tab.items.is_empty())
    }

    fn status_kind(&self) -> PhaseKind {
        if self.info_error.is_some() {
            return PhaseKind::Failed;
        }
        if self.info.is_none() {
            return PhaseKind::Loading;
        }
        if self.is_rows() {
            if self.tabs.iter().all(|tab| tab.items.is_empty()) {
                if self.tabs.iter().any(|tab| tab.loading) {
                    return PhaseKind::Loading;
                }
                if self.tabs.iter().any(|tab| tab.error.is_some()) {
                    return PhaseKind::Failed;
                }
            }
            return PhaseKind::Empty;
        }
        let Some(tab) = self.selected_tab() else { return PhaseKind::Empty };
        if tab.error.is_some() && tab.items.is_empty() {
            return PhaseKind::Failed;
        }
        if tab.loading && tab.items.is_empty() {
            return PhaseKind::Loading;
        }
        if !tab.available {
            return PhaseKind::Empty;
        }
        PhaseKind::Empty
    }

    fn can_retry(&self) -> bool {
        self.info_error.is_some()
            || (self.info.is_some()
                && if self.is_rows() {
                    self.tabs.iter().any(|tab| tab.available && tab.error.is_some() && tab.items.is_empty())
                } else {
                    self.selected_tab().is_some_and(|tab| tab.error.is_some() && tab.available)
                })
    }

    /// The actual provider/folder reason under a Failed read-out. Provider notices are crafted by
    /// the shim and never contain a credential; still, only the selected/first failing source's
    /// own safe notice is shown rather than a raw HTTP payload.
    fn status_reason(&self) -> String {
        if let Some(error) = &self.info_error {
            return error.clone();
        }
        if self.is_rows() {
            if let Some(error) = self
                .tabs
                .iter()
                .filter(|tab| tab.items.is_empty())
                .find_map(|tab| tab.error.clone())
            {
                return error;
            }
        } else if let Some(error) = self.selected_tab().and_then(|tab| tab.error.clone()) {
            return error;
        }
        String::new()
    }

    /// Where the page's read-out sits: below the tabbed header, or below the taller rows hero
    /// so it never covers the folder's backdrop.
    fn status_frame(&self) -> Rect {
        if self.is_rows() {
            Rect {
                x: theme::space::LG,
                y: ROW_HEAD_H + 48.0,
                w: plx_ui::consts::SCR_W - 2.0 * theme::space::LG,
                h: 360.0,
            }
        } else {
            STATUS_FRAME
        }
    }

    fn status_overlay<'a>(&self, tick: u32, reason: &'a std::ffi::CStr) -> StatusOverlay<'a> {
        let frame = self.status_frame();
        match self.status_kind() {
            // placeholder-exempt: builds the value only; StatusOverlay counts the Working spinner where drawn
            PhaseKind::Loading => StatusOverlay::new(
                frame,
                plx_os::i18n::msg::browse_collection_loading_c(),
                StatusKind::Working,
            )
            .phase(tick),
            PhaseKind::Failed => {
                let overlay = StatusOverlay::new(
                    frame,
                    plx_os::i18n::msg::browse_home_failed_c(),
                    StatusKind::Failed,
                );
                // The page-placed verdict has a fixed screen-space anchor that suits the tabbed
                // header; below a rows hero it would cut through the backdrop, so keep it in the
                // region beneath the hero instead.
                let overlay = if self.is_rows() { overlay } else { overlay.page(Icon::ServerBadgeMinus) };
                let overlay = if reason.to_bytes().is_empty() {
                    overlay
                } else {
                    overlay.reason(reason)
                };
                if self.can_retry() {
                    overlay.action(plx_os::i18n::msg::browse_action_retry_c())
                } else {
                    overlay
                }
            }
            PhaseKind::Empty => StatusOverlay::new(
                frame,
                plx_os::i18n::msg::browse_collection_empty_c(),
                StatusKind::Empty,
            ),
        }
    }

    fn tab_titles(&self) -> Vec<String> {
        self.tabs.iter().map(|tab| tab.title.clone()).collect()
    }

    fn tab_lays(&self, measure: &dyn Measure) -> Vec<widgets::StripLay> {
        widgets::strip_layout_measured(
            self.tab_titles().into_iter(),
            theme::space::LG + widgets::STRIP_PAD,
            theme::size::BODY,
            TAB_GAP,
            measure,
        )
    }

    fn tab_rects(&self, measure: &dyn Measure) -> Vec<Rect> {
        self.tab_lays(measure)
            .iter()
            .map(|lay| {
                let rect = widgets::strip_pill_rect(lay, 0.0, TAB_H);
                Rect::new(rect.x - self.tab_scroll.pos, rect.y, rect.w, rect.h)
            })
            .collect()
    }

    fn tab_hscroll_target(&self, measure: &dyn Measure, focused: Option<usize>) -> f32 {
        let Some(index) = focused else { return self.tab_scroll.pos };
        let Some(rect) = self.tab_rects(measure).get(index).copied() else { return self.tab_scroll.pos };
        let x = rect.x + self.tab_scroll.pos;
        let lo = x + rect.w + TAB_GAP - (plx_ui::consts::SCR_W - theme::space::LG);
        let hi = x - theme::space::XL - theme::space::LG;
        ui_cards::reveal(self.tab_scroll.pos, lo, hi, f32::MAX)
    }

    fn sync_tab_strip(&mut self, focus: Option<FocusKey<u32>>, measure: &dyn Measure, dt: f32) -> bool {
        if !self.show_tabs() {
            return false;
        }
        let focused = self.current_tab(focus);
        self.tab_pop.step(focused.map(|_| 0), dt);
        let lays = self.tab_lays(measure);
        self.tabs_strip.update(
            self.selected as i32,
            focused.map_or(-1, |i| i as i32),
            |i| widgets::strip_span(&lays, i, TAB_H),
            SelMark::Travels,
            dt,
        );
        let before = (self.tab_scroll.pos, self.tab_scroll.vel);
        let target = self.tab_hscroll_target(measure, focused);
        self.tab_scroll.step(target, 240.0, dt);
        before != (self.tab_scroll.pos, self.tab_scroll.vel)
    }

    /// The ROWS / FOLLOW_LAYOUT hero. `hero_backdrop_url` and `title_logo_url` are painted here
    /// (the latter with the shared HeroLogo ink fit); `hero_video_url` and focus GIFs stay in the
    /// account mirror for wire parity, but this page has no video-plane or animated-GIF binding.
    fn draw_row_hero<H: ContentLike>(&self, p: Painter, f: &mut DrawFrame<'_, '_, H>, r: Rect) {
        let measure = f.measure;
        let hero = Rect::new(
            HERO_X,
            r.y + HERO_TOP,
            plx_ui::consts::SCR_W - 2.0 * HERO_X,
            HERO_H,
        );
        let sid = H::screen_inputs(f.cx).current_server.raw();
        let backdrop = self
            .hero_backdrop_url
            .as_deref()
            .filter(|url| !url.trim().is_empty())
            .or_else(|| self.cover_image_url.as_deref().filter(|url| !url.trim().is_empty()));
        let mut drew = false;
        if let Some(url) = backdrop {
            let art = plx_ui::tex::resolve_art_on(sid, url, 1920, 1080, false, None);
            if art.id != 0 {
                let uv = hero.cover_uv(art.w, art.h, plx_ui::Crop::Centre);
                p.tex_uv(art.id, uv, hero, HERO_RAD, theme::TINT_WHITE);
                drew = true;
            }
        }
        if !drew {
            // placeholder-exempt: absence, the folder supplied no hero/cover image; nothing will arrive
            // An absent hero image is absence, not a wait: the same never-sentinel collection
            // ground the card uses, so the title always has a stable surface.
            p.rrect_sheened(hero, HERO_RAD, theme::CARD_ABSENT);
        }
        // The hero copy sits on the left, as the original's follow-layout gradient protects it.
        p.rect(
            hero,
            HERO_RAD,
            theme::with_a(theme::SURFACE_APP, 0.78),
            theme::with_a(theme::SURFACE_APP, 0.16),
            0.0,
        );
        let text_x = hero.x + 48.0;
        let text_w = hero.w - 96.0;
        if !self.collection_title.is_empty() {
            let eyebrow = measure.fit_line(&self.collection_title, text_w, theme::size::LABEL, false);
            Label::new(eyebrow.as_ptr(), theme::size::LABEL, theme::TEXT_SECONDARY)
                .v(plx_ui::label::VAlign::CapTop)
                .draw(p, Rect::new(text_x, hero.y + 44.0, text_w, 0.0));
        }
        let band = Rect::new(text_x, hero.y + hero.h - 196.0, text_w, 136.0);
        if let Some(url) = self.title_logo_url.as_deref().filter(|url| !url.trim().is_empty()) {
            let logo = plx_ui::tex::resolve_art_on(
                sid,
                url,
                660,
                240,
                true,
                Some(plx_ui::art_fit::Derive::INK),
            );
            if logo.id != 0 {
                let ink = match logo.ink {
                    Some(plx_ui::art_fit::Ink::Box(box_)) => Some(box_),
                    _ => None,
                };
                let ((w, h), uv) = plx_ui::hero_logo::fit_ink(
                    plx_ui::hero_logo::LogoRung::Hero,
                    logo.w,
                    logo.h,
                    ink,
                    band.w.min(640.0),
                );
                let at = plx_ui::hero_logo::place(band, w, h, plx_ui::label::HAlign::Left);
                p.tex_uv(logo.id, uv, at, 0.0, theme::TEXT_PRIMARY);
                return;
            }
        }
        let title = measure.fit_line(&self.folder_title, band.w, theme::size::HERO, true);
        Label::new(title.as_ptr(), theme::size::HERO, theme::TEXT_PRIMARY)
            .bold()
            .v(plx_ui::label::VAlign::CapTop)
            .draw(p, Rect::new(band.x, band.y + 44.0, band.w, 0.0));
    }

    fn draw_source_notice<H: ContentLike>(
        &self,
        p: Painter,
        f: &mut DrawFrame<'_, '_, H>,
        r: Rect,
        index: usize,
    ) {
        let Some(tab) = self.tabs.get(index) else { return };
        let title = f.measure.fit_line(
            &tab.title,
            plx_ui::consts::SCR_W - 2.0 * theme::space::LG,
            theme::size::HEADLINE,
            true,
        );
        let p_title = f.painter.alpha(f.page_alpha).translate(0.0, r.y);
        plx_ui::cards::draw_heading_c(
            p_title,
            &title,
            c"",
            c"",
            theme::space::LG,
            0.0,
            1.0,
            f.measure,
        );
        let notice = tab
            .error
            .clone()
            .unwrap_or_else(|| unavailable_reason(&tab.provider));
        let notice = f.measure.fit_line(
            &notice,
            plx_ui::consts::SCR_W - 2.0 * theme::space::LG,
            theme::size::BODY,
            false,
        );
        Label::new(notice.as_ptr(), theme::size::BODY, theme::TEXT_SECONDARY)
            .v(plx_ui::label::VAlign::CapTop)
            .draw(p, Rect::new(
                theme::space::LG,
                r.y + SHELF_HEADING_H - 6.0,
                plx_ui::consts::SCR_W - 2.0 * theme::space::LG,
                0.0,
            ));
    }

    fn draw_tab_header<H: ContentLike>(&self, p: Painter, f: &mut DrawFrame<'_, '_, H>, r: Rect) {
        let measure = f.measure;
        if !self.collection_title.is_empty() {
            Label::new(self.eyebrow_c.as_ptr(), theme::size::LABEL, theme::TEXT_SECONDARY)
                .v(plx_ui::label::VAlign::CapTop)
                .draw(p, Rect::new(theme::space::LG, r.y + EYEBROW_Y, plx_ui::consts::SCR_W - 2.0 * theme::space::LG, 0.0));
        }
        let title = measure.fit_line(
            &self.folder_title,
            plx_ui::consts::SCR_W - 2.0 * theme::space::LG,
            theme::size::DISPLAY,
            true,
        );
        Label::new(title.as_ptr(), theme::size::DISPLAY, theme::TEXT_PRIMARY)
            .bold()
            .v(plx_ui::label::VAlign::CapTop)
            .draw(p, Rect::new(theme::space::LG, r.y + TITLE_Y, plx_ui::consts::SCR_W - 2.0 * theme::space::LG, 0.0));
        if !self.show_tabs() {
            return;
        }
        let lays = self.tab_lays(measure);
        let clip = Rect::new(theme::space::LG, r.y + TAB_Y - theme::space::SM, plx_ui::consts::SCR_W - 2.0 * theme::space::LG, TAB_H + 2.0 * theme::space::SM);
        p.clip(clip);
        widgets::draw_strip(
            p,
            &self.tabs_strip,
            &lays,
            r.y + TAB_Y,
            TAB_H,
            self.tab_scroll.pos,
            TabGround::Plated { pop: self.tab_pop.scale_with(0, f.press) },
        );
        p.clip_clear();
    }
}

impl<H: ContentLike> StackPage<H> for Page {
    type Key = Sec;
    type Cards<'a> = TabCards<'a>;

    fn revision(&self, _cx: &Cx<'_, H>) -> u64 {
        self.revision
    }

    fn pending(&self, _cx: &Cx<'_, H>, want: &u32) -> bool {
        self.restore_focus == Some(*want)
            && if self.is_rows() {
                self.tabs.iter().any(|tab| tab.loading)
            } else {
                self.selected_tab().is_some_and(|tab| tab.loading)
            }
    }

    fn sections(&self, _cx: &Cx<'_, H>, out: &mut Vec<SectionSpec<Sec>>) {
        if self.is_rows() {
            out.push(SectionSpec::new(
                Sec::Head,
                ui_cards::Kind::Custom { height: ROW_HEAD_H, focusable: false },
                HEAD_GROUP,
            ).ranked(0).named("head"));
            let mut rank = 1;
            for (index, tab) in self.tabs.iter().enumerate() {
                if tab.source_index < 0 {
                    continue;
                }
                let kind = if tab.items.is_empty() && (tab.error.is_some() || !tab.available) {
                    ui_cards::Kind::Custom { height: SHELF_HEADING_H + 64.0, focusable: false }
                } else {
                    ui_cards::Kind::Shelf { style: &RowStyle::HOME, heading: SHELF_HEADING_H }
                };
                let key = if matches!(kind, ui_cards::Kind::Custom { .. }) {
                    Sec::Notice(index)
                } else {
                    Sec::Shelf(index)
                };
                out.push(SectionSpec::new(
                    key,
                    kind,
                    GroupId(SHELF_GROUP_BASE + index as u32),
                ).ranked(rank).named_at("source", index));
                rank += 1;
            }
            out.push(SectionSpec::new(
                Sec::Status,
                ui_cards::Kind::Overlay { rect: self.status_frame(), focusable: self.can_retry() },
                STATUS_GROUP,
            ).ranked(1000).named("status"));
            return;
        }
        let tabs_focusable = self.show_tabs();
        out.push(SectionSpec::new(
            Sec::Head,
            ui_cards::Kind::Custom { height: HEAD_H, focusable: tabs_focusable },
            HEAD_GROUP,
        ).ranked(0).named("head"));
        out.push(SectionSpec::new(
            Sec::Items,
            ui_cards::Kind::Grid { spec: GridSpec::new(HEAD_H, GRID_EDGE) },
            GRID_GROUP,
        ).ranked(1).named("items"));
        out.push(SectionSpec::new(
            Sec::Status,
            ui_cards::Kind::Overlay { rect: self.status_frame(), focusable: self.can_retry() },
            STATUS_GROUP,
        ).ranked(2).named("status"));
    }

    fn fallback(&self, _cx: &Cx<'_, H>, out: &mut Vec<Sec>) {
        if self.is_rows() {
            out.push(Sec::Head);
            out.extend((0..self.tabs.len()).filter_map(|index| {
                let tab = self.tabs.get(index)?;
                (tab.source_index >= 0).then_some(if tab.items.is_empty() && tab.error.is_some() {
                    Sec::Notice(index)
                } else {
                    Sec::Shelf(index)
                })
            }));
            out.push(Sec::Status);
        } else {
            out.extend([Sec::Head, Sec::Items, Sec::Status]);
        }
    }

    fn cards<'a>(&'a self, cx: &'a Cx<'_, H>, k: Sec) -> Option<Self::Cards<'a>> {
        let index = match k {
            Sec::Items => self.selected,
            Sec::Shelf(index) => index,
            _ => return None,
        };
        self.tabs.get(index).map(|tab| TabCards {
            tab,
            policy: super::registry::captions::policy_for(H::screen_inputs(cx)),
        })
    }

    fn caption_policy(&self, cx: &Cx<'_, H>, k: Sec) -> Option<plx_ui::caption_policy::CaptionPolicy> {
        matches!(k, Sec::Items | Sec::Shelf(_))
            .then(|| super::registry::captions::policy_for(H::screen_inputs(cx)))
    }

    fn plain_len(&self, k: Sec) -> usize {
        match k {
            Sec::Head => if self.show_tabs() { self.tabs.len() } else { 0 },
            Sec::Status => usize::from(self.can_retry()),
            Sec::Items | Sec::Shelf(_) | Sec::Notice(_) => 0,
        }
    }

    fn plain_elem(&self, k: Sec, n: usize) -> Option<u32> {
        match k {
            Sec::Head => (self.show_tabs() && n < self.tabs.len()).then_some(TAB_ELEM_BASE + n as u32),
            Sec::Status => (n == 0 && self.can_retry()).then_some(RETRY_ELEM),
            Sec::Items | Sec::Shelf(_) | Sec::Notice(_) => None,
        }
    }

    fn plain_step(&self, k: Sec, at: usize, dir: Dir) -> Option<usize> {
        if k != Sec::Head || !self.show_tabs() {
            return None;
        }
        match dir {
            Dir::Left => at.checked_sub(1),
            Dir::Right => {
                let next = at.checked_add(1)?;
                (next < self.tabs.len()).then_some(next)
            }
            _ => None,
        }
    }

    fn focus_rect(&self, _cx: &Cx<'_, H>, k: Sec, section: Rect) -> Rect {
        match k {
            Sec::Head if self.show_tabs() => Rect::new(
                theme::space::LG,
                section.y + TAB_Y,
                plx_ui::consts::SCR_W - 2.0 * theme::space::LG,
                TAB_H,
            ),
            Sec::Head => section,
            Sec::Status => self.status_frame(),
            Sec::Items | Sec::Shelf(_) | Sec::Notice(_) => section,
        }
    }

    fn element_rect(&self, cx: &Cx<'_, H>, k: Sec, n: usize, section: Rect) -> Rect {
        match k {
            Sec::Head => self
                .tab_rects(cx.measure)
                .get(n)
                .map_or(section, |rect| Rect::new(rect.x, section.y + TAB_Y, rect.w, rect.h)),
            Sec::Status => self
                .status_overlay(0, c"")
                .action_frame_measured(cx.measure)
                .unwrap_or_else(|| self.status_frame()),
            Sec::Items | Sec::Shelf(_) | Sec::Notice(_) => section,
        }
    }

    fn plain_group(&self, _cx: &Cx<'_, H>, k: Sec, id: GroupId, extent: Rect) -> GroupSpec {
        match k {
            Sec::Head => GroupSpec {
                id,
                kind: GroupKind::Row { wrap: false },
                seat: Seat::Remembered,
                reachable: AxisMask::BOTH,
                edge: [EdgeRule::Stop, EdgeRule::Geometric, EdgeRule::Stop, EdgeRule::Stop],
                extent,
                len: self.tabs.len(),
                elem: ElemKind::Bare,
            },
            Sec::Status => GroupSpec {
                id,
                kind: GroupKind::Row { wrap: false },
                seat: Seat::First,
                reachable: AxisMask::BOTH,
                edge: [EdgeRule::Geometric, EdgeRule::Geometric, EdgeRule::Stop, EdgeRule::Stop],
                extent,
                len: usize::from(self.can_retry()),
                elem: ElemKind::Control,
            },
            Sec::Items | Sec::Shelf(_) | Sec::Notice(_) => GroupSpec {
                id,
                kind: GroupKind::Free,
                seat: Seat::First,
                reachable: AxisMask::BOTH,
                edge: [EdgeRule::Stop; 4],
                extent,
                len: 0,
                elem: ElemKind::Bare,
            },
        }
    }

    fn plain_a11y<'a>(&'a self, _cx: &Cx<'_, H>, k: Sec, n: usize, a11y: A11y<'a>) -> A11y<'a> {
        match k {
            Sec::Head => match self.tabs.get(n) {
                Some(tab) => a11y.with_label(tab.title.as_str()),
                None => a11y,
            },
            Sec::Status => a11y.with_label(plx_os::i18n::msg::browse_action_retry()),
            Sec::Items | Sec::Shelf(_) | Sec::Notice(_) => a11y,
        }
    }

    fn shelf_foot(&self, _cx: &Cx<'_, H>, k: Sec) -> f32 {
        if !self.is_rows() {
            return 0.0;
        }
        let last = self.tabs.iter().rposition(|tab| tab.source_index >= 0);
        match k {
            Sec::Shelf(index) if Some(index) != last => SHELF_FOOT,
            _ => 0.0,
        }
    }

    fn draw_heading(&self, k: Sec, f: &mut DrawFrame<'_, '_, H>, r: Rect, lift: f32) {
        let Sec::Shelf(index) = k else { return };
        let Some(tab) = self.tabs.get(index) else { return };
        let title = f.measure.fit_line(
            &tab.title,
            plx_ui::consts::SCR_W - 2.0 * theme::space::LG,
            theme::size::HEADLINE,
            true,
        );
        let p = f.painter.alpha(f.page_alpha).translate(0.0, r.y);
        plx_ui::cards::draw_heading_c(
            p,
            &title,
            c"",
            c"",
            theme::space::LG,
            -lift,
            1.0,
            f.measure,
        );
    }

    fn custom_draw(&self, k: Sec, f: &mut DrawFrame<'_, '_, H>, r: Rect, _scroll: f32) {
        let p = f.painter.alpha(f.page_alpha);
        match k {
            Sec::Head if self.is_rows() => self.draw_row_hero(p, f, r),
            Sec::Head => self.draw_tab_header(p, f, r),
            Sec::Status => {
                if self.status_visible() {
                    let focused = f.focus.current.is_some_and(|key| key.entry == self.entry && key.elem == RETRY_ELEM);
                    let reason = CString::new(self.status_reason()).unwrap_or_default();
                    let overlay = self.status_overlay(f.cx.tick.ms, reason.as_c_str()).focused(focused);
                    overlay.draw_measured(&Env::inert(), p, f.measure);
                }
            }
            Sec::Items | Sec::Shelf(_) => {}
            Sec::Notice(index) => self.draw_source_notice(p, f, r, index),
        }
    }
}

plx_ui::focusable_via_view!(NuvioCollectionScreen, H: [ContentLike], view);

pub struct NuvioCollectionScreen {
    page: Page,
    stack: Stack<Sec>,
    ground: PageGround,
}

impl NuvioCollectionScreen {
    pub const SHAPE: &'static str = "NuvioCollectionScreen{collection_id:str,folder_id:str,info:u8,info_pending:u32,error:bool,mode:u32,selected:u32,tabs:[{source:i32,loaded:bool,loading:bool,items:usize,has_more:bool}],stack:Stack{scroll:{pos:f32,vel:f32},target:f32,sections:[Grid{bands,pop}|Shelf{row,pop}]}}";

    pub fn new(entry: EntryId, collection_id: String, folder_id: String) -> Self {
        Self {
            page: Page::new(entry, collection_id, folder_id),
            stack: Stack::new(entry).home_when_unfocused(true),
            ground: PageGround::new(),
        }
    }

    pub fn restore(&mut self, memory: &NuvioCollectionFolderMemory) {
        self.page.cards.merge(&memory.cards, FIRST_CARD_ELEM, "nuvio-collection");
        self.page.restore_tab = Some(memory.selected_tab);
        self.page.restore_focus = memory.focus_elem;
        self.page.restore_index = memory.focus_index;
        let shelves = memory
            .shelves
            .iter()
            .map(|(index, scroll)| (Sec::Shelf(*index as usize), *scroll))
            .collect();
        self.stack.restore(&StackMemory { scroll: memory.scroll, shelves });
    }

    fn view<H: ContentLike>(&self) -> impl Focusable<H> + '_ {
        self.stack.view(&self.page)
    }

    fn entry(&self) -> EntryId {
        self.page.entry
    }

    fn memory(&self, focus: Option<FocusKey<u32>>) -> NuvioCollectionFolderMemory {
        let focus_elem = focus.filter(|key| key.entry == self.entry()).map(|key| key.elem);
        let stack = self.stack.memory();
        let shelves = stack
            .shelves
            .into_iter()
            .filter_map(|(sec, scroll)| match sec {
                Sec::Shelf(index) => Some((index as u32, scroll)),
                _ => None,
            })
            .collect();
        NuvioCollectionFolderMemory {
            cards: self.page.cards.clone(),
            selected_tab: self.page.selected,
            scroll: stack.scroll,
            shelves,
            focus_elem,
            focus_index: focus_elem.and_then(|elem| self.page.item_index_any(elem)),
        }
    }

    fn open_focused<H: ContentLike>(
        &mut self,
        sec: Sec,
        focus: Option<FocusKey<u32>>,
        fx: &mut Effects<'_, H>,
    ) {
        let Some(item) = self.page.focused_item(sec, focus) else { return };
        fx.push(Fx::App(AppFx::Content(ContentReq::Push(ContentArg::Detail {
            sid: item.sid,
            rk: item.rk.clone(),
        }))));
    }

    fn apply_nuvio<H: ContentLike>(
        &mut self,
        req: u32,
        result: &NuvioResult,
        cx: &Cx<'_, H>,
        fx: &mut Effects<'_, H>,
    ) -> bool {
        match result {
            NuvioResult::CollectionFolder(info) if self.page.info_pending == Some(req) => {
                self.page.info_pending = None;
                match info {
                    Some(info) => self.page.apply_info(info.clone()),
                    None => {
                        self.page.info_error = Some(plx_os::i18n::msg::browse_collection_unavailable().to_string());
                        self.page.bump();
                    }
                }
                if self.page.info.is_some() {
                    self.page.ensure_loaded(fx);
                }
                true
            }
            NuvioResult::CollectionFolderItems(page) => {
                let Some(index) = self
                    .page
                    .tabs
                    .iter()
                    .position(|tab| tab.pending == Some(req))
                else {
                    return true;
                };
                let sid = H::screen_inputs(cx).current_server;
                let append = self.page.tabs[index].pending_append;
                self.page.tabs[index].pending = None;
                self.page.tabs[index].pending_append = false;
                self.page.tabs[index].loading = false;
                match page.as_ref() {
                    Some(page) => {
                        let mut incoming: Vec<Arc<PmsMovie>> = page
                            .metadata
                            .iter()
                            .map(|meta| Arc::new(parse_item(meta, sid)))
                            .collect();
                        if append {
                            let seen = self.page.tabs[index]
                                .items
                                .iter()
                                .map(|item| item.rk.as_str())
                                .collect::<std::collections::HashSet<_>>();
                            incoming.retain(|item| !seen.contains(item.rk.as_str()));
                            self.page.tabs[index].items.extend(incoming);
                        } else {
                            self.page.tabs[index].items = incoming;
                        }
                        let elems = {
                            let tab = &self.page.tabs[index];
                            self.page.cards.intern_all(
                                tab.items.iter().map(|item| (item.sid, item.rk.as_str())),
                                "nuvio-collection",
                            )
                        };
                        let tab = &mut self.page.tabs[index];
                        tab.elems = elems;
                        tab.next_skip = page.next_skip as u32;
                        tab.has_more = page.has_more;
                        tab.loaded = true;
                        tab.error = page.error.clone();
                        tab.epoch = tab.epoch.wrapping_add(1);
                        tab.revision = tab.revision.wrapping_add(1);
                        let live: std::collections::HashSet<u32> = self
                            .page
                            .tabs
                            .iter()
                            .flat_map(|tab| tab.elems.iter().copied())
                            .collect();
                        self.page.cards.prune(256, |elem| live.contains(&elem));
                    }
                    None => {
                        let tab = &mut self.page.tabs[index];
                        tab.loaded = true;
                        tab.error = Some(plx_os::i18n::msg::browse_auth_unreachable().to_string());
                        tab.epoch = tab.epoch.wrapping_add(1);
                        tab.revision = tab.revision.wrapping_add(1);
                    }
                }
                self.page.bump();
                true
            }
            _ => false,
        }
    }

    fn handle_tick<H: ContentLike>(&mut self, t: Tick, cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) {
        let changed = self.page.sync_tab_strip(cx.focus.current, cx.measure, t.dt());
        if changed {
            fx.note(PresentEvent::Motion);
        }
        let restored_landed = self
            .page
            .restore_focus
            .is_some_and(|want| self.page.tabs.iter().any(|tab| tab.elems.contains(&want)));
        if restored_landed {
            // The remembered card has landed; release the pending guard so the engine can seat it.
            self.page.restore_focus = None;
            fx.invalidate(Provenance::Landing(fx.from()));
        }
    }

    fn request_more<H: ContentLike>(&mut self, index: usize, fx: &mut Effects<'_, H>) {
        if self.page.tabs.get(index).is_some_and(|tab| tab.has_more && !tab.loading && tab.available) {
            self.page.request_items(index, true, fx);
        }
    }
}

impl<H: ContentLike> Machine<H> for NuvioCollectionScreen {
    type Ev = ScreenEvent<H>;

    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> Handled {
        let mut handled = Handled::No;
        // Landed shim answers update the page before the stack reads its sections this frame.
        if let ScreenEvent::Async(RequestId(req), AppMsg::Nuvio(result)) = ev {
            if self.apply_nuvio(*req, result, cx, fx) {
                handled = Handled::Yes;
                fx.invalidate(Provenance::Landing(fx.from()));
            }
        }
        match ev {
            ScreenEvent::RestoreMemory(PageMemory::NuvioCollectionFolder(memory)) => {
                self.restore(memory);
                handled = Handled::Yes;
            }
            ScreenEvent::Enter(_) | ScreenEvent::Uncover => {
                self.page.ensure_loaded(fx);
                handled = Handled::Yes;
                fx.invalidate(Provenance::Nav);
            }
            ScreenEvent::FocusMoved { to, by, .. } => {
                if let Some(index) = self.page.current_tab(Some(*to)) {
                    self.page.pick_tab(index, fx);
                }
                if matches!(by, By::Dir | By::Pointer | By::Script) {
                    self.page.restore_focus = None;
                    self.page.restore_index = None;
                }
                handled = Handled::Yes;
                fx.invalidate(Provenance::Input);
            }
            ScreenEvent::Activate(elem) => {
                if let Some(offset) = elem.checked_sub(TAB_ELEM_BASE) {
                    let index = offset as usize;
                    if self.page.show_tabs() && index < self.page.tabs.len() {
                        self.page.pick_tab(index, fx);
                        handled = Handled::Yes;
                    }
                }
                if *elem == RETRY_ELEM {
                    self.page.retry(fx);
                    handled = Handled::Yes;
                }
            }
            ScreenEvent::Input(InputEvent { kind: InputKind::Key { key: Key::Back, edge: plx_machine::machine::Edge::Down, .. }, .. }) => {
                fx.push(Fx::App(AppFx::Content(ContentReq::Back)));
                return Handled::Yes;
            }
            _ => {}
        }

        let (card_sec, card) = match self.stack.on(&self.page, ev, cx, fx) {
            Some(StackEvent::Card(sec, card)) => (Some(sec), Some(card)),
            Some(StackEvent::Press(Sec::Head)) => {
                if let Some(index) = self.page.current_tab(cx.focus.current) {
                    self.page.pick_tab(index, fx);
                }
                (None, None)
            }
            Some(StackEvent::Press(Sec::Status)) => {
                self.page.retry(fx);
                (None, None)
            }
            _ => (None, None),
        };

        match ev {
            ScreenEvent::Tick(t) => {
                self.handle_tick(*t, cx, fx);
                if let Some(CardEvent::Want(_)) = card {
                    let index = match card_sec {
                        Some(Sec::Shelf(index)) => index,
                        _ => self.page.selected,
                    };
                    self.request_more(index, fx);
                }
                Handled::Yes
            }
            ScreenEvent::PressCommit(_) => {
                if let Some(CardEvent::Activate(_)) = card {
                    self.open_focused(card_sec.unwrap_or(Sec::Items), cx.focus.current, fx);
                }
                Handled::Yes
            }
            _ if handled == Handled::Yes => Handled::Yes,
            _ => Handled::No,
        }
    }
}

impl<H: ContentLike> Screen<H> for NuvioCollectionScreen {
    fn name(&self) -> &'static str {
        super::registry::word::NUVIO_COLLECTION
    }
    fn state(&self) -> &dyn LogicalState {
        self
    }
    fn crumb(&self, _cx: &Cx<'_, H>) -> Option<Cow<'_, str>> {
        None
    }
    fn prepare(&mut self, _budget: &mut plx_ui::frame::Budget, _cx: &Cx<'_, H>) {}
    fn draw(&mut self, f: &mut DrawFrame<'_, '_, H>) {
        let p = f.painter.alpha(f.page_alpha);
        self.ground.draw(p, Rect::FULL);
        self.stack.view(&self.page).paint(f);
    }
    fn render(&self) -> RenderStrategy {
        RenderStrategy::Page
    }
    fn focus_source(&self) -> FocusSource {
        FocusSource::Engine
    }
    fn hit_source(&self) -> HitSource {
        HitSource::Engine
    }
    fn held_step_ms(&self) -> Option<u32> {
        Some(super::registry::CARD_REPEAT_MS)
    }
    fn memory_at(&self, focus: Option<FocusKey<u32>>) -> PageMemory {
        PageMemory::NuvioCollectionFolder(self.memory(focus))
    }
    fn glides(&self) -> bool {
        true
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

impl LogicalState for NuvioCollectionScreen {
    fn write(&self, c: &mut Canon) {
        c.str(&self.page.collection_id).str(&self.page.folder_id);
        let info = match (&self.page.info, self.page.info_error.is_some()) {
            (_, true) => 2u32,
            (Some(_), false) => 1,
            (None, false) => 0,
        };
        c.u32(info).u32(self.page.info_pending.unwrap_or(0)).u32(self.page.view_mode.code()).u32(self.page.selected as u32);
        c.seq(self.page.tabs.len());
        for tab in &self.page.tabs {
            c.u32(tab.source_index as u32).bool(tab.loaded).bool(tab.loading).seq(tab.items.len()).bool(tab.has_more);
        }
        self.stack.write(c);
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!(
            "nuvio_collection collection={} folder={} info={} mode={} tabs={} selected={}",
            self.page.collection_id,
            self.page.folder_id,
            self.page.info.is_some(),
            self.page.view_mode.code(),
            self.page.tabs.len(),
            self.page.selected
        ));
    }
}


#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use plx_machine::machine::{
        Cx, Effects, FocusRead, Host, InputOwner, InstanceId, MachineId, PressRead, Stamped, Tick,
    };
    use plx_plex::plex::Metadata;
    use plx_plex::plex::nuvio::NuvioCollectionFolderPage;
    use plx_ui::fixture::FixtureMeasure;
    use plx_ui::screen::{Enter, FocusTarget};

    struct TestHost;
    impl Host for TestHost {
        type Arg = super::super::registry::SettingsPage;
        type Fx = AppFx;
        type Msg = AppMsg;
        type Elem = u32;
        type Views<'a> = ();
        type Init = super::super::registry::NoInit;
        type Memory = PageMemory;
    }
    impl super::super::registry::ScreenInputsLike for TestHost {
        fn screen_inputs<'a>(_: &Cx<'a, Self>) -> &'a super::super::registry::ScreenInputs {
            super::super::registry::caption_fixture()
        }
    }

    const ENTRY: EntryId = EntryId(9);

    fn info() -> NuvioCollectionFolderInfo {
        NuvioCollectionFolderInfo {
            collection_id: "c1".into(),
            collection_title: "Favoritos".into(),
            folder_id: "f1".into(),
            folder_title: "Marvel".into(),
            view_mode: "TABBED_GRID".into(),
            show_all_tab: true,
            tile_shape: "SQUARE".into(),
            hide_title: false,
            focus_glow_enabled: true,
            sources: vec![
                plx_plex::plex::nuvio::NuvioCollectionFolderSource {
                    index: 0, title: "Movies".into(), provider: "addon".into(), available: true,
                },
                plx_plex::plex::nuvio::NuvioCollectionFolderSource {
                    index: 1, title: "Discover".into(), provider: "tmdb".into(), available: true,
                },
            ],
            ..Default::default()
        }
    }

    fn meta(rk: &str, title: &str) -> Metadata {
        Metadata {
            kind: "movie".into(),
            rating_key: rk.into(),
            title: title.into(),
            ..Default::default()
        }
    }

    fn page(metadata: Vec<Metadata>, has_more: bool, next_skip: usize) -> NuvioCollectionFolderPage {
        NuvioCollectionFolderPage { metadata, offset: 0, next_skip, has_more, error: None }
    }

    fn cx(focus: Option<FocusKey<u32>>) -> Cx<'static, TestHost> {
        Cx {
            views: (),
            tick: Tick { ms: 0, dt_us: 16_667 },
            measure: &FixtureMeasure,
            press: PressRead::default(),
            modal: Default::default(),
            page_image: Default::default(),
            hold_hint: Default::default(),
            focus: FocusRead { current: focus, ..Default::default() },
            owner: InputOwner::Entry(ENTRY),
        }
    }

    fn step(
        screen: &mut NuvioCollectionScreen,
        ev: ScreenEvent<TestHost>,
        focus: Option<FocusKey<u32>>,
    ) -> Vec<Stamped<TestHost>> {
        let mut present = plx_machine::present::Present::new();
        let mut out = Vec::new();
        {
            let mut fx = Effects::new(
                &mut out,
                MachineId::Instance(InstanceId(9)),
                &mut present,
            );
            Machine::<TestHost>::step(screen, &ev, &cx(focus), &mut fx);
        }
        out
    }

    fn nuvio(fx: Vec<Stamped<TestHost>>) -> Vec<NuvioReq> {
        fx.into_iter().filter_map(|stamped| match stamped.fx {
            Fx::App(AppFx::Nuvio(req)) => Some(req),
            _ => None,
        }).collect()
    }

    fn request_id(req: &NuvioReq) -> u32 {
        match req {
            NuvioReq::CollectionFolder { reply, .. }
            | NuvioReq::CollectionFolderItems { reply, .. } => reply.request,
            _ => panic!("not a collection request"),
        }
    }

    fn loaded() -> NuvioCollectionScreen {
        let mut screen = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        screen.page.apply_info(info());
        screen.page.tabs[0].items = vec![Arc::new(parse_item(&meta("1", "A"), plx_plex::plex::ServerId::UNSET))];
        screen.page.tabs[0].elems = screen.page.cards.intern_all(
            screen.page.tabs[0].items.iter().map(|item| (item.sid, item.rk.as_str())),
            "nuvio-collection",
        );
        screen.page.tabs[0].loaded = true;
        screen.page.tabs[0].has_more = true;
        screen.page.tabs[0].next_skip = 24;
        screen.page.bump();
        step(&mut screen, ScreenEvent::Tick(Tick { ms: 0, dt_us: 16_667 }), None);
        screen
    }

    #[test]
    fn opening_a_folder_loads_info_then_the_selected_source_on_demand() {
        let mut screen = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        // Enter asks for the folder header, not for any source items.
        let fx = step(&mut screen, ScreenEvent::Enter(Enter::Fresh { focus: FocusTarget::FirstInGroup(HEAD_GROUP) }), None);
        let reqs = nuvio(fx);
        let req = reqs.first().expect("folder info request");
        assert!(matches!(req, NuvioReq::CollectionFolder { collection_id, folder_id, .. }
            if collection_id == "c1" && folder_id == "f1"));
        let req_id = request_id(req);
        // The info landing creates the All tab plus the two source tabs, and only then asks for
        // the selected (All) source's first page.
        let fx = step(&mut screen, ScreenEvent::Async(RequestId(req_id), AppMsg::Nuvio(NuvioResult::CollectionFolder(Some(info())))), None);
        let reqs = nuvio(fx);
        assert!(matches!(reqs.first(), Some(NuvioReq::CollectionFolderItems { source_index: -1, skip: 0, .. })));
        assert_eq!(screen.page.tabs.len(), 3);
        assert_eq!(screen.page.tabs[0].title, plx_os::i18n::msg::browse_library_all());
        assert_eq!(screen.page.tabs[1].title, "Movies");
        assert_eq!(screen.page.tabs[2].title, "Discover");
    }

    #[test]
    fn changing_tabs_requests_the_right_source_and_paginates_at_next_skip() {
        let mut screen = loaded();
        // The loaded fixture's All tab is at index 0; move to the Movies tab.
        let movies_elem = TAB_ELEM_BASE + 1;
        let fx = step(
            &mut screen,
            ScreenEvent::FocusMoved {
                from: None,
                to: FocusKey { entry: ENTRY, elem: movies_elem },
                by: By::Dir,
            },
            Some(FocusKey { entry: ENTRY, elem: movies_elem }),
        );
        let reqs = nuvio(fx);
        assert!(matches!(reqs.first(), Some(NuvioReq::CollectionFolderItems { source_index: 0, skip: 0, limit: 24, .. })));
        let req_id = request_id(&reqs[0]);
        let fx = step(
            &mut screen,
            ScreenEvent::Async(RequestId(req_id), AppMsg::Nuvio(NuvioResult::CollectionFolderItems(Some(page(vec![meta("10", "M1")], true, 24))))),
            None,
        );
        let _ = fx;
        assert_eq!(screen.page.tabs[1].items.len(), 1);
        assert!(screen.page.tabs[1].has_more);
        assert_eq!(screen.page.tabs[1].next_skip, 24);
        // The next page is asked at the source's next skip, not at zero again.
        let mut present = plx_machine::present::Present::new();
        let mut out = Vec::new();
        {
            let mut effects = Effects::new(&mut out, MachineId::Instance(InstanceId(9)), &mut present);
            screen.request_more(1, &mut effects);
        }
        let reqs = nuvio(out);
        assert!(matches!(reqs.first(), Some(NuvioReq::CollectionFolderItems { source_index: 0, skip: 24, .. })));
    }

    #[test]
    fn a_second_page_appends_and_dedupes() {
        let mut screen = loaded();
        screen.page.tabs[0].items = vec![Arc::new(parse_item(&meta("1", "A"), plx_plex::plex::ServerId::UNSET))];
        screen.page.tabs[0].elems = screen.page.cards.intern_all(
            screen.page.tabs[0].items.iter().map(|item| (item.sid, item.rk.as_str())),
            "nuvio-collection",
        );
        screen.page.tabs[0].pending = Some(7);
        screen.page.tabs[0].pending_append = true;
        screen.page.tabs[0].loading = true;
        let ev = ScreenEvent::Async(
            RequestId(7),
            AppMsg::Nuvio(NuvioResult::CollectionFolderItems(Some(page(
                vec![meta("1", "A"), meta("2", "B")], false, 2,
            )))),
        );
        step(&mut screen, ev, None);
        let titles: Vec<_> = screen.page.tabs[0].items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, vec!["A", "B"]);
        assert_eq!(screen.page.tabs[0].elems.len(), 2);
    }

    #[test]
    fn a_press_commit_on_a_card_opens_the_normal_detail_route() {
        let mut screen = loaded();
        let card = FocusKey { entry: ENTRY, elem: FIRST_CARD_ELEM };
        let fx = step(&mut screen, ScreenEvent::PressCommit(plx_machine::machine::PressId(1)), Some(card));
        let pushed = fx.into_iter().find_map(|stamped| match stamped.fx {
            Fx::App(AppFx::Content(ContentReq::Push(ContentArg::Detail { sid, rk }))) => Some((sid, rk)),
            _ => None,
        }).expect("detail push");
        assert_eq!(pushed.1, "1");
    }

    #[test]
    fn an_unavailable_source_degrades_to_a_retryable_error_not_a_fatal_folder() {
        let mut screen = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        let mut info = info();
        info.sources[0].available = false;
        screen.page.apply_info(info);
        screen.page.tabs[1].available = false;
        screen.page.tabs[1].loaded = true;
        screen.page.tabs[1].error = Some("The source addon is unavailable".into());
        screen.page.selected = 1;
        screen.page.bump();
        assert!(screen.page.status_visible());
        assert_eq!(screen.page.status_kind(), PhaseKind::Failed);
        assert!(!screen.page.can_retry(), "a missing source has no network retry");
    }

    #[test]
    fn a_single_source_folder_has_no_tabs_and_loads_that_source_directly() {
        let mut screen = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        let start = step(
            &mut screen,
            ScreenEvent::Enter(Enter::Fresh { focus: FocusTarget::FirstInGroup(HEAD_GROUP) }),
            None,
        );
        let req_id = request_id(nuvio(start).first().expect("info request"));
        let mut one = info();
        one.show_all_tab = true;
        one.sources.truncate(1);
        let fx = step(
            &mut screen,
            ScreenEvent::Async(
                RequestId(req_id),
                AppMsg::Nuvio(NuvioResult::CollectionFolder(Some(one))),
            ),
            None,
        );
        assert_eq!(screen.page.tabs.len(), 1);
        assert!(!screen.page.show_tabs());
        let reqs = nuvio(fx);
        assert!(matches!(reqs.first(), Some(NuvioReq::CollectionFolderItems { source_index: 0, skip: 0, .. })));
    }

    #[test]
    fn show_all_tab_false_keeps_only_the_real_source_tabs() {
        let mut screen = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        let start = step(
            &mut screen,
            ScreenEvent::Enter(Enter::Fresh { focus: FocusTarget::FirstInGroup(HEAD_GROUP) }),
            None,
        );
        let req_id = request_id(nuvio(start).first().expect("info request"));
        let mut without_all = info();
        without_all.show_all_tab = false;
        let _ = step(
            &mut screen,
            ScreenEvent::Async(
                RequestId(req_id),
                AppMsg::Nuvio(NuvioResult::CollectionFolder(Some(without_all))),
            ),
            None,
        );
        assert_eq!(screen.page.tabs.len(), 2);
        assert_eq!(screen.page.tabs[0].title, "Movies");
        assert_eq!(screen.page.tabs[1].title, "Discover");
        assert!(screen.page.show_tabs());
    }

    #[test]
    fn rows_view_mode_builds_one_shelf_per_source_and_loads_them_together() {
        let mut screen = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        let start = step(
            &mut screen,
            ScreenEvent::Enter(Enter::Fresh { focus: FocusTarget::FirstInGroup(HEAD_GROUP) }),
            None,
        );
        let req_id = request_id(nuvio(start).first().expect("info request"));
        let mut rows = info();
        rows.view_mode = "ROWS".into();
        let fx = step(
            &mut screen,
            ScreenEvent::Async(
                RequestId(req_id),
                AppMsg::Nuvio(NuvioResult::CollectionFolder(Some(rows))),
            ),
            None,
        );
        assert_eq!(screen.page.view_mode, ViewMode::Rows);
        assert_eq!(screen.page.tabs.len(), 2, "rows mode has no synthetic All tab");
        let reqs = nuvio(fx);
        assert_eq!(reqs.len(), 2, "every source shelf opens together");
        assert!(matches!(reqs[0], NuvioReq::CollectionFolderItems { source_index: 0, .. }));
        assert!(matches!(reqs[1], NuvioReq::CollectionFolderItems { source_index: 1, .. }));

        let mut sections = Vec::new();
        StackPage::<TestHost>::sections(&screen.page, &cx(None), &mut sections);
        assert!(matches!(sections[0].kind, ui_cards::Kind::Custom { .. }));
        assert!(matches!(sections[1].kind, ui_cards::Kind::Shelf { .. }));
        assert!(matches!(sections[2].kind, ui_cards::Kind::Shelf { .. }));
        assert!(matches!(sections[3].kind, ui_cards::Kind::Overlay { .. }));
    }

    #[test]
    fn rows_mode_keeps_an_unavailable_source_visible_as_an_inline_notice() {
        let mut screen = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        let start = step(
            &mut screen,
            ScreenEvent::Enter(Enter::Fresh { focus: FocusTarget::FirstInGroup(HEAD_GROUP) }),
            None,
        );
        let req_id = request_id(nuvio(start).first().expect("info request"));
        let mut rows = info();
        rows.view_mode = "FOLLOW_LAYOUT".into();
        rows.sources[0].available = false;
        let _ = step(
            &mut screen,
            ScreenEvent::Async(
                RequestId(req_id),
                AppMsg::Nuvio(NuvioResult::CollectionFolder(Some(rows))),
            ),
            None,
        );
        let mut sections = Vec::new();
        StackPage::<TestHost>::sections(&screen.page, &cx(None), &mut sections);
        assert!(matches!(sections[1].kind, ui_cards::Kind::Custom { .. }), "an unavailable shelf is an inline notice");
        assert_eq!(sections[1].key, Sec::Notice(0));
        assert!(matches!(sections[2].kind, ui_cards::Kind::Shelf { .. }));
    }

    #[test]
    fn a_failed_source_reason_reaches_the_overlay_copy() {
        let mut screen = loaded();
        screen.page.selected = 1;
        screen.page.tabs[1].items.clear();
        screen.page.tabs[1].error = Some("TMDB is not configured".into());
        assert_eq!(screen.page.status_kind(), PhaseKind::Failed);
        assert_eq!(screen.page.status_reason(), "TMDB is not configured");
    }

    #[test]
    fn memory_roundtrip_keeps_selected_tab_scroll_and_focus() {
        let mut screen = loaded();
        screen.page.selected = 1;
        screen.stack.jump_to(180.0);
        let focus = Some(FocusKey { entry: ENTRY, elem: FIRST_CARD_ELEM });
        let memory = screen.memory(focus);
        let mut restored = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        restored.restore(&memory);
        assert_eq!(restored.page.restore_tab, Some(1));
        assert_eq!(restored.page.restore_focus, Some(FIRST_CARD_ELEM));
        assert_eq!(restored.stack.scroll(), 180.0);
        assert!(restored.page.cards.keys.iter().any(|key| key.rk == "1"));
    }

    #[test]
    fn rows_memory_round_trips_each_sources_horizontal_scroll() {
        let mut screen = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        let mut rows = info();
        rows.view_mode = "ROWS".into();
        screen.page.apply_info(rows);
        for (tab_index, tab) in screen.page.tabs.iter_mut().enumerate() {
            for item_index in 0..10 {
                tab.items.push(Arc::new(parse_item(
                    &meta(
                        &format!("row-{tab_index}-{item_index}"),
                        &format!("Item {tab_index}-{item_index}"),
                    ),
                    plx_plex::plex::ServerId::UNSET,
                )));
            }
            tab.loaded = true;
        }
        let elems = {
            let ids: Vec<_> = screen
                .page
                .tabs
                .iter()
                .flat_map(|tab| tab.items.iter().map(|item| (item.sid, item.rk.as_str())))
                .collect();
            screen.page.cards.intern_all(ids.into_iter(), "nuvio-collection")
        };
        let mut offset = 0;
        for tab in screen.page.tabs.iter_mut() {
            let n = tab.items.len();
            tab.elems = elems[offset..offset + n].to_vec();
            offset += n;
        }
        screen.page.bump();
        screen.stack.restore(&StackMemory {
            scroll: 42.0,
            shelves: vec![(Sec::Shelf(0), 120.0), (Sec::Shelf(1), 40.0)],
        });
        let _ = step(&mut screen, ScreenEvent::Tick(Tick { ms: 16, dt_us: 16_667 }), None);
        let memory = screen.memory(None);
        assert!(memory.scroll > 0.0, "the page scroll was restored before the spring settled");
        assert_eq!(memory.shelves, vec![(0, 120.0), (1, 40.0)]);

        let saved_scroll = memory.scroll;
        let mut restored = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        restored.restore(&memory);
        assert_eq!(restored.stack.memory().scroll, saved_scroll);
        assert_eq!(restored.page.restore_focus, None);
    }

    #[test]
    fn the_page_answers_accessibility_ids_for_tabs_and_cards() {
        assert!(!nuvio_collection_conforms().is_empty());
    }

    pub(crate) fn nuvio_collection_conforms() -> plx_ui::a11y::Namespaces {
        let mut screen = loaded();
        // One Tick lets the Stack lay out the custom head and the poster grid, so the id
        // conformance sees both focus groups.
        let _ = step(&mut screen, ScreenEvent::Tick(Tick { ms: 16, dt_us: 16_667 }), None);
        let mut out = vec![plx_ui::a11y::conform::<TestHost, _>(&screen, &cx(None))];

        // The rows layout has a hero, several source shelves and no tab strip: it must conform
        // as well, not just the default tabbed grid.
        let mut rows = NuvioCollectionScreen::new(ENTRY, "c1".into(), "f1".into());
        let mut info = info();
        info.view_mode = "ROWS".into();
        rows.page.apply_info(info);
        for (index, tab) in rows.page.tabs.iter_mut().enumerate() {
            tab.items.push(Arc::new(parse_item(
                &meta(&format!("row-{index}"), &format!("Item {index}")),
                plx_plex::plex::ServerId::UNSET,
            )));
            tab.loaded = true;
        }
        let elems = {
            let ids: Vec<_> = rows
                .page
                .tabs
                .iter()
                .flat_map(|tab| tab.items.iter().map(|item| (item.sid, item.rk.as_str())))
                .collect();
            rows.page.cards.intern_all(ids.into_iter(), "nuvio-collection")
        };
        let mut offset = 0;
        for tab in rows.page.tabs.iter_mut() {
            let n = tab.items.len();
            tab.elems = elems[offset..offset + n].to_vec();
            offset += n;
        }
        rows.page.bump();
        let _ = step(&mut rows, ScreenEvent::Tick(Tick { ms: 16, dt_us: 16_667 }), None);
        out.push(plx_ui::a11y::conform::<TestHost, _>(&rows, &cx(None)));
        out
    }
}
