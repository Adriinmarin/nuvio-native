//! Nuvio account collections: the typed model, the tolerant pull parser and the dynamic source
//! resolvers. Collections are user-owned content synchronised from the Nuvio account; Native is
//! read-only (no push). A collection is a list of folders and each folder resolves one or more
//! dynamic sources (an installed addon catalog, a TMDB source or a Trakt list).
//!
//! The parser deliberately never fails a whole payload because one collection, folder or source
//! is malformed: valid entries are kept and invalid ones are dropped, mirroring the original
//! Nuvio client's `normalizeCollection` / `normalizeFolder` / `normalizeCollectionSource`.

use serde::Serialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

use crate::addon_http;
use crate::addons_tmdb::TmdbClient;
use crate::model::{Error, MetaPreview, Result};

/// How a folder view presents its resolved items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NuvioCollectionViewMode {
    #[default]
    TabbedGrid,
    Rows,
    FollowLayout,
}

impl NuvioCollectionViewMode {
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim).unwrap_or_default().to_ascii_uppercase().as_str() {
            "ROWS" => Self::Rows,
            "FOLLOW_LAYOUT" => Self::FollowLayout,
            _ => Self::TabbedGrid,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TabbedGrid => "TABBED_GRID",
            Self::Rows => "ROWS",
            Self::FollowLayout => "FOLLOW_LAYOUT",
        }
    }
}

/// The visual shape of a folder card in its collection shelf.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NuvioTileShape {
    Poster,
    #[default]
    Square,
    Landscape,
}

impl NuvioTileShape {
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim).unwrap_or_default().to_ascii_uppercase().as_str() {
            "POSTER" => Self::Poster,
            "LANDSCAPE" | "WIDE" => Self::Landscape,
            _ => Self::Square,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Poster => "POSTER",
            Self::Square => "SQUARE",
            Self::Landscape => "LANDSCAPE",
        }
    }
}

/// The media kind a TMDB or Trakt source resolves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum NuvioMediaType {
    #[default]
    #[serde(rename = "MOVIE")]
    Movie,
    #[serde(rename = "TV")]
    Tv,
}

impl NuvioMediaType {
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim).unwrap_or_default().to_ascii_uppercase().as_str() {
            "TV" | "SHOW" | "SERIES" => Self::Tv,
            _ => Self::Movie,
        }
    }

    pub fn stremio_type(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Tv => "series",
        }
    }

    pub fn tmdb_path(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Tv => "tv",
        }
    }
}

/// One collection folder display shape and its dynamic sources.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NuvioCollectionFolder {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_gif_url: Option<String>,
    pub focus_gif_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_emoji: Option<String>,
    pub tile_shape: NuvioTileShape,
    pub hide_title: bool,
    pub sources: Vec<NuvioCollectionSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hero_backdrop_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hero_video_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_logo_url: Option<String>,
}

/// A Nuvio account collection: a titled shelf of folders.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NuvioCollection {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_image_url: Option<String>,
    pub pin_to_top: bool,
    pub focus_glow_enabled: bool,
    pub view_mode: NuvioCollectionViewMode,
    pub show_all_tab: bool,
    pub folders: Vec<NuvioCollectionFolder>,
}

/// An installed addon catalog source.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NuvioAddonSource {
    pub addon_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addon_base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addon_name: Option<String>,
    #[serde(rename = "type")]
    pub type_: String,
    pub catalog_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_name: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
}

/// The optional filters a TMDB DISCOVER/COMPANY/NETWORK source can carry.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NuvioTmdbFilters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_genres: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub without_genres: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_date_gte: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_date_lte: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vote_average_gte: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vote_average_lte: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vote_count_gte: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_original_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_origin_country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_keywords: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub without_keywords: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_companies: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub without_companies: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_networks: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch_region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_watch_providers: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub without_watch_providers: Option<String>,
}

/// A TMDB-backed folder source.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NuvioTmdbSource {
    pub tmdb_source_type: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb_id: Option<u64>,
    pub media_type: NuvioMediaType,
    pub sort_by: String,
    pub filters: NuvioTmdbFilters,
}

/// A Trakt list source.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NuvioTraktSource {
    pub title: String,
    pub trakt_list_id: u64,
    pub media_type: NuvioMediaType,
    pub sort_by: String,
    pub sort_how: String,
}

/// One dynamic folder source.
#[derive(Clone, Debug, PartialEq)]
pub enum NuvioCollectionSource {
    Addon(NuvioAddonSource),
    Tmdb(NuvioTmdbSource),
    Trakt(NuvioTraktSource),
    /// An account payload may name a provider this build does not know. Keeping it lets the
    /// folder show an unavailable tab instead of throwing the source — or the collection — away.
    Unknown { provider: String, title: String },
}

impl NuvioCollectionSource {
    pub fn provider(&self) -> &str {
        match self {
            Self::Addon(_) => "addon",
            Self::Tmdb(_) => "tmdb",
            Self::Trakt(_) => "trakt",
            Self::Unknown { provider, .. } => provider.as_str(),
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Addon(s) => &s.title,
            Self::Tmdb(s) => &s.title,
            Self::Trakt(s) => &s.title,
            Self::Unknown { title, .. } => title,
        }
    }
}

impl Serialize for NuvioCollectionSource {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let value = match self {
            Self::Addon(s) => {
                let mut v = serde_json::to_value(s).unwrap_or_else(|_| json!({}));
                if let Value::Object(map) = &mut v {
                    map.insert("provider".into(), json!("addon"));
                }
                v
            }
            Self::Tmdb(s) => {
                let mut v = serde_json::to_value(s).unwrap_or_else(|_| json!({}));
                if let Value::Object(map) = &mut v {
                    map.insert("provider".into(), json!("tmdb"));
                }
                v
            }
            Self::Trakt(s) => {
                let mut v = serde_json::to_value(s).unwrap_or_else(|_| json!({}));
                if let Value::Object(map) = &mut v {
                    map.insert("provider".into(), json!("trakt"));
                }
                v
            }
            Self::Unknown { provider, title } => json!({
                "provider": provider,
                "title": title,
            }),
        };
        value.serialize(serializer)
    }
}

/// One resolved source page, before the PMS shim turns its rows into metadata cards.
#[derive(Clone, Debug, Default)]
pub struct NuvioSourcePage {
    pub items: Vec<MetaPreview>,
    pub has_more: bool,
    pub next_skip: u32,
}

/// A stored account payload is `{ "collections": [ ... ] }`. The wrapper keeps the on-disk shape
/// explicit and stable rather than letting an old array-only payload masquerade as a full state.
#[derive(Serialize)]
struct StoredPayload<'a> {
    collections: &'a [NuvioCollection],
}

