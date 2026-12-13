//! What a finished job actually produced.
//!
//! The generation path is deliberately unchanged: a failed block still keeps its
//! chapter from being merged, exactly as before. What this module adds is the
//! answer a caller needs **without hunting for it**: for every chapter of the
//! job, whether the audio exists and why not, plus every failed block with the
//! reason the engine or the duration check gave.
//!
//! Nothing here retries anything. The agent that receives this verdict asks the
//! user whether to retry, then calls `recover retry`, and `recover merge` once
//! the blocks succeed. Doing that silently would take a decision away from the
//! person paying for the GPU time.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::recovery;

/// One chapter of the job, as it stands on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterVerdict {
    pub chapter: String,
    /// Blocks with audio on disk.
    pub synthesized_chunks: usize,
    /// Blocks recorded as failed for this chapter.
    pub failed_chunks: usize,
    /// The chapter file (MP3, or WAV when ffmpeg is missing) exists.
    pub merged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One block that still has to be redone.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedBlock {
    pub chapter: String,
    #[serde(rename = "chunk")]
    pub chunk_index: usize,
    pub reason: String,
}

/// The whole answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    /// `complete` when every chapter produced its audio, `incomplete` when at
    /// least one did not, `unknown` when the folder carries no recovery record.
    pub state: String,
    pub chapters: Vec<ChapterVerdict>,
    pub failed_blocks: Vec<FailedBlock>,
    pub merged: usize,
    pub not_merged: usize,
    /// What to do next, in the words the agent should relay.
    pub advice: String,
}

impl Verdict {
    /// A short text form for the job's final message.
    pub fn summary(&self) -> String {
        let mut out = format!(
            "Chapters: {} merged, {} not merged ({} failed block(s))",
            self.merged,
            self.not_merged,
            self.failed_blocks.len()
        );
        for chapter in self.chapters.iter().filter(|c| !c.merged) {
            let reason = chapter.reason.as_deref().unwrap_or("no audio produced");
            out.push_str(&format!("\n  NOT MERGED: {} — {reason}", chapter.chapter));
        }
        out.push('\n');
        out.push_str(&self.advice);
        out
    }
}

