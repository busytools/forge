//! The per-seat approval cache for repeated vault reads.
//!
//! An entry records an approval key, the live validation fact the approval
//! was granted against, and the session's `lock_generation`. It never stores
//! a value, item name, generated reveal temp path or result row; an
//! `attachment_get` key holds both the caller's destination spelling and the
//! resolved destination path, which are not secrets: two spellings of the
//! same path stay distinct, and a spelling that resolves to another path
//! misses. Every cached read runs live against Vaultwarden; the entry only
//! decides whether a fresh approval card is needed.

use std::collections::HashMap;

use forge_primitives::SessionSlot;
use serde_json::Value;

use crate::vault::models::{Folder, SyncData};

/// Default search limit, mirrored from `prepare_action`.
pub(crate) const DEFAULT_SEARCH_LIMIT: usize = 20;

/// The effective search limit: clamped to 1..=100 as `prepare_action` does.
pub(crate) fn effective_search_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_SEARCH_LIMIT).clamp(1, 100)
}

/// The query as search matches it: trimmed and lowercased.
pub(crate) fn normalized_query(query: &str) -> String {
    query.trim().to_lowercase()
}

/// The live item fact a cached item read must still match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemRevision {
    pub revision_date: Option<String>,
    pub deleted: bool,
}

impl ItemRevision {
    pub(crate) fn of(cipher: &Value) -> Self {
        Self {
            revision_date: cipher.get("revisionDate").and_then(Value::as_str).map(str::to_owned),
            deleted: cipher.get("deletedDate").is_some_and(|value| !value.is_null()),
        }
    }
}

/// The identity of one cached approval.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CacheKey {
    Search {
        seat: SessionSlot,
        query: String,
        limit: usize,
        detail: bool,
    },
    FolderList {
        seat: SessionSlot,
    },
    Metadata {
        seat: SessionSlot,
        item_id: String,
    },
    Field {
        seat: SessionSlot,
        item_id: String,
        field: String,
    },
    Fill {
        seat: SessionSlot,
        item_id: String,
        field: String,
        origin: String,
    },
    Attachment {
        seat: SessionSlot,
        item_id: String,
        attachment_id: String,
        destination: String,
        resolved_path: String,
    },
}

impl CacheKey {
    pub(crate) fn seat(&self) -> &SessionSlot {
        match self {
            Self::Search { seat, .. }
            | Self::FolderList { seat }
            | Self::Metadata { seat, .. }
            | Self::Field { seat, .. }
            | Self::Fill { seat, .. }
            | Self::Attachment { seat, .. } => seat,
        }
    }

    pub(crate) fn item_id(&self) -> Option<&str> {
        match self {
            Self::Metadata { item_id, .. }
            | Self::Field { item_id, .. }
            | Self::Fill { item_id, .. }
            | Self::Attachment { item_id, .. } => Some(item_id.as_str()),
            Self::Search { .. } | Self::FolderList { .. } => None,
        }
    }

    pub(crate) fn is_search(&self) -> bool {
        matches!(self, Self::Search { .. })
    }

    pub(crate) fn is_folder_list(&self) -> bool {
        matches!(self, Self::FolderList { .. })
    }
}

/// What the approval was validated against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ValidationFact {
    Item(ItemRevision),
    SyncFingerprint(u64),
    FolderFingerprint(u64),
}

#[derive(Clone, Debug)]
struct Entry {
    fact: ValidationFact,
    generation: u64,
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<CacheKey, Entry>,
    seat_epochs: HashMap<SessionSlot, u64>,
    clear_epoch: u64,
}

/// The in-memory cache; one per `VaultSession`.
#[derive(Default)]
pub(crate) struct ApprovalCache {
    inner: parking_lot::Mutex<CacheState>,
}

