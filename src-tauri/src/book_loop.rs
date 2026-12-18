//! The shared book-generation loop: chapter selection, recovery state, cast
//! segments, per-chunk rate guard, levelling and merge.
//!
//! Each engine keeps what belongs to it through `BookEngine`: preparation,
//! the per-piece request, synthesis and the few differences in reporting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use tracing::warn;

use crate::base_plugin::SynthesizeRequest;
use crate::direction::{Direction, Plan, Segment};
use crate::input::Chapter;
use crate::recovery::{RecoveryMeta, RecoveryState};

pub type Progress = Option<Box<dyn FnMut(&str) + Send>>;

/// The book-level inputs of a generation.
pub struct BookSpec<'a> {
    pub epub_path: &'a Path,
    pub output_dir: &'a Path,
    pub max_words: usize,
    pub max_chars: usize,
    pub ffmpeg: Option<&'a Path>,
    pub voice: Option<&'a str>,
    pub language: Option<&'a str>,
    pub reference_audio: Option<&'a str>,
    pub only: Option<&'a [String]>,
}

/// What a piece may read while its request is built.
pub struct PieceCtx<'a> {
    pub spec: &'a BookSpec<'a>,
    pub cast: Option<&'a Plan>,
    pub extra: &'a HashMap<String, String>,
}

/// One piece of a chapter, before the engine turns it into a request.
pub struct WorkPiece {
    pub text: String,
    pub speaker: Option<String>,
    /// Engine-specific per-segment payload (instruction, description, profile,
    /// raw controls). The loop carries it; the engine decides what it means.
    pub payload: Option<String>,
    /// Direction recorded in the piece list for this piece.
    pub direction: Option<Direction>,
}

pub trait BookEngine {
    fn engine_id(&self) -> &str;

    /// Engine-specific preparation after the chapters are extracted: reference
    /// preflight, seed, profile, starting the engine. It may emit progress
    /// messages and adjust `extra`.
    fn prepare(
        &mut self,
        spec: &BookSpec<'_>,
        extra: &mut HashMap<String, String>,
        progress: &mut Progress,
    ) -> Result<()>;

