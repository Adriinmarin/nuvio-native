//! Credential-free stream summaries and selection on the in-process Nuvio server.
use super::Client;
use super::Metadata;
use super::client::QueryBuilder;
use super::paging::{paged_path, PageReq};

#[derive(Clone, Default, Debug, PartialEq, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StreamChoice {
    pub index: usize,
    pub label: String,
    pub addon: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub height: Option<u32>,
    pub hdr: String,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub size_bytes: Option<u64>,
    pub bitrate_kbps: Option<u64>,
    /// P2P seeders, read out of the addon's text (`👤 123`, `👤 1.2k`). The shim already sends
    /// it in `/nuvio/streams`; the picker needs it to rank a swarm by whether anybody seeds it.
    pub seeders: Option<u32>,
}

#[derive(Clone, Default, serde::Deserialize)]
pub struct StreamList {
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub streams: Vec<StreamChoice>,
    // a stream-addon fault is not an empty answer. The picker shows a Retry row
    // instead of an empty menu when `failed`, and a partial hint when some addons answered.
    #[serde(default)]
    pub faulted: bool,
    #[serde(default)]
    pub failed: bool,
    #[serde(default, rename = "retryAfterMs")]
    pub retry_after_ms: u32,
    /// The ranked sidecars the shim has so far. The player's background poll appends
    /// the late ones to the playing item; the pickers ignore them.
    #[serde(default)]
    pub subtitles: Vec<StreamSubtitle>,
    #[serde(default, rename = "subtitlesComplete")]
    pub subtitles_complete: bool,
    /// The crowd markers (IntroDB/SkipDB) the shim's caches can already answer, in
    /// PMS shape. The player's poll appends them live; the pickers ignore them.
    #[serde(default)]
    pub markers: Vec<StreamMarker>,
    #[serde(default, rename = "markersComplete")]
    pub markers_complete: bool,
}

/// One crowd marker in a [`StreamList`] answer, in the shim's PMS shape. Its own
/// cloneable mirror of the models marker (which carries no `Clone`): the player
/// poll converts it at the append site.
#[derive(Clone, Default, Debug, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct StreamMarker {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "startTimeOffset")]
    pub start_time_offset: i64,
    #[serde(rename = "endTimeOffset")]
    pub end_time_offset: i64,
    #[serde(rename = "final")]
    pub is_final: bool,
}

/// One ranked sidecar in a [`StreamList`] answer: the delivery key/codec mirror the
/// Stream row the decision built for it, so a late append is the same row.
#[derive(Clone, Default, Debug, PartialEq, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StreamSubtitle {
    pub id: i64,
    pub lang: String,
    pub title: Option<String>,
    pub selected: bool,
    pub key: Option<String>,
    pub codec: Option<String>,
}

/// One Nuvio folder source as a tab the folder screen can render.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NuvioCollectionFolderSource {
    /// Zero-based source position in the folder; `-1` is the synthetic All tab.
    pub index: i32,
    pub title: String,
    pub provider: String,
    pub available: bool,
}

/// The folder header and its source tabs. The shim answers this from the durable account mirror;
/// no source fetch happens until the screen asks for a tab's items.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NuvioCollectionFolderInfo {
    pub collection_id: String,
    pub collection_title: String,
    pub folder_id: String,
    pub folder_title: String,
    pub view_mode: String,
    pub show_all_tab: bool,
    pub tile_shape: String,
    pub hide_title: bool,
    pub focus_glow_enabled: bool,
    pub cover_emoji: Option<String>,
    pub cover_image_url: Option<String>,
    pub hero_backdrop_url: Option<String>,
    pub hero_video_url: Option<String>,
    pub title_logo_url: Option<String>,
    pub sources: Vec<NuvioCollectionFolderSource>,
}

/// One page of a folder source, already in PMS `Metadata[]` shape so the screen maps it through
/// the same `plx_data::pms::parse_item` path every other catalog card uses.
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NuvioCollectionFolderPage {
    #[serde(rename = "Metadata")]
    pub metadata: Vec<Metadata>,
    pub offset: usize,
    pub next_skip: usize,
    pub has_more: bool,
    pub error: Option<String>,
}

impl Client {
    pub fn is_nuvio(&self) -> bool {
        self.machine_id() == "nuvionative-pmsshim-0001"
            || plx_base::local_server::get().is_some_and(|s| s.origin == self.origin().base())
    }

