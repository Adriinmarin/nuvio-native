//! Pure Nuvio account-collection projections for the PMS shim.
//!
//! Home receives one hub per collection and one card per folder; the folder screen receives the
//! collection/folder header plus one resolved page at a time. The network-free projections here
//! keep that JSON shape testable without a live shim, addon or account.

use plx_stremio::nuvio_collections::{
    NuvioAddonSource, NuvioCollection, NuvioCollectionFolder, NuvioCollectionSource, NuvioSourcePage,
    NuvioTraktSource, NuvioTmdbSource,
};
use serde_json::{json, Value};

/// The stable folder-card identity required by the collection contract:
/// `collection:<collection_id>:<folder_id>`.
pub fn card_id(collection_id: &str, folder_id: &str) -> String {
    format!("collection:{collection_id}:{folder_id}")
}

/// The Home row key for one collection: `collection_<collection_id>`.
pub fn row_key(collection_id: &str) -> String {
    format!("collection_{collection_id}")
}

/// Collections in Home order: `pinToTop` first, preserving the account's own order inside each
/// group. The caller's folder-card builder is invoked only for collections with at least one
/// folder, so an empty collection never leaves an empty heading on Home.
pub fn collection_hubs(
    collections: &[NuvioCollection],
    mut folder_row: impl FnMut(&NuvioCollection, &NuvioCollectionFolder) -> Value,
) -> Vec<Value> {
    let mut ordered: Vec<&NuvioCollection> = collections.iter().collect();
    ordered.sort_by_key(|collection| !collection.pin_to_top);
    ordered
        .into_iter()
        .filter(|collection| !collection.folders.is_empty())
        .map(|collection| {
            let metadata: Vec<Value> = collection
                .folders
                .iter()
                .map(|folder| folder_row(collection, folder))
                .collect();
            json!({
                "title": collection.title,
                "type": "mixed",
                "hubIdentifier": row_key(&collection.id),
                "key": format!("/hubs/nuvio/collections/{}", collection.id),
                "size": metadata.len(),
                "totalSize": metadata.len(),
                "more": false,
                "Metadata": metadata,
            })
        })
        .collect()
}

/// One folder card in PMS `Metadata` shape, plus the additive `nuvioCollectionFolder` object Home
/// reads to open the folder screen. The numeric key is stable for the card's life and reserved
/// outside the real and TMDB ranges; the screen never sends it to Detail (it routes by the two
/// ids in the wire object).
pub fn folder_card_json(
    collection: &NuvioCollection,
    folder: &NuvioCollectionFolder,
    rating_key: i64,
) -> Value {
    let id = card_id(&collection.id, &folder.id);
    let cover = folder
        .cover_image_url
        .clone()
        .or_else(|| collection.backdrop_image_url.clone())
        .unwrap_or_default();
    let art = folder
        .hero_backdrop_url
        .clone()
        .or_else(|| folder.cover_image_url.clone())
        .or_else(|| collection.backdrop_image_url.clone())
        .unwrap_or_default();
    let title = if folder.hide_title { String::new() } else { folder.title.clone() };
    let mut row = json!({
        "ratingKey": rating_key.to_string(),
        "key": format!("/nuvio/collections/folder?collection_id={}&folder_id={}", collection.id, folder.id),
        "guid": id,
        "type": "collection",
        "title": title,
        "titleSort": folder.title,
        "librarySectionID": 0,
        "librarySectionTitle": collection.title,
        "summary": collection.title,
        "thumb": cover,
        "art": art,
        "childCount": folder.sources.len(),
        "updatedAt": 0,
        "nuvioCollectionFolder": nuvio_collection_folder_wire(collection, folder),
    });
    if let Some(logo) = folder.title_logo_url.as_deref().filter(|s| !s.trim().is_empty()) {
        row["clearLogo"] = json!(logo);
    }
    row
}

fn nuvio_collection_folder_wire(collection: &NuvioCollection, folder: &NuvioCollectionFolder) -> Value {
    json!({
        "collectionId": collection.id,
        "collectionTitle": collection.title,
        "folderId": folder.id,
        "folderTitle": folder.title,
        "cardId": card_id(&collection.id, &folder.id),
        "tileShape": folder.tile_shape.as_str(),
        "hideTitle": folder.hide_title,
        "focusGlowEnabled": collection.focus_glow_enabled,
        "viewMode": collection.view_mode.as_str(),
        "showAllTab": collection.show_all_tab,
        "focusGifUrl": folder.focus_gif_url,
        "focusGifEnabled": folder.focus_gif_enabled,
        "coverEmoji": folder.cover_emoji,
        "heroBackdropUrl": folder.hero_backdrop_url,
        "heroVideoUrl": folder.hero_video_url,
        "titleLogoUrl": folder.title_logo_url,
    })
}