/// Serialize a profile's collections in a deterministic, canonical form for mirroring and change
/// detection. Field order is the Rust struct order and optional absent values are omitted, so two
/// equivalent payloads with different JSON key order / null-vs-absent spelling compare byte-equal.
pub fn canonical_store_bytes(collections: &[NuvioCollection]) -> std::result::Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&StoredPayload { collections })
}

/// A stable fingerprint of the canonical payload, useful for diagnostics/tests.
pub fn payload_fingerprint(collections: &[NuvioCollection]) -> String {
    let bytes = canonical_store_bytes(collections).unwrap_or_default();
    let hash = plx_base::sha256::sha256(&bytes);
    let mut out = String::with_capacity(hash.len() * 2);
    for b in hash {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Parse the RPC answer of `sync_pull_collections` (or a saved mirror). Invalid top-level values
/// are an error so a backend outage/HTML page cannot erase the local mirror; malformed entries
/// inside a valid payload are skipped.
pub fn parse_collections_rpc(value: &Value) -> Result<Vec<NuvioCollection>> {
    parse_payload_root(value)
}

/// Tolerant parser for the durable mirror and for tests. Corrupt data reads as empty.
pub fn parse_collections_payload(value: &Value) -> Vec<NuvioCollection> {
    parse_payload_root(value).unwrap_or_default()
}

/// Parse the bytes saved by [`canonical_store_bytes`]. Corrupt bytes read as empty.
pub fn parse_stored(bytes: &[u8]) -> Vec<NuvioCollection> {
    serde_json::from_slice::<Value>(bytes)
        .map(|v| parse_collections_payload(&v))
        .unwrap_or_default()
}

fn parse_payload_root(value: &Value) -> Result<Vec<NuvioCollection>> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::String(raw) => {
            if raw.trim().is_empty() {
                return Ok(Vec::new());
            }
            let parsed: Value = serde_json::from_str(raw)
                .map_err(|e| Error::Parse(format!("invalid collections JSON: {e}")))?;
            parse_payload_root(&parsed)
        }
        Value::Array(rows) => {
            if rows.is_empty() {
                return Ok(Vec::new());
            }
            if let Some(payload) = rows.iter().find_map(|row| {
                row.get("collections_json").or_else(|| row.get("collectionsJson"))
            }) {
                return parse_payload_root(payload);
            }
            Ok(rows.iter().filter_map(parse_collection).collect())
        }
        Value::Object(map) => {
            if let Some(payload) = map.get("collections_json").or_else(|| map.get("collectionsJson")) {
                return parse_payload_root(payload);
            }
            if let Some(payload) = map.get("collections") {
                return parse_payload_root(payload);
            }
            if map.contains_key("id") || map.contains_key("title") {
                return Ok(parse_collection(value).into_iter().collect());
            }
            Err(Error::Parse("unrecognised collections payload".into()))
        }
        _ => Err(Error::Parse("unsupported collections payload".into())),
    }
}

fn parse_collection(value: &Value) -> Option<NuvioCollection> {
    let obj = value.as_object()?;
    let id = str_field(obj, &["id"]).unwrap_or_default();
    let title = str_field(obj, &["title"]).unwrap_or_default();
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let folders = obj
        .get("folders")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(parse_folder).collect())
        .unwrap_or_default();
    Some(NuvioCollection {
        id,
        title,
        backdrop_image_url: str_field(obj, &["backdropImageUrl", "backdrop_image_url"]),
        pin_to_top: bool_field(obj, &["pinToTop", "pin_to_top"], false),
        focus_glow_enabled: bool_field(obj, &["focusGlowEnabled", "focus_glow_enabled"], true),
        view_mode: NuvioCollectionViewMode::parse(
            str_field(obj, &["viewMode", "view_mode"]).as_deref(),
        ),
        show_all_tab: bool_field(obj, &["showAllTab", "show_all_tab"], true),
        folders,
    })
}

fn parse_folder(value: &Value) -> Option<NuvioCollectionFolder> {
    let obj = value.as_object()?;
    let id = str_field(obj, &["id"]).unwrap_or_default();
    let title = str_field(obj, &["title"]).unwrap_or_default();
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let mut sources: Vec<NuvioCollectionSource> = obj
        .get("sources")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(|v| parse_source(v, None)).collect())
        .unwrap_or_default();
    if sources.is_empty() {
        sources = obj
            .get("catalogSources")
            .or_else(|| obj.get("catalog_sources"))
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(|v| parse_source(v, Some("addon"))).collect())
            .unwrap_or_default();
    }
    Some(NuvioCollectionFolder {
        id,
        title,
        cover_image_url: str_field(obj, &["coverImageUrl", "cover_image_url", "coverImage"]),
        focus_gif_url: str_field(obj, &["focusGifUrl", "focus_gif_url"]),
        focus_gif_enabled: bool_field(obj, &["focusGifEnabled", "focus_gif_enabled"], true),
        cover_emoji: str_field(obj, &["coverEmoji", "cover_emoji"]),
        tile_shape: NuvioTileShape::parse(
            str_field(obj, &["tileShape", "tile_shape", "posterShape", "poster_shape"]).as_deref(),
        ),
        hide_title: bool_field(obj, &["hideTitle", "hide_title"], false),
        sources,
        hero_backdrop_url: str_field(obj, &["heroBackdropUrl", "hero_backdrop_url"]),
        hero_video_url: str_field(obj, &["heroVideoUrl", "hero_video_url"]),
        title_logo_url: str_field(obj, &["titleLogoUrl", "title_logo_url"]),
    })
}

