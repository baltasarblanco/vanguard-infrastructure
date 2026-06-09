//! In-memory write buffer for the LSM-tree engine.
//!
//! The `MemTable` is the first tier of the LSM hierarchy: every write lands here
//! (after being durably appended to the WAL — see `wal.rs`, Phase 2.b) before it is
//! eventually flushed to an on-disk L0 SSTable (Phase 3). Reads probe the MemTable
//! first; a hit shadows any older value living in deeper levels.
//!
//! Keys are ordered (`BTreeMap`) so a flush can stream entries to the SSTable in
//! sorted order, which is what makes the SSTable's sparse index and binary search
//! possible (Phase 3). See `chronos/CHOICES.md` Decision 2 (4 MiB flush threshold)
//! and the Phase 2 design-decisions companion (D2 + D4).
//!
//! Scope note: during Phase 2 the `MemTable` is exercised only by its own unit tests
//! and (from Phase 2.c) by `Engine`, which is itself wired into `server.rs`/`main.rs`
//! only at the end of the sprint (Phase 8.b). Until then a release/bin build reports
//! `MemTable`/`InternalValue` as dead code — a known, registered warning, not a
//! regression (see the Phase 2 KPI-correction companion, Correction C).

use std::collections::BTreeMap;

/// A value as stored inside the LSM, distinguishing live data from delete markers.
///
/// Mirrors the WAL record `type` byte 1:1 (Phase 2 design D1): `Bytes` <-> type 0,
/// `Tombstone` <-> type 1. The enum exists instead of a magic sentinel value (the
/// `__TOMBSTONE__` string the LegacyEngine used) so a delete marker can never collide
/// with legitimate user bytes — the canonical LevelDB / RocksDB approach
/// (`kTypeValue` / `kTypeDeletion`). See `CHOICES.md` Decision 7.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalValue {
    /// Live data: the bytes the user wrote.
    Bytes(Vec<u8>),
    /// Delete marker. A read that hits a tombstone returns "not found" and stops probing
    /// deeper levels (the tombstone shadows older values). Physically reclaimed during
    /// compaction (Phases 5 + 7).
    Tombstone,
}

impl InternalValue {
    /// Logical byte footprint of the value half of an entry, for flush-threshold
    /// accounting. `Tombstone` contributes 0; `Bytes(v)` contributes `v.len()`.
    ///
    /// This is an approximation of memory use (it ignores `Vec` / `BTreeMap` node
    /// overhead), matching the spirit of RocksDB's `write_buffer_size` accounting.
    /// It is precise enough to answer "is it time to flush?", which is all the
    /// threshold needs.
    fn value_footprint(&self) -> usize {
        match self {
            InternalValue::Bytes(v) => v.len(),
            InternalValue::Tombstone => 0,
        }
    }
}

/// The in-memory, ordered write buffer of the LSM-tree.
///
/// Wraps a `BTreeMap` and maintains a running `size_bytes` so the engine can decide when
/// to flush without an O(n) rescan (`CHOICES.md` Decision 2: 4 MiB threshold). Invariant:
/// `size_bytes == Σ (key.len() + value.value_footprint())` over all live entries.
#[derive(Debug, Default)]
pub struct MemTable {
    entries: BTreeMap<Vec<u8>, InternalValue>,
    size_bytes: usize,
}

impl MemTable {
    /// Create an empty MemTable.
    pub fn new() -> Self {
        MemTable {
            entries: BTreeMap::new(),
            size_bytes: 0,
        }
    }

    /// Insert or overwrite `key` with `value`, keeping `size_bytes` exact.
    ///
    /// Handles the four overwrite cases correctly: a brand-new key adds
    /// `key.len() + value_footprint`; overwriting an existing key adjusts only by the
    /// *delta* of the value footprints (the key bytes were already counted). Inserting a
    /// `Tombstone` over live `Bytes` therefore *decreases* `size_bytes`.
    pub fn insert(&mut self, key: Vec<u8>, value: InternalValue) {
        let new_value_footprint = value.value_footprint();
        let key_len = key.len();

        match self.entries.insert(key, value) {
            Some(old_value) => {
                // Key already existed: its bytes were already counted. Adjust by the
                // difference of value footprints. Evaluated left-to-right as
                // `(size_bytes + new) - old`; since `size_bytes` already includes `old`,
                // `size_bytes + new >= old`, so there is no usize underflow.
                let old_value_footprint = old_value.value_footprint();
                self.size_bytes = self.size_bytes + new_value_footprint - old_value_footprint;
            }
            None => {
                // Brand-new key: count both key and value.
                self.size_bytes += key_len + new_value_footprint;
            }
        }
    }

    /// Look up `key`. Returns the stored `InternalValue` (which may be a `Tombstone`),
    /// or `None` if the key is absent from this MemTable.
    ///
    /// The caller (the engine's read path) interprets a `Tombstone` as "deleted, stop
    /// probing" vs `None` as "not here, keep probing deeper levels".
    pub fn get(&self, key: &[u8]) -> Option<&InternalValue> {
        self.entries.get(key)
    }

    /// Number of entries (including tombstones) currently buffered.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the MemTable holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Running logical size in bytes, checked against the flush threshold.
    pub fn size_bytes(&self) -> usize {
        self.size_bytes
    }

