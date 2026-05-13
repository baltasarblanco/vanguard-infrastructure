//! New LSM-tree engine — the storage backend that replaces `LegacyEngine`
//! over the course of Phases 2–7 of the 1.8 sprint.
//!
//! Currently a skeleton: every `Storage` method panics with `todo!()`. As MemTable
//! (Phase 2), WAL with CRC32 + fsync (Phase 2), SSTables with sparse index (Phase 3),
//! bloom filters (Phase 4), tombstones (Phase 5), multi-level L1+ (Phase 6), and
//! leveled compaction (Phase 7) are implemented, this struct grows into a real
//! LSM-tree per `CHOICES.md`.
//!
//! During the sprint, server.rs and main.rs are wired to `LegacyEngine`; this `Engine`
//! is constructed and wired in production only at the end of the sprint
//! (Phase 8.b: `chore(chronos): remove LegacyEngine, update README with empirical numbers`).

use std::io;

use crate::storage::Storage;

/// LSM-tree storage engine. Skeleton — grows out across Phases 2–7 of the 1.8 sprint.
///
/// See `legacy_engine.rs` for the `HashMap` + log implementation that this replaces.
pub struct Engine;

impl Storage for Engine {
    fn set(&mut self, _key: &[u8], _value: &[u8]) -> io::Result<()> {
        todo!("Phase 2-3: write to MemTable, append to WAL with CRC32 + fsync per Decision 6")
    }

    fn get(&mut self, _key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        todo!("Phase 3-6: probe MemTable, then L0 SSTables (bloom-checked), then L1")
    }

    fn delete(&mut self, _key: &[u8]) -> io::Result<()> {
        todo!("Phase 5: insert InternalValue::Tombstone into MemTable")
    }

    fn flush(&mut self) -> io::Result<()> {
        todo!("Phase 3: flush MemTable to L0 SSTable via atomic rename")
    }
}