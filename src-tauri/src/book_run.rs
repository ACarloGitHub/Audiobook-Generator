//! Book generation across engines: every block goes to the engine of whoever
//! speaks it, in reading order.
//!
//! A book whose cast asks for the book engine only keeps the engine's own
//! loop (each plugin's `synthesize_book`): nothing changes there. This module
//! is the mixed case: a character names a different engine, so a chapter may
//! alternate between engines, and the chapter is still merged in reading order.
//!
//! The validation rules of `direction.rs` already hold per character; here we
//! only route the blocks and build each block's request in its own engine's
//! terms (the same keys the retry path uses through `PieceVoice::apply_to`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use futures::executor::block_on;
use tracing::{info, warn};

use crate::base_plugin::{BaseTTSPlugin, EngineHandle, SynthesizeRequest};
use crate::direction::{self, Direction, PieceVoice, Plan};

/// One block of a chapter, with the engine that must speak it.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedPiece {
    pub text: String,
    pub speaker: Option<String>,
    pub engine: String,
    pub direction: Option<Direction>,
}

/// Cut a chapter at its marks and into blocks, tagging every block with the
/// engine of its speaker. Without a cast this is the plain chunking the
/// engines have always done, tagged with the book engine.
pub fn plan_chapter(
    plan: Option<&Plan>,
    chapter_title: &str,
    chapter_text: &str,
    book_engine: &str,
    max_words: usize,
    max_chars: usize,
    language: Option<&str>,
) -> Vec<PlannedPiece> {
    let Some(plan) = plan else {
        return crate::chunker::chunk_text(chapter_text, max_words, max_chars, language)
            .into_iter()
            .map(|text| PlannedPiece {
                text,
                speaker: None,
                engine: book_engine.to_string(),
                direction: None,
            })
            .collect();
    };
    let cut = crate::direction::segments(
        chapter_text,
        plan.marks_for(chapter_title),
        &plan.default_speaker,
    );
    let cut = if cut.is_empty() {
        vec![crate::direction::Segment {
            text: chapter_text.to_string(),
            speaker: plan.default_speaker.clone(),
            direction: None,
        }]
    } else {
        cut
    };
    let mut out = Vec::new();
    for segment in cut {
        let speaker = plan.speaker(&segment.speaker);
        let chosen = segment
            .direction
            .clone()
            .or_else(|| speaker.and_then(|s| s.direction.clone()));
        let engine = speaker
            .and_then(|s| s.engine.clone())
            .unwrap_or_else(|| book_engine.to_string());
        for text in crate::chunker::chunk_text(&segment.text, max_words, max_chars, language) {
            out.push(PlannedPiece {
                text,
                speaker: Some(segment.speaker.clone()),
                engine: engine.clone(),
                direction: chosen.clone(),
            });
        }
    }
    out
}

/// Book-level voice settings (for the book engine) passed down to the request
/// builder.
pub struct SessionVoice<'a> {
    pub voice: Option<&'a str>,
    pub reference: Option<&'a str>,
    pub language: Option<&'a str>,
    pub extra: &'a HashMap<String, String>,
}

fn steer_payload(direction: Option<&Direction>) -> Option<String> {
    direction.and_then(|direction| {
        let mut payload = serde_json::Map::new();
        if let Some(controls) = direction.controls.as_ref() {
            for (k, v) in controls {
                payload.insert(k.clone(), v.clone());
            }
        }
        if let Some(accents) = direction.accents.as_ref() {
            for (k, v) in accents {
                payload.insert(k.clone(), v.clone());
            }
        }
        if payload.is_empty() {
            None
        } else {
            Some(serde_json::Value::Object(payload).to_string())
        }
    })
}

fn new_seed() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(42);
    (((nanos ^ (nanos >> 32)) % 9_999_999) + 1).to_string()
}

