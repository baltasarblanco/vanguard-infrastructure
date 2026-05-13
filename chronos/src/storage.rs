//! Storage trait — the API contract that any chronos storage engine must satisfy.
//!
//! This trait is implemented by the legacy `HashMap` + log engine during the 1.8 sprint
//! (via an adapter on `Engine`), and will be implemented natively by the new LSM-tree
//! engine as it grows through Phases 2–7. See `chronos/CHOICES.md` for the architectural
//! decisions that shape this API — notably Decision 6 (single-writer scope, all methods
//! take `&mut self`) and Decision 7 (tombstones live inside the storage, never observable
//! at this API boundary).

use std::io;

/// A byte-oriented key-value storage engine.
///
/// All methods take `&mut self` per Decision 6 of CHOICES.md (single-writer, single-thread
/// scope for the 1.8 sprint). Keys and values are arbitrary byte slices; UTF-8 validation,
/// if needed, happens above this layer at the wire-protocol boundary.
pub trait Storage {
    /// Insert or overwrite `key` with the given `value`.
    fn set(&mut self, key: &[u8], value: &[u8]) -> io::Result<()>;

    /// Look up `key`. Returns `None` for keys that were never set or have been deleted.
    ///
    /// Tombstoned keys and never-set keys are NOT distinguished at this API boundary,
    /// per Decision 7 of CHOICES.md.
    fn get(&mut self, key: &[u8]) -> io::Result<Option<Vec<u8>>>;

    /// Mark `key` as deleted. Subsequent `get(key)` returns `None`.
    ///
    /// Deleting a key that was never set is observably a no-op but may write a tombstone
    /// internally — that is implementation-defined.
    fn delete(&mut self, key: &[u8]) -> io::Result<()>;

    /// Force any in-memory state to be persisted to durable storage.
    ///
    /// For the legacy engine, this rewrites the log from the in-memory `HashMap`.
    /// For the LSM engine (Phases 2–7), this flushes the active MemTable to an L0 SSTable.
    fn flush(&mut self) -> io::Result<()>;
}