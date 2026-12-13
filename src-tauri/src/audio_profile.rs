//! The values that must not drift across sessions for one book.
//!
//! Written once as `<book>/audio_profile.json` and read back on every later run:
//! the loudness target, the prosody conditions, the speaking rate, the frame
//! settings and the per-book seed. A job stopped after three chapters and
//! resumed later must sound like the same recording, so these values win over
//! the registry defaults when the file exists. Unlike `failed_chunks.json` this
//! file is never deleted: it is not state to clean up, it is what the book
//! sounds like.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const PROFILE_FILE: &str = "audio_profile.json";
pub const CURRENT_VERSION: u32 = 1;

/// The level every block is matched to when the book has no recorded target
/// yet, in dBFS measured over speech only.
///
/// Measured on 2026-12-08 on an Italian narration paragraph (-21.6 dBFS over
/// speech, peaks stable). It is a listening level, not a property of an engine,
/// so the same value serves all five: a book keeps its level even if it is
/// generated again with another engine.
pub const DEFAULT_LOUDNESS_TARGET_DBFS: f64 = -21.6;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioProfile {
    pub version: u32,
    #[serde(default)]
    pub engine_id: Option<String>,
    /// One loudness target for the whole book, in dBFS over speech only.
    pub loudness_target_dbfs: f64,
    #[serde(default)]
    pub speaking_rate: Option<f64>,
    #[serde(default)]
    pub frame_rate_hz: Option<f64>,
    #[serde(default)]
    pub max_tokens_ceiling: Option<u32>,
    /// The three prosody conditions actually sent to the engine.
    #[serde(default)]
    pub conditions: Option<serde_json::Value>,
    #[serde(default)]
    pub seed: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

pub fn profile_path(book_dir: &Path) -> PathBuf {
    book_dir.join(PROFILE_FILE)
}

pub fn load(book_dir: &Path) -> Option<AudioProfile> {
    let text = std::fs::read_to_string(profile_path(book_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save(book_dir: &Path, profile: &AudioProfile) -> Result<PathBuf> {
    std::fs::create_dir_all(book_dir)
        .with_context(|| format!("cannot create {}", book_dir.display()))?;
    let path = profile_path(book_dir);
    std::fs::write(&path, serde_json::to_string_pretty(profile)?)
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

/// Read the book's profile, or create and save it from the values given.
/// Returns the profile and whether it had to be created.
pub fn load_or_create(book_dir: &Path, fresh: AudioProfile) -> Result<(AudioProfile, bool)> {
    if let Some(existing) = load(book_dir) {
        return Ok((existing, false));
    }
    save(book_dir, &fresh)?;
    Ok((fresh, true))
}

/// The level this book is matched to, written and read once per book.
///
/// Engines that have no prosody settings of their own still need the one value
/// that must not drift: a target recorded by an earlier run wins, whichever
/// engine wrote it, so re-generating a book with another engine does not move
/// its level.
pub fn loudness_target_for(book_dir: &Path, engine_id: &str) -> f64 {
    let fresh = AudioProfile {
        version: CURRENT_VERSION,
        engine_id: Some(engine_id.to_string()),
        loudness_target_dbfs: DEFAULT_LOUDNESS_TARGET_DBFS,
        speaking_rate: None,
        frame_rate_hz: None,
        max_tokens_ceiling: None,
        conditions: None,
        seed: None,
        created_at: Some(crate::recovery::now_stamp()),
    };
    match load_or_create(book_dir, fresh) {
        Ok((profile, _)) => profile.loudness_target_dbfs,
        Err(e) => {
            tracing::warn!("cannot read or write the audio profile: {e:#}");
            DEFAULT_LOUDNESS_TARGET_DBFS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("abg-profile-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn profile(seed: &str) -> AudioProfile {
        AudioProfile {
            version: CURRENT_VERSION,
            engine_id: Some("ZONOS3-Mini".into()),
            loudness_target_dbfs: -20.0,
            speaking_rate: Some(15.6),
            frame_rate_hz: Some(15.0),
            max_tokens_ceiling: Some(2000),
            conditions: Some(serde_json::json!({ "loudness": -21.6, "fmax": 20000.0, "speaking_rate": 15.6 })),
            seed: Some(seed.into()),
            created_at: Some("1797000000".into()),
        }
    }

    #[test]
    fn the_profile_is_written_once_and_then_reused() {
        let d = dir("reuse");
        let (first, created) = load_or_create(&d, profile("111")).unwrap();
        assert!(created);
        assert_eq!(first.seed.as_deref(), Some("111"));
        assert!(d.join(PROFILE_FILE).exists());

        // A later run must read the stored values, not the ones it was handed.
        let (again, created) = load_or_create(&d, profile("999")).unwrap();
        assert!(!created, "the existing profile must not be overwritten");
        assert_eq!(again.seed.as_deref(), Some("111"));
        assert_eq!(again.loudness_target_dbfs, -20.0);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn the_loudness_target_is_written_once_and_reused_by_another_engine() {
        let d = dir("target");
        // First engine to write the book: the documented default is recorded.
        assert_eq!(
            loudness_target_for(&d, "Qwen3-TTS-12Hz-0.6B-Base"),
            DEFAULT_LOUDNESS_TARGET_DBFS
        );
        assert!(d.join(PROFILE_FILE).exists());

        // A target recorded by an earlier run wins, whichever engine wrote it.
        let mut written = profile("x");
        written.loudness_target_dbfs = -18.0;
        save(&d, &written).unwrap();
        assert_eq!(loudness_target_for(&d, "Audio8-TTS-Realistic"), -18.0);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_missing_profile_loads_as_nothing() {
        let d = dir("missing");
        assert!(load(&d).is_none());
        std::fs::remove_dir_all(&d).ok();
    }
}