/// The request one block needs: the voice and parameters of its character's
/// engine, in that engine's own keys. A character that names its own engine
/// takes its own `params` (never the book engine's parameters); a character
/// that falls back to the book engine takes the session's.
pub fn piece_request(
    piece: &PlannedPiece,
    plan: &Plan,
    wav: &Path,
    book_engine: &str,
    session: &SessionVoice<'_>,
    auto_seeds: &mut HashMap<String, String>,
) -> SynthesizeRequest {
    let engine = piece.engine.as_str();
    let speaker = piece.speaker.as_deref().and_then(|id| plan.speaker(id));
    let own_engine = engine != book_engine;

    let direction = piece
        .direction
        .clone()
        .or_else(|| speaker.and_then(|s| s.direction.clone()));

    // Base extra: the character's own parameters for its own engine, the
    // session's parameters for the book engine.
    let mut extra: HashMap<String, String> = if own_engine {
        speaker.and_then(|s| s.params.clone()).unwrap_or_default()
    } else {
        session.extra.clone()
    };

    // Book-wide instruction fallback, only where the single-engine loops apply
    // it: Qwen Voice Design and VoxCPM2 Voice Design.
    let book_wide_instruction = if own_engine {
        None
    } else if direction::is_qwen(engine) && direction::is_voice_design(engine) {
        extra.get("instruct").cloned().filter(|t| !t.trim().is_empty())
    } else if direction::is_voxcpm2(engine)
        && extra.get("voice_mode").map(|m| m.trim() == "design").unwrap_or(false)
    {
        extra.get("voice_description").cloned().filter(|t| !t.trim().is_empty())
    } else {
        None
    };

    let mut instruct = direction
        .as_ref()
        .and_then(|d| d.instruct.clone())
        .filter(|t| !t.trim().is_empty());
    if instruct.is_none() {
        instruct = book_wide_instruction;
    }
    let steer = steer_payload(direction.as_ref());

    let mut voice = speaker.and_then(|s| s.voice.clone());
    let mut reference = speaker.and_then(|s| s.reference_audio.clone());
    let transcript = speaker.and_then(|s| s.transcript.clone());

    // The session's single voice is a fallback only for the engine it was set for.
    if !own_engine {
        if voice.is_none() {
            voice = session.voice.map(str::to_string);
        }
        if reference.is_none() {
            reference = session.reference.map(str::to_string);
        }
    }

    // Mode rules: a preset voice and a reference clip never travel together.
    if direction::is_qwen(engine) {
        if direction::is_voice_clone(engine) {
            // Base clones a clip and knows no presets.
            voice = None;
            if reference.is_none() && !own_engine {
                reference = session.reference.map(str::to_string);
            }
        } else if direction::is_custom_voice(engine) {
            reference = None;
        } else if direction::is_voice_design(engine) {
            voice = None;
            reference = None;
        }
    } else if direction::is_voxcpm2(engine) {
        let design_mode = extra
            .get("voice_mode")
            .map(|m| m.trim() == "design")
            .unwrap_or(false);
        if design_mode {
            reference = None;
        } else if own_engine && reference.is_none() && instruct.is_some() {
            // A description and no clip on its own engine means Voice Design.
            extra.insert("voice_mode".into(), "design".into());
            reference = None;
        }
    } else if direction::is_audio8(engine) {
        voice = None;
    } else if direction::is_outetts(engine) {
        // OuteTTS reads a speaker profile by name and ignores a clip.
        reference = None;
    }

    let pv = PieceVoice {
        engine: Some(engine.to_string()),
        params: None,
        language: None,
        voice: voice.clone(),
        reference_audio: reference.clone(),
        transcript: transcript.clone(),
        steer,
        instruct,
    };
    pv.apply_to(&mut extra, engine, session.reference);

    // VoxCPM2 and Audio8: one seed per engine for the whole book unless the
    // character (or the session) already carries one.
    if direction::is_voxcpm2(engine) || direction::is_audio8(engine) {
        let missing = extra
            .get("seed")
            .map(|s| s.trim().is_empty() || s.trim() == "-1")
            .unwrap_or(true);
        if missing {
            let seed = auto_seeds
                .entry(engine.to_string())
                .or_insert_with(new_seed)
                .clone();
            extra.insert("seed".into(), seed);
        }
    }

    let language = speaker
        .and_then(|s| s.language.clone())
        .or_else(|| session.language.map(str::to_string));

    SynthesizeRequest {
        text: piece.text.clone(),
        output_path: wav.to_string_lossy().to_string(),
        reference_audio: reference,
        language,
        voice,
        extra,
    }
}

