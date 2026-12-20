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

    pub(crate) fn scope(&self) -> CacheScope {
        match self {
            Self::Search { .. } => CacheScope::Search,
            Self::FolderList { .. } => CacheScope::Folder,
            Self::Metadata { item_id, .. }
            | Self::Field { item_id, .. }
            | Self::Fill { item_id, .. }
            | Self::Attachment { item_id, .. } => CacheScope::Item(item_id.clone()),
        }
    }
}

/// The invalidation scope a cache key belongs to: one item, every search, or
/// every folder list. A write clear advances its scope's epoch so a prepared
/// call can tell its captured epoch moved and fence its seed or cached run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CacheScope {
    Item(String),
    Search,
    Folder,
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
    item_epochs: HashMap<String, u64>,
    search_epoch: u64,
    folder_epoch: u64,
    /// Writes whose request flight is in progress, per scope; a read prepared
    /// during the flight cannot seed or validate until the write settles.
    in_flight_items: HashMap<String, u64>,
    in_flight_search: u64,
    in_flight_folder: u64,
}

impl CacheState {
    /// The current invalidation epoch of `scope`: 0 until a write clear
    /// advances it.
    fn scope_epoch(&self, scope: &CacheScope) -> u64 {
        match scope {
            CacheScope::Item(item_id) => self.item_epochs.get(item_id).copied().unwrap_or(0),
            CacheScope::Search => self.search_epoch,
            CacheScope::Folder => self.folder_epoch,
        }
    }

    /// Whether a write for `scope` is in flight: seeds and validations for
    /// that scope are refused until it settles. Item and folder writes also
    /// invalidate every search, so the search scope is unsettled while any of
    /// those is in flight.
    fn scope_in_flight(&self, scope: &CacheScope) -> bool {
        match scope {
            CacheScope::Item(item_id) => {
                self.in_flight_items.get(item_id).copied().unwrap_or(0) > 0
            }
            CacheScope::Search => {
                self.in_flight_search > 0
                    || self.in_flight_folder > 0
                    || self.in_flight_items.values().any(|count| *count > 0)
            }
            CacheScope::Folder => self.in_flight_folder > 0,
        }
    }

    fn bump_scope(&mut self, scope: &CacheScope) {
        match scope {
            CacheScope::Item(item_id) => {
                let epoch = self.item_epochs.entry(item_id.clone()).or_insert(0);
                *epoch = epoch.wrapping_add(1);
            }
            CacheScope::Search => self.search_epoch = self.search_epoch.wrapping_add(1),
            CacheScope::Folder => self.folder_epoch = self.folder_epoch.wrapping_add(1),
        }
    }

    /// Drop the item's entries across every seat and kind, and every search,
    /// bumping both scopes' invalidation epochs.
    fn clear_item_and_searches_locked(state: &mut Self, item_id: &str) {
        state.entries.retain(|key, _| key.item_id() != Some(item_id) && !key.is_search());
        state.bump_scope(&CacheScope::Item(item_id.to_owned()));
        state.bump_scope(&CacheScope::Search);
    }

    /// Drop every search entry and bump the search scope's epoch.
    fn clear_searches_locked(state: &mut Self) {
        state.entries.retain(|key, _| !key.is_search());
        state.bump_scope(&CacheScope::Search);
    }

    /// Drop searches and folder lists, bumping both scopes' epochs.
    fn clear_folders_locked(state: &mut Self) {
        state.entries.retain(|key, _| !key.is_search() && !key.is_folder_list());
        state.bump_scope(&CacheScope::Search);
        state.bump_scope(&CacheScope::Folder);
    }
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
    #[cfg(test)]
    pub(crate) fn lookup(&self, key: &CacheKey, generation: u64, fact: &ValidationFact) -> bool {
        let mut state = self.inner.lock();
        Self::lookup_locked(&mut state, key, generation, fact)
    }

    /// Whether `key` is approved and still matches `fact` at `generation`,
    /// only while its scope is not in flight and its invalidation epoch still
    /// equals `scope_epoch`; checked under one lock without mutating the
    /// cache.
    pub(crate) fn lookup_in_scope(
        &self,
        key: &CacheKey,
        generation: u64,
        fact: &ValidationFact,
        scope_epoch: u64,
    ) -> bool {
        let mut state = self.inner.lock();
        let scope = key.scope();
        if state.scope_in_flight(&scope) || state.scope_epoch(&scope) != scope_epoch {
            return false;
        }
        Self::lookup_locked(&mut state, key, generation, fact)
    }

