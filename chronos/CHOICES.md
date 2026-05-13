# chronos — Design Decisions

This document records the architectural decisions made for chronos's LSM-tree rewrite (sprint 1.8). Each decision lists the choice made, the reasoning, and the trade-off accepted. Items deliberately deferred are listed under "Out of scope" at the end.

This document is signed **before the first refactor commit** so that scope is anchored before code changes. The surrounding context (audit that motivated the rewrite, calendar and effort estimates, operational rules) lives in `vanguard_context_transfer_v6.md` and `plan_operativo_vanguard_v6.md`.

## Sprint scope

The 1.8 sprint rewrites chronos from `HashMap<String, String>` + CSV append log into a real LSM-tree. The scope is **single-thread, single-writer, levels L0 + L1**. Multi-threaded compaction, MVCC, range queries, and block compression are explicitly out of scope — see the final section.

## Decisions

### 1. Bloom filter hash family — `xxhash-rust` (xxh3_64)

Bloom hashes are derived from a single `xxh3_64` call, split into high and low 32-bit halves and combined via Kirsch-Mitzenmacher (`h_i(k) = h1(k) + i * h2(k) mod m`).

**Why xxh3_64 over `ahash`**: `ahash` uses a random seed by default. The hashes are not deterministic across processes, which is fatal for bloom filters persisted to disk — a bloom written by process A cannot be queried by process B because the *k* hashes of the same key differ. `ahash` is seedable via `RandomState::with_seeds()`, but that is boilerplate and a future footgun.

`xxh3_64` is deterministic by construction, has comparable throughput (~7 GB/s on modern hardware), is portable, and has a stable on-disk format. RocksDB has used it for checksums and bloom hashes since 2020.

### 2. MemTable flush threshold — 4 MiB by bytes

Flush is triggered when the MemTable exceeds **4 MiB of accumulated key + value bytes**. BTreeMap node overhead is ignored — what governs the decision is the size of the resulting SSTable, not runtime memory.

**Why bytes over record count**: record count lies under variable-sized values. 10k records of 4-byte values (40 KB total) and 10k records of 4 KB values (40 MB total) have completely different physical costs. The budget governing flush is on-disk footprint.

**Why 4 MiB**: LevelDB and RocksDB default for `write_buffer_size`. Page-cache friendly without being so small that benchmarks struggle to exercise the multi-SSTable read path.

### 3. SSTable serialization format — custom binary with footer

SSTables are custom binary files with the following tentative layout (block size and sparse index frequency are refined in Phase 3):

```
[ magic:        8 bytes "CHRONOS\0" ]
[ version:      u32 ]
[ block 0:      contiguous (key_len u32, key, val_len u32, val) records ]
[ block 1:      ... ]
[ ...                                                                  ]
[ sparse index: (key, block_offset u64) pairs, one per N records       ]
[ bloom filter: bit array + metadata (m, k)                            ]
[ footer:       index_offset u64, bloom_offset u64, magic 8 bytes      ]
```

Block size target: 4 KiB (page-aligned). Sparse index entry frequency: every 16 records (tentative).

**Why custom binary over `bincode`**: `bincode` couples to the crate version (a future bincode release with serialization changes would break existing SSTables), it does not control on-disk layout, and it is not mmap-friendly. A real SSTable needs to seek to specific offsets (footer → sparse index → block → key within block), which a `bincode`-encoded blob does not permit without full deserialization.

LevelDB's block format and RocksDB's SST format are custom binary formats with explicit footers; this design replicates that pattern at a deliberately smaller scale.

### 4. Level fan-out — 10x

L1 is sized at ~10x of L0, L2 would be ~10x of L1, and so on.

**Specifically for this sprint** (which exercises only L0 → L1):

- L0: up to ~4 SSTables (~16 MiB total) before triggering L0 → L1 compaction.
- L1: ~40 MiB before triggering L1 → L2 (out of sprint scope).

**Why 10x**: LevelDB and RocksDB default. The trade-off is well-known — higher fan-out means more write amplification per compaction but fewer total levels and better read locality. Deviating from 10x would require empirical justification a 5–7 week sprint cannot produce.