/// The chapter file, whichever form the merger produced.
pub fn merged_file(book_dir: &Path, chapter: &str) -> Option<PathBuf> {
    let base = crate::utils::sanitize_filename(chapter);
    for extension in ["mp3", "wav"] {
        let candidate = book_dir.join(format!("{base}.{extension}"));
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

const NEXT_STEPS: &str = "Ask the user whether to retry the missing blocks: recover action=retry \
     with this book_dir, then recover action=merge for each chapter once its blocks succeed. \
     Nothing is retried automatically.";

/// Read the folder and report what is there.
pub fn build(book_dir: &Path) -> Verdict {
    let state = recovery::RecoveryState::load(book_dir).ok().filter(|s| {
        !s.done.is_empty() || !s.failed.is_empty()
    });

    let Some(state) = state else {
        // No recovery record: report the chapter files that exist, and say the
        // block-level story is not available rather than inventing one.
        let mut chapters = Vec::new();
        if let Ok(entries) = std::fs::read_dir(book_dir) {
            let mut found: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_file()
                        && matches!(
                            p.extension().and_then(|e| e.to_str()),
                            Some("mp3") | Some("wav")
                        )
                })
                .collect();
            found.sort();
            for path in found {
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                chapters.push(ChapterVerdict {
                    chapter: name,
                    synthesized_chunks: 0,
                    failed_chunks: 0,
                    merged: true,
                    merged_file: path.file_name().map(|n| n.to_string_lossy().to_string()),
                    reason: None,
                });
            }
        }
        let merged = chapters.len();
        let (state, advice) = if merged > 0 {
            // The record is removed once nothing is left to retry, so a folder
            // with audio and no record is a job that finished and was cleaned up.
            (
                "complete",
                "The recovery record is gone (it is removed when nothing is left to retry), and \
                 every chapter listed has its audio file. Nothing to retry."
                    .to_string(),
            )
        } else {
            (
                "unknown",
                "No recovery record and no audio files in this folder: there is nothing to report."
                    .to_string(),
            )
        };
        return Verdict {
            state: state.to_string(),
            chapters,
            failed_blocks: Vec::new(),
            merged,
            not_merged: 0,
            advice,
        };
    };

    let mut names: Vec<String> = state
        .done
        .keys()
        .chain(state.failed.keys())
        .cloned()
        .collect();
    names.sort();
    names.dedup();

    let mut chapters = Vec::with_capacity(names.len());
    let mut failed_blocks = Vec::new();
    for chapter in names {
        let synthesized = state.done.get(&chapter).map(|v| v.len()).unwrap_or(0);
        let failed = state.failed.get(&chapter).cloned().unwrap_or_default();
        for block in &failed {
            failed_blocks.push(FailedBlock {
                chapter: chapter.clone(),
                chunk_index: block.chunk_index,
                reason: block.error.clone(),
            });
        }
        let file = merged_file(book_dir, &chapter);
        let reason = if file.is_some() {
            None
        } else if failed.is_empty() && synthesized > 0 {
            // Every block has audio, the chapter file was never built: the retry
            // path does not merge on purpose, so this is the step the agent owes.
            Some(
                "every block has audio but the chapter was not merged: call recover action=merge \
                 for this chapter"
                    .to_string(),
            )
        } else if failed.is_empty() {
            Some("no audio was produced for this chapter".to_string())
        } else {
            let first = failed
                .first()
                .map(|b| b.error.clone())
                .unwrap_or_default();
            Some(format!(
                "{} block(s) failed (first: {first}), so the merge was skipped",
                failed.len()
            ))
        };
        chapters.push(ChapterVerdict {
            chapter,
            synthesized_chunks: synthesized,
            failed_chunks: failed.len(),
            merged: file.is_some(),
            merged_file: file.map(|p| p.to_string_lossy().to_string()),
            reason,
        });
    }

    let merged = chapters.iter().filter(|c| c.merged).count();
    let not_merged = chapters.len() - merged;
    let state_name = if not_merged == 0 {
        "complete"
    } else {
        "incomplete"
    };
    let advice = if not_merged == 0 {
        "Every chapter produced its audio.".to_string()
    } else {
        NEXT_STEPS.to_string()
    };

    Verdict {
        state: state_name.to_string(),
        chapters,
        failed_blocks,
        merged,
        not_merged,
        advice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::{FailedChunk, RecoveryState};

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("abg-verdict-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn state(dir: &Path, done: &[usize], failed: &[usize]) {
        let mut s = RecoveryState::default();
        s.done.insert("Canto I".into(), done.to_vec());
        s.failed.insert(
            "Canto I".into(),
            failed
                .iter()
                .map(|i| FailedChunk {
                    chunk_index: *i,
                    text: "testo".into(),
                    error: "the engine closed early".into(),
                })
                .collect(),
        );
        s.save(dir).unwrap();
    }

    #[test]
    fn a_chapter_without_its_file_is_not_merged_and_says_why() {
        let d = dir("incomplete");
        state(&d, &[0, 1, 2], &[3]);
        let verdict = build(&d);
        assert_eq!(verdict.state, "incomplete");
        assert_eq!(verdict.merged, 0);
        assert_eq!(verdict.not_merged, 1);
        let chapter = &verdict.chapters[0];
        assert!(!chapter.merged);
        assert_eq!(chapter.failed_chunks, 1);
        assert_eq!(chapter.synthesized_chunks, 3);
        let reason = chapter.reason.as_deref().unwrap_or_default();
        assert!(reason.contains("1 block(s) failed"), "{reason}");
        assert!(reason.contains("the engine closed early"), "{reason}");
        assert_eq!(verdict.failed_blocks.len(), 1);
        assert_eq!(verdict.failed_blocks[0].chunk_index, 3);
        // The advice must not read as "it fixes itself".
        assert!(verdict.advice.contains("Ask the user"), "{}", verdict.advice);
        assert!(verdict.advice.contains("recover action=retry"), "{}", verdict.advice);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_chapter_with_its_file_counts_as_merged() {
        let d = dir("complete");
        state(&d, &[0, 1], &[]);
        std::fs::write(d.join("Canto_I.mp3"), b"x").unwrap();
        let verdict = build(&d);
        assert_eq!(verdict.state, "complete");
        assert_eq!(verdict.merged, 1);
        assert_eq!(verdict.not_merged, 0);
        assert!(verdict.chapters[0].merged);
        assert!(verdict.chapters[0].merged_file.is_some());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn blocks_without_a_merge_point_at_the_merge_step() {
        let d = dir("needs-merge");
        state(&d, &[0, 1, 2], &[]);
        let verdict = build(&d);
        assert_eq!(verdict.state, "incomplete");
        let reason = verdict.chapters[0].reason.as_deref().unwrap_or_default();
        assert!(reason.contains("recover action=merge"), "{reason}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_folder_without_a_record_but_with_audio_is_a_finished_job() {
        let d = dir("norecord");
        std::fs::write(d.join("Canto_I.wav"), b"x").unwrap();
        let verdict = build(&d);
        assert_eq!(verdict.state, "complete");
        assert_eq!(verdict.merged, 1);
        assert!(verdict.failed_blocks.is_empty());
        assert!(verdict.advice.contains("Nothing to retry"), "{}", verdict.advice);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn an_empty_folder_without_a_record_is_unknown() {
        let d = dir("empty");
        let verdict = build(&d);
        assert_eq!(verdict.state, "unknown");
        assert_eq!(verdict.merged, 0);
        assert!(verdict.advice.contains("nothing to report"), "{}", verdict.advice);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn the_summary_names_the_chapter_and_never_promises_a_retry() {
        let d = dir("summary");
        state(&d, &[0], &[1]);
        let verdict = build(&d);
        let text = verdict.summary();
        assert!(text.contains("NOT MERGED: Canto I"), "{text}");
        assert!(text.contains("Nothing is retried automatically"), "{text}");
        std::fs::remove_dir_all(&d).ok();
    }
}