    fn lookup_locked(
        state: &mut CacheState,
        key: &CacheKey,
        generation: u64,
        fact: &ValidationFact,
    ) -> bool {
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

    /// The current invalidation epoch of `scope`, for a prepared call to
    /// compare against the epoch it captured at prepare entry.
    pub(crate) fn scope_epoch(&self, scope: &CacheScope) -> u64 {
        self.inner.lock().scope_epoch(scope)
    }

    /// The current invalidation epoch of the scope shared by `keys`, or
    /// `None` when `keys` is empty.
    pub(crate) fn scope_epoch_for(&self, keys: &[CacheKey]) -> Option<u64> {
        let first = keys.first()?;
        Some(self.inner.lock().scope_epoch(&first.scope()))
    }

    /// Whether every key validates against `fact` at `generation` while the
    /// shared scope's invalidation epoch still equals `scope_epoch`, read
    /// under one lock without mutating the cache.
    pub(crate) fn contains_all(
        &self,
        keys: &[CacheKey],
        fact: &ValidationFact,
        generation: u64,
        scope_epoch: u64,
    ) -> bool {
        let state = self.inner.lock();
        keys.iter().all(|key| {
            let scope = key.scope();
            !state.scope_in_flight(&scope)
                && state.scope_epoch(&scope) == scope_epoch
                && state
                    .entries
                    .get(key)
                    .is_some_and(|entry| entry.generation == generation && &entry.fact == fact)
        })
    }

    /// Whether every key validates against `fact` at `generation` while the
    /// shared scope's invalidation epoch still equals `scope_epoch`, checked
    /// in one lock; a mismatch sends the key through `lookup_locked`, which
    /// drops stale entries in its scope as `lookup` does.
    pub(crate) fn all_valid_in_scope(
        &self,
        keys: &[CacheKey],
        fact: &ValidationFact,
        generation: u64,
        scope_epoch: u64,
    ) -> bool {
        let mut state = self.inner.lock();
        let Some(first) = keys.first() else { return true };
        let first_scope = first.scope();
        if state.scope_in_flight(&first_scope) || state.scope_epoch(&first_scope) != scope_epoch {
            return false;
        }
        keys.iter().all(|key| Self::lookup_locked(&mut state, key, generation, fact))
    }

    /// Record an approval with the generation it was validated under, the
    /// seat epoch, the store-wide clear epoch and the scope epoch, all
    /// captured when the call prepared. The insert lands only when none has
    /// moved since, checked under the cache's one lock; a clear or a write
    /// that landed while the call ran makes this a no-op.
    pub(crate) fn remember_for_seat(
        &self,
        key: CacheKey,
        fact: ValidationFact,
        generation: u64,
        seat_epoch: u64,
        clear_epoch: u64,
        scope_epoch: u64,
    ) {
        let mut state = self.inner.lock();
        let scope = key.scope();
        let current_epoch = state.seat_epochs.get(key.seat()).copied().unwrap_or(0);
        if current_epoch == seat_epoch
            && state.clear_epoch == clear_epoch
            && state.scope_epoch(&scope) == scope_epoch
            && !state.scope_in_flight(&scope)
        {
            state.entries.insert(key, Entry { fact, generation });
        }
    }

    #[cfg(test)]
    pub(crate) fn remember(&self, key: CacheKey, fact: ValidationFact, generation: u64) {
        let (seat_epoch, clear_epoch, scope_epoch) = {
            let state = self.inner.lock();
            (
                state.seat_epochs.get(key.seat()).copied().unwrap_or(0),
                state.clear_epoch,
                state.scope_epoch(&key.scope()),
            )
        };
        self.remember_for_seat(key, fact, generation, seat_epoch, clear_epoch, scope_epoch);
    }

    /// Insert an approval as the current state stands, under the cache's one
    /// lock: a test seed with no torn epoch snapshot.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn remember_now(&self, key: CacheKey, fact: ValidationFact, generation: u64) {
        let mut state = self.inner.lock();
        state.entries.insert(key, Entry { fact, generation });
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

    /// Mark an item write in flight and clear its scope, so reads prepared
    /// during the request cannot seed or validate.
    pub(crate) fn begin_item_write(&self, item_id: &str) {
        let mut state = self.inner.lock();
        let count = state.in_flight_items.entry(item_id.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
        CacheState::clear_item_and_searches_locked(&mut state, item_id);
    }

    /// The item write settled: drop the in-flight marker and clear the scope
    /// again, advancing both epochs past anything a read captured in flight.
    pub(crate) fn end_item_write(&self, item_id: &str) {
        let mut state = self.inner.lock();
        let zero = match state.in_flight_items.get_mut(item_id) {
            Some(count) => {
                *count = count.saturating_sub(1);
                *count == 0
            }
            None => false,
        };
        if zero {
            state.in_flight_items.remove(item_id);
        }
        CacheState::clear_item_and_searches_locked(&mut state, item_id);
    }

    /// Mark a create write in flight and clear every search.
    pub(crate) fn begin_create_write(&self) {
        let mut state = self.inner.lock();
        state.in_flight_search = state.in_flight_search.saturating_add(1);
        CacheState::clear_searches_locked(&mut state);
    }

    /// The create write settled: drop the in-flight marker and clear every
    /// search again.
    pub(crate) fn end_create_write(&self) {
        let mut state = self.inner.lock();
        state.in_flight_search = state.in_flight_search.saturating_sub(1);
        CacheState::clear_searches_locked(&mut state);
    }

    /// Mark a folder write in flight and clear searches and folder lists.
    pub(crate) fn begin_folder_write(&self) {
        let mut state = self.inner.lock();
        state.in_flight_folder = state.in_flight_folder.saturating_add(1);
        CacheState::clear_folders_locked(&mut state);
    }

    /// The folder write settled: drop the in-flight marker and clear searches
    /// and folder lists again.
    pub(crate) fn end_folder_write(&self) {
        let mut state = self.inner.lock();
        state.in_flight_folder = state.in_flight_folder.saturating_sub(1);
        CacheState::clear_folders_locked(&mut state);
    }

    /// Clearing for an item write: that item's entries across every seat and
    /// every search, under one lock; the item's and the search scope's
    /// invalidation epochs advance.
    #[cfg(test)]
    pub(crate) fn clear_item_and_searches(&self, item_id: &str) {
        let mut state = self.inner.lock();
        CacheState::clear_item_and_searches_locked(&mut state, item_id);
    }

    #[cfg(test)]
    pub(crate) fn clear_searches(&self) {
        let mut state = self.inner.lock();
        CacheState::clear_searches_locked(&mut state);
    }

    /// Clearing for a folder write: searches and folder lists, under one
    /// lock; the search and folder scope invalidation epochs advance.
    #[cfg(test)]
    pub(crate) fn clear_folders(&self) {
        let mut state = self.inner.lock();
        CacheState::clear_folders_locked(&mut state);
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

    fn search_key(seat: &SessionSlot, query: &str) -> CacheKey {
        CacheKey::Search { seat: seat.clone(), query: query.to_owned(), limit: 20, detail: false }
    }

    fn folder_key(seat: &SessionSlot) -> CacheKey {
        CacheKey::FolderList { seat: seat.clone() }
    }

    fn metadata_key(seat: &SessionSlot, item_id: &str) -> CacheKey {
        CacheKey::Metadata { seat: seat.clone(), item_id: item_id.to_owned() }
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
        let scope_epoch = cache.scope_epoch(&CacheScope::Item("item-1".to_owned()));
        cache.remember_for_seat(
            key.clone(),
            fact.clone(),
            generation,
            old_epoch,
            clear_epoch,
            scope_epoch,
        );
        assert!(cache.contains_key_for_test(&key));

        cache.clear_seat(&first);
        let new_epoch = cache.seat_epoch(&first);
        assert_eq!(new_epoch, old_epoch + 1, "clearing a seat advances its epoch");
        assert_eq!(cache.clear_epoch(), clear_epoch, "clearing one seat leaves the clear epoch");
        assert!(!cache.contains_key_for_test(&key), "the cleared seat loses its entries");
        assert_eq!(cache.seat_epoch(&second), 0, "another seat's epoch does not move");

        cache.remember_for_seat(
            key.clone(),
            fact.clone(),
            generation,
            old_epoch,
            clear_epoch,
            scope_epoch,
        );
        assert!(
            !cache.contains_key_for_test(&key),
            "a seed carrying the pre-clear epoch is rejected",
        );
        cache.remember_for_seat(
            key.clone(),
            fact.clone(),
            generation,
            new_epoch,
            clear_epoch,
            scope_epoch,
        );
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
        cache.remember_for_seat(
            key.clone(),
            fact.clone(),
            generation,
            new_epoch,
            clear_epoch,
            scope_epoch,
        );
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
            scope_epoch,
        );
        assert!(
            cache.contains_key_for_test(&key),
            "a recorded seat's seed at the post-clear epochs lands",
        );
        let second_key = CacheKey::Metadata { seat: second.clone(), item_id: "item-2".to_owned() };
        let second_scope_epoch = cache.scope_epoch(&CacheScope::Item("item-2".to_owned()));
        cache.remember_for_seat(
            second_key.clone(),
            fact.clone(),
            generation,
            0,
            clear_epoch,
            second_scope_epoch,
        );
        assert!(
            !cache.contains_key_for_test(&second_key),
            "a seat never cleared is still fenced by the bumped clear epoch",
        );
        cache.remember_for_seat(
            second_key.clone(),
            fact.clone(),
            generation,
            0,
            new_clear,
            second_scope_epoch,
        );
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
        let scope_epoch = cache.scope_epoch(&CacheScope::Item("item-1".to_owned()));
        cache.remember_for_seat(key.clone(), fact.clone(), generation, 0, clear_epoch, scope_epoch);
        assert!(cache.contains_key_for_test(&key));

        cache.clear_all();
        let new_clear = cache.clear_epoch();
        assert_eq!(cache.seat_epoch(&unrecorded), 0, "the seat's own epoch is still 0");
        cache.remember_for_seat(key.clone(), fact.clone(), generation, 0, clear_epoch, scope_epoch);
        assert!(
            !cache.contains_key_for_test(&key),
            "a pre-clear seed is rejected for an unrecorded seat",
        );
        cache.remember_for_seat(key.clone(), fact.clone(), generation, 0, new_clear, scope_epoch);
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

    #[test]
    fn clear_searches_bumps_only_the_search_epoch() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let fact = item_fact("rev-1");
        let item = metadata_key(&first, "item-1");
        let folder = folder_key(&first);
        let search = search_key(&first, "bank");
        let item_scope = CacheScope::Item("item-1".to_owned());
        let item_epoch = cache.scope_epoch(&item_scope);
        let search_epoch = cache.scope_epoch(&CacheScope::Search);
        let folder_epoch = cache.scope_epoch(&CacheScope::Folder);

        cache.clear_searches();

        assert_eq!(cache.scope_epoch(&CacheScope::Search), search_epoch + 1);
        assert_eq!(cache.scope_epoch(&item_scope), item_epoch, "an item epoch does not move");
        assert_eq!(
            cache.scope_epoch(&CacheScope::Folder),
            folder_epoch,
            "a folder epoch does not move"
        );
        let (seat_epoch, clear_epoch) = (cache.seat_epoch(&first), cache.clear_epoch());
        cache.remember_for_seat(item.clone(), fact, 1, seat_epoch, clear_epoch, item_epoch);
        assert!(cache.contains_key_for_test(&item), "an item seed at its unchanged epoch lands");
        cache.remember_for_seat(
            folder.clone(),
            ValidationFact::FolderFingerprint(2),
            1,
            seat_epoch,
            clear_epoch,
            folder_epoch,
        );
        assert!(cache.contains_key_for_test(&folder), "a folder seed at its unchanged epoch lands");
        cache.remember_for_seat(
            search.clone(),
            ValidationFact::SyncFingerprint(3),
            1,
            seat_epoch,
            clear_epoch,
            search_epoch,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "a search seed carrying the pre-clear search epoch is rejected",
        );
        cache.remember_for_seat(
            search.clone(),
            ValidationFact::SyncFingerprint(3),
            1,
            seat_epoch,
            clear_epoch,
            cache.scope_epoch(&CacheScope::Search),
        );
        assert!(cache.contains_key_for_test(&search), "a search seed at the new epoch lands");
    }

    #[test]
    fn clear_folders_bumps_search_and_folder_epochs() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let item = metadata_key(&first, "item-1");
        let search = search_key(&first, "bank");
        let folder = folder_key(&first);
        let item_scope = CacheScope::Item("item-1".to_owned());
        let item_epoch = cache.scope_epoch(&item_scope);
        let search_epoch = cache.scope_epoch(&CacheScope::Search);
        let folder_epoch = cache.scope_epoch(&CacheScope::Folder);

        cache.clear_folders();

        assert_eq!(cache.scope_epoch(&CacheScope::Search), search_epoch + 1);
        assert_eq!(cache.scope_epoch(&CacheScope::Folder), folder_epoch + 1);
        assert_eq!(cache.scope_epoch(&item_scope), item_epoch, "an item epoch does not move");
        let (seat_epoch, clear_epoch) = (cache.seat_epoch(&first), cache.clear_epoch());
        cache.remember_for_seat(
            item.clone(),
            item_fact("rev-1"),
            1,
            seat_epoch,
            clear_epoch,
            item_epoch,
        );
        assert!(cache.contains_key_for_test(&item), "an item seed at its unchanged epoch lands");
        cache.remember_for_seat(
            search.clone(),
            ValidationFact::SyncFingerprint(3),
            1,
            seat_epoch,
            clear_epoch,
            search_epoch,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "a search seed carrying the pre-clear search epoch is rejected",
        );
        cache.remember_for_seat(
            folder.clone(),
            ValidationFact::FolderFingerprint(4),
            1,
            seat_epoch,
            clear_epoch,
            folder_epoch,
        );
        assert!(
            !cache.contains_key_for_test(&folder),
            "a folder seed carrying the pre-clear folder epoch is rejected",
        );
    }

    #[test]
    fn scope_epochs_are_isolated_per_scope() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let (seat_epoch, clear_epoch) = (cache.seat_epoch(&first), cache.clear_epoch());
        let item_one_scope = CacheScope::Item("item-1".to_owned());
        let item_two_scope = CacheScope::Item("item-2".to_owned());
        let item_one_epoch = cache.scope_epoch(&item_one_scope);
        let item_two_epoch = cache.scope_epoch(&item_two_scope);
        let search_epoch = cache.scope_epoch(&CacheScope::Search);
        let folder_epoch = cache.scope_epoch(&CacheScope::Folder);

        cache.clear_item_and_searches("item-1");

        assert_eq!(cache.scope_epoch(&item_one_scope), item_one_epoch + 1);
        assert_eq!(cache.scope_epoch(&CacheScope::Search), search_epoch + 1);
        assert_eq!(
            cache.scope_epoch(&item_two_scope),
            item_two_epoch,
            "another item's epoch does not move",
        );
        assert_eq!(cache.scope_epoch(&CacheScope::Folder), folder_epoch);
        let item_two = metadata_key(&first, "item-2");
        cache.remember_for_seat(
            item_two.clone(),
            item_fact("rev-1"),
            1,
            seat_epoch,
            clear_epoch,
            item_two_epoch,
        );
        assert!(
            cache.contains_key_for_test(&item_two),
            "an unrelated item's seed still lands at its captured epoch",
        );
        let item_one = metadata_key(&first, "item-1");
        cache.remember_for_seat(
            item_one.clone(),
            item_fact("rev-1"),
            1,
            seat_epoch,
            clear_epoch,
            item_one_epoch,
        );
        assert!(
            !cache.contains_key_for_test(&item_one),
            "the invalidated item's stale seed is rejected",
        );
    }