fn parse_source(value: &Value, forced_provider: Option<&str>) -> Option<NuvioCollectionSource> {
    let obj = value.as_object()?;
    let provider = forced_provider
        .map(str::to_string)
        .or_else(|| str_field(obj, &["provider"]))
        .unwrap_or_else(|| "addon".into())
        .to_ascii_lowercase();
    match provider.as_str() {
        "addon" => {
            let base = str_field(
                obj,
                &["addonBaseUrl", "addon_base_url", "baseUrl", "base_url", "addonUrl", "url"],
            );
            let addon_id = str_field(obj, &["addonId", "addon_id"])
                .or_else(|| base.clone())?;
            let type_ = str_field(obj, &["type", "apiType", "api_type"])?
                .to_ascii_lowercase();
            let catalog_id = str_field(obj, &["catalogId", "catalog_id"])?;
            if type_.is_empty() || catalog_id.is_empty() {
                return None;
            }
            let catalog_name = str_field(obj, &["catalogName", "catalog_name", "name"]);
            let title = str_field(obj, &["title"])
                .or_else(|| catalog_name.clone())
                .unwrap_or_else(|| catalog_id.clone());
            Some(NuvioCollectionSource::Addon(NuvioAddonSource {
                addon_id,
                addon_base_url: base,
                addon_name: str_field(obj, &["addonName", "addon_name", "providerName"]),
                type_,
                catalog_id,
                catalog_name,
                title,
                genre: str_field(obj, &["genre"]),
            }))
        }
        "tmdb" => {
            let tmdb_source_type = str_field(obj, &["tmdbSourceType", "tmdb_source_type"])?
                .to_ascii_uppercase();
            if tmdb_source_type.is_empty() {
                return None;
            }
            let title = str_field(obj, &["title"]).unwrap_or_else(|| {
                let mut chars = tmdb_source_type.chars();
                match chars.next() {
                    Some(c) => c.to_ascii_uppercase().to_string() + chars.as_str(),
                    None => "TMDB".into(),
                }
            });
            Some(NuvioCollectionSource::Tmdb(NuvioTmdbSource {
                tmdb_source_type,
                title,
                tmdb_id: u64_field(obj, &["tmdbId", "tmdb_id"]),
                media_type: NuvioMediaType::parse(
                    str_field(obj, &["mediaType", "media_type"]).as_deref(),
                ),
                sort_by: str_field(obj, &["sortBy", "sort_by"])
                    .unwrap_or_else(|| "popularity.desc".into()),
                filters: obj
                    .get("filters")
                    .map(parse_tmdb_filters)
                    .unwrap_or_default(),
            }))
        }
        "trakt" => {
            let trakt_list_id = u64_field(obj, &["traktListId", "trakt_list_id"])?;
            if trakt_list_id == 0 {
                return None;
            }
            Some(NuvioCollectionSource::Trakt(NuvioTraktSource {
                title: str_field(obj, &["title"])
                    .unwrap_or_else(|| format!("List {trakt_list_id}")),
                trakt_list_id,
                media_type: NuvioMediaType::parse(
                    str_field(obj, &["mediaType", "media_type"]).as_deref(),
                ),
                sort_by: str_field(obj, &["sortBy", "sort_by"])
                    .unwrap_or_else(|| "rank".into()),
                sort_how: str_field(obj, &["sortHow", "sort_how"])
                    .unwrap_or_else(|| "asc".into()),
            }))
        }
        other if !other.is_empty() => Some(NuvioCollectionSource::Unknown {
            title: str_field(obj, &["title"]).unwrap_or_else(|| other.to_string()),
            provider: other.to_string(),
        }),
        _ => None,
    }
}

fn parse_tmdb_filters(value: &Value) -> NuvioTmdbFilters {
    let Some(obj) = value.as_object() else { return NuvioTmdbFilters::default() };
    NuvioTmdbFilters {
        with_genres: str_field(obj, &["withGenres", "with_genres"]),
        without_genres: str_field(obj, &["withoutGenres", "without_genres"]),
        release_date_gte: str_field(obj, &["releaseDateGte", "release_date_gte"]),
        release_date_lte: str_field(obj, &["releaseDateLte", "release_date_lte"]),
        vote_average_gte: f64_field(obj, &["voteAverageGte", "vote_average_gte"]),
        vote_average_lte: f64_field(obj, &["voteAverageLte", "vote_average_lte"]),
        vote_count_gte: u64_field(obj, &["voteCountGte", "vote_count_gte"]),
        with_original_language: str_field(obj, &["withOriginalLanguage", "with_original_language"]),
        with_origin_country: str_field(obj, &["withOriginCountry", "with_origin_country"]),
        with_keywords: str_field(obj, &["withKeywords", "with_keywords"]),
        without_keywords: str_field(obj, &["withoutKeywords", "without_keywords"]),
        with_companies: str_field(obj, &["withCompanies", "with_companies"]),
        without_companies: str_field(obj, &["withoutCompanies", "without_companies"]),
        with_networks: str_field(obj, &["withNetworks", "with_networks"]),
        year: u64_field(obj, &["year"]).and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0),
        watch_region: str_field(obj, &["watchRegion", "watch_region"]),
        with_watch_providers: str_field(obj, &["withWatchProviders", "with_watch_providers"]),
        without_watch_providers: str_field(obj, &["withoutWatchProviders", "without_watch_providers"]),
    }
}

fn str_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| obj.get(*key).and_then(value_string))
}

fn value_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn bool_field(obj: &serde_json::Map<String, Value>, keys: &[&str], default: bool) -> bool {
    for key in keys {
        match obj.get(*key) {
            Some(Value::Bool(b)) => return *b,
            Some(Value::Number(n)) => return n.as_f64().is_some_and(|v| v != 0.0),
            Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => return true,
                "false" | "0" => return false,
                _ => {}
            },
            _ => {}
        }
    }
    default
}

fn u64_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| obj.get(*key).and_then(|v| match v {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }))
}

fn f64_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| obj.get(*key).and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    })).filter(|n| n.is_finite())
}

// ---- source resolution -------------------------------------------------------------------------

/// TMDB list and discover endpoints return fixed 20-item pages and address them by one-based
/// page number, never by an arbitrary `skip`. The folder screen speaks offsets, so map an offset
/// to the enclosing TMDB page and always advance by the whole returned page. This is why `skip`
/// has to be aligned from the previous `next_skip` rather than recomputed from the screen's
/// 24-card grid limit: asking `skip=24` would otherwise map back to page 2 and repeat page 1's
/// tail.
const TMDB_PAGE_SIZE: u32 = 20;

fn tmdb_page_for_skip(skip: u32) -> (u32, u32) {
    let page = skip / TMDB_PAGE_SIZE + 1;
    (page, page.saturating_mul(TMDB_PAGE_SIZE))
}