/// The tab label the folder screen shows for one source. A source with no title falls back to
/// its catalog/provider identity so a tab is never blank.
pub fn source_title(source: &NuvioCollectionSource) -> String {
    let title = source.title().trim();
    if !title.is_empty() {
        return title.to_string();
    }
    match source {
        NuvioCollectionSource::Addon(s) => {
            if s.catalog_name.as_deref().is_some_and(|v| !v.trim().is_empty()) {
                s.catalog_name.clone().unwrap_or_default()
            } else if s.addon_name.as_deref().is_some_and(|v| !v.trim().is_empty()) {
                s.addon_name.clone().unwrap_or_default()
            } else if !s.catalog_id.trim().is_empty() {
                s.catalog_id.clone()
            } else {
                "Catalog".into()
            }
        }
        NuvioCollectionSource::Tmdb(s) => s.tmdb_source_type.clone(),
        NuvioCollectionSource::Trakt(s) => format!("List {}", s.trakt_list_id),
        NuvioCollectionSource::Unknown { provider, .. } => provider.clone(),
    }
}

/// Build the metadata-only answer for `/nuvio/collections/folder` (no `source` query). `available`
/// carries each source's build-capability (missing TMDB key / Trakt client id degrade the tab).
pub fn folder_info_json(
    collection: &NuvioCollection,
    folder: &NuvioCollectionFolder,
    tmdb_available: bool,
    trakt_available: bool,
) -> Value {
    let sources: Vec<Value> = folder
        .sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            let available = match source {
                NuvioCollectionSource::Addon(_) | NuvioCollectionSource::Unknown { .. } => true,
                NuvioCollectionSource::Tmdb(_) => tmdb_available,
                NuvioCollectionSource::Trakt(_) => trakt_available,
            };
            json!({
                "index": index,
                "title": source_title(source),
                "provider": source.provider(),
                "available": available,
            })
        })
        .collect();
    json!({
        "collectionId": collection.id,
        "collectionTitle": collection.title,
        "folderId": folder.id,
        "folderTitle": folder.title,
        "viewMode": collection.view_mode.as_str(),
        "showAllTab": collection.show_all_tab,
        "tileShape": folder.tile_shape.as_str(),
        "hideTitle": folder.hide_title,
        "focusGlowEnabled": collection.focus_glow_enabled,
        "coverEmoji": folder.cover_emoji,
        "coverImageUrl": folder.cover_image_url,
        "heroBackdropUrl": folder.hero_backdrop_url,
        "heroVideoUrl": folder.hero_video_url,
        "titleLogoUrl": folder.title_logo_url,
        "sources": sources,
    })
}

/// Build the items answer for `/nuvio/collections/folder?...&source=…`.
pub fn folder_page_json(
    metadata: Vec<Value>,
    offset: usize,
    next_skip: usize,
    has_more: bool,
    error: Option<String>,
) -> Value {
    json!({
        "Metadata": metadata,
        "offset": offset,
        "nextSkip": next_skip,
        "hasMore": has_more,
        "error": error,
    })
}

/// Round-robin merge used by the synthetic All tab: first item of every source, then the second
/// item of every source, deduplicated by the row's stable id. Mirrors the original client's
/// `roundRobinMerge`, moved into the shim so the screen receives already-normalised rows.
pub fn round_robin_rows(lists: &[Vec<Value>]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let max = lists.iter().map(Vec::len).max().unwrap_or(0);
    for i in 0..max {
        for list in lists {
            let Some(row) = list.get(i) else { continue };
            let key = row
                .get("ratingKey")
                .and_then(Value::as_str)
                .or_else(|| row.get("guid").and_then(Value::as_str))
                .unwrap_or_default()
                .to_string();
            if !key.is_empty() && !seen.insert(key) {
                continue;
            }
            out.push(row.clone());
        }
    }
    out
}

/// Cursor for the synthetic All tab: every source is asked at the same `skip`, so the next
/// page must advance by the smallest returned cursor among sources that still have more. This
/// keeps a small-page source (TMDB's fixed 20) from being skipped past by a large-page addon;
/// overlapping rows on the large-page source are deduplicated by the screen. A source that
/// answered `has_more = false` does not constrain the cursor, and a cursor that would not move
/// cannot loop the page.
pub fn all_tab_progress(skip: u32, pages: &[(u32, bool)]) -> (u32, bool) {
    let mut next: Option<u32> = None;
    for &(next_skip, has_more) in pages {
        if has_more && next_skip > skip {
            next = Some(next.map_or(next_skip, |n: u32| n.min(next_skip)));
        }
    }
    match next {
        Some(n) => (n, true),
        None => (skip, false),
    }
}