impl ApprovalCache {
    /// Whether `key` is approved and still matches `fact` at `generation`.
    /// A mismatch drops what the stale entry could have vouched for in the
    /// same scope, keeping any entry that already sits at the live fact and
    /// generation: the scope is every search, every folder-list entry, or
    /// every entry for that item across seats and kinds.
    pub(crate) fn lookup(&self, key: &CacheKey, generation: u64, fact: &ValidationFact) -> bool {
        let mut state = self.inner.lock();
        let Some(entry) = state.entries.get(key) else {
            return false;
        };
        if entry.generation == generation && &entry.fact == fact {
            return true;
        }
        let current = |entry: &Entry| entry.generation == generation && &entry.fact == fact;
        match key {
            CacheKey::Search { .. } => {
                state.entries.retain(|candidate, entry| !candidate.is_search() || current(entry));
            }
            CacheKey::FolderList { .. } => {
                state
                    .entries
                    .retain(|candidate, entry| !candidate.is_folder_list() || current(entry));
            }
            _ => match key.item_id() {
                Some(item) => state
                    .entries
                    .retain(|candidate, entry| candidate.item_id() != Some(item) || current(entry)),
                None => {
                    state.entries.remove(key);
                }
            },
        }
        false
    }

    /// The current clear epoch for `seat`: 0 until the seat is cleared.
    pub(crate) fn seat_epoch(&self, seat: &SessionSlot) -> u64 {
        self.inner.lock().seat_epochs.get(seat).copied().unwrap_or(0)
    }

    /// The store-wide clear epoch, bumped by every `clear_all` (a lock), so a
    /// prepared call from a seat that was never cleared is still fenced.
    pub(crate) fn clear_epoch(&self) -> u64 {
        self.inner.lock().clear_epoch
    }

    /// Whether every key exists with a matching generation and validation
    /// fact, read under one lock without mutating the cache.
    pub(crate) fn contains_all(
        &self,
        keys: &[CacheKey],
        fact: &ValidationFact,
        generation: u64,
    ) -> bool {
        let state = self.inner.lock();
        keys.iter().all(|key| {
            state
                .entries
                .get(key)
                .is_some_and(|entry| entry.generation == generation && &entry.fact == fact)
        })
    }

    /// Record an approval with the generation it was validated under, the
    /// seat epoch and the store-wide clear epoch both captured when the card
    /// was prepared. The insert lands only when neither epoch has moved since,
    /// checked under the cache's one lock; a clear that landed while the call
    /// ran makes this a no-op.
    pub(crate) fn remember_for_seat(
        &self,
        key: CacheKey,
        fact: ValidationFact,
        generation: u64,
        seat_epoch: u64,
        clear_epoch: u64,
    ) {
        let mut state = self.inner.lock();
        let current_epoch = state.seat_epochs.get(key.seat()).copied().unwrap_or(0);
        if current_epoch == seat_epoch && state.clear_epoch == clear_epoch {
            state.entries.insert(key, Entry { fact, generation });
        }
    }

    #[cfg(test)]
    pub(crate) fn remember(&self, key: CacheKey, fact: ValidationFact, generation: u64) {
        let (seat_epoch, clear_epoch) = {
            let state = self.inner.lock();
            (state.seat_epochs.get(key.seat()).copied().unwrap_or(0), state.clear_epoch)
        };
        self.remember_for_seat(key, fact, generation, seat_epoch, clear_epoch);
    }

    /// Remove every entry and advance the store-wide clear epoch so a call
    /// prepared before the clear cannot seed afterwards for any seat, recorded
    /// or not. The seat epochs are dropped rather than bumped: the clear epoch
    /// already fences every pre-clear seed, and a later `clear_seat` still
    /// bumps from zero.
    pub(crate) fn clear_all(&self) {
        let mut state = self.inner.lock();
        state.entries.clear();
        state.clear_epoch = state.clear_epoch.wrapping_add(1);
        state.seat_epochs.clear();
    }

    pub(crate) fn clear_seat(&self, seat: &SessionSlot) {
        let mut state = self.inner.lock();
        state.entries.retain(|key, _| key.seat() != seat);
        let epoch = state.seat_epochs.entry(seat.clone()).or_insert(0);
        *epoch = epoch.wrapping_add(1);
    }