/// Resolve one TMDB source page. `skip` is the zero-based row offset the folder screen is asking
/// for; `limit` is the screen's page size, used only by providers that accept one (Trakt). TMDB
/// LIST/DISCOVER are fixed 20-item pages; COLLECTION/PERSON/DIRECTOR are one-shot lists.
pub fn resolve_tmdb_source(source: &NuvioTmdbSource, skip: u32, _limit: u32) -> Result<NuvioSourcePage> {
    let client = TmdbClient::from_env().ok_or(Error::NoAddon)?;
    let media = source.media_type;
    let source_type = source.tmdb_source_type.trim().to_ascii_uppercase();
    let mut page = NuvioSourcePage { items: Vec::new(), has_more: false, next_skip: skip };

    match source_type.as_str() {
        "COLLECTION" => {
            if skip > 0 {
                return Ok(page);
            }
            let id = source.tmdb_id.ok_or_else(|| Error::Parse("TMDB collection has no id".into()))?;
            let collection = client.collection_details(id)?;
            let mut parts = collection.parts;
            sort_tmdb_movies(&mut parts, &source.sort_by);
            let items: Vec<MetaPreview> = parts.iter().filter_map(tmdb_movie_preview).collect();
            page.next_skip = skip.saturating_add(items.len() as u32);
            page.items = items;
            Ok(page)
        }
        "LIST" => {
            // A TMDB list can mix movies and shows; the source's media type is the fallback.
            let id = source.tmdb_id.ok_or_else(|| Error::Parse("TMDB list has no id".into()))?;
            let (page_no, next_skip) = tmdb_page_for_skip(skip);
            let response = client.list_page(id, page_no)?;
            let mut raw = response.items;
            sort_tmdb_source_items(&mut raw, &source.sort_by);
            let items: Vec<MetaPreview> = raw
                .iter()
                .filter_map(|item| tmdb_list_item_preview(item, media))
                .collect();
            page.has_more = response.page < response.total_pages && !items.is_empty();
            page.next_skip = next_skip;
            page.items = items;
            Ok(page)
        }
        "PERSON" | "DIRECTOR" => {
            if skip > 0 {
                return Ok(page);
            }
            let id = source.tmdb_id.ok_or_else(|| Error::Parse("TMDB person has no id".into()))?;
            let credits = client.person_career(id)?;
            let mut items: Vec<MetaPreview> = if source_type == "DIRECTOR" {
                credits
                    .crew
                    .iter()
                    .filter(|credit| credit.job.eq_ignore_ascii_case("director"))
                    .filter_map(|credit| tmdb_credit_preview(credit, media))
                    .collect()
            } else {
                credits
                    .cast
                    .iter()
                    .filter_map(|credit| tmdb_credit_preview(credit, media))
                    .collect()
            };
            sort_previews(&mut items, &source.sort_by);
            page.next_skip = skip.saturating_add(items.len() as u32);
            page.items = items;
            Ok(page)
        }
        "COMPANY" | "NETWORK" | "DISCOVER" => {
            let (path_media, params) = tmdb_discover_query(source, &source_type, media)?;
            let (page_no, next_skip) = tmdb_page_for_skip(skip);
            let show = path_media == NuvioMediaType::Tv;
            let response = client.discover_page(path_media.tmdb_path(), &params, page_no)?;
            let items: Vec<MetaPreview> = response
                .results
                .iter()
                .filter_map(|item| tmdb_discover_item_preview(item, if show { "tv" } else { "movie" }))
                .collect();
            // DISCOVER/COMPANY/NETWORK already come ordered by TMDB's own `sort_by`; re-sorting
            // the mapped previews would lose vote counts and day-level dates.
            page.has_more = response.page < response.total_pages && !items.is_empty();
            page.next_skip = next_skip;
            page.items = items;
            Ok(page)
        }
        _ => Err(Error::Parse(format!("unsupported TMDB source type: {source_type}"))),
    }
}

fn tmdb_discover_params(source: &NuvioTmdbSource, media: NuvioMediaType) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut push = |key: &str, value: Option<String>| {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            out.push((key.to_string(), value));
        }
    };
    let default_sort = if media == NuvioMediaType::Tv { "first_air_date.desc" } else { "popularity.desc" };
    let sort = if source.sort_by.is_empty() { default_sort } else { source.sort_by.as_str() };
    push("sort_by", Some(sort.to_string()));
    let f = &source.filters;
    push("with_genres", f.with_genres.clone());
    push("without_genres", f.without_genres.clone());
    if media == NuvioMediaType::Tv {
        push("first_air_date.gte", f.release_date_gte.clone());
        push("first_air_date.lte", f.release_date_lte.clone());
    } else {
        push("primary_release_date.gte", f.release_date_gte.clone());
        push("primary_release_date.lte", f.release_date_lte.clone());
    }
    push("vote_average.gte", f.vote_average_gte.map(|n| n.to_string()));
    push("vote_average.lte", f.vote_average_lte.map(|n| n.to_string()));
    push("vote_count.gte", f.vote_count_gte.map(|n| n.to_string()));
    push("with_original_language", f.with_original_language.clone());
    push("with_origin_country", f.with_origin_country.clone());
    push("with_keywords", f.with_keywords.clone());
    push("without_keywords", f.without_keywords.clone());
    push("with_companies", f.with_companies.clone());
    push("without_companies", f.without_companies.clone());
    if media == NuvioMediaType::Tv {
        push("with_networks", f.with_networks.clone());
    }
    if let Some(year) = f.year {
        push(if media == NuvioMediaType::Tv { "first_air_date_year" } else { "year" }, Some(year.to_string()));
    }
    if f.with_watch_providers.is_some() || f.without_watch_providers.is_some() {
        push("watch_region", Some(f.watch_region.clone().unwrap_or_else(|| "US".into())));
    }
    push("with_watch_providers", f.with_watch_providers.clone());
    if f.with_watch_providers.is_some() {
        push("with_watch_monetization_types", Some("flatrate|free|ads|rent|buy".into()));
    }
    push("without_watch_providers", f.without_watch_providers.clone());
    out
}

/// The media path and final discover parameters for COMPANY, NETWORK and DISCOVER sources.
/// A NETWORK shelf is TV-only and asks TMDB for already-aired statuses, matching the original
/// client; explicit provider ids replace any same-named filter rather than being sent twice.
fn tmdb_discover_query(
    source: &NuvioTmdbSource,
    source_type: &str,
    media: NuvioMediaType,
) -> Result<(NuvioMediaType, Vec<(String, String)>)> {
    let (path_media, extra) = match source_type {
        "COMPANY" => {
            let id = source
                .tmdb_id
                .ok_or_else(|| Error::Parse("TMDB company has no id".into()))?;
            (media, vec![("with_companies".to_string(), id.to_string())])
        }
        "NETWORK" => {
            let id = source
                .tmdb_id
                .ok_or_else(|| Error::Parse("TMDB network has no id".into()))?;
            (
                NuvioMediaType::Tv,
                vec![
                    ("with_networks".to_string(), id.to_string()),
                    ("with_status".to_string(), "0|3|4".to_string()),
                ],
            )
        }
        _ => (media, Vec::new()),
    };
    let mut params = tmdb_discover_params(source, path_media);
    for (key, value) in extra {
        params.retain(|(existing, _)| existing != &key);
        params.push((key, value));
    }
    Ok((path_media, params))
}

