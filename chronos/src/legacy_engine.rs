// Legacy engine — HashMap<String, String> + append-only CSV log.
//
// This is the kv store that chronos ran on during the pre-1.8 period. Preserved here
// as `LegacyEngine` throughout the 1.8 sprint for three reasons:
//
//   (a) it remains the actual backing storage used by server.rs and main.rs until the
//       new `Engine` LSM (in `engine.rs`) is wired in at sprint end (Phase 8.b cleanup);
//   (b) narrative material — the audit episode (potential Ep 8, "the claim that did
//       not survive the grep, part 2") needs both before-and-after accessible in tree;
//   (c) regression baseline for smoke-testing throughout the rewrite.
//
// The original decorative comments inside this file (`// Este es el CEREBRO`, etc.)
// are deliberately preserved as historical record. They go away when this entire file
// is deleted in the final sprint commit (Phase 8.b: `chore(chronos): remove LegacyEngine`).

// Este es el CEREBRO (El motor LSM)
// Archivo dedicado exclusivamente a manejar el almacenamiento, los archivos y la memoria.
// Nada de INTERNET. Nada de TCP. ---->>> SOLO DATOS!!

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};

use crate::storage::Storage;

pub const DB_PATH: &str = "chronos_v3.db";

// Le decimos a Rust que esta estructura es pública
pub struct LegacyEngine {
    map: HashMap<String, String>,
    log_file: File,
}

impl LegacyEngine {
    pub fn new(filepath: &str) -> io::Result<Self> {
        let path = filepath.to_string();
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;

        let mut map = HashMap::new();
        tracing::info!(path = %path, "chronos: rehydrating from log");
        let reader = BufReader::new(file.try_clone()?);

        for line in reader.lines() {
            if let Ok(record) = line {
                if let Some((k, v)) = record.split_once(',') {
                    map.insert(k.to_string(), v.to_string());
                }
            }
        }
        tracing::info!(records = map.len(), "chronos: rehydration complete");
        Ok(LegacyEngine {
            map,
            log_file: file,
        })
    }

    pub fn set(&mut self, key: &str, value: &str) -> io::Result<()> {
        self.map.insert(key.to_string(), value.to_string());
        writeln!(self.log_file, "{},{}", key, value)?;
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<&String> {
        self.map.get(key)
    }

    pub fn compact(&mut self) -> io::Result<()> {
        let temp_path = "chronos_temp.db";
        tracing::info!("chronos: compaction started");

        let mut temp_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(temp_path)?;

        for (key, value) in &self.map {
            writeln!(temp_file, "{},{}", key, value)?;
        }
        temp_file.sync_all()?;
        fs::rename(temp_path, DB_PATH)?;

        self.log_file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(DB_PATH)?;
        tracing::info!("chronos: compaction complete");
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Storage trait adapter for the legacy engine.
//
// The trait operates on byte slices and exposes `delete` / `flush` as first-class
// methods. This impl bridges the byte-oriented API to the legacy String + magic-string-
// tombstone implementation underneath. The new LSM engine (in `engine.rs`, Phases 2–7)
// will implement this same trait natively over bytes, without the conversions below.
//
// During the sprint, server.rs continues to call the concrete `LegacyEngine` methods
// directly; this impl exists for compile-time validation that the legacy engine satisfies
// the target API, and to allow future code paths to depend on `dyn Storage`.
// ---------------------------------------------------------------------------
impl Storage for LegacyEngine {
    fn set(&mut self, key: &[u8], value: &[u8]) -> io::Result<()> {
        let key_str = std::str::from_utf8(key)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let value_str = std::str::from_utf8(value)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        LegacyEngine::set(self, key_str, value_str)
    }

    fn get(&mut self, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        let key_str = std::str::from_utf8(key)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        // Legacy semantics: a value equal to "__TOMBSTONE__" represents a deleted key.
        // The new LSM (Decision 7 of CHOICES.md) replaces this with InternalValue::Tombstone.
        match LegacyEngine::get(self, key_str) {
            Some(v) if v == "__TOMBSTONE__" => Ok(None),
            Some(v) => Ok(Some(v.as_bytes().to_vec())),
            None => Ok(None),
        }
    }

    fn delete(&mut self, key: &[u8]) -> io::Result<()> {
        let key_str = std::str::from_utf8(key)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        LegacyEngine::set(self, key_str, "__TOMBSTONE__")
    }

    fn flush(&mut self) -> io::Result<()> {
        LegacyEngine::compact(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;
    use std::fs;

    /// Returns a per-process unique path so parallel `cargo test` runs do not collide.
    fn unique_test_path() -> String {
        format!("/tmp/chronos_storage_smoke_{}.db", std::process::id())
    }

    #[test]
    fn legacy_engine_satisfies_storage_trait_contract() {
        let path = unique_test_path();
        let _ = fs::remove_file(&path);

        let mut engine =
            LegacyEngine::new(&path).expect("engine should initialise on a fresh path");

        // Set + get roundtrip through the trait surface.
        Storage::set(&mut engine, b"key1", b"value1").expect("trait set should succeed");
        assert_eq!(
            Storage::get(&mut engine, b"key1").expect("trait get should succeed"),
            Some(b"value1".to_vec()),
            "live key should return Some(value) through the trait"
        );

        // Tombstone semantics: delete makes the key indistinguishable from never-set at the
        // trait boundary, even though the legacy engine internally stores a magic-string value.
        // This is the contract the adapter enforces (per Decision 7 of CHOICES.md).
        Storage::delete(&mut engine, b"key1").expect("trait delete should succeed");
        assert_eq!(
            Storage::get(&mut engine, b"key1").expect("trait get should succeed"),
            None,
            "deleted key should be indistinguishable from never-set at the trait boundary"
        );

        // Never-set key also returns None — covers the third branch of the adapter's match.
        assert_eq!(
            Storage::get(&mut engine, b"ghost").expect("trait get should succeed"),
            None,
            "never-set key should return None"
        );

        // NOTE: `Storage::flush` is intentionally NOT exercised here. The legacy `compact()`
        // it delegates to ignores the engine's `filepath` and renames to the hardcoded
        // `DB_PATH` constant, which would touch a file outside the test's scope. This will
        // be covered properly once the LSM engine has a configurable path (Phase 3+).

        let _ = fs::remove_file(&path);
    }
}