    /// Clearing for an item write: that item's entries across every seat and
    /// every search, under one lock.
    pub(crate) fn clear_item_and_searches(&self, item_id: &str) {
        self.inner
            .lock()
            .entries
            .retain(|key, _| key.item_id() != Some(item_id) && !key.is_search());
    }

    pub(crate) fn clear_searches(&self) {
        self.inner.lock().entries.retain(|key, _| !key.is_search());
    }

    /// Clearing for a folder write: searches and folder lists, under one lock.
    pub(crate) fn clear_folders(&self) {
        self.inner.lock().entries.retain(|key, _| !key.is_search() && !key.is_folder_list());
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn snapshot_for_test(&self) -> Vec<(CacheKey, ValidationFact, u64)> {
        self.inner
            .lock()
            .entries
            .iter()
            .map(|(key, entry)| (key.clone(), entry.fact.clone(), entry.generation))
            .collect()
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn contains_key_for_test(&self, key: &CacheKey) -> bool {
        self.inner.lock().entries.contains_key(key)
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn any_for_seat_for_test(&self, seat: &SessionSlot) -> bool {
        self.inner.lock().entries.keys().any(|key| key.seat() == seat)
    }

    /// Whether this seat has a cached folder_list approval (a cached-check
    /// candidate). Used by the prepare path to decide whether to fetch the
    /// folder list for a fingerprint before the gate.
    pub(crate) fn has_folder_list_for(&self, seat: &SessionSlot) -> bool {
        self.inner.lock().entries.keys().any(|key| key.is_folder_list() && key.seat() == seat)
    }

    /// Whether `key` currently has any entry, regardless of its generation or
    /// validation fact. Used by the prepare path to tell that a seat holds a
    /// cache candidate for a read whose prepare-time fetch failed.
    pub(crate) fn has_key(&self, key: &CacheKey) -> bool {
        self.inner.lock().entries.contains_key(key)
    }
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x100_0000_01b3;

fn fnv1a(parts: &[&str], mut out: u64) -> u64 {
    fn mix(bytes: &[u8], mut hash: u64) -> u64 {
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash
    }
    for part in parts {
        out = mix(&(part.len() as u64).to_le_bytes(), out);
        out = mix(part.as_bytes(), out);
    }
    out
}

/// An order-independent digest over every sync input a search result reads:
/// each cipher's id, revisionDate, deleted flag and folderId, and each
/// folder's id and name; any other cipher content a search reads is covered
/// through its revisionDate.
pub(crate) fn sync_fingerprint(sync: &SyncData) -> u64 {
    let mut ciphers: Vec<&Value> = sync.ciphers.iter().collect();
    ciphers.sort_by(|left, right| cipher_id(left).cmp(cipher_id(right)));
    let cipher_count = ciphers.len().to_string();
    let mut hash = fnv1a(&[&cipher_count], FNV_OFFSET_BASIS);
    for cipher in ciphers {
        let id = cipher_id(cipher);
        let revision = cipher.get("revisionDate").and_then(Value::as_str).unwrap_or("");
        let deleted =
            if cipher.get("deletedDate").is_some_and(|value| !value.is_null()) { "1" } else { "0" };
        let folder = cipher.get("folderId").and_then(Value::as_str).unwrap_or("");
        hash = fnv1a(&[id, revision, deleted, folder], hash);
    }
    let mut folders: Vec<&Folder> = sync.folders.iter().collect();
    folders.sort_by(|left, right| left.id.cmp(&right.id));
    let folder_count = folders.len().to_string();
    hash = fnv1a(&[&folder_count], hash);
    for folder in folders {
        hash = fnv1a(&[&folder.id, &folder.name], hash);
    }
    hash
}

/// The folders-only digest for a folder list: id and name per folder, never
/// the ciphers, so an item write does not re-park `vault__folder_list`.
pub(crate) fn folder_fingerprint(folders: &[Folder]) -> u64 {
    let mut sorted: Vec<&Folder> = folders.iter().collect();
    sorted.sort_by(|left, right| left.id.cmp(&right.id));
    let count = sorted.len().to_string();
    let mut hash = fnv1a(&[&count], FNV_OFFSET_BASIS);
    for folder in sorted {
        hash = fnv1a(&[&folder.id, &folder.name], hash);
    }
    hash
}

fn cipher_id(cipher: &Value) -> &str {
    cipher.get("id").and_then(Value::as_str).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::models::Profile;

    fn seat(label: &str) -> SessionSlot {
        SessionSlot::thread("Busytools", "forge", label)
    }

    fn cipher(id: &str, revision: &str, folder: &str) -> Value {
        serde_json::json!({
            "id": id,
            "revisionDate": revision,
            "folderId": folder,
        })
    }

    fn folder(id: &str, name: &str) -> Folder {
        Folder { id: id.to_owned(), name: name.to_owned() }
    }

    fn sync(ciphers: Vec<Value>, folders: Vec<Folder>) -> SyncData {
        SyncData { profile: Profile::default(), folders, ciphers }
    }

    fn sample_sync() -> SyncData {
        sync(
            vec![cipher("cipher-1", "rev-1", "folder-1"), cipher("cipher-2", "rev-2", "folder-2")],
            vec![folder("folder-1", "Bank"), folder("folder-2", "Mail")],
        )
    }

    fn item_fact(revision: &str) -> ValidationFact {
        ValidationFact::Item(ItemRevision {
            revision_date: Some(revision.to_owned()),
            deleted: false,
        })
    }

    #[test]
    fn the_sync_fingerprint_covers_every_cached_input() {
        let base = sample_sync();
        let hash = sync_fingerprint(&base);

        let mut reordered = base.clone();
        reordered.ciphers.reverse();
        reordered.folders.reverse();
        assert_eq!(hash, sync_fingerprint(&reordered), "order does not change the fingerprint");

        let mut changed = base.clone();
        changed.ciphers[0]["id"] = serde_json::json!("cipher-3");
        assert_ne!(hash, sync_fingerprint(&changed), "a changed cipher id differs");

        let mut changed = base.clone();
        changed.ciphers[0]["revisionDate"] = serde_json::json!("rev-9");
        assert_ne!(hash, sync_fingerprint(&changed), "a changed revisionDate differs");

        let mut null_deleted = base.clone();
        null_deleted.ciphers[0]["deletedDate"] = Value::Null;
        assert_eq!(
            hash,
            sync_fingerprint(&null_deleted),
            "a null deletedDate reads the same as an absent one",
        );

        let mut deleted = base.clone();
        deleted.ciphers[0]["deletedDate"] = serde_json::json!("2026-12-19T00:00:00Z");
        assert_ne!(hash, sync_fingerprint(&deleted), "a deleted cipher differs");

        let mut changed = base.clone();
        changed.ciphers[0]["folderId"] = serde_json::json!("folder-2");
        assert_ne!(hash, sync_fingerprint(&changed), "a changed folderId differs");

        let mut changed = base.clone();
        changed.folders[0].id = "folder-3".to_owned();
        assert_ne!(hash, sync_fingerprint(&changed), "a changed folder id differs");

        let mut changed = base.clone();
        changed.folders[0].name = "Renamed".to_owned();
        assert_ne!(hash, sync_fingerprint(&changed), "a changed folder name differs");

        assert_ne!(
            sync_fingerprint(&sync(Vec::new(), Vec::new())),
            sync_fingerprint(&sync(vec![cipher("", "", "")], Vec::new())),
            "an empty entry still differs from an empty sync",
        );
        assert_ne!(
            sync_fingerprint(&sync(Vec::new(), Vec::new())),
            sync_fingerprint(&sync(Vec::new(), vec![folder("", "")])),
            "an empty folder still differs from no folders",
        );
    }

    #[test]
    fn the_folder_fingerprint_covers_folders_only() {
        let folders = vec![folder("folder-1", "Bank"), folder("folder-2", "Mail")];
        let hash = folder_fingerprint(&folders);

        let reordered = vec![folders[1].clone(), folders[0].clone()];
        assert_eq!(
            hash,
            folder_fingerprint(&reordered),
            "folder order does not change the fingerprint",
        );

        let mut renamed = folders.clone();
        renamed[0].name = "Renamed".to_owned();
        assert_ne!(hash, folder_fingerprint(&renamed), "a renamed folder differs");

        let mut added = folders.clone();
        added.push(folder("folder-3", "Bills"));
        assert_ne!(hash, folder_fingerprint(&added), "an added folder differs");

        let mut moved = folders.clone();
        moved[0].id = "folder-9".to_owned();
        assert_ne!(hash, folder_fingerprint(&moved), "a changed folder id differs");

        let first = sync(vec![cipher("cipher-1", "rev-1", "folder-1")], folders.clone());
        let second = sync(vec![cipher("cipher-9", "rev-9", "folder-2")], folders);
        assert_eq!(
            folder_fingerprint(&first.folders),
            folder_fingerprint(&second.folders),
            "a cipher change alone leaves the folder fingerprint equal",
        );
    }

    #[test]
    fn the_item_revision_reads_revision_and_deleted() {
        let present = serde_json::json!({ "revisionDate": "rev-1" });
        assert_eq!(
            ItemRevision::of(&present),
            ItemRevision { revision_date: Some("rev-1".to_owned()), deleted: false },
        );

        let null_deleted = serde_json::json!({ "revisionDate": "rev-1", "deletedDate": null });
        assert!(!ItemRevision::of(&null_deleted).deleted, "a null deletedDate is not deleted");

        let deleted_view =
            serde_json::json!({ "revisionDate": "rev-1", "deletedDate": "2026-12-19T00:00:00Z" });
        assert!(ItemRevision::of(&deleted_view).deleted, "a date string is deleted");

        let absent = serde_json::json!({});
        assert_eq!(ItemRevision::of(&absent), ItemRevision { revision_date: None, deleted: false },);
    }

    #[test]
    fn lock_lookup_expires_and_mismatch_clears_the_right_scope() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let second = seat("second");
        let generation = 7;

        let search_first = CacheKey::Search {
            seat: first.clone(),
            query: "bank".to_owned(),
            limit: 20,
            detail: false,
        };
        let search_second = CacheKey::Search {
            seat: second.clone(),
            query: "bank".to_owned(),
            limit: 20,
            detail: false,
        };
        let folders_first = CacheKey::FolderList { seat: first.clone() };
        let folders_second = CacheKey::FolderList { seat: second.clone() };
        let metadata = |seat: &SessionSlot, item: &str| CacheKey::Metadata {
            seat: seat.clone(),
            item_id: item.to_owned(),
        };
        let field = |seat: &SessionSlot, item: &str| CacheKey::Field {
            seat: seat.clone(),
            item_id: item.to_owned(),
            field: "password".to_owned(),
        };
        let fill = |seat: &SessionSlot, item: &str| CacheKey::Fill {
            seat: seat.clone(),
            item_id: item.to_owned(),
            field: "password".to_owned(),
            origin: "https://bank.example".to_owned(),
        };
        let attachment = |seat: &SessionSlot, item: &str| CacheKey::Attachment {
            seat: seat.clone(),
            item_id: item.to_owned(),
            attachment_id: "att-1".to_owned(),
            destination: "/tmp/out".to_owned(),
            resolved_path: "/tmp/out".to_owned(),
        };

        let sync_fact = ValidationFact::SyncFingerprint(10);
        let folder_fact = ValidationFact::FolderFingerprint(20);
        let item_one = item_fact("rev-1");
        let item_two = item_fact("rev-2");

        assert!(
            !cache.lookup(&metadata(&first, "absent"), generation, &item_one),
            "an unknown key is a miss",
        );

        cache.remember(metadata(&first, "item-2"), item_two.clone(), generation);
        assert!(
            !cache.lookup(&metadata(&first, "item-2"), generation + 1, &item_two),
            "a newer generation mismatches",
        );
        assert!(
            !cache.contains_key_for_test(&metadata(&first, "item-2")),
            "the stale item entry is dropped",
        );
        cache.remember(metadata(&first, "item-2"), item_two.clone(), generation);

        cache.remember(search_first.clone(), sync_fact.clone(), generation);
        cache.remember(search_second.clone(), sync_fact.clone(), generation);
        cache.remember(folders_first.clone(), folder_fact.clone(), generation);
        cache.remember(folders_second.clone(), folder_fact.clone(), generation);
        cache.remember(metadata(&first, "item-1"), item_one.clone(), generation);
        cache.remember(field(&first, "item-1"), item_one.clone(), generation);
        cache.remember(fill(&first, "item-1"), item_one.clone(), generation);
        cache.remember(attachment(&second, "item-1"), item_one.clone(), generation);

        assert!(cache.lookup(&search_first, generation, &sync_fact), "a matching search hits");
        assert!(
            !cache.lookup(&search_first, generation, &ValidationFact::SyncFingerprint(11)),
            "a sync mismatch misses",
        );
        assert!(!cache.contains_key_for_test(&search_first));
        assert!(
            !cache.contains_key_for_test(&search_second),
            "every search entry is dropped on a sync mismatch",
        );
        assert!(
            cache.contains_key_for_test(&folders_first),
            "folder lists survive a sync mismatch",
        );
        assert!(
            cache.contains_key_for_test(&metadata(&first, "item-1")),
            "item entries survive a sync mismatch",
        );

        cache.remember(search_first.clone(), sync_fact.clone(), generation);
        assert!(
            !cache.lookup(&folders_first, generation, &ValidationFact::FolderFingerprint(21)),
            "a folder mismatch misses",
        );
        assert!(!cache.contains_key_for_test(&folders_first));
        assert!(
            !cache.contains_key_for_test(&folders_second),
            "every folder-list entry is dropped on a folder mismatch",
        );
        assert!(cache.contains_key_for_test(&search_first), "searches survive a folder mismatch");
        assert!(
            cache.contains_key_for_test(&metadata(&first, "item-1")),
            "item entries survive a folder mismatch",
        );

        cache.remember(folders_first.clone(), folder_fact.clone(), generation);
        assert!(
            !cache.lookup(&metadata(&first, "item-1"), generation, &item_fact("rev-9")),
            "a revision mismatch misses",
        );
        assert!(!cache.contains_key_for_test(&metadata(&first, "item-1")));
        assert!(!cache.contains_key_for_test(&field(&first, "item-1")));
        assert!(!cache.contains_key_for_test(&fill(&first, "item-1")));
        assert!(
            !cache.contains_key_for_test(&attachment(&second, "item-1")),
            "the item scope spans seats and kinds",
        );
        assert!(cache.contains_key_for_test(&metadata(&first, "item-2")), "another item survives");
        assert!(cache.contains_key_for_test(&search_first), "searches survive an item mismatch");
        assert!(
            cache.contains_key_for_test(&folders_first),
            "folder lists survive an item mismatch",
        );
        assert!(
            cache.lookup(&metadata(&first, "item-2"), generation, &item_two),
            "the surviving entry still hits",
        );
    }

    #[test]
    fn a_mismatch_lookup_keeps_entries_already_at_the_live_fact() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let second = seat("second");
        let generation = 7;
        let old = item_fact("rev-1");
        let live = item_fact("rev-2");

        let key_a = CacheKey::Metadata { seat: first.clone(), item_id: "item-1".to_owned() };
        let key_b = CacheKey::Metadata { seat: second.clone(), item_id: "item-1".to_owned() };
        cache.remember(key_a.clone(), old.clone(), generation);
        cache.remember(key_b.clone(), live.clone(), generation);
        assert!(!cache.lookup(&key_a, generation, &live), "seat A's stale entry misses");
        assert!(!cache.contains_key_for_test(&key_a), "the stale entry is dropped");
        assert!(
            cache.contains_key_for_test(&key_b),
            "seat B's entry at the live fact and generation survives seat A's mismatch",
        );
        assert!(cache.lookup(&key_b, generation, &live), "seat B's repeat stays cached");

        let search_a = CacheKey::Search {
            seat: first.clone(),
            query: "bank".to_owned(),
            limit: 20,
            detail: false,
        };
        let search_b = CacheKey::Search {
            seat: second.clone(),
            query: "bank".to_owned(),
            limit: 20,
            detail: false,
        };
        let live_sync = ValidationFact::SyncFingerprint(11);
        cache.remember(search_a.clone(), ValidationFact::SyncFingerprint(10), generation);
        cache.remember(search_b.clone(), live_sync.clone(), generation);
        assert!(!cache.lookup(&search_a, generation, &live_sync));
        assert!(!cache.contains_key_for_test(&search_a));
        assert!(
            cache.contains_key_for_test(&search_b),
            "a search entry at the live fingerprint survives another seat's mismatch",
        );
        assert!(cache.lookup(&search_b, generation, &live_sync));
    }

    #[test]
    fn clear_seat_bumps_the_epoch_and_rejects_stale_seeds() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let second = seat("second");
        let generation = 5;
        let fact = item_fact("rev-1");
        let key = CacheKey::Metadata { seat: first.clone(), item_id: "item-1".to_owned() };

        assert_eq!(cache.seat_epoch(&first), 0, "a fresh seat defaults to epoch 0");
        assert_eq!(cache.seat_epoch(&second), 0);
        let old_epoch = cache.seat_epoch(&first);
        let clear_epoch = cache.clear_epoch();
        cache.remember_for_seat(key.clone(), fact.clone(), generation, old_epoch, clear_epoch);
        assert!(cache.contains_key_for_test(&key));

        cache.clear_seat(&first);
        let new_epoch = cache.seat_epoch(&first);
        assert_eq!(new_epoch, old_epoch + 1, "clearing a seat advances its epoch");
        assert_eq!(cache.clear_epoch(), clear_epoch, "clearing one seat leaves the clear epoch");
        assert!(!cache.contains_key_for_test(&key), "the cleared seat loses its entries");
        assert_eq!(cache.seat_epoch(&second), 0, "another seat's epoch does not move");

        cache.remember_for_seat(key.clone(), fact.clone(), generation, old_epoch, clear_epoch);
        assert!(
            !cache.contains_key_for_test(&key),
            "a seed carrying the pre-clear epoch is rejected",
        );
        cache.remember_for_seat(key.clone(), fact.clone(), generation, new_epoch, clear_epoch);
        assert!(cache.contains_key_for_test(&key), "a seed at the current epoch lands");

        cache.clear_all();
        let new_clear = cache.clear_epoch();
        assert!(new_clear > clear_epoch, "clear_all bumps the store-wide clear epoch");
        assert!(!cache.contains_key_for_test(&key));
        assert_eq!(
            cache.seat_epoch(&first),
            0,
            "clear_all drops the recorded seat epochs; the clear epoch fences the seat",
        );
        assert_eq!(cache.seat_epoch(&second), 0, "an unrecorded seat stays at 0");
        cache.remember_for_seat(key.clone(), fact.clone(), generation, new_epoch, clear_epoch);
        assert!(
            !cache.contains_key_for_test(&key),
            "a late seed for a recorded seat is rejected after clear_all",
        );
        cache.remember_for_seat(
            key.clone(),
            fact.clone(),
            generation,
            cache.seat_epoch(&first),
            new_clear,
        );
        assert!(
            cache.contains_key_for_test(&key),
            "a recorded seat's seed at the post-clear epochs lands",
        );
        let second_key = CacheKey::Metadata { seat: second.clone(), item_id: "item-2".to_owned() };
        cache.remember_for_seat(second_key.clone(), fact.clone(), generation, 0, clear_epoch);
        assert!(
            !cache.contains_key_for_test(&second_key),
            "a seat never cleared is still fenced by the bumped clear epoch",
        );
        cache.remember_for_seat(second_key.clone(), fact.clone(), generation, 0, new_clear);
        assert!(
            cache.contains_key_for_test(&second_key),
            "a seat never cleared seeds at its untouched seat epoch and the current clear epoch",
        );
    }

    #[test]
    fn clear_all_rejects_a_fenced_seed_for_an_unrecorded_seat() {
        let cache = ApprovalCache::default();
        let unrecorded = seat("never-cleared");
        let generation = 9;
        let fact = item_fact("rev-1");
        let key = CacheKey::Metadata { seat: unrecorded.clone(), item_id: "item-1".to_owned() };
        let clear_epoch = cache.clear_epoch();
        cache.remember_for_seat(key.clone(), fact.clone(), generation, 0, clear_epoch);
        assert!(cache.contains_key_for_test(&key));

        cache.clear_all();
        let new_clear = cache.clear_epoch();
        assert_eq!(cache.seat_epoch(&unrecorded), 0, "the seat's own epoch is still 0");
        cache.remember_for_seat(key.clone(), fact.clone(), generation, 0, clear_epoch);
        assert!(
            !cache.contains_key_for_test(&key),
            "a pre-clear seed is rejected for an unrecorded seat",
        );
        cache.remember_for_seat(key.clone(), fact.clone(), generation, 0, new_clear);
        assert!(cache.contains_key_for_test(&key), "the current clear epoch lands");
    }

    #[test]
    fn normalized_query_and_effective_limit_normalize() {
        assert_eq!(normalized_query("  Bank  "), "bank");
        assert_eq!(normalized_query("MiXeD Case"), "mixed case");
        assert_eq!(normalized_query("two  words"), "two  words");
        assert_eq!(effective_search_limit(None), DEFAULT_SEARCH_LIMIT);
        assert_eq!(effective_search_limit(Some(0)), 1);
        assert_eq!(effective_search_limit(Some(1)), 1);
        assert_eq!(effective_search_limit(Some(50)), 50);
        assert_eq!(effective_search_limit(Some(100)), 100);
        assert_eq!(effective_search_limit(Some(1000)), 100);
    }

    #[test]
    fn a_folder_list_candidate_is_found_per_seat() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let second = seat("second");
        let folder_fact = ValidationFact::FolderFingerprint(20);
        let search_key = CacheKey::Search {
            seat: second.clone(),
            query: "bank".to_owned(),
            limit: 20,
            detail: false,
        };

        assert!(!cache.has_folder_list_for(&first), "a fresh cache has no candidate");
        cache.remember(CacheKey::FolderList { seat: first.clone() }, folder_fact, 1);
        cache.remember(search_key.clone(), ValidationFact::SyncFingerprint(10), 1);
        cache.remember(
            CacheKey::Metadata { seat: second.clone(), item_id: "item-1".to_owned() },
            item_fact("rev-1"),
            1,
        );

        assert!(cache.has_folder_list_for(&first), "the seat with a folder list is a candidate");
        assert!(
            !cache.has_folder_list_for(&second),
            "other entry kinds are not folder-list candidates",
        );

        cache.clear_folders();
        assert!(!cache.has_folder_list_for(&first), "clearing folders drops the candidate");
        assert!(!cache.contains_key_for_test(&search_key), "clearing folders clears searches");
        assert!(
            cache.contains_key_for_test(&CacheKey::Metadata {
                seat: second.clone(),
                item_id: "item-1".to_owned(),
            }),
            "item entries survive clearing folders",
        );
    }
}