fn tmdb_image(path: Option<&str>, size: &str) -> Option<String> {
    let path = path?.trim();
    if path.is_empty() {
        return None;
    }
    let base = crate::addons_tmdb::tmdb_image_base().trim_end_matches('/');
    Some(if path.starts_with("http://") || path.starts_with("https://") {
        path.to_string()
    } else {
        format!("{base}/{size}/{}", path.trim_start_matches('/'))
    })
}

fn year_of(date: Option<&str>) -> Option<String> {
    date.and_then(|d| d.get(..4)).filter(|y| y.bytes().all(|b| b.is_ascii_digit())).map(str::to_string)
}

fn preview_from_parts(
    id: u64,
    title: String,
    type_: &str,
    overview: Option<&str>,
    poster_path: Option<&str>,
    backdrop_path: Option<&str>,
    date: Option<&str>,
    rating: Option<f64>,
) -> Option<MetaPreview> {
    if id == 0 || title.trim().is_empty() {
        return None;
    }
    let poster = tmdb_image(poster_path, "w500").or_else(|| tmdb_image(backdrop_path, "w780"));
    let background = tmdb_image(backdrop_path, "w780").or_else(|| poster.clone());
    Some(MetaPreview {
        id: format!("tmdb:{id}"),
        type_: type_.to_string(),
        name: title,
        poster,
        background,
        logo: None,
        description: overview.map(str::to_string),
        release_info: year_of(date),
        imdb_rating: rating.filter(|v| v.is_finite()).map(|v| format!("{v:.1}")),
        genres: Vec::new(),
        ..Default::default()
    })
}

fn tmdb_movie_preview(movie: &crate::addons_tmdb::TmdbMovie) -> Option<MetaPreview> {
    preview_from_parts(
        movie.id,
        movie.title.clone(),
        "movie",
        movie.overview.as_deref(),
        movie.poster_path.as_deref(),
        movie.backdrop_path.as_deref(),
        movie.release_date.as_deref(),
        movie.vote_average,
    )
}

fn tmdb_list_item_preview(item: &crate::addons_tmdb::TmdbSourceItem, fallback: NuvioMediaType) -> Option<MetaPreview> {
    let media = match item.media_type.as_deref().unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "tv" | "show" | "series" => NuvioMediaType::Tv,
        "movie" => NuvioMediaType::Movie,
        _ => fallback,
    };
    let type_ = if media == NuvioMediaType::Tv { "series" } else { "movie" };
    preview_from_parts(
        item.id,
        item.display_title().to_string(),
        type_,
        item.overview.as_deref(),
        item.poster_path.as_deref(),
        item.backdrop_path.as_deref(),
        item.display_date(),
        item.vote_average,
    )
}

fn tmdb_discover_item_preview(item: &crate::addons_tmdb::TmdbSourceItem, media: &str) -> Option<MetaPreview> {
    let type_ = if matches!(media, "tv" | "show" | "series") { "series" } else { "movie" };
    preview_from_parts(
        item.id,
        item.display_title().to_string(),
        type_,
        item.overview.as_deref(),
        item.poster_path.as_deref(),
        item.backdrop_path.as_deref(),
        item.display_date(),
        item.vote_average,
    )
}

fn tmdb_credit_preview(credit: &crate::addons_tmdb::TmdbCredit, fallback: NuvioMediaType) -> Option<MetaPreview> {
    let media = match credit.media_type.trim().to_ascii_lowercase().as_str() {
        "tv" | "show" | "series" => NuvioMediaType::Tv,
        "movie" => NuvioMediaType::Movie,
        _ => fallback,
    };
    let type_ = if media == NuvioMediaType::Tv { "series" } else { "movie" };
    let title = if credit.title.trim().is_empty() { credit.name.clone() } else { credit.title.clone() };
    preview_from_parts(
        credit.id,
        title,
        type_,
        credit.overview.as_deref(),
        credit.poster_path.as_deref(),
        credit.backdrop_path.as_deref(),
        credit.release_date.as_deref().or(credit.first_air_date.as_deref()),
        None,
    )
}

fn sort_previews(items: &mut [MetaPreview], sort_by: &str) {
    match sort_by {
        "vote_average.desc" => items.sort_by(|a, b| {
            let score = |p: &MetaPreview| p.imdb_rating.as_deref().and_then(|s| s.parse::<f64>().ok()).unwrap_or(-1.0);
            score(b).total_cmp(&score(a)).then_with(|| b.release_info.cmp(&a.release_info))
        }),
        "primary_release_date.desc" | "first_air_date.desc" => {
            items.sort_by(|a, b| b.release_info.cmp(&a.release_info));
        }
        _ => {}
    }
}

/// Local sort for a TMDB LIST page: the list endpoint has no `sort_by` parameter, so the original
/// client orders the returned rows itself. Sort before mapping to `MetaPreview` so `vote_count`
/// and the unrounded vote average (which the Stremio preview no longer carries) stay authoritative.
fn sort_tmdb_source_items(items: &mut [crate::addons_tmdb::TmdbSourceItem], sort_by: &str) {
    match sort_by {
        "vote_average.desc" => items.sort_by(|a, b| {
            b.vote_average
                .unwrap_or(-1.0)
                .total_cmp(&a.vote_average.unwrap_or(-1.0))
                .then_with(|| b.display_date().cmp(&a.display_date()))
        }),
        "vote_count.desc" => items.sort_by(|a, b| {
            b.vote_count
                .unwrap_or(0)
                .cmp(&a.vote_count.unwrap_or(0))
                .then_with(|| {
                    b.vote_average
                        .unwrap_or(-1.0)
                        .total_cmp(&a.vote_average.unwrap_or(-1.0))
                })
        }),
        "primary_release_date.desc" | "first_air_date.desc" => {
            items.sort_by(|a, b| b.display_date().cmp(&a.display_date()));
        }
        _ => {}
    }
}

/// Local sort for a TMDB COLLECTION's parts. `TmdbMovie` has no vote count, so a
/// `vote_count.desc` source falls back to the audience rating, exactly as the original client
/// does when the count is absent.
fn sort_tmdb_movies(items: &mut [crate::addons_tmdb::TmdbMovie], sort_by: &str) {
    match sort_by {
        "vote_average.desc" => items.sort_by(|a, b| {
            b.vote_average
                .unwrap_or(-1.0)
                .total_cmp(&a.vote_average.unwrap_or(-1.0))
                .then_with(|| b.release_date.cmp(&a.release_date))
        }),
        "vote_count.desc" => items.sort_by(|a, b| {
            b.vote_average
                .unwrap_or(-1.0)
                .total_cmp(&a.vote_average.unwrap_or(-1.0))
        }),
        "primary_release_date.desc" | "first_air_date.desc" => {
            items.sort_by(|a, b| b.release_date.cmp(&a.release_date));
        }
        _ => {}
    }
}