/// Everything one mixed-engine run needs.
pub struct MixedRun<'a> {
    pub epub_path: &'a Path,
    pub output_dir: &'a Path,
    pub max_words: usize,
    pub max_chars: usize,
    pub ffmpeg: Option<&'a Path>,
    pub book_engine: &'a str,
    pub voice: Option<&'a str>,
    pub language: Option<&'a str>,
    pub reference_audio: Option<&'a str>,
    pub extra: &'a HashMap<String, String>,
    pub only: Option<&'a [String]>,
    pub progress: Option<Box<dyn FnMut(&str) + Send>>,
    pub make_plugin: &'a (dyn Fn(&str) -> Option<Arc<dyn BaseTTSPlugin>> + Send + Sync),
}

/// Run a book whose cast mixes engines. Same book-level behaviour as the
/// single-engine loops: recovery state, piece list, loudness, merge in reading
/// order, Stop, progress lines.
pub fn synthesize_book(run: MixedRun<'_>) -> Result<usize> {
    let MixedRun {
        epub_path,
        output_dir,
        max_words,
        max_chars,
        ffmpeg,
        book_engine,
        voice,
        language,
        reference_audio,
        extra,
        only,
        mut progress,
        make_plugin,
    } = run;

    if let Some(cb) = progress.as_deref_mut() {
        cb("Reading EPUB...");
    }
    if ffmpeg.is_none() {
        if let Some(cb) = progress.as_deref_mut() {
            cb("ffmpeg not found — chapters will be saved as WAV with the fallback merger.");
        }
    }

    let chapters = crate::input::extract_chapters_from(epub_path)?;
    let chapters: Vec<_> = match only {
        Some(titles) if !titles.is_empty() => chapters
            .into_iter()
            .filter(|c| titles.iter().any(|t| t == &c.title))
            .collect(),
        _ => chapters,
    };
    if chapters.is_empty() {
        anyhow::bail!("no chapters left after applying the chapter selection");
    }
    let total_chapters = chapters.len();

    let plan = crate::direction::load_plan(output_dir, &crate::config::paths::reference_voices_dir())?
        .context("a generation across engines needs the book's cast")?;
    if let Some(cb) = progress.as_deref_mut() {
        cb(&format!(
            "Cast found: {} characters, default speaker '{}'",
            plan.speakers.len(),
            plan.default_speaker
        ));
    }
    let loudness_target = crate::audio_profile::loudness_target_for(output_dir, book_engine);

    // Plan every chapter first: the engines needed are known before loading.
    let planned: Vec<Vec<PlannedPiece>> = chapters
        .iter()
        .map(|c| {
            plan_chapter(
                Some(&plan),
                &c.title,
                &c.text,
                book_engine,
                max_words,
                max_chars,
                language,
            )
        })
        .collect();
    let mut engines: Vec<String> = Vec::new();
    for piece in planned.iter().flatten() {
        if !engines.contains(&piece.engine) {
            engines.push(piece.engine.clone());
        }
    }
    if let Some(cb) = progress.as_deref_mut() {
        cb(&format!("Engines for this book: {}", engines.join(", ")));
    }

    std::fs::create_dir_all(output_dir)?;
    let mut recovery_state = crate::recovery::RecoveryState::load(output_dir).unwrap_or_default();
    let chunking_changed = recovery_state.reset_if_chunking_changed();
    recovery_state.set_meta(crate::recovery::RecoveryMeta {
        engine_id: Some(book_engine.to_string()),
        reference_audio: reference_audio.map(str::to_string),
        voice: voice.map(str::to_string),
        language: language.map(str::to_string),
        extra: extra.clone(),
        generated_at: Some(crate::recovery::now_stamp()),
        chunker_version: crate::recovery::CURRENT_CHUNKER_VERSION,
    });
    recovery_state.save(output_dir)?;
    if chunking_changed {
        if let Some(cb) = progress.as_deref_mut() {
            cb("Text extraction/chunking changed: previous chunk records were discarded, the book will be re-synthesized.");
        }
    }

    // One live plugin per engine for the whole book (the persistent servers,
    // OuteTTS and ZONOS3-Mini, stay loaded until the end).
    let mut live: Vec<(String, Arc<dyn BaseTTSPlugin>, EngineHandle)> = Vec::new();
    for engine in &engines {
        match make_plugin(engine) {
            Some(plugin) => {
                let handle = block_on(plugin.load_model(engine))
                    .with_context(|| format!("loading engine '{engine}'"))?;
                live.push((engine.clone(), plugin, handle));
            }
            None => {
                anyhow::bail!(
                    "engine '{engine}' is needed by the cast but is not installed, or its model files are missing"
                );
            }
        }
    }

    let session = SessionVoice {
        voice,
        reference: reference_audio,
        language,
        extra,
    };
    let mut auto_seeds: HashMap<String, String> = HashMap::new();
    let mut done_count = 0usize;
    let mut failed_count = 0usize;
    let mut rate_guard = crate::audio_check::RateGuard::new();

    for (i, chapter) in chapters.iter().enumerate() {
        if crate::commands::is_stop_requested() {
            if let Some(cb) = progress.as_deref_mut() {
                cb("STOP requested — saving recovery state and exiting.");
            }
            break;
        }
        let chapter_dir = output_dir.join(crate::utils::sanitize_filename(&chapter.title));
        std::fs::create_dir_all(&chapter_dir)?;
        let work = &planned[i];
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!(
                "Chapter {}/{}: {} ({} chunks)",
                i + 1,
                total_chapters,
                chapter.title,
                work.len()
            ));
        }

        let mut pieces = crate::direction::PieceList {
            version: crate::direction::CURRENT_VERSION,
            chapter: chapter.title.clone(),
            pieces: Vec::new(),
        };
        let mut wavs = Vec::with_capacity(work.len());
        for (j, piece) in work.iter().enumerate() {
            if crate::commands::is_stop_requested() {
                if let Some(cb) = progress.as_deref_mut() {
                    cb("STOP requested — saving recovery state and exiting.");
                }
                break;
            }
            let wav_path = chapter_dir.join(format!("chunk_{:04}.wav", j + 1));
            // Recorded before synthesis: a block that fails must still be
            // retried with its own engine and voice.
            pieces.pieces.push(crate::direction::Piece {
                index: j,
                speaker: piece.speaker.clone().unwrap_or_default(),
                engine: Some(piece.engine.clone()),
                direction: piece.direction.clone(),
                chars: piece.text.chars().count(),
                file: wav_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string()),
            });
            if recovery_state.is_done(&chapter.title, j) && wav_path.exists() {
                if let Some(secs) = crate::audio_check::wav_duration_seconds(&wav_path) {
                    let _ = rate_guard.observe(piece.text.chars().count(), secs);
                }
                wavs.push(wav_path);
                continue;
            }
            let (_, plugin, handle) = live
                .iter()
                .find(|(e, _, _)| e == &piece.engine)
                .with_context(|| format!("no live plugin for engine '{}'", piece.engine))?;
            let request = piece_request(
                piece,
                &plan,
                &wav_path,
                book_engine,
                &session,
                &mut auto_seeds,
            );
            match block_on(plugin.synthesize(handle, &request)) {
                Ok(()) => {
                    let suspicion = crate::audio_check::wav_duration_seconds(&wav_path)
                        .and_then(|secs| {
                            rate_guard.observe(piece.text.chars().count(), secs)
                        });
                    if let Some(reason) = suspicion {
                        failed_count += 1;
                        warn!("chunk {}/{} looks incomplete: {reason}", j + 1, work.len());
                        if let Some(cb) = progress.as_deref_mut() {
                            cb(&format!(
                                "WARN: chunk {}/{} looks incomplete ({reason}). Retry it in Error Recovery.",
                                j + 1,
                                work.len()
                            ));
                        }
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
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!(
                            "WARN: chunk {}/{} failed: {}",
                            j + 1,
                            work.len(),
                            e.to_string().lines().next().unwrap_or(&e.to_string())
                        ));
                    }
                    recovery_state.mark_failed(&chapter.title, j, &piece.text, &format!("{e:#}"));
                }
            }
        }

        if let Err(e) = crate::direction::save_pieces(output_dir, &pieces) {
            warn!("cannot write the piece list for '{}': {e:#}", chapter.title);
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
            if let Some(cb) = progress.as_deref_mut() {
                cb(&format!(
                    "Merge skipped for '{}': {n} chunk(s) failed. Retry them in Error Recovery, then use Merge All Chunks.",
                    chapter.title
                ));
            }
        } else if !wavs.is_empty() {
            crate::loudness::match_chapter_blocks(&wavs, loudness_target, &mut progress);
            let base = crate::utils::sanitize_filename(&chapter.title);
            match crate::merger::merge_chapter(&wavs, output_dir, &base, ffmpeg) {
                Ok(path) => {
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!(
                            "Merged {} chunk(s) into {}",
                            wavs.len(),
                            path.display()
                        ));
                    }
                }
                Err(e) => {
                    warn!("merge failed for {}: {e:#}", chapter.title);
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!("ERROR: merge failed for {}: {}", chapter.title, e));
                    }
                }
            }
        }

        recovery_state.save(output_dir)?;
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!("Chapter {}/{} done", i + 1, total_chapters));
        }
    }

    for (engine, plugin, handle) in &live {
        if let Err(e) = block_on(plugin.unload(handle)) {
            warn!("cannot unload '{engine}': {e:#}");
        }
    }

    info!(
        "mixed-engine run finished: {done_count} chunks synthesized, {failed_count} failed across {total_chapters} chapters"
    );
    if let Some(cb) = progress.as_deref_mut() {
        cb(&format!(
            "Done: {done_count} chunks synthesized, {failed_count} failed across {total_chapters} chapters"
        ));
    }
    Ok(done_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direction::{CastMember, CastFile, ChapterMarks, Mark, Meta, Speaker};

    fn two_engine_plan() -> Plan {
        let mut speakers = HashMap::new();
        speakers.insert(
            "narratore".to_string(),
            Speaker {
                id: "narratore".into(),
                engine: Some("ZONOS3-Mini".into()),
                language: None,
                params: None,
                voice: Some("Ginevra_it_F_1".into()),
                reference_audio: None,
                transcript: None,
                direction: None,
            },
        );
        speakers.insert(
            "marta".to_string(),
            Speaker {
                id: "marta".into(),
                engine: Some("Qwen3-TTS-12Hz-0.6B-CustomVoice".into()),
                language: Some("Italian".into()),
                params: Some(HashMap::from([(
                    "temperature".to_string(),
                    "0.4".to_string(),
                )])),
                voice: Some("Serena".into()),
                reference_audio: None,
                transcript: None,
                direction: Some(Direction {
                    instruct: Some("Read slowly.".into()),
                    ..Direction::default()
                }),
            },
        );
        let mut chapters = HashMap::new();
        chapters.insert(
            "Canto I".to_string(),
            vec![Mark {
                chapter: None,
                quote: "Disse Marta.".into(),
                occurrence: 1,
                speaker: Some("marta".into()),
                direction: None,
            }],
        );
        Plan {
            default_speaker: "narratore".into(),
            speakers,
            chapters,
        }
    }

    #[test]
    fn a_chapter_is_planned_in_reading_order_with_its_speakers_engines() {
        let plan = two_engine_plan();
        let text = "Prima il narratore. Disse Marta. Poi di nuovo il narratore.";
        let pieces = plan_chapter(Some(&plan), "Canto I", text, "ZONOS3-Mini", 1000, 1000, None);
        assert_eq!(pieces.len(), 3, "{pieces:?}");
        assert_eq!(pieces[0].speaker.as_deref(), Some("narratore"));
        assert_eq!(pieces[0].engine, "ZONOS3-Mini");
        assert_eq!(pieces[1].speaker.as_deref(), Some("marta"));
        assert_eq!(pieces[1].engine, "Qwen3-TTS-12Hz-0.6B-CustomVoice");
        assert_eq!(pieces[2].speaker.as_deref(), Some("narratore"));
        assert_eq!(pieces[2].engine, "ZONOS3-Mini");
        let rebuilt: String = pieces.iter().map(|p| p.text.clone()).collect();
        assert_eq!(rebuilt.trim_start().len() > 0, true);
        assert!(rebuilt.contains("Prima il narratore."));
        assert!(rebuilt.contains("Disse Marta."));
    }

    #[test]
    fn a_block_gets_the_character_engine_parameters_not_the_book_ones() {
        let plan = two_engine_plan();
        let pieces = plan_chapter(
            Some(&plan),
            "Canto I",
            "Prima. Disse Marta. Dopo.",
            "ZONOS3-Mini",
            1000,
            1000,
            None,
        );
        let marta = pieces
            .iter()
            .find(|p| p.speaker.as_deref() == Some("marta"))
            .expect("a piece for marta");
        // The session parameters belong to the book engine (Zonos) and must not
        // leak into the Qwen character.
        let session_extra = HashMap::from([
            ("steer".to_string(), "{\"gender\":2}".to_string()),
            ("temperature".to_string(), "1.0".to_string()),
        ]);
        let session = SessionVoice {
            voice: None,
            reference: None,
            language: Some("Italian"),
            extra: &session_extra,
        };
        let mut seeds = HashMap::new();
        let request = piece_request(
            marta,
            &plan,
            Path::new("chunk.wav"),
            "ZONOS3-Mini",
            &session,
            &mut seeds,
        );
        assert_eq!(request.voice.as_deref(), Some("Serena"));
        assert_eq!(request.reference_audio, None);
        assert_eq!(
            request.extra.get("instruct").map(String::as_str),
            Some("Read slowly.")
        );
        assert_eq!(
            request.extra.get("temperature").map(String::as_str),
            Some("0.4"),
            "the character's own parameters: {:?}",
            request.extra
        );
        assert!(
            request.extra.get("steer").is_none(),
            "the book engine's direction must not reach a Qwen block: {:?}",
            request.extra
        );
    }

    #[test]
    fn a_book_engine_block_keeps_the_session_voice_and_direction() {
        let plan = two_engine_plan();
        let pieces = plan_chapter(
            Some(&plan),
            "Canto I",
            "Prima il narratore. Disse Marta.",
            "ZONOS3-Mini",
            1000,
            1000,
            None,
        );
        let narrator = pieces
            .iter()
            .find(|p| p.speaker.as_deref() == Some("narratore"))
            .expect("a piece for the narrator");
        let session_extra = HashMap::from([("seed".to_string(), "7".to_string())]);
        let session = SessionVoice {
            voice: Some("Lorenzo_it_M_1"),
            reference: None,
            language: Some("Italian"),
            extra: &session_extra,
        };
        let mut seeds = HashMap::new();
        let request = piece_request(
            narrator,
            &plan,
            Path::new("chunk.wav"),
            "ZONOS3-Mini",
            &session,
            &mut seeds,
        );
        // The cast character's voice wins over the session voice.
        assert_eq!(request.voice.as_deref(), Some("Ginevra_it_F_1"));
        assert_eq!(request.language.as_deref(), Some("Italian"));
        assert_eq!(request.extra.get("seed").map(String::as_str), Some("7"));
    }

    /// The cast round-trips the new per-character settings through the file.
    #[test]
    fn a_cast_member_keeps_its_own_engine_and_parameters() {
        let cast = CastFile {
            version: 1,
            meta: Meta::default(),
            default_speaker: Some("narratore".into()),
            cast: vec![CastMember {
                id: "marta".into(),
                name: Some("Marta".into()),
                engine: Some("Qwen3-TTS-12Hz-0.6B-CustomVoice".into()),
                language: Some("Italian".into()),
                params: Some(HashMap::from([("temperature".into(), "0.4".into())])),
                color: Some("#c0504d".into()),
                role: Some("Protagonista".into()),
                description: None,
                notes: None,
                voice_set_by: Some("user".into()),
                candidates: None,
                voice_ref: None,
                voice: Some("Serena".into()),
                reference_audio: None,
                direction: None,
            }],
        };
        let dir = std::env::temp_dir().join(format!("abg-book-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        direction::save_cast(&dir, &cast).unwrap();
        let back = direction::load_cast(&dir).unwrap();
        assert_eq!(
            back.cast[0].engine.as_deref(),
            Some("Qwen3-TTS-12Hz-0.6B-CustomVoice")
        );
        assert_eq!(
            back.cast[0]
                .params
                .as_ref()
                .and_then(|p| p.get("temperature"))
                .map(String::as_str),
            Some("0.4")
        );
        assert_eq!(back.cast[0].color.as_deref(), Some("#c0504d"));
        assert_eq!(back.cast[0].role.as_deref(), Some("Protagonista"));
        assert_eq!(back.cast[0].voice_set_by.as_deref(), Some("user"));
        let _ = ChapterMarks {
            version: 1,
            chapter: "Canto I".into(),
            marks: vec![],
        };
        std::fs::remove_dir_all(&dir).ok();
    }
}