    #[test]
    fn remember_for_seat_rejects_a_moved_scope_epoch_for_each_scope() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let generation = 3;
        let (seat_epoch, clear_epoch) = (cache.seat_epoch(&first), cache.clear_epoch());
        let item_scope = CacheScope::Item("item-1".to_owned());

        let item = metadata_key(&first, "item-1");
        let item_epoch = cache.scope_epoch(&item_scope);
        cache.clear_item_and_searches("item-1");
        cache.remember_for_seat(
            item.clone(),
            item_fact("rev-1"),
            generation,
            seat_epoch,
            clear_epoch,
            item_epoch,
        );
        assert!(!cache.contains_key_for_test(&item), "a stale item-scope seed is rejected");
        let current_item = cache.scope_epoch(&item_scope);
        cache.remember_for_seat(
            item.clone(),
            item_fact("rev-1"),
            generation,
            seat_epoch,
            clear_epoch,
            current_item,
        );
        assert!(
            cache.contains_key_for_test(&item),
            "an item-scope seed at the current epoch lands"
        );

        let search = search_key(&first, "bank");
        let search_epoch = cache.scope_epoch(&CacheScope::Search);
        cache.clear_searches();
        cache.remember_for_seat(
            search.clone(),
            ValidationFact::SyncFingerprint(1),
            generation,
            seat_epoch,
            clear_epoch,
            search_epoch,
        );
        assert!(!cache.contains_key_for_test(&search), "a stale search-scope seed is rejected");
        let current_search = cache.scope_epoch(&CacheScope::Search);
        cache.remember_for_seat(
            search.clone(),
            ValidationFact::SyncFingerprint(1),
            generation,
            seat_epoch,
            clear_epoch,
            current_search,
        );
        assert!(
            cache.contains_key_for_test(&search),
            "a search-scope seed at the current epoch lands"
        );