/// Whether this build has a Trakt client id. A missing id degrades the Trakt tab instead of
/// failing the whole folder.
pub fn trakt_configured() -> bool {
    trakt_config().is_some()
}

fn trakt_config() -> Option<(String, String)> {
    let client_id = option_env!("TRAKT_CLIENT_ID")
        .map(str::to_string)
        .or_else(|| std::env::var("TRAKT_CLIENT_ID").ok())?
        .trim()
        .to_string();
    if client_id.is_empty() {
        return None;
    }
    let base = option_env!("TRAKT_API_URL")
        .map(str::to_string)
        .or_else(|| std::env::var("TRAKT_API_URL").ok())
        .unwrap_or_else(|| "https://api.trakt.tv".into());
    Some((base.trim_end_matches('/').to_string(), client_id))
}

/// Resolve one Trakt list page (`GET /lists/{id}/items/{movie|show}`). The public API is read
/// only; this client never writes the user's Trakt list.
pub fn resolve_trakt_source(source: &NuvioTraktSource, skip: u32, limit: u32) -> Result<NuvioSourcePage> {
    let (api, client_id) = trakt_config().ok_or(Error::NoAddon)?;
    if source.trakt_list_id == 0 {
        return Err(Error::Parse("Trakt list has no id".into()));
    }
    let limit = limit.clamp(1, 100);
    let page = skip / limit + 1;
    let media = trakt_item_media(source.media_type);
    let url = format!(
        "{api}/lists/{}/items/{media}?extended=full%2Cimages&page={page}&limit={limit}&sort_by={}&sort_how={}",
        source.trakt_list_id,
        addon_http::encode_component(source.sort_by.trim()),
        addon_http::encode_component(source.sort_how.trim()),
    );
    let headers = vec![
        "Content-Type: application/json".to_string(),
        "trakt-api-version: 2".to_string(),
        format!("trakt-api-key: {client_id}"),
    ];
    let body = addon_http::request_raw(&url, "GET", &headers, None, addon_http::CONTROL)?;
    let payload: Value = serde_json::from_slice(&body).map_err(|e| Error::Parse(e.to_string()))?;
    let rows = payload.as_array().ok_or_else(|| Error::Parse("invalid Trakt list page".into()))?;
    let items: Vec<MetaPreview> = rows
        .iter()
        .filter_map(|entry| {
            if source.media_type == NuvioMediaType::Tv {
                entry.get("show").and_then(|show| trakt_entity_preview(show, true))
            } else {
                entry.get("movie").and_then(|movie| trakt_entity_preview(movie, false))
            }
        })
        .collect();
    Ok(NuvioSourcePage {
        has_more: items.len() >= limit as usize,
        next_skip: skip.saturating_add(items.len() as u32),
        items,
    })
}

/// Trakt's list-items route names the media in the singular, matching both the Nuvio account
/// contract and the original client: `/lists/{id}/items/movie` or `/lists/{id}/items/show`.
fn trakt_item_media(media_type: NuvioMediaType) -> &'static str {
    match media_type {
        NuvioMediaType::Movie => "movie",
        NuvioMediaType::Tv => "show",
    }
}

fn trakt_entity_preview(entity: &Value, is_show: bool) -> Option<MetaPreview> {
    let ids = entity.get("ids");
    let id_value = |key: &str| ids.and_then(|v| v.get(key));
    let imdb = id_value("imdb").and_then(value_string);
    let tmdb = id_value("tmdb").and_then(|v| match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    });
    let slug = id_value("slug").and_then(value_string);
    let trakt = id_value("trakt").and_then(|v| match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    });
    let content_id = imdb
        .filter(|id| id.starts_with("tt"))
        .or_else(|| tmdb.map(|id| format!("tmdb:{id}")))
        .or_else(|| slug.map(|s| format!("trakt:{s}")))
        .or_else(|| trakt.map(|id| format!("trakt:{id}")))?;
    let title = str_value(entity, &["title", "name"])?;
    let type_ = if is_show { "series" } else { "movie" };
    let images = entity.get("images");
    let poster = trakt_best_image(images, &["poster", "posters", "fanart"])
        .or_else(|| trakt_best_image(images, &["thumb"]));
    let background = trakt_best_image(images, &["fanart", "background", "backdrop", "banner", "thumb", "poster"])
        .or_else(|| poster.clone());
    let logo = trakt_best_image(images, &["logo", "clearart"]);
    let year = entity.get("year").and_then(|v| match v {
        Value::Number(n) => n.as_u64().map(|n| n.to_string()),
        Value::String(s) => Some(s.trim().to_string()),
        _ => None,
    });
    let released = str_value(entity, &["released", "first_aired"]);
    let release_info = year.or_else(|| year_of(released.as_deref()));
    let runtime = number_value(entity.get("runtime")).map(|n| format!("{n} min"));
    let rating = number_value(entity.get("rating"));
    let genres = entity
        .get("genres")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    Some(MetaPreview {
        id: content_id,
        type_: type_.to_string(),
        name: title,
        poster,
        background,
        logo,
        description: str_value(entity, &["overview"]),
        release_info,
        imdb_rating: rating.map(|v| format!("{v:.1}")),
        genres,
        runtime,
        ..Default::default()
    })
}

fn str_value(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| value.get(*key).and_then(value_string))
}

fn number_value(value: Option<&Value>) -> Option<f64> {
    (match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    })
    .filter(|n| n.is_finite())
}

fn trakt_best_image(images: Option<&Value>, kinds: &[&str]) -> Option<String> {
    let images = images?;
    for kind in kinds {
        let list = match images.get(*kind) {
            Some(Value::Array(list)) => list,
            Some(Value::Object(obj)) => {
                if let Some(url) = obj.get("full").and_then(value_string).or_else(|| obj.get("url").and_then(value_string)) {
                    return Some(url);
                }
                continue;
            }
            _ => continue,
        };
        for entry in list {
            if let Some(url) = entry
                .get("full")
                .and_then(value_string)
                .or_else(|| entry.get("url").and_then(value_string))
            {
                return Some(url);
            }
        }
    }
    None
}

// ---- pull backoff ------------------------------------------------------------------------------

/// Per-process backoff for the account collections pull. A failed pull must not hammer the
/// backend (mirrors Nuvio's `syncBackoffPolicy`); a successful pull clears it.
#[derive(Clone, Debug, Default)]
pub struct PullBackoff {
    failures: u32,
    retry_at: Option<Instant>,
}

impl PullBackoff {
    pub fn allows(&self, now: Instant) -> bool {
        self.retry_at.is_none_or(|until| now >= until)
    }