/// Friendly, provider-neutral notice for a source that cannot be resolved. The detail text may
/// come from an addon/HTTP error, so let the caller pass a category and keep secrets out.
pub fn source_unavailable_notice(provider: &str) -> String {
    match provider {
        "tmdb" => "TMDB is not configured".into(),
        "trakt" => "Trakt is not configured".into(),
        "addon" => "The source addon is unavailable".into(),
        other => format!("Unsupported source provider: {other}"),
    }
}

/// Resolve a page using injected provider callbacks so the branch logic is host-testable.
pub fn resolve_page_with(
    source: &NuvioCollectionSource,
    skip: u32,
    limit: u32,
    mut addon: impl FnMut(&NuvioAddonSource, u32, u32) -> plx_stremio::model::Result<NuvioSourcePage>,
    mut tmdb: impl FnMut(&NuvioTmdbSource, u32, u32) -> plx_stremio::model::Result<NuvioSourcePage>,
    mut trakt: impl FnMut(&NuvioTraktSource, u32, u32) -> plx_stremio::model::Result<NuvioSourcePage>,
) -> plx_stremio::model::Result<NuvioSourcePage> {
    match source {
        NuvioCollectionSource::Addon(s) => addon(s, skip, limit),
        NuvioCollectionSource::Tmdb(s) => tmdb(s, skip, limit),
        NuvioCollectionSource::Trakt(s) => trakt(s, skip, limit),
        NuvioCollectionSource::Unknown { provider, .. } => {
            Err(plx_stremio::model::Error::Parse(source_unavailable_notice(provider)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_stremio::nuvio_collections::{NuvioCollectionViewMode, NuvioMediaType, NuvioTileShape};

    fn collection(id: &str, pin: bool, folders: Vec<NuvioCollectionFolder>) -> NuvioCollection {
        NuvioCollection {
            id: id.into(),
            title: format!("Collection {id}"),
            backdrop_image_url: Some("https://img/collection.jpg".into()),
            pin_to_top: pin,
            focus_glow_enabled: true,
            view_mode: NuvioCollectionViewMode::TabbedGrid,
            show_all_tab: true,
            folders,
        }
    }

    fn folder(id: &str) -> NuvioCollectionFolder {
        NuvioCollectionFolder {
            id: id.into(),
            title: format!("Folder {id}"),
            cover_image_url: Some("https://img/folder.jpg".into()),
            focus_gif_url: Some("https://img/folder.gif".into()),
            focus_gif_enabled: true,
            cover_emoji: Some("🎬".into()),
            tile_shape: NuvioTileShape::Square,
            hide_title: false,
            sources: vec![
                NuvioCollectionSource::Addon(NuvioAddonSource {
                    addon_id: "com.example".into(),
                    addon_base_url: None,
                    addon_name: Some("Example".into()),
                    type_: "movie".into(),
                    catalog_id: "top".into(),
                    catalog_name: Some("Top".into()),
                    title: "Top movies".into(),
                    genre: None,
                }),
                NuvioCollectionSource::Tmdb(NuvioTmdbSource {
                    tmdb_source_type: "DISCOVER".into(),
                    title: "Discover".into(),
                    tmdb_id: None,
                    media_type: NuvioMediaType::Movie,
                    sort_by: "popularity.desc".into(),
                    filters: Default::default(),
                }),
                NuvioCollectionSource::Trakt(NuvioTraktSource {
                    title: "Ranked".into(),
                    trakt_list_id: 42,
                    media_type: NuvioMediaType::Tv,
                    sort_by: "rank".into(),
                    sort_how: "asc".into(),
                }),
            ],
            hero_backdrop_url: Some("https://img/hero.jpg".into()),
            hero_video_url: Some("https://video/hero.mp4".into()),
            title_logo_url: Some("https://img/logo.png".into()),
        }
    }

    #[test]
    fn home_rows_are_pinned_first_and_carry_the_required_keys() {
        let list = vec![
            collection("a", false, vec![folder("a1")]),
            collection("b", true, vec![folder("b1"), folder("b2")]),
            collection("empty", true, vec![]),
        ];
        let rows = collection_hubs(&list, |collection, folder| {
            folder_card_json(collection, folder, 6_000_000_000)
        });
        assert_eq!(rows.len(), 2, "an empty collection leaves no heading");
        assert_eq!(rows[0]["hubIdentifier"], "collection_b");
        assert_eq!(rows[0]["key"], "/hubs/nuvio/collections/b");
        assert_eq!(rows[0]["Metadata"].as_array().unwrap().len(), 2);
        assert_eq!(rows[1]["hubIdentifier"], "collection_a");
        let card = &rows[0]["Metadata"][0];
        assert_eq!(card["guid"], "collection:b:b1");
        assert_eq!(card["nuvioCollectionFolder"]["cardId"], "collection:b:b1");
        assert_eq!(card["nuvioCollectionFolder"]["folderId"], "b1");
        assert_eq!(card["nuvioCollectionFolder"]["tileShape"], "SQUARE");
        assert_eq!(card["nuvioCollectionFolder"]["viewMode"], "TABBED_GRID");
        assert_eq!(card["nuvioCollectionFolder"]["showAllTab"], true);
        assert_eq!(card["nuvioCollectionFolder"]["focusGlowEnabled"], true);
        assert_eq!(card["nuvioCollectionFolder"]["focusGifUrl"], "https://img/folder.gif");
        assert_eq!(card["nuvioCollectionFolder"]["focusGifEnabled"], true);
        assert_eq!(card["nuvioCollectionFolder"]["coverEmoji"], "🎬");
        assert_eq!(card["nuvioCollectionFolder"]["heroBackdropUrl"], "https://img/hero.jpg");
        assert_eq!(card["nuvioCollectionFolder"]["heroVideoUrl"], "https://video/hero.mp4");
        assert_eq!(card["nuvioCollectionFolder"]["titleLogoUrl"], "https://img/logo.png");
        assert_eq!(card["thumb"], "https://img/folder.jpg");
        assert_eq!(card["clearLogo"], "https://img/logo.png");
    }

    #[test]
    fn hide_title_and_hidden_folder_fields_are_respected() {
        let mut f = folder("f");
        f.hide_title = true;
        let c = collection("c", false, vec![f]);
        let row = folder_card_json(&c, &c.folders[0], 6_000_000_001);
        assert_eq!(row["title"], "");
        assert_eq!(row["nuvioCollectionFolder"]["hideTitle"], true);
        assert_eq!(row["nuvioCollectionFolder"]["folderTitle"], "Folder f");
    }

    #[test]
    fn folder_info_lists_sources_with_availability_and_stable_indices() {
        let c = collection("c", false, vec![folder("f")]);
        let info = folder_info_json(&c, &c.folders[0], false, false);
        let sources = info["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 3);
        assert_eq!(sources[0]["index"], 0);
        assert_eq!(sources[0]["title"], "Top movies");
        assert_eq!(sources[0]["provider"], "addon");
        assert_eq!(sources[1]["available"], false);
        assert_eq!(sources[2]["provider"], "trakt");
        assert_eq!(info["viewMode"], "TABBED_GRID");
        assert_eq!(info["showAllTab"], true);
        assert_eq!(info["tileShape"], "SQUARE");
        assert_eq!(info["hideTitle"], false);
        assert_eq!(info["focusGlowEnabled"], true);
        assert_eq!(info["coverEmoji"], "🎬");
        assert_eq!(info["heroBackdropUrl"], "https://img/hero.jpg");
        assert_eq!(info["heroVideoUrl"], "https://video/hero.mp4");
        assert_eq!(info["titleLogoUrl"], "https://img/logo.png");
    }

    #[test]
    fn all_tab_round_robin_dedupes_and_keeps_source_order() {
        let rows = vec![
            vec![json!({"ratingKey": "1"}), json!({"ratingKey": "2"})],
            vec![json!({"ratingKey": "2"}), json!({"ratingKey": "3"})],
        ];
        let merged = round_robin_rows(&rows);
        let keys: Vec<_> = merged.iter().map(|r| r["ratingKey"].as_str().unwrap()).collect();
        assert_eq!(keys, vec!["1", "2", "3"]);
    }

    #[test]
    fn all_tab_progress_uses_the_smallest_still_open_cursor() {
        assert_eq!(all_tab_progress(0, &[(20, true), (100, true)]), (20, true));
        assert_eq!(all_tab_progress(20, &[(40, true), (100, false)]), (40, true));
        assert_eq!(all_tab_progress(20, &[(20, true)]), (20, false), "a non-moving cursor stops");
        assert_eq!(all_tab_progress(20, &[(40, false), (100, false)]), (20, false));
    }

    #[test]
    fn resolve_page_with_dispatches_each_provider_and_degrades_unknown_cleanly() {
        let c = collection("c", false, vec![folder("f")]);
        let sources = &c.folders[0].sources;
        let addon = resolve_page_with(&sources[0], 0, 24, |_, _, _| Ok(NuvioSourcePage { has_more: true, ..Default::default() }), |_, _, _| Ok(Default::default()), |_, _, _| Ok(Default::default()));
        assert!(addon.unwrap().has_more);
        let unknown = NuvioCollectionSource::Unknown { provider: "future".into(), title: "Future".into() };
        let result = resolve_page_with(&unknown, 0, 24, |_, _, _| Ok(Default::default()), |_, _, _| Ok(Default::default()), |_, _, _| Ok(Default::default()));
        assert!(matches!(result, Err(plx_stremio::model::Error::Parse(_))));
    }
}