    /// `retry` asks the shim to drop this item's stream slot and fan out again now,
    /// bypassing the fault backoff. A normal poll leaves the slot alone.
    pub fn nuvio_streams(&self, rk: &str, retry: bool, duration_ms: i64) -> Option<StreamList> {
        if !self.is_nuvio() { return None; }
        let mut q = QueryBuilder::new("/nuvio/streams").str("ratingKey", rk);
        if retry { q = q.int("retry", 1); }
        // The playing file's probed duration, for the poll's marker parse; 0 (unknown)
        // sends nothing and the shim falls back to its row duration.
        q = q.opt_int("durationMs", duration_ms);
        let path = q.build();
        serde_json::from_slice(&self.get_bytes(&path)?).ok()
    }

    /// the shim answers `/library/metadata/{rk}/allLeaves` with every episode of
    /// a show in one hop, built from the already-cached series meta (`shim_pms.rs`'s `leaves()`).
    /// The detail data layer reads it instead of the serial season → season → episode chain so a
    /// show open costs one round trip rather than three. A real PMS has no such route: return None
    /// there so callers take the ordinary `/children` path unchanged.
    pub fn all_leaves(&self, rk: &str) -> Option<super::MediaContainer> {
        if !self.is_nuvio() { return None; }
        self.get_json(&format!("/library/metadata/{rk}/allLeaves"))
    }

    /// `GET /nuvio/collections/folder`: the durable account mirror's header and source tabs for
    /// one folder. This is metadata only; no addon/TMDB/Trakt request is made here.
    pub fn nuvio_collection_folder(
        &self,
        collection_id: &str,
        folder_id: &str,
    ) -> Option<NuvioCollectionFolderInfo> {
        if !self.is_nuvio() { return None; }
        let path = QueryBuilder::new("/nuvio/collections/folder")
            .str("collection_id", collection_id)
            .str("folder_id", folder_id)
            .build();
        serde_json::from_slice(&self.get_bytes(&path)?).ok()
    }

    /// `GET /nuvio/collections/folder?source=…&skip=…&limit=…`: one page of a folder source.
    /// `source_index == -1` addresses the synthetic All tab. The shim returns the already-resolved
    /// `Metadata[]` rows and pagination facts; the caller maps them through `parse_item`.
    pub fn nuvio_collection_folder_items(
        &self,
        collection_id: &str,
        folder_id: &str,
        source_index: i32,
        skip: usize,
        limit: usize,
    ) -> Option<NuvioCollectionFolderPage> {
        if !self.is_nuvio() { return None; }
        let base = QueryBuilder::new("/nuvio/collections/folder")
            .str("collection_id", collection_id)
            .str("folder_id", folder_id)
            .int("source", i64::from(source_index))
            .build();
        // Follow the PMS window convention (X-Plex-Container-Start/Size) rather than
        // reintroducing a private skip/limit spelling: the shim reads the same window.
        let path = paged_path(&base, PageReq { start: skip, size: limit });
        serde_json::from_slice(&self.get_bytes(&path)?).ok()
    }

    pub fn nuvio_select(&self, rk: &str, index: usize) -> bool {
        if !self.is_nuvio() { return false; }
        let path = QueryBuilder::new("/nuvio/select").str("ratingKey", rk).int("index", index as i64).build();
        self.get_bytes(&path).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|v| v["ok"] == true)
    }
}


#[derive(Clone, Copy, Default, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryState { pub signed_in: bool, pub saved: bool }

impl Client {
    pub fn nuvio_library(&self, rk: &str, saved: Option<bool>) -> Option<LibraryState> {
        if !self.is_nuvio() { return None; }
        let mut path = QueryBuilder::new("/nuvio/library").str("ratingKey", rk);
        let method = if let Some(saved) = saved {
            path = path.int("saved", i64::from(saved));
            crate::http::Method::Post
        } else { crate::http::Method::Get };
        serde_json::from_slice(&self.body_2xx(&path.build(), method, &[])?).ok()
    }
}

// the old fork's addon-enable seam, ported verbatim. The screens layer may not
// name `pmsshim` (it is a lower layer and cannot depend on the app), so Settings asks for the
// installed addon list and flips one through this registered control instead. Registration stays
// at boot in the application; no store record is introduced — the shim's own account prefs and
// `AddonBackend` remain the one durable source.
use std::sync::{Arc, OnceLock};