    fn recovery_meta(&self, spec: &BookSpec<'_>, extra: &HashMap<String, String>) -> RecoveryMeta;

    /// Max chars per chunk actually used by this engine (Zonos clamps it to
    /// its frame ceiling).
    fn max_chars(&self, requested: usize) -> usize {
        requested
    }

    fn announces_extracted(&self) -> bool {
        true
    }

    fn announces_chapter_done(&self) -> bool {
        true
    }

    fn plan_chapter(
        &mut self,
        chapter: &Chapter,
        cast: Option<&Plan>,
        extra: &HashMap<String, String>,
        max_words: usize,
        max_chars: usize,
        language: Option<&str>,
        progress: &mut Progress,
    ) -> Result<Vec<WorkPiece>>;

    fn build_request(
        &mut self,
        piece: &WorkPiece,
        wav_path: &Path,
        ctx: &PieceCtx<'_>,
        progress: &mut Progress,
    ) -> Result<SynthesizeRequest>;

    fn synthesize(&mut self, request: &SynthesizeRequest) -> Result<()>;

    /// Engine-specific failure check after a successful synthesis (Zonos
    /// truncation). Returns the reason to mark the block failed.
    fn extra_failure(&mut self, _piece: &WorkPiece, _wav_path: &Path) -> Option<String> {
        None
    }

    /// Level the chapter's blocks and merge them. The default matches every
    /// block to the book target and reports merge errors without aborting.
    fn finish_chapter(
        &mut self,
        wavs: &[PathBuf],
        loudness_target: f64,
        output_dir: &Path,
        chapter_title: &str,
        ffmpeg: Option<&Path>,
        progress: &mut Progress,
    ) -> Result<()> {
        crate::loudness::match_chapter_blocks(wavs, loudness_target, progress);
        merge_chapter_files(wavs, output_dir, chapter_title, ffmpeg, progress);
        Ok(())
    }

    fn final_message(&self, done: usize, failed: usize, total: usize) -> String {
        format!("Done: {done} chunks synthesized, {failed} failed across {total} chapters")
    }

    /// Engine teardown after the loop (stopping persistent servers, unloading).
    fn finish(&mut self) {}
}

pub fn say(progress: &mut Progress, msg: &str) {
    if let Some(cb) = progress.as_deref_mut() {
        cb(msg);
    }
}

/// Keep the chapters chosen by `only` (None/empty = all).
pub fn select_chapters(chapters: Vec<Chapter>, only: Option<&[String]>) -> Result<Vec<Chapter>> {
    let chapters: Vec<Chapter> = match only {
        Some(titles) if !titles.is_empty() => chapters
            .into_iter()
            .filter(|c| titles.iter().any(|t| t == &c.title))
            .collect(),
        _ => chapters,
    };
    if chapters.is_empty() {
        anyhow::bail!("no chapters left after applying the chapter selection");
    }
    Ok(chapters)
}

/// The cast segments of a chapter, with the fallback to the whole chapter when
/// the marks cut nothing.
pub fn cast_segments(chapter_text: &str, cast: &Plan, chapter_title: &str) -> Vec<Segment> {
    let cut = crate::direction::segments(
        chapter_text,
        cast.marks_for(chapter_title),
        &cast.default_speaker,
    );
    if cut.is_empty() {
        vec![Segment {
            text: chapter_text.to_string(),
            speaker: cast.default_speaker.clone(),
            direction: None,
        }]
    } else {
        cut
    }
}

/// The default chunking of a chapter for one speaker.
pub fn plain_chunks(
    chapter_text: &str,
    max_words: usize,
    max_chars: usize,
    language: Option<&str>,
) -> Vec<String> {
    crate::chunker::chunk_text(chapter_text, max_words, max_chars, language)
}

/// Match every block of the chapter to the book target, then merge; a merge
/// error is reported in the progress and does not abort the book.
pub fn merge_chapter_files(
    wavs: &[PathBuf],
    output_dir: &Path,
    chapter_title: &str,
    ffmpeg: Option<&Path>,
    progress: &mut Progress,
) {
    let base = crate::utils::sanitize_filename(chapter_title);
    match crate::merger::merge_chapter(wavs, output_dir, &base, ffmpeg) {
        Ok(path) => say(
            progress,
            &format!("Merged {} chunk(s) into {}", wavs.len(), path.display()),
        ),
        Err(e) => {
            warn!("merge failed for {chapter_title}: {e:#}");
            say(
                progress,
                &format!("ERROR: merge failed for {chapter_title}: {e}"),
            );
        }
    }
}

/// Run the book generation loop for one engine.
pub fn run_book<E: BookEngine>(
    engine: &mut E,
    spec: &BookSpec<'_>,
    initial_extra: &HashMap<String, String>,
    mut progress: Progress,
) -> Result<usize> {
    say(&mut progress, "Reading EPUB...");
    if spec.ffmpeg.is_none() {
        say(
            &mut progress,
            "ffmpeg not found — chapters will be saved as WAV with the fallback merger.",
        );
    }
    let chapters = select_chapters(crate::input::extract_chapters_from(spec.epub_path)?, spec.only)?;
    let total_chapters = chapters.len();

    let mut extra = initial_extra.clone();
    engine.prepare(spec, &mut extra, &mut progress)?;
    let max_chars = engine.max_chars(spec.max_chars);

    std::fs::create_dir_all(spec.output_dir)?;
    let recovery_path = spec.output_dir.join("failed_chunks.json");
    if engine.announces_extracted() {
        say(
            &mut progress,
            &format!("Extracted {total_chapters} chapters"),
        );
    }

    let mut recovery_state = RecoveryState::load(spec.output_dir).unwrap_or_default();
    let chunking_changed = recovery_state.reset_if_chunking_changed();
    recovery_state.set_meta(engine.recovery_meta(spec, &extra));
    // Persist immediately so the retry commands can resolve the engine even
    // if the very first chapter fails or is stopped.
    let _ = recovery_state.save(spec.output_dir);
    if chunking_changed {
        say(
            &mut progress,
            "Text extraction/chunking changed: previous chunk records were discarded, the book will be re-synthesized.",
        );
    }

    // The book's level: one value for the whole book, written once and reused by
    // every engine, so a job resumed later does not move.
    let loudness_target = crate::audio_profile::loudness_target_for(spec.output_dir, engine.engine_id());
    // The cast, if this book has one: read once, and every chapter cut at its
    // marks. Without a cast nothing below changes: one voice, as always.
    let plan = crate::direction::load_plan(
        spec.output_dir,
        &crate::config::paths::reference_voices_dir(),
    )
    .ok()
    .flatten();
    if let Some(p) = plan.as_ref() {
        say(
            &mut progress,
            &format!(
                "Cast found: {} characters, default speaker '{}'",
                p.speakers.len(),
                p.default_speaker
            ),
        );
    }

    let mut done_count = 0usize;
    let mut failed_count = 0usize;
    let mut rate_guard = crate::audio_check::RateGuard::new();

    for (i, chapter) in chapters.iter().enumerate() {
        if crate::commands::is_stop_requested() {
            say(&mut progress, "STOP requested — saving recovery state and exiting.");
            break;
        }
        let chapter_dir = spec.output_dir.join(crate::utils::sanitize_filename(&chapter.title));
        std::fs::create_dir_all(&chapter_dir)?;

        let work = engine.plan_chapter(
            chapter,
            plan.as_ref(),
            &extra,
            spec.max_words,
            max_chars,
            spec.language,
            &mut progress,
        )?;
        say(
            &mut progress,
            &format!(
                "Chapter {}/{}: {} ({} chunks)",
                i + 1,
                total_chapters,
                chapter.title,
                work.len()
            ),
        );

        let mut pieces = crate::direction::PieceList {
            version: crate::direction::CURRENT_VERSION,
            chapter: chapter.title.clone(),
            pieces: Vec::new(),
        };
        let mut wavs = Vec::with_capacity(work.len());
        for (j, piece) in work.iter().enumerate() {
            if crate::commands::is_stop_requested() {
                say(&mut progress, "STOP requested — saving recovery state and exiting.");
                break;
            }
            let wav_path = chapter_dir.join(format!("chunk_{:04}.wav", j + 1));
            if recovery_state.is_done(&chapter.title, j) && wav_path.exists() {
                if let Some(secs) = crate::audio_check::wav_duration_seconds(&wav_path) {
                    let _ = rate_guard.observe(piece.text.chars().count(), secs);
                }
                wavs.push(wav_path);
                continue;
            }

            let ctx = PieceCtx {
                spec,
                cast: plan.as_ref(),
                extra: &extra,
            };
            let request = engine.build_request(piece, &wav_path, &ctx, &mut progress)?;
            pieces.pieces.push(crate::direction::Piece {
                index: j,
                speaker: piece.speaker.clone().unwrap_or_default(),
                engine: None,
                direction: piece.direction.clone(),
                chars: piece.text.chars().count(),
                file: wav_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string()),
            });
            match engine.synthesize(&request) {
                Ok(()) => {
                    let failure = engine.extra_failure(piece, &wav_path).or_else(|| {
                        crate::audio_check::wav_duration_seconds(&wav_path).and_then(|secs| {
                            rate_guard.observe(piece.text.chars().count(), secs)
                        })
                    });
                    if let Some(reason) = failure {
                        failed_count += 1;
                        warn!("chunk {}/{} looks incomplete: {reason}", j + 1, work.len());
                        say(
                            &mut progress,
                            &format!(
                                "WARN: chunk {}/{} looks incomplete ({reason}). Retry it in Error Recovery.",
                                j + 1,
                                work.len()
                            ),
                        );
                        recovery_state.mark_failed(&chapter.title, j, &piece.text, &reason);
                    } else {
                        recovery_state.mark_done(&chapter.title, j);
                        wavs.push(wav_path);
                        done_count += 1;
                    }
                }
                Err(e) => {
                    failed_count += 1;
                    warn!("chunk {}/{} failed: {e:#}", j + 1, work.len());
                    let first_line = e.to_string();
                    say(
                        &mut progress,
                        &format!(
                            "WARN: chunk {}/{} failed: {}",
                            j + 1,
                            work.len(),
                            first_line.lines().next().unwrap_or(&first_line)
                        ),
                    );
                    recovery_state.mark_failed(&chapter.title, j, &piece.text, &format!("{e:#}"));
                }
            }
        }

        // The piece list is written chapter by chapter: it is what lets a retry
        // reproduce the same voice and direction for this block.
        if plan.is_some() {
            if let Err(e) = crate::direction::save_pieces(spec.output_dir, &pieces) {
                warn!("cannot write the piece list for '{}': {e:#}", chapter.title);
            }
        }

        let chapter_failed = recovery_state
            .failed
            .get(&chapter.title)
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        if chapter_failed {
            let n = recovery_state
                .failed
                .get(&chapter.title)
                .map(|v| v.len())
                .unwrap_or(0);
            say(
                &mut progress,
                &format!(
                    "Merge skipped for '{}': {n} chunk(s) failed. Retry them in Error Recovery, then use Merge All Chunks.",
                    chapter.title
                ),
            );
        } else if !wavs.is_empty() {
            engine.finish_chapter(
                &wavs,
                loudness_target,
                spec.output_dir,
                &chapter.title,
                spec.ffmpeg,
                &mut progress,
            )?;
        }

        let _ = std::fs::write(
            &recovery_path,
            serde_json::to_string_pretty(&recovery_state).unwrap_or_else(|_| "{}".to_string()),
        );
        if engine.announces_chapter_done() {
            say(
                &mut progress,
                &format!("Chapter {}/{} done", i + 1, total_chapters),
            );
        }
    }

    engine.finish();
    let final_message = engine.final_message(done_count, failed_count, total_chapters);
    say(&mut progress, &final_message);
    Ok(done_count)
}

#[cfg(all(test, feature = "local-tests"))]
#[path = "../../AudiobookGenerator-Tests/rust/book_loop_tests.rs"]
mod tests;
