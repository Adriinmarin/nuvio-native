//! Durable Nuvio account collections, profile-scoped in the one `nuvio.redb`.
//!
//! `plx_nuvio_store` is deliberately schema-free: the account layer (in `plx_stremio`) owns the
//! JSON encoding and this module owns only the table key and the profile isolation rules. A row is
//! a complete payload (`{"collections":[…]}`), never one row per collection, because a collection
//! list is account state and a full pull replaces it atomically.
//!
//! Rules that matter at the boundary:
//! - the key is `collections:<profile_id>` — never a shared key and never a fallback to profile 1;
//! - a profile with no row reads `None` (the caller renders its empty state, not profile 1's data);
//! - another profile's row is never touched by save/clear;
//! - `clear_all_from` exists for sign-out/profile deletion, where the account is gone and the
//!   mirror must not survive for the next account that occupies the slot.

use super::{get, Store, Table};

const PREFIX: &str = "collections:";

/// The stable row key for one profile. Invalid profile ids are refused rather than silently
/// mapped to another slot.
pub fn key(profile_id: &str) -> Result<String, String> {
    let n = profile_id
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("invalid collections profile id: {profile_id:?}"))?;
    Ok(format!("{PREFIX}{n}"))
}

/// Read the complete collections payload for `profile_id` from the installed store.
pub fn load(profile_id: &str) -> Option<Vec<u8>> {
    load_from(get()?, profile_id)
}

pub fn load_from(store: &Store, profile_id: &str) -> Option<Vec<u8>> {
    let key = key(profile_id).ok()?;
    store.get(Table::NuvioCollections, &key)
}

/// Replace the complete payload for `profile_id` in the installed store.
pub fn save(profile_id: &str, payload: &[u8]) -> Result<(), String> {
    let store = get().ok_or_else(|| "nuvio store is not installed".to_string())?;
    save_to(store, profile_id, payload)
}

pub fn save_to(store: &Store, profile_id: &str, payload: &[u8]) -> Result<(), String> {
    let key = key(profile_id)?;
    store.put(Table::NuvioCollections, &key, payload)
}

/// Remove only one profile's payload.
pub fn clear(profile_id: &str) -> Result<(), String> {
    let store = get().ok_or_else(|| "nuvio store is not installed".to_string())?;
    clear_to(store, profile_id)
}

pub fn clear_to(store: &Store, profile_id: &str) -> Result<(), String> {
    let key = key(profile_id)?;
    store.remove(Table::NuvioCollections, &key)
}

/// Remove every profile's collections. Sign-out and account replacement use this because the
/// profile-scoped keys alone cannot distinguish two accounts sharing slot 1.
pub fn clear_all() -> Result<(), String> {
    let store = get().ok_or_else(|| "nuvio store is not installed".to_string())?;
    clear_all_from(store)
}

pub fn clear_all_from(store: &Store) -> Result<(), String> {
    let keys: Vec<String> = store
        .list(Table::NuvioCollections)
        .into_iter()
        .map(|(key, _)| key)
        .filter(|key| key.starts_with(PREFIX))
        .collect();
    if keys.is_empty() {
        return Ok(());
    }
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    store.put_many(Table::NuvioCollections, &[], &refs)
}


#[cfg(test)]
mod tests {
    use super::*;

    fn store(label: &str) -> (std::path::PathBuf, std::sync::Arc<Store>) {
        let dir = plx_base::testscratch::process_dir(label);
        (dir.clone(), Store::open_at(&dir.join("nuvio.redb")).unwrap())
    }

    #[test]
    fn profile_rows_round_trip_and_rewrite_atomically() {
        let (dir, store) = store("nuvio-collections-roundtrip");
        assert_eq!(load_from(&store, "1"), None, "an empty profile reads empty, never profile 1");
        save_to(&store, "1", br#"{"collections":[]}"#).unwrap();
        save_to(&store, "2", br#"{"collections":[{"id":"two"}]}"#).unwrap();
        assert_eq!(load_from(&store, "1").as_deref(), Some(&br#"{"collections":[]}"#[..]));
        assert_eq!(load_from(&store, "2").as_deref(), Some(&br#"{"collections":[{"id":"two"}]}"#[..]));
        save_to(&store, "1", br#"{"collections":[{"id":"one"}]}"#).unwrap();
        assert_eq!(
            String::from_utf8(load_from(&store, "1").unwrap()).unwrap(),
            r#"{"collections":[{"id":"one"}]}"#,
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clearing_one_profile_never_touches_another() {
        let (dir, store) = store("nuvio-collections-isolation");
        save_to(&store, "1", b"one").unwrap();
        save_to(&store, "2", b"two").unwrap();
        clear_to(&store, "1").unwrap();
        assert!(load_from(&store, "1").is_none());
        assert_eq!(load_from(&store, "2").as_deref(), Some(&b"two"[..]));
        clear_to(&store, "2").unwrap();
        assert!(load_from(&store, "2").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clear_all_removes_only_collection_rows() {
        let (dir, store) = store("nuvio-collections-clear-all");
        save_to(&store, "1", b"one").unwrap();
        save_to(&store, "2", b"two").unwrap();
        store.put(Table::Watch, "state:1", b"watch").unwrap();
        clear_all_from(&store).unwrap();
        assert!(load_from(&store, "1").is_none());
        assert!(load_from(&store, "2").is_none());
        assert_eq!(store.get(Table::Watch, "state:1").as_deref(), Some(&b"watch"[..]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn large_payload_and_corrupt_bytes_are_stored_verbatim() {
        let (dir, store) = store("nuvio-collections-large");
        let payload = vec![b'x'; 2 * 1024 * 1024];
        save_to(&store, "1", &payload).unwrap();
        assert_eq!(load_from(&store, "1").unwrap(), payload);
        // The store is deliberately opaque: corrupt bytes survive a read so the owner can decide
        // to overwrite them with the next successful pull, never panic or erase them implicitly.
        save_to(&store, "1", b"{not json").unwrap();
        assert_eq!(load_from(&store, "1").as_deref(), Some(&b"{not json"[..]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_profile_ids_are_refused() {
        for bad in ["", "0", "x", "2x", "-1"] {
            assert!(key(bad).is_err(), "{bad:?}");
        }
        assert_eq!(key(" 2 ").unwrap(), "collections:2");
    }
}