    /// Iterate entries in ascending key order. Used by the flush path (Phase 3) to stream
    /// the MemTable into a sorted L0 SSTable.
    pub fn iter(&self) -> impl Iterator<Item = (&Vec<u8>, &InternalValue)> {
        self.entries.iter()
    }

    /// Drop all entries and reset `size_bytes` to zero in one operation, preserving the
    /// invariant. Called after a successful flush (Phase 3).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.size_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_memtable_is_empty_and_zero_sized() {
        let mt = MemTable::new();
        assert!(mt.is_empty());
        assert_eq!(mt.len(), 0);
        assert_eq!(mt.size_bytes(), 0);
    }

    #[test]
    fn default_matches_new() {
        let mt = MemTable::default();
        assert!(mt.is_empty());
        assert_eq!(mt.size_bytes(), 0);
    }

    #[test]
    fn insert_new_key_counts_key_plus_value() {
        let mut mt = MemTable::new();
        mt.insert(b"key1".to_vec(), InternalValue::Bytes(b"value1".to_vec()));
        assert_eq!(mt.len(), 1);
        // key1 (4) + value1 (6) = 10
        assert_eq!(mt.size_bytes(), 10);
        assert_eq!(
            mt.get(b"key1"),
            Some(&InternalValue::Bytes(b"value1".to_vec()))
        );
    }

    #[test]
    fn multiple_inserts_accumulate_size() {
        let mut mt = MemTable::new();
        mt.insert(b"a".to_vec(), InternalValue::Bytes(b"xx".to_vec())); // 1 + 2 = 3
        mt.insert(b"bb".to_vec(), InternalValue::Bytes(b"yyy".to_vec())); // 2 + 3 = 5
        assert_eq!(mt.len(), 2);
        assert_eq!(mt.size_bytes(), 8);
    }

    #[test]
    fn overwrite_with_larger_value_increases_size_by_delta() {
        let mut mt = MemTable::new();
        mt.insert(b"k".to_vec(), InternalValue::Bytes(b"vv".to_vec())); // 1 + 2 = 3
        mt.insert(b"k".to_vec(), InternalValue::Bytes(b"vvvv".to_vec())); // key already counted; +2
        assert_eq!(mt.len(), 1, "overwrite must not add an entry");
        assert_eq!(mt.size_bytes(), 5); // 1 + 4
    }

    #[test]
    fn overwrite_with_smaller_value_decreases_size_by_delta() {
        let mut mt = MemTable::new();
        mt.insert(b"k".to_vec(), InternalValue::Bytes(b"vvvv".to_vec())); // 1 + 4 = 5
        mt.insert(b"k".to_vec(), InternalValue::Bytes(b"v".to_vec())); // -3
        assert_eq!(mt.size_bytes(), 2); // 1 + 1
    }

    #[test]
    fn tombstone_over_live_value_decreases_size_keeping_key() {
        let mut mt = MemTable::new();
        mt.insert(b"k".to_vec(), InternalValue::Bytes(b"value".to_vec())); // 1 + 5 = 6
        mt.insert(b"k".to_vec(), InternalValue::Tombstone); // value footprint 0; -5
        assert_eq!(mt.len(), 1);
        assert_eq!(mt.size_bytes(), 1, "key bytes stay counted, value drops to 0");
        assert_eq!(mt.get(b"k"), Some(&InternalValue::Tombstone));
    }

    #[test]
    fn tombstone_on_new_key_counts_key_only() {
        let mut mt = MemTable::new();
        mt.insert(b"ghost".to_vec(), InternalValue::Tombstone); // 5 + 0
        assert_eq!(mt.size_bytes(), 5);
        assert_eq!(mt.get(b"ghost"), Some(&InternalValue::Tombstone));
    }

    #[test]
    fn overwrite_tombstone_with_value_increases_size() {
        let mut mt = MemTable::new();
        mt.insert(b"k".to_vec(), InternalValue::Tombstone); // 1 + 0 = 1
        mt.insert(b"k".to_vec(), InternalValue::Bytes(b"back".to_vec())); // +4
        assert_eq!(mt.size_bytes(), 5); // 1 + 4
        assert_eq!(mt.get(b"k"), Some(&InternalValue::Bytes(b"back".to_vec())));
    }

    #[test]
    fn get_absent_key_returns_none() {
        let mt = MemTable::new();
        assert_eq!(mt.get(b"nope"), None);
    }

    #[test]
    fn iter_yields_entries_in_ascending_key_order() {
        let mut mt = MemTable::new();
        mt.insert(b"charlie".to_vec(), InternalValue::Bytes(b"3".to_vec()));
        mt.insert(b"alpha".to_vec(), InternalValue::Bytes(b"1".to_vec()));
        mt.insert(b"bravo".to_vec(), InternalValue::Bytes(b"2".to_vec()));
        let keys: Vec<&Vec<u8>> = mt.iter().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            vec![&b"alpha".to_vec(), &b"bravo".to_vec(), &b"charlie".to_vec()]
        );
    }

    #[test]
    fn clear_empties_and_resets_size() {
        let mut mt = MemTable::new();
        mt.insert(b"k1".to_vec(), InternalValue::Bytes(b"v1".to_vec()));
        mt.insert(b"k2".to_vec(), InternalValue::Bytes(b"v2".to_vec()));
        assert!(mt.size_bytes() > 0);
        mt.clear();
        assert!(mt.is_empty());
        assert_eq!(mt.len(), 0);
        assert_eq!(mt.size_bytes(), 0);
    }
}