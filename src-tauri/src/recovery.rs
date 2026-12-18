//! Per-book recovery state.
//!
//! Written to `<book_dir>/failed_chunks.json` so an interrupted
//! generation can resume. See AudiobookGenerator-Wiki/wiki/concepts/plugin-architecture.md
//! for the recovery interaction with the engine lifecycle.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Bump when text extraction or chunking changes the chunk boundaries.
/// Chunk indices from an older version no longer describe the same audio,
/// so resuming would splice the wrong pieces together.
pub const CURRENT_CHUNKER_VERSION: u32 = 2;

fn legacy_chunker_version() -> u32 {
    1
}

/// Metadata for recovery files that predate the field: treat them as the
/// first chunking version so their chunk indices are discarded.
fn legacy_meta() -> RecoveryMeta {
    RecoveryMeta {
        chunker_version: legacy_chunker_version(),
        ..RecoveryMeta::default()
    }
}

/// Generation metadata captured when a book is synthesized, so the recovery
/// commands can re-synthesize failed chunks with the same engine and
/// parameters. All fields are optional: recovery files written before this
/// struct existed deserialize with `None` everywhere, and the retry commands
/// fall back to the currently selected engine in that case.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryMeta {
    #[serde(default)]
    pub engine_id: Option<String>,
    #[serde(default)]
    pub reference_audio: Option<String>,
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub extra: HashMap<String, String>,
    #[serde(default)]
    pub generated_at: Option<String>,
    /// Text-extraction/chunking version this record belongs to.
    #[serde(default = "legacy_chunker_version")]
    pub chunker_version: u32,
}

impl Default for RecoveryMeta {
    fn default() -> Self {
        Self {
            engine_id: None,
            reference_audio: None,
            voice: None,
            language: None,
            extra: HashMap::new(),
            generated_at: None,
            chunker_version: CURRENT_CHUNKER_VERSION,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct RecoveryState {
    #[serde(default = "legacy_meta")]
    pub meta: RecoveryMeta,
    pub done: HashMap<String, Vec<usize>>,
    pub failed: HashMap<String, Vec<FailedChunk>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedChunk {
    pub chunk_index: usize,
    pub text: String,
    pub error: String,
}

/// Timestamp string (seconds since UNIX epoch) for recovery metadata.
/// Kept dependency-free; it only needs to be informative, not pretty.
pub fn now_stamp() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_default()
}

impl RecoveryState {
    pub fn load(book_dir: &Path) -> Result<Self> {
        let path = book_dir.join("failed_chunks.json");
        if !path.exists() {
            return Ok(Self::default());
        }
        let body = std::fs::read_to_string(&path)?;
        Ok(serde_json::from_str(&body).unwrap_or_default())
    }

    pub fn save(&self, book_dir: &Path) -> Result<()> {
        let path = book_dir.join("failed_chunks.json");
        let body = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, body)?;
        Ok(())
    }

    /// Delete `failed_chunks.json` when there is nothing left to recover.
    pub fn remove_file_if_empty(book_dir: &Path, state: &Self) -> Result<()> {
        if state.failed.is_empty() && state.done.is_empty() {
            let path = book_dir.join("failed_chunks.json");
            if path.exists() {
                std::fs::remove_file(&path)?;
            }
        }
        Ok(())
    }

    pub fn set_meta(&mut self, meta: RecoveryMeta) {
        self.meta = meta;
    }

    /// Discard chunk records written by an older chunking version: their
    /// indices and saved texts describe different audio, so reusing them
    /// would merge unrelated pieces. Returns true when records were dropped.
    pub fn reset_if_chunking_changed(&mut self) -> bool {
        if self.meta.chunker_version >= CURRENT_CHUNKER_VERSION {
            return false;
        }
        let had_records = !self.done.is_empty() || !self.failed.is_empty();
        self.done.clear();
        self.failed.clear();
        self.meta.chunker_version = CURRENT_CHUNKER_VERSION;
        had_records
    }

    pub fn is_done(&self, chapter: &str, chunk_index: usize) -> bool {
        self.done
            .get(chapter)
            .map(|v| v.contains(&chunk_index))
            .unwrap_or(false)
    }

    pub fn mark_done(&mut self, chapter: &str, chunk_index: usize) {
        self.done
            .entry(chapter.to_string())
            .or_default()
            .push(chunk_index);
    }

    pub fn mark_failed(&mut self, chapter: &str, chunk_index: usize, text: &str, error: &str) {
        self.failed
            .entry(chapter.to_string())
            .or_default()
            .push(FailedChunk {
                chunk_index,
                text: text.to_string(),
                error: error.to_string(),
            });
    }

    /// Remove a failed-chunk record (e.g. after a successful retry) and
    /// drop the chapter entry from `failed` once it has no failures left.
    pub fn remove_failed(&mut self, chapter: &str, chunk_index: usize) {
        if let Some(v) = self.failed.get_mut(chapter) {
            v.retain(|f| f.chunk_index != chunk_index);
            if v.is_empty() {
                self.failed.remove(chapter);
            }
        }
    }

    /// Update the error (and optionally the text) of an existing failed
    /// record. If the record does not exist, it is created.
    pub fn update_failed(&mut self, chapter: &str, chunk_index: usize, text: &str, error: &str) {
        let entry = self.failed.entry(chapter.to_string()).or_default();
        if let Some(f) = entry.iter_mut().find(|f| f.chunk_index == chunk_index) {
            f.text = text.to_string();
            f.error = error.to_string();
        } else {
            entry.push(FailedChunk {
                chunk_index,
                text: text.to_string(),
                error: error.to_string(),
            });
        }
    }

    /// Drop a chapter from both `done` and `failed` (after a manual merge
    /// the chapter is considered finished and no longer tracked).
    pub fn clear_chapter(&mut self, chapter: &str) {
        self.done.remove(chapter);
        self.failed.remove(chapter);
    }
}

#[cfg(all(test, feature = "local-tests"))]
#[path = "../../AudiobookGenerator-Tests/rust/recovery_tests.rs"]
mod tests;