    pub fn fail(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        let secs = 30u64.saturating_mul(1u64 << self.failures.saturating_sub(1).min(4));
        self.retry_at = Some(now + Duration::from_secs(secs.min(480)));
    }

    pub fn succeed(&mut self) {
        self.failures = 0;
        self.retry_at = None;
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        self.retry_at
            .filter(|until| *until > now)
            .map(|until| until.saturating_duration_since(now))
            .unwrap_or_default()
    }
}

static PULL_BACKOFF: std::sync::Mutex<PullBackoff> = std::sync::Mutex::new(PullBackoff {
    failures: 0,
    retry_at: None,
});

pub fn pull_backoff_allows(now: Instant) -> bool {
    PULL_BACKOFF.lock().unwrap_or_else(|e| e.into_inner()).allows(now)
}

pub fn note_pull_failure(now: Instant) {
    PULL_BACKOFF.lock().unwrap_or_else(|e| e.into_inner()).fail(now);
}

pub fn note_pull_success() {
    PULL_BACKOFF.lock().unwrap_or_else(|e| e.into_inner()).succeed();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_json() -> Value {
        json!([
            {
                "id": "col-1",
                "title": "Mis favoritos",
                "backdropImageUrl": "https://img/back.jpg",
                "pinToTop": true,
                "focusGlowEnabled": false,
                "viewMode": "ROWS",
                "showAllTab": false,
                "folders": [
                    {
                        "id": "folder-1",
                        "title": "Marvel",
                        "coverImageUrl": "https://img/cover.jpg",
                        "coverEmoji": "🦸",
                        "tileShape": "LANDSCAPE",
                        "hideTitle": true,
                        "sources": [
                            {"provider": "addon", "addonId": "com.a", "addonBaseUrl": "https://a.example",
                             "addonName": "A", "type": "movie", "catalogId": "top", "catalogName": "Top",
                             "title": "Top movies", "genre": "Action"},
                            {"provider": "tmdb", "tmdbSourceType": "COLLECTION", "title": "Saga",
                             "tmdbId": 234, "mediaType": "MOVIE", "sortBy": "original_order",
                             "filters": {"withGenres": "28,12"}},
                            {"provider": "trakt", "title": "Lista Trakt", "traktListId": 123,
                             "mediaType": "TV", "sortBy": "rank", "sortHow": "asc"}
                        ]
                    }
                ]
            }
        ])
    }

    #[test]
    fn parses_valid_payload_with_expected_types() {
        let cols = parse_collections_rpc(&sample_json()).unwrap();
        assert_eq!(cols.len(), 1);
        let c = &cols[0];
        assert_eq!((c.id.as_str(), c.title.as_str()), ("col-1", "Mis favoritos"));
        assert!(c.pin_to_top && !c.focus_glow_enabled && !c.show_all_tab);
        assert_eq!(c.view_mode, NuvioCollectionViewMode::Rows);
        let f = &c.folders[0];
        assert_eq!(f.tile_shape, NuvioTileShape::Landscape);
        assert!(f.hide_title && f.focus_gif_enabled);
        assert_eq!(f.sources.len(), 3);
        assert!(matches!(&f.sources[0], NuvioCollectionSource::Addon(s) if s.catalog_id == "top"));
        assert!(matches!(&f.sources[1], NuvioCollectionSource::Tmdb(s) if s.tmdb_id == Some(234)
            && s.filters.with_genres.as_deref() == Some("28,12")));
        assert!(matches!(&f.sources[2], NuvioCollectionSource::Trakt(s) if s.trakt_list_id == 123
            && s.media_type == NuvioMediaType::Tv));
    }

    #[test]
    fn accepts_rpc_row_flat_object_and_json_string_shapes() {
        let inner = sample_json();
        for payload in [
            json!([{"collections_json": inner}]),
            json!([{"collectionsJson": inner.to_string()}]),
            json!({"collections": inner}),
            json!({"collections_json": inner.to_string()}),
            inner.clone(),
        ] {
            let cols = parse_collections_rpc(&payload).unwrap();
            assert_eq!(cols.len(), 1, "payload shape: {payload}");
            assert_eq!(cols[0].id, "col-1");
        }
        assert!(parse_collections_rpc(&json!({"collections_json": null})).unwrap().is_empty());
        assert!(parse_collections_rpc(&json!([])).unwrap().is_empty());
        assert!(parse_collections_rpc(&Value::Null).unwrap().is_empty());
    }

    #[test]
    fn invalid_entries_are_dropped_but_the_rest_survives() {
        let payload = json!({
            "collections_json": [
                {"id": "", "title": "missing id", "folders": []},
                {"id": "ok", "title": "OK", "folders": [
                    {"id": "f1", "title": "One"},
                    {"id": "", "title": "bad folder"},
                    {"id": "f2", "title": "Two", "sources": [{"provider": "unknown", "title": "Future"}]}
                ]},
                {"id": "no-title"},
                {"id": "also-ok", "title": "Also OK", "folders": "not-an-array"}
            ]
        });
        let cols = parse_collections_payload(&payload);
        assert_eq!(cols.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["ok", "also-ok"]);
        assert_eq!(cols[0].folders.len(), 2);
        assert!(matches!(cols[1].folders.len(), 0));
        assert!(matches!(&cols[0].folders[1].sources[0], NuvioCollectionSource::Unknown { provider, .. } if provider == "unknown"));
    }

    #[test]
    fn snake_case_and_legacy_catalog_sources_are_accepted() {
        let payload = json!({
            "collections_json": [{
                "id": "c", "title": "C", "pin_to_top": true, "view_mode": "FOLLOW_LAYOUT",
                "folders": [{
                    "id": "f", "title": "F", "tile_shape": "WIDE", "hide_title": "true",
                    "catalogSources": [{"addon_base_url": "https://x.example", "api_type": "series", "catalog_id": "top"}]
                }]
            }]
        });
        let cols = parse_collections_payload(&payload);
        assert_eq!(cols[0].view_mode, NuvioCollectionViewMode::FollowLayout);
        let f = &cols[0].folders[0];
        assert_eq!(f.tile_shape, NuvioTileShape::Landscape);
        assert!(f.hide_title);
        assert!(matches!(&f.sources[0], NuvioCollectionSource::Addon(s)
            if s.addon_id == "https://x.example" && s.type_ == "series"));
    }

    #[test]
    fn canonical_bytes_ignore_key_order_and_absent_vs_null_fields() {
        let a = parse_collections_payload(&json!({"collections": sample_json()}));
        let reordered = json!({
            "folders": sample_json()[0]["folders"].clone(),
            "showAllTab": false, "viewMode": "ROWS", "focusGlowEnabled": false,
            "pinToTop": true, "backdropImageUrl": "https://img/back.jpg",
            "title": "Mis favoritos", "id": "col-1"
        });
        let b = parse_collections_payload(&json!([reordered]));
        assert_eq!(canonical_store_bytes(&a).unwrap(), canonical_store_bytes(&b).unwrap());
        assert_eq!(payload_fingerprint(&a), payload_fingerprint(&b));
    }

    #[test]
    fn large_payload_and_empty_profile_are_handled() {
        let folders: Vec<Value> = (0..1500)
            .map(|i| json!({"id": format!("f{i}"), "title": format!("Folder {i}"),
                "sources": [{"provider":"addon","addonId":"a","type":"movie","catalogId":format!("c{i}")}]}))
            .collect();
        let payload = json!([{"id": "big", "title": "Big", "folders": folders}]);
        let cols = parse_collections_rpc(&payload).unwrap();
        assert_eq!(cols[0].folders.len(), 1500);
        assert!(canonical_store_bytes(&cols).unwrap().len() > 100_000);
        assert!(parse_collections_payload(&json!({"collections": []})).is_empty());
        assert!(parse_stored(b"not json").is_empty());
    }

    #[test]
    fn tmdb_source_item_and_filters_map_to_the_existing_client_shape() {
        let source = NuvioTmdbSource {
            tmdb_source_type: "DISCOVER".into(),
            title: "Discover".into(),
            tmdb_id: None,
            media_type: NuvioMediaType::Tv,
            sort_by: "vote_average.desc".into(),
            filters: NuvioTmdbFilters {
                with_genres: Some("18".into()),
                year: Some(2024),
                ..Default::default()
            },
        };
        let params = tmdb_discover_params(&source, NuvioMediaType::Tv);
        assert!(params.contains(&("with_genres".into(), "18".into())));
        assert!(params.contains(&("first_air_date_year".into(), "2024".into())));
        assert!(params.contains(&("sort_by".into(), "vote_average.desc".into())));
        let item = crate::addons_tmdb::TmdbSourceItem {
            id: 1396,
            name: Some("Breaking Bad".into()),
            first_air_date: Some("2008-01-20".into()),
            vote_average: Some(8.9),
            ..Default::default()
        };
        let preview = tmdb_discover_item_preview(&item, "tv").unwrap();
        assert_eq!(preview.id, "tmdb:1396");
        assert_eq!(preview.type_, "series");
        assert_eq!(preview.release_info.as_deref(), Some("2008"));
    }

    #[test]
    fn tmdb_list_sort_uses_the_raw_vote_count_and_preserves_original_order() {
        let item = |id: u64, count: Option<u64>, rating: Option<f64>, date: &str| crate::addons_tmdb::TmdbSourceItem {
            id,
            title: Some(format!("Item {id}")),
            vote_count: count,
            vote_average: rating,
            release_date: Some(date.into()),
            ..Default::default()
        };
        let mut rows = vec![
            item(1, Some(10), Some(9.1), "2025-01-01"),
            item(2, Some(500), Some(7.0), "2024-01-01"),
            item(3, Some(10), Some(9.4), "2020-01-01"),
        ];
        sort_tmdb_source_items(&mut rows, "vote_count.desc");
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2, 3, 1]);
        sort_tmdb_source_items(&mut rows, "first_air_date.desc");
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 2, 3]);
        let before: Vec<u64> = rows.iter().map(|r| r.id).collect();
        sort_tmdb_source_items(&mut rows, "original_order");
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), before);
    }

    #[test]
    fn a_tmdb_network_source_asks_for_aired_statuses_and_never_duplicates_network_ids() {
        let source = NuvioTmdbSource {
            tmdb_source_type: "NETWORK".into(),
            title: "Netflix".into(),
            tmdb_id: Some(213),
            media_type: NuvioMediaType::Tv,
            sort_by: "popularity.desc".into(),
            filters: NuvioTmdbFilters {
                with_networks: Some("999".into()),
                ..Default::default()
            },
        };
        let (path_media, params) = tmdb_discover_query(&source, "NETWORK", NuvioMediaType::Movie).unwrap();
        assert_eq!(path_media, NuvioMediaType::Tv);
        let networks: Vec<_> = params.iter().filter(|(key, _)| key == "with_networks").collect();
        assert_eq!(networks, vec![&("with_networks".to_string(), "213".to_string())]);
        assert!(params.contains(&("with_status".into(), "0|3|4".into())));
    }

    #[test]
    fn trakt_list_items_use_the_singular_media_segment() {
        assert_eq!(trakt_item_media(NuvioMediaType::Movie), "movie");
        assert_eq!(trakt_item_media(NuvioMediaType::Tv), "show");
    }

    #[test]
    fn trakt_entity_mapping_prefers_imdb_then_tmdb() {
        let entity = json!({
            "title": "The Matrix",
            "year": 1999,
            "ids": {"imdb": "tt0133093", "tmdb": 603, "trakt": 481},
            "images": {"poster": [{"full": "https://img/p.jpg"}]},
            "overview": "Neo"
        });
        let p = trakt_entity_preview(&entity, false).unwrap();
        assert_eq!(p.id, "tt0133093");
        assert_eq!(p.type_, "movie");
        assert_eq!(p.poster.as_deref(), Some("https://img/p.jpg"));
        assert_eq!(p.release_info.as_deref(), Some("1999"));
        let only_tmdb = json!({"title": "Show", "ids": {"tmdb": 1396}});
        assert_eq!(trakt_entity_preview(&only_tmdb, true).unwrap().id, "tmdb:1396");
    }

    #[test]
    fn tmdb_fixed_pages_advance_by_the_returned_twenty_not_the_grid_limit() {
        assert_eq!(tmdb_page_for_skip(0), (1, 20));
        assert_eq!(tmdb_page_for_skip(19), (1, 20));
        assert_eq!(tmdb_page_for_skip(20), (2, 40));
        assert_eq!(tmdb_page_for_skip(24), (2, 40), "skip=24 must not repeat page 1");
        assert_eq!(tmdb_page_for_skip(40), (3, 60));
    }

    #[test]
    fn backoff_escalates_and_recovers() {
        let now = Instant::now();
        let mut b = PullBackoff::default();
        assert!(b.allows(now));
        b.fail(now);
        assert!(!b.allows(now + Duration::from_secs(1)));
        assert!(b.remaining(now) >= Duration::from_secs(29));
        assert!(b.allows(now + Duration::from_secs(31)));
        b.fail(now);
        assert!(b.remaining(now) >= Duration::from_secs(59));
        b.succeed();
        assert!(b.allows(now));
    }
}