/// Runtime control over the installed addon set, registered by the app at boot (the screens
/// layer may not name `pmsshim` directly). `installed` returns `(key, display name, enabled)`.
/// One Home catalogue for Settings > Home catalogues: its stable key
/// (`addon-id/type/catalog-id`), the shelf heading Home itself shows, the name of
/// the addon it came from, and whether it stands on Home. The list is every
/// Home-eligible catalogue in effective Home order, hidden ones included in
/// place — the page toggles and reorders what it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeCatalogRow {
    pub key: String,
    pub title: String,
    pub addon: String,
    pub shown: bool,
}

pub trait AddonControl: Send + Sync {
    fn installed(&self) -> Vec<(String, String, bool)>;
    fn set_enabled(&self, key: String, enabled: bool) -> bool;
    /// Settings ▸ Addons ▸ Sync Addons. Pull the account's addon rows and
    /// reconcile locally; returns whether the work was queued. A pull only — never a cloud push.
    fn sync(&self) -> bool;
    /// Settings > Home catalogues' rows, in effective Home order. The default (no
    /// catalogue control registered) answers none, like every quiet seam above.
    fn home_catalogs(&self) -> Vec<HomeCatalogRow> {
        Vec::new()
    }
    /// Whether a Home catalogue preference is in effect (the page's Reset row is
    /// offered while one is recorded, exactly as Library order's is).
    fn home_catalogs_custom(&self) -> bool {
        false
    }
    /// The rows and the custom flag under ONE lock acquisition: a worker landing
    /// between two separate reads would hand the caller a mismatched pair for one
    /// rebuild. The default composes the two reads above for controls that cache
    /// nothing.
    fn home_catalog_snapshot(&self) -> (Vec<HomeCatalogRow>, bool) {
        (self.home_catalogs(), self.home_catalogs_custom())
    }
    /// Record a Home catalogue write: `order` is the catalogue keys in displayed
    /// order, `hidden` the keys switched off among them. Empty order and empty
    /// hidden is Reset. Returns whether the write was taken (queued optimistically
    /// where the control caches, as `set_enabled` does).
    fn set_home_catalogs(&self, _order: Vec<String>, _hidden: Vec<String>) -> bool {
        false
    }
}

static ADDON_CONTROL: OnceLock<Arc<dyn AddonControl>> = OnceLock::new();

pub fn register_addon_control(ctl: Arc<dyn AddonControl>) {
    let _ = ADDON_CONTROL.set(ctl);
}

pub fn installed_addons() -> Vec<(String, String, bool)> {
    ADDON_CONTROL.get().map(|c| c.installed()).unwrap_or_default()
}

pub fn set_addon_enabled(key: String, enabled: bool) -> bool {
    ADDON_CONTROL.get().map(|c| c.set_enabled(key, enabled)).unwrap_or(false)
}

/// the Settings row's Sync action. No-op (false) before the app registers a
/// control, so unit tests and pre-boot screens never invent account work.
pub fn sync_addons() -> bool {
    ADDON_CONTROL.get().map(|c| c.sync()).unwrap_or(false)
}

/// Settings > Home catalogues' rows. No-op (empty) before the app registers a
/// control, so unit tests and pre-boot screens never invent account work.
pub fn home_catalogs() -> Vec<HomeCatalogRow> {
    ADDON_CONTROL.get().map(|c| c.home_catalogs()).unwrap_or_default()
}

/// Whether a Home catalogue preference is in effect.
pub fn home_catalogs_custom() -> bool {
    ADDON_CONTROL.get().is_some_and(|c| c.home_catalogs_custom())
}

/// Record a Home catalogue write (see [`AddonControl::set_home_catalogs`]).
pub fn set_home_catalogs(order: Vec<String>, hidden: Vec<String>) -> bool {
    ADDON_CONTROL.get().is_some_and(|c| c.set_home_catalogs(order, hidden))
}

/// The rows and custom flag as ONE snapshot (see
/// [`AddonControl::home_catalog_snapshot`]).
pub fn home_catalog_snapshot() -> (Vec<HomeCatalogRow>, bool) {
    ADDON_CONTROL.get().map(|c| c.home_catalog_snapshot()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    /// before the app registers its boot control (the state of every unit-test
    /// process) a screen must see an empty addon list and a refused flip, never a panic. The
    /// once-set seam is deliberately quiet rather than fabricating a backend.
    #[test]
    fn addon_control_is_quiet_until_the_app_registers_it() {
        assert!(super::installed_addons().is_empty());
        assert!(!super::set_addon_enabled("https://addon.example/manifest.json".into(), true));
        assert!(!super::sync_addons());
        assert!(super::home_catalogs().is_empty());
        assert!(!super::home_catalogs_custom());
        assert!(!super::set_home_catalogs(vec!["a".into()], Vec::new()));
    }
}