**Honesty about scope**: this sprint validates the fan-out empirically only at the L0 → L1 boundary. L2+ behavior is architecturally supported but not benchmarked.

### 5. Tombstone TTL — drop at the deepest existing level

Tombstones are preserved across compactions until they reach the deepest level that currently exists. At that level, since no deeper level can hold a shadowed value, the tombstone has served its purpose and is dropped.

**For this sprint**: the deepest level is L1, so a tombstone is dropped during L0 → L1 compaction once it lands in L1 with no L2 to shadow.

**Why drop-at-deepest over explicit TTL with timestamps**: explicit TTL requires per-record timestamps (more bytes on disk, more logic in the compactor). Drop-at-deepest is the simplest rule that maintains correctness. LevelDB and RocksDB use this approach.

### 6. Read path concurrency — `&mut self` directly

The `Storage` trait methods take `&mut self`. There is no `Arc<RwLock<Inner>>`, no interior mutability, no concurrent reads with writes.

**Why `&mut self`**: single-writer, single-thread is the sprint's signed scope. The architecture supports migration to `Arc<RwLock<Inner>>` with `Vec<Arc<SSTable>>` for concurrent reads with writes — that is v2 scope. The technical reason for deferring it: correct coordination between background flushes, inter-level compaction, and reads that snapshot state requires its own sprint with contention benchmarks that demonstrate the complexity cost is worth it.

**What this enables**: simpler implementation, simpler tests, simpler proofs of correctness within the sprint budget. Reads block during writes, but the workload during the sprint is single-client; no production claim is made about concurrent throughput.

**What this trades off**: not defendable in interview as a finished product. Defendable as a phase-1 implementation with a documented migration path. This document is the migration anchor.

### 7. Wire protocol DEL/GET — preserve current observable behavior

The TCP wire protocol stays compatible with the existing clients (`chronos/src/bin/{client.rs, mvp_check.rs}`):

- `DEL key` → `OK_DELETED\n`
- `GET key` over a deleted (tombstoned) or never-set key → `NULL\n`
- `GET key` over a live key → `{value}\n`

**Internally**, the magic string `__TOMBSTONE__` used by the legacy server disappears. The storage layer exposes a proper `delete(&key)` method and returns `Option<Bytes>` from `get(&key)` — tombstoned and never-set both collapse to `None` at the storage API boundary. The server maps `None` to `NULL\n` and `Some(b)` to `{b}\n` without needing to know about tombstones.

The tombstone enum lives strictly inside the storage:

```rust
enum InternalValue {
    Tombstone,
    Bytes(Vec<u8>),
}
```

It is only visible during compaction, where tombstones must be preserved or dropped per Decision 5.

**Why preserve wire compatibility**: `client.rs` and `mvp_check.rs` are out of sprint scope (decisions deferred to post-1.8). Breaking the wire would require touching them or accepting them as dead. The bench binary is rewritten in Phase 7 regardless; client and mvp_check survive untouched as proof that the server's contract holds across the rewrite.

**Bug fixed as a side effect**: in the legacy code, `SET key "__TOMBSTONE__"` (literal string as value) made the key invisible to GET. The new implementation distinguishes tombstones from values by type, not by string content. The bug disappears by construction.

### 8. Cargo.toml hygiene — LSM deps in, `serde` and `bincode` preserved until `mvp_check.rs` retires

**Correction note added during 1.8.1.c.** The original wording of this decision called for the removal of `serde` and `bincode` from `chronos/Cargo.toml`. That call was based on an audit that read `engine.rs`, `main.rs`, `server.rs`, `parser.rs`, and `Cargo.toml`, but did NOT include the binaries under `chronos/src/bin/`. A second pass during the deps commit revealed that `chronos/src/bin/mvp_check.rs` actively uses both crates: `Serialize`/`Deserialize` derives on its `Entry` struct (via `serde`) and `serialize_into` / `deserialize_from` via `bincode`. Removing them would have broken the build for that binary. The other two binaries — `bench.rs` and `client.rs` — are pure `std::net::TcpStream` and do not depend on either crate.