        let folder = folder_key(&first);
        let folder_epoch = cache.scope_epoch(&CacheScope::Folder);
        cache.clear_folders();
        cache.remember_for_seat(
            folder.clone(),
            ValidationFact::FolderFingerprint(2),
            generation,
            seat_epoch,
            clear_epoch,
            folder_epoch,
        );
        assert!(!cache.contains_key_for_test(&folder), "a stale folder-scope seed is rejected");
        let current_folder = cache.scope_epoch(&CacheScope::Folder);
        cache.remember_for_seat(
            folder.clone(),
            ValidationFact::FolderFingerprint(2),
            generation,
            seat_epoch,
            clear_epoch,
            current_folder,
        );
        assert!(
            cache.contains_key_for_test(&folder),
            "a folder-scope seed at the current epoch lands"
        );
        assert_eq!(cache.seat_epoch(&first), seat_epoch, "scope clears leave the seat epoch");
        assert_eq!(cache.clear_epoch(), clear_epoch, "scope clears leave the clear epoch");
    }

    #[test]
    fn clear_all_clear_seat_and_lookup_mismatch_leave_scope_epochs_unchanged() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let generation = 4;
        let item_key = metadata_key(&first, "item-1");
        let search = search_key(&first, "bank");
        let folder = folder_key(&first);
        let item_scope = CacheScope::Item("item-1".to_owned());
        cache.clear_item_and_searches("item-1");
        cache.clear_folders();
        let item_epoch = cache.scope_epoch(&item_scope);
        let search_epoch = cache.scope_epoch(&CacheScope::Search);
        let folder_epoch = cache.scope_epoch(&CacheScope::Folder);
        assert_eq!(item_epoch, 1, "the item scope starts non-zero");
        assert_eq!(search_epoch, 2, "the search scope starts non-zero");
        assert_eq!(folder_epoch, 1, "the folder scope starts non-zero");

        cache.remember(item_key.clone(), item_fact("rev-1"), generation);
        cache.remember(search.clone(), ValidationFact::SyncFingerprint(1), generation);
        cache.remember(folder.clone(), ValidationFact::FolderFingerprint(2), generation);

        assert!(
            !cache.lookup(&item_key, generation, &item_fact("rev-2")),
            "a fact mismatch misses"
        );
        assert!(!cache.lookup(&search, generation, &ValidationFact::SyncFingerprint(2)));
        assert!(!cache.lookup(&folder, generation, &ValidationFact::FolderFingerprint(3)));
        assert_eq!(
            cache.scope_epoch(&item_scope),
            item_epoch,
            "a mismatch drop does not bump the item epoch",
        );
        assert_eq!(cache.scope_epoch(&CacheScope::Search), search_epoch);
        assert_eq!(cache.scope_epoch(&CacheScope::Folder), folder_epoch);

        cache.clear_seat(&first);
        assert_eq!(cache.scope_epoch(&item_scope), item_epoch, "clear_seat leaves scope epochs");
        assert_eq!(cache.scope_epoch(&CacheScope::Search), search_epoch);
        assert_eq!(cache.scope_epoch(&CacheScope::Folder), folder_epoch);

        let pre_clear = cache.clear_epoch();
        cache.clear_all();
        assert_eq!(cache.scope_epoch(&item_scope), item_epoch, "clear_all leaves scope epochs");
        assert_eq!(cache.scope_epoch(&CacheScope::Search), search_epoch);
        assert_eq!(cache.scope_epoch(&CacheScope::Folder), folder_epoch);
        let seat_epoch = cache.seat_epoch(&first);
        let clear_epoch = cache.clear_epoch();
        cache.remember_for_seat(
            item_key.clone(),
            item_fact("rev-1"),
            generation,
            seat_epoch,
            clear_epoch,
            item_epoch,
        );
        assert!(
            cache.contains_key_for_test(&item_key),
            "a post-lock seed at the unchanged scope epochs lands",
        );
        // A distinct key in the same item scope: its non-zero scope epoch
        // matches, so the pre-clear clear epoch alone rejects the seed.
        let other = CacheKey::Field {
            seat: first.clone(),
            item_id: "item-1".to_owned(),
            field: "password".to_owned(),
        };
        cache.remember_for_seat(
            other.clone(),
            item_fact("rev-1"),
            generation,
            seat_epoch,
            pre_clear,
            item_epoch,
        );
        assert!(
            !cache.contains_key_for_test(&other),
            "a pre-clear seed is still rejected by the clear epoch",
        );
    }

    #[test]
    fn validation_checks_fence_the_scope_epoch_under_one_lock() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let generation = 2;
        let key = metadata_key(&first, "item-1");
        let fact = item_fact("rev-1");
        let item_scope = CacheScope::Item("item-1".to_owned());
        cache.remember(key.clone(), fact.clone(), generation);
        let epoch = cache.scope_epoch(&item_scope);
        let keys = std::slice::from_ref(&key);
        assert!(cache.contains_all(keys, &fact, generation, epoch));
        assert!(cache.all_valid_in_scope(keys, &fact, generation, epoch));
        assert!(cache.lookup_in_scope(&key, generation, &fact, epoch));

        cache.clear_item_and_searches("item-1");
        // A same-fact entry re-seeded at the new epoch passes the fact and
        // generation comparison; the validators still refuse the stale epoch.
        cache.remember(key.clone(), fact.clone(), generation);
        assert!(
            !cache.contains_all(keys, &fact, generation, epoch),
            "contains_all refuses a moved scope epoch even with a matching entry",
        );
        assert!(
            !cache.all_valid_in_scope(keys, &fact, generation, epoch),
            "all_valid_in_scope refuses a moved scope epoch even with a matching entry",
        );
        assert!(
            !cache.lookup_in_scope(&key, generation, &fact, epoch),
            "lookup_in_scope refuses a moved scope epoch even with a matching entry",
        );
        let current = cache.scope_epoch(&item_scope);
        assert!(cache.contains_all(keys, &fact, generation, current));
        assert!(cache.all_valid_in_scope(keys, &fact, generation, current));
        assert!(cache.lookup_in_scope(&key, generation, &fact, current));
    }

    #[test]
    fn an_in_flight_item_write_fences_seeds_and_validations_until_it_settles() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let generation = 6;
        let seat_epoch = cache.seat_epoch(&first);
        let clear_epoch = cache.clear_epoch();

        // An item write fences its item until the flight settles.
        let item_scope = CacheScope::Item("item-1".to_owned());
        let item = metadata_key(&first, "item-1");
        let item_fact_value = item_fact("rev-1");
        let search = search_key(&first, "bank");
        let search_fact = ValidationFact::SyncFingerprint(11);
        let pre_write_epoch = cache.scope_epoch(&item_scope);
        cache.remember(item.clone(), item_fact_value.clone(), generation);
        assert!(cache.contains_key_for_test(&item), "the pre-write seed lands");

        cache.begin_item_write("item-1");
        let in_flight_epoch = cache.scope_epoch(&item_scope);
        assert_eq!(in_flight_epoch, pre_write_epoch + 1, "begin advances the item scope");
        assert!(!cache.contains_key_for_test(&item), "begin clears the item's entries");
        cache.remember_for_seat(
            item.clone(),
            item_fact_value.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_epoch,
        );
        assert!(!cache.contains_key_for_test(&item), "a seed at the in-flight epoch is rejected");
        // Even with a matching entry present, the read validators refuse while
        // the write is in flight; plain lookup is not the fence.
        cache
            .inner
            .lock()
            .entries
            .insert(item.clone(), Entry { fact: item_fact_value.clone(), generation });
        assert!(
            cache.lookup(&item, generation, &item_fact_value),
            "lookup itself still sees the entry",
        );
        assert!(
            !cache.lookup_in_scope(&item, generation, &item_fact_value, in_flight_epoch),
            "lookup_in_scope refuses while the item write is in flight",
        );
        let keys = std::slice::from_ref(&item);
        assert!(
            !cache.contains_all(keys, &item_fact_value, generation, in_flight_epoch),
            "contains_all refuses while the item write is in flight",
        );
        assert!(
            !cache.all_valid_in_scope(keys, &item_fact_value, generation, in_flight_epoch),
            "all_valid_in_scope refuses while the item write is in flight",
        );
        // An item write also fences every search scope: a matching search
        // entry is refused by every validator while the item write is in
        // flight.
        let in_flight_search = cache.scope_epoch(&CacheScope::Search);
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_search,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "remember_for_seat refuses a search while an item write is in flight",
        );
        cache
            .inner
            .lock()
            .entries
            .insert(search.clone(), Entry { fact: search_fact.clone(), generation });
        let search_keys = std::slice::from_ref(&search);
        assert!(
            !cache.contains_all(search_keys, &search_fact, generation, in_flight_search),
            "contains_all refuses a search while an item write is in flight",
        );
        assert!(
            !cache.all_valid_in_scope(search_keys, &search_fact, generation, in_flight_search),
            "all_valid_in_scope refuses a search while an item write is in flight",
        );
        assert!(
            !cache.lookup_in_scope(&search, generation, &search_fact, in_flight_search),
            "lookup_in_scope refuses a search while an item write is in flight",
        );

        cache.end_item_write("item-1");
        let settled_epoch = cache.scope_epoch(&item_scope);
        assert_eq!(
            settled_epoch,
            in_flight_epoch + 1,
            "settling advances the item scope once more"
        );
        assert!(!cache.contains_key_for_test(&item), "settling clears the scope again");
        cache.remember_for_seat(
            item.clone(),
            item_fact_value.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_epoch,
        );
        assert!(
            !cache.contains_key_for_test(&item),
            "a seed captured at the in-flight epoch is rejected after the write settles",
        );
        cache.remember_for_seat(
            item.clone(),
            item_fact_value.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            settled_epoch,
        );
        assert!(cache.contains_key_for_test(&item), "a seed at the settled epoch lands");
        assert!(cache.contains_all(keys, &item_fact_value, generation, settled_epoch));
        assert!(cache.all_valid_in_scope(keys, &item_fact_value, generation, settled_epoch));
        assert!(cache.lookup_in_scope(&item, generation, &item_fact_value, settled_epoch));
        let settled_search = cache.scope_epoch(&CacheScope::Search);
        assert_eq!(
            settled_search,
            in_flight_search + 1,
            "settling advances the search scope once more",
        );
        assert!(!cache.contains_key_for_test(&search), "settling clears searches again");
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            settled_search,
        );
        assert!(
            cache.contains_key_for_test(&search),
            "a search seed at the settled search epoch lands",
        );
        assert!(cache.contains_all(search_keys, &search_fact, generation, settled_search));
        assert!(cache.all_valid_in_scope(search_keys, &search_fact, generation, settled_search));
        assert!(cache.lookup_in_scope(&search, generation, &search_fact, settled_search));
    }

    #[test]
    fn an_in_flight_create_write_fences_seeds_and_validations_until_it_settles() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let generation = 6;
        let seat_epoch = cache.seat_epoch(&first);
        let clear_epoch = cache.clear_epoch();

        // A create write fences every search scope.
        let search = search_key(&first, "bank");
        let search_fact = ValidationFact::SyncFingerprint(11);
        let pre_create_epoch = cache.scope_epoch(&CacheScope::Search);
        cache.remember(search.clone(), search_fact.clone(), generation);
        cache.begin_create_write();
        let in_flight_search = cache.scope_epoch(&CacheScope::Search);
        assert_eq!(in_flight_search, pre_create_epoch + 1, "begin advances the search scope");
        assert!(!cache.contains_key_for_test(&search), "begin clears searches");
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_search,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "a search seed at the in-flight epoch is rejected",
        );
        cache
            .inner
            .lock()
            .entries
            .insert(search.clone(), Entry { fact: search_fact.clone(), generation });
        let search_keys = std::slice::from_ref(&search);
        assert!(
            !cache.contains_all(search_keys, &search_fact, generation, in_flight_search),
            "contains_all refuses a search while a create is in flight",
        );
        assert!(
            !cache.all_valid_in_scope(search_keys, &search_fact, generation, in_flight_search),
            "all_valid_in_scope refuses a search while a create is in flight",
        );
        assert!(
            !cache.lookup_in_scope(&search, generation, &search_fact, in_flight_search),
            "lookup_in_scope refuses a search while a create is in flight",
        );
        cache.end_create_write();
        let settled_search = cache.scope_epoch(&CacheScope::Search);
        assert_eq!(
            settled_search,
            in_flight_search + 1,
            "settling advances the search scope once more",
        );
        assert!(!cache.contains_key_for_test(&search), "settling clears searches again");
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_search,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "a search seed captured at the in-flight epoch is rejected after settle",
        );
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            settled_search,
        );
        assert!(cache.contains_key_for_test(&search), "a search seed at the settled epoch lands");
        assert!(cache.contains_all(search_keys, &search_fact, generation, settled_search));
        assert!(cache.all_valid_in_scope(search_keys, &search_fact, generation, settled_search));
        assert!(cache.lookup_in_scope(&search, generation, &search_fact, settled_search));
    }

    #[test]
    fn an_in_flight_folder_write_fences_seeds_and_validations_until_it_settles() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let generation = 6;
        let seat_epoch = cache.seat_epoch(&first);
        let clear_epoch = cache.clear_epoch();

        // A folder write fences folder lists and advances both the search and
        // folder scopes.
        let search = search_key(&first, "bank");
        let search_fact = ValidationFact::SyncFingerprint(11);
        let folder = folder_key(&first);
        let folder_fact = ValidationFact::FolderFingerprint(7);
        let pre_folder_epoch = cache.scope_epoch(&CacheScope::Folder);
        let pre_folder_search_epoch = cache.scope_epoch(&CacheScope::Search);
        cache.remember(folder.clone(), folder_fact.clone(), generation);
        cache.remember(search.clone(), search_fact.clone(), generation);
        cache.begin_folder_write();
        let in_flight_folder = cache.scope_epoch(&CacheScope::Folder);
        let in_flight_folder_search = cache.scope_epoch(&CacheScope::Search);
        assert_eq!(in_flight_folder, pre_folder_epoch + 1, "begin advances the folder scope");
        assert_eq!(
            in_flight_folder_search,
            pre_folder_search_epoch + 1,
            "begin advances the search scope",
        );
        assert!(!cache.contains_key_for_test(&folder), "begin clears folder lists");
        assert!(!cache.contains_key_for_test(&search), "begin clears searches");
        cache.remember_for_seat(
            folder.clone(),
            folder_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_folder,
        );
        assert!(
            !cache.contains_key_for_test(&folder),
            "a folder seed at the in-flight epoch is rejected",
        );
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_folder_search,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "a search seed at the folder-write in-flight epoch is rejected",
        );
        cache
            .inner
            .lock()
            .entries
            .insert(folder.clone(), Entry { fact: folder_fact.clone(), generation });
        cache
            .inner
            .lock()
            .entries
            .insert(search.clone(), Entry { fact: search_fact.clone(), generation });
        let folder_keys = std::slice::from_ref(&folder);
        let search_keys = std::slice::from_ref(&search);
        assert!(
            !cache.contains_all(folder_keys, &folder_fact, generation, in_flight_folder),
            "contains_all refuses a folder list while a folder write is in flight",
        );
        assert!(
            !cache.all_valid_in_scope(folder_keys, &folder_fact, generation, in_flight_folder),
            "all_valid_in_scope refuses a folder list while a folder write is in flight",
        );
        assert!(
            !cache.contains_all(search_keys, &search_fact, generation, in_flight_folder_search),
            "contains_all refuses a search while a folder write is in flight",
        );
        assert!(
            !cache.all_valid_in_scope(
                search_keys,
                &search_fact,
                generation,
                in_flight_folder_search
            ),
            "all_valid_in_scope refuses a search while a folder write is in flight",
        );
        assert!(
            !cache.lookup_in_scope(&folder, generation, &folder_fact, in_flight_folder),
            "lookup_in_scope refuses a folder list while a folder write is in flight",
        );
        assert!(
            !cache.lookup_in_scope(&search, generation, &search_fact, in_flight_folder_search),
            "lookup_in_scope refuses a search while a folder write is in flight",
        );
        cache.end_folder_write();
        let settled_folder = cache.scope_epoch(&CacheScope::Folder);
        let settled_folder_search = cache.scope_epoch(&CacheScope::Search);
        assert_eq!(
            settled_folder,
            in_flight_folder + 1,
            "settling advances the folder scope once more",
        );
        assert_eq!(
            settled_folder_search,
            in_flight_folder_search + 1,
            "settling advances the search scope once more",
        );
        assert!(!cache.contains_key_for_test(&folder), "settling clears folder lists again");
        assert!(!cache.contains_key_for_test(&search), "settling clears searches again");
        cache.remember_for_seat(
            folder.clone(),
            folder_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_folder,
        );
        assert!(
            !cache.contains_key_for_test(&folder),
            "a folder seed captured at the in-flight epoch is rejected after settle",
        );
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            in_flight_folder_search,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "a search seed captured at the folder-write in-flight epoch is rejected after settle",
        );
        cache.remember_for_seat(
            folder.clone(),
            folder_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            settled_folder,
        );
        assert!(cache.contains_key_for_test(&folder), "a folder seed at the settled epoch lands");
        assert!(cache.contains_all(folder_keys, &folder_fact, generation, settled_folder));
        assert!(cache.all_valid_in_scope(folder_keys, &folder_fact, generation, settled_folder));
        assert!(cache.lookup_in_scope(&folder, generation, &folder_fact, settled_folder));
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            settled_folder_search,
        );
        assert!(cache.contains_key_for_test(&search), "a search seed at the settled epoch lands");
        assert!(cache.contains_all(search_keys, &search_fact, generation, settled_folder_search));
        assert!(cache.all_valid_in_scope(
            search_keys,
            &search_fact,
            generation,
            settled_folder_search,
        ));
        assert!(cache.lookup_in_scope(&search, generation, &search_fact, settled_folder_search,));
    }

    #[test]
    fn overlapping_in_flight_writes_keep_the_scope_fenced_until_the_last_settles() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let generation = 6;
        let seat_epoch = cache.seat_epoch(&first);
        let clear_epoch = cache.clear_epoch();

        // Two overlapping item writes: the first settle leaves the item
        // scope fenced until the second write settles.
        let item_scope = CacheScope::Item("item-1".to_owned());
        let item = metadata_key(&first, "item-1");
        let item_fact_value = item_fact("rev-1");
        cache.begin_item_write("item-1");
        cache.begin_item_write("item-1");
        cache.end_item_write("item-1");
        let first_settle = cache.scope_epoch(&item_scope);
        cache.remember_for_seat(
            item.clone(),
            item_fact_value.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            first_settle,
        );
        assert!(
            !cache.contains_key_for_test(&item),
            "a seed at the first settle epoch is refused while the second write is in flight",
        );
        cache
            .inner
            .lock()
            .entries
            .insert(item.clone(), Entry { fact: item_fact_value.clone(), generation });
        let keys = std::slice::from_ref(&item);
        assert!(
            !cache.contains_all(keys, &item_fact_value, generation, first_settle),
            "contains_all refuses while an overlapping item write remains in flight",
        );
        assert!(
            !cache.all_valid_in_scope(keys, &item_fact_value, generation, first_settle),
            "all_valid_in_scope refuses while an overlapping item write remains in flight",
        );
        assert!(
            !cache.lookup_in_scope(&item, generation, &item_fact_value, first_settle),
            "lookup_in_scope refuses while an overlapping item write remains in flight",
        );
        cache.end_item_write("item-1");
        let final_settle = cache.scope_epoch(&item_scope);
        assert_eq!(
            final_settle,
            first_settle + 1,
            "the last settle advances the item scope once more",
        );
        assert!(!cache.contains_key_for_test(&item), "the last settle clears the scope again");
        cache.remember_for_seat(
            item.clone(),
            item_fact_value.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            first_settle,
        );
        assert!(
            !cache.contains_key_for_test(&item),
            "a seed captured at the first settle epoch is rejected after the last write settles",
        );
        cache.remember_for_seat(
            item.clone(),
            item_fact_value.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            final_settle,
        );
        assert!(cache.contains_key_for_test(&item), "a seed at the final settled epoch lands");
        assert!(cache.contains_all(keys, &item_fact_value, generation, final_settle));
        assert!(cache.all_valid_in_scope(keys, &item_fact_value, generation, final_settle));
        assert!(cache.lookup_in_scope(&item, generation, &item_fact_value, final_settle));

        // Two overlapping create writes: one settle leaves searches fenced.
        let search = search_key(&first, "bank");
        let search_fact = ValidationFact::SyncFingerprint(11);
        cache.begin_create_write();
        cache.begin_create_write();
        cache.end_create_write();
        let first_search_settle = cache.scope_epoch(&CacheScope::Search);
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            first_search_settle,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "a search seed is refused while an overlapping create write remains in flight",
        );
        cache.end_create_write();
        let final_search_settle = cache.scope_epoch(&CacheScope::Search);
        assert_eq!(
            final_search_settle,
            first_search_settle + 1,
            "the last create settle advances the search scope once more",
        );
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            first_search_settle,
        );
        assert!(
            !cache.contains_key_for_test(&search),
            "a search seed captured at the first create settle epoch is rejected after the last \
             settles",
        );
        cache.remember_for_seat(
            search.clone(),
            search_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            final_search_settle,
        );
        assert!(
            cache.contains_key_for_test(&search),
            "a search seed at the final settled epoch lands",
        );

        // Two overlapping folder writes: one settle leaves folder lists
        // fenced.
        let folder = folder_key(&first);
        let folder_fact = ValidationFact::FolderFingerprint(7);
        cache.begin_folder_write();
        cache.begin_folder_write();
        cache.end_folder_write();
        let first_folder_settle = cache.scope_epoch(&CacheScope::Folder);
        cache.remember_for_seat(
            folder.clone(),
            folder_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            first_folder_settle,
        );
        assert!(
            !cache.contains_key_for_test(&folder),
            "a folder seed is refused while an overlapping folder write remains in flight",
        );
        cache.end_folder_write();
        let final_folder_settle = cache.scope_epoch(&CacheScope::Folder);
        assert_eq!(
            final_folder_settle,
            first_folder_settle + 1,
            "the last folder settle advances the folder scope once more",
        );
        cache.remember_for_seat(
            folder.clone(),
            folder_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            first_folder_settle,
        );
        assert!(
            !cache.contains_key_for_test(&folder),
            "a folder seed captured at the first folder settle epoch is rejected after the last \
             settles",
        );
        cache.remember_for_seat(
            folder.clone(),
            folder_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            final_folder_settle,
        );
        assert!(
            cache.contains_key_for_test(&folder),
            "a folder seed at the final settled epoch lands",
        );
    }

    #[test]
    fn unaffected_scopes_stay_valid_while_a_write_is_in_flight() {
        let cache = ApprovalCache::default();
        let first = seat("first");
        let generation = 6;
        let item_one = metadata_key(&first, "item-1");
        let item_one_fact = item_fact("rev-1");
        let item_two = metadata_key(&first, "item-2");
        let item_two_fact = item_fact("rev-2");
        let item_two_field = CacheKey::Field {
            seat: first.clone(),
            item_id: "item-2".to_owned(),
            field: "password".to_owned(),
        };
        let folder = folder_key(&first);
        let folder_fact = ValidationFact::FolderFingerprint(7);
        cache.remember(item_two.clone(), item_two_fact.clone(), generation);
        cache.remember(folder.clone(), folder_fact.clone(), generation);
        cache.remember(item_one.clone(), item_one_fact.clone(), generation);

        // An item write fences its own item and every search, leaving another
        // item and the folder scope valid and seedable.
        cache.begin_item_write("item-1");
        let item_two_epoch = cache.scope_epoch(&CacheScope::Item("item-2".to_owned()));
        let folder_epoch = cache.scope_epoch(&CacheScope::Folder);
        let seat_epoch = cache.seat_epoch(&first);
        let clear_epoch = cache.clear_epoch();
        let item_two_keys = std::slice::from_ref(&item_two);
        assert!(cache.contains_all(item_two_keys, &item_two_fact, generation, item_two_epoch));
        assert!(cache.all_valid_in_scope(
            item_two_keys,
            &item_two_fact,
            generation,
            item_two_epoch,
        ));
        assert!(cache.lookup_in_scope(&item_two, generation, &item_two_fact, item_two_epoch));
        let folder_keys = std::slice::from_ref(&folder);
        assert!(cache.contains_all(folder_keys, &folder_fact, generation, folder_epoch));
        assert!(cache.all_valid_in_scope(folder_keys, &folder_fact, generation, folder_epoch));
        assert!(cache.lookup_in_scope(&folder, generation, &folder_fact, folder_epoch));
        cache.remember_for_seat(
            item_two_field.clone(),
            item_two_fact.clone(),
            generation,
            seat_epoch,
            clear_epoch,
            item_two_epoch,
        );
        assert!(
            cache.contains_key_for_test(&item_two_field),
            "a seed for an unaffected item lands during the write",
        );
        cache.end_item_write("item-1");
        assert!(!cache.contains_key_for_test(&item_one), "the write cleared item-1");

        // A create write fences searches only: item-2 and folder lists stay
        // valid.
        cache.begin_create_write();
        let item_two_epoch = cache.scope_epoch(&CacheScope::Item("item-2".to_owned()));
        let folder_epoch = cache.scope_epoch(&CacheScope::Folder);
        assert!(cache.contains_all(item_two_keys, &item_two_fact, generation, item_two_epoch));
        assert!(cache.all_valid_in_scope(
            item_two_keys,
            &item_two_fact,
            generation,
            item_two_epoch,
        ));
        assert!(cache.lookup_in_scope(&item_two, generation, &item_two_fact, item_two_epoch));
        assert!(cache.contains_all(folder_keys, &folder_fact, generation, folder_epoch));
        assert!(cache.all_valid_in_scope(folder_keys, &folder_fact, generation, folder_epoch));
        assert!(cache.lookup_in_scope(&folder, generation, &folder_fact, folder_epoch));
        cache.end_create_write();

        // A folder write fences folder lists and searches: item-2 stays valid,
        // and a matching folder entry or search entry is refused.
        cache.begin_folder_write();
        let item_two_epoch = cache.scope_epoch(&CacheScope::Item("item-2".to_owned()));
        let folder_epoch = cache.scope_epoch(&CacheScope::Folder);
        assert!(cache.contains_all(item_two_keys, &item_two_fact, generation, item_two_epoch));
        assert!(cache.all_valid_in_scope(
            item_two_keys,
            &item_two_fact,
            generation,
            item_two_epoch,
        ));
        assert!(cache.lookup_in_scope(&item_two, generation, &item_two_fact, item_two_epoch));
        cache.remember_now(folder.clone(), folder_fact.clone(), generation);
        assert!(
            !cache.contains_all(folder_keys, &folder_fact, generation, folder_epoch),
            "contains_all refuses a folder list while a folder write is in flight",
        );
        assert!(
            !cache.all_valid_in_scope(folder_keys, &folder_fact, generation, folder_epoch),
            "all_valid_in_scope refuses a folder list while a folder write is in flight",
        );
        assert!(
            !cache.lookup_in_scope(&folder, generation, &folder_fact, folder_epoch),
            "lookup_in_scope refuses a folder list while a folder write is in flight",
        );
        let search = search_key(&first, "bank");
        let search_fact = ValidationFact::SyncFingerprint(11);
        let search_epoch = cache.scope_epoch(&CacheScope::Search);
        cache.remember_now(search.clone(), search_fact.clone(), generation);
        let search_keys = std::slice::from_ref(&search);
        assert!(
            !cache.contains_all(search_keys, &search_fact, generation, search_epoch),
            "contains_all refuses a search while a folder write is in flight",
        );
        assert!(
            !cache.all_valid_in_scope(search_keys, &search_fact, generation, search_epoch),
            "all_valid_in_scope refuses a search while a folder write is in flight",
        );
        assert!(
            !cache.lookup_in_scope(&search, generation, &search_fact, search_epoch),
            "lookup_in_scope refuses a search while a folder write is in flight",
        );
        cache.end_folder_write();
    }

    #[test]
    fn cache_keys_map_to_their_invalidation_scope() {
        let first = seat("first");
        let item_scope = CacheScope::Item("item-1".to_owned());
        let item_keys = [
            metadata_key(&first, "item-1"),
            CacheKey::Field {
                seat: first.clone(),
                item_id: "item-1".to_owned(),
                field: "password".to_owned(),
            },
            CacheKey::Fill {
                seat: first.clone(),
                item_id: "item-1".to_owned(),
                field: "password".to_owned(),
                origin: "https://bank.example".to_owned(),
            },
            CacheKey::Attachment {
                seat: first.clone(),
                item_id: "item-1".to_owned(),
                attachment_id: "att-1".to_owned(),
                destination: "/tmp/out".to_owned(),
                resolved_path: "/tmp/out".to_owned(),
            },
        ];
        for key in item_keys {
            assert_eq!(key.scope(), item_scope, "an item key maps to its item scope: {key:?}");
        }
        assert_eq!(search_key(&first, "bank").scope(), CacheScope::Search);
        assert_eq!(folder_key(&first).scope(), CacheScope::Folder);
    }

    #[test]
    fn repeated_clears_advance_the_epoch_each_time() {
        let cache = ApprovalCache::default();
        let item_scope = CacheScope::Item("item-1".to_owned());

        cache.clear_item_and_searches("item-1");
        cache.clear_item_and_searches("item-1");
        assert_eq!(cache.scope_epoch(&item_scope), 2, "each item clear bumps the item epoch");
        assert_eq!(cache.scope_epoch(&CacheScope::Search), 2, "each item clear bumps search");
        assert_eq!(cache.scope_epoch(&CacheScope::Folder), 0, "item clears leave the folder epoch");

        cache.clear_searches();
        assert_eq!(cache.scope_epoch(&CacheScope::Search), 3, "a search clear bumps search");
        assert_eq!(cache.scope_epoch(&item_scope), 2, "a search clear leaves the item epoch");
        assert_eq!(cache.scope_epoch(&CacheScope::Folder), 0, "a search clear leaves folder");

        cache.clear_folders();
        cache.clear_folders();
        assert_eq!(cache.scope_epoch(&CacheScope::Folder), 2, "each folder clear bumps folder");
        assert_eq!(
            cache.scope_epoch(&CacheScope::Search),
            5,
            "folder clears bump search by two more",
        );
        assert_eq!(cache.scope_epoch(&item_scope), 2, "folder clears leave the item epoch");
    }
}