The corrected decision: **`serde` and `bincode` are kept in `Cargo.toml` for as long as `mvp_check.rs` exists**. They are scheduled to leave with it, in a post-1.8 cleanup commit (the v6 anchoring document lists `bench` / `client` / `mvp_check` as "candidates for post-1.8 decision"). When `mvp_check.rs` is deleted or refactored away from `bincode`, `serde` and `bincode` exit `Cargo.toml` in the same commit.

The `chore(chronos): add LSM-required dependencies` commit in Phase 1 therefore only adds and does not remove (with `Cargo.lock` staged in the same commit, per operational rule 10):

**Added**:

- `xxhash-rust = { version = "0.8", features = ["xxh3"] }` — bloom hashes (Decision 1).
- `bytes = "1"` — value buffer ergonomics, zero-copy slicing.
- `crc32fast = "1"` — WAL record checksums.
- `memmap2 = "0.9"` — mmap for SSTable reads.

**Kept** (in active use by `chronos/src/bin/mvp_check.rs`):

- `serde = { version = "1.0", features = ["derive"] }`
- `bincode = "1.3"`

**Not added** despite mention in `plan_operativo_vanguard_v6.md`:

- `ahash` — discarded per Decision 1 (random-seed-default breaks cross-process bloom persistence) and not justified by any other current use case. The plan operativo commit message for Phase 1.c is corrected to drop `ahash` from the list.

**Why this correction matters**: the original wording was a direct repeat of the Episode 5 pattern in reverse — claiming a dependency relationship that the code did not match. Letting it stand uncorrected would have produced the exact same kind of `Cargo.toml`-vs-`grep` discrepancy that the v6 audit caught and that this sprint exists to address. Recording the miss explicitly, along with its mechanism (incomplete `src/bin/` audit) and its remediation (operational rule 13 v2 — read every `.rs` under `src/`, including `bin/`, `examples/`, and `tests/`, before signing decisions that name dependencies), is the correct outcome.

## Out of scope (v2 and beyond)

These items are deliberately deferred. Reopening them during the 1.8 sprint is a violation of operational rule 5 ("no reopening frozen scope"). Each has a stated reason for deferral; none is permanent.

- **Block compression in SSTables (Snappy/LZ4)** — adds a dependency and a code path that does not change the architectural claim of "LSM-tree from scratch." v2.
- **Leveled bloom filters with per-level parameters** — at higher levels with larger SSTables, smaller bloom filters per byte can improve cache locality. Optimization, not architecture. v2.
- **Range queries / iterator API** — would extend the public API surface; the wire protocol does not need them for the current bench/client workload. v2.
- **Multi-threaded compaction** — coordination with the foreground writer is non-trivial and the single-writer scope does not motivate it. v2.
- **Concurrent reads (`Arc<RwLock<Inner>>` migration)** — see Decision 6. v2.
- **MVCC / snapshot isolation** — requires versioned values, GC, and a transaction model. v3.
- **`ArcSwap` for lock-free hot-swap of internal state** — premature optimization unless `RwLock` contention is measured (and `RwLock` is not in 1.8 anyway). Later iteration.
- **Edition 2024 upgrade for the crate** — the workspace stays on edition 2021 throughout the sprint. Cosmetic upgrade for a separate hygiene pass.
- **Cleanup of decorative comments in `server.rs` and `main.rs`** (`// EL CORAZON`, `// Los BRAZOS`, etc.) — those files survive the rewrite (they are the network layer). Opportunistic cleanup when those files are touched for functional reasons. No dedicated commit.
- **Retirement of `chronos/src/bin/mvp_check.rs`** and the subsequent removal of `serde` + `bincode` from `Cargo.toml` — see Decision 8 correction note. Scheduled for post-1.8 cleanup.

## Anchoring documents

- `vanguard_context_transfer_v6.md` (and forward, `_v7.md`) — state of the repo at sprint start and milestones, audit narrative, operational rules.
- `plan_operativo_vanguard_v6.md` — phase and hour breakdown, KPIs, calendar.
- This document — the architectural commitments signed before the first code commit of the sprint, with corrections recorded inline as they arise.
