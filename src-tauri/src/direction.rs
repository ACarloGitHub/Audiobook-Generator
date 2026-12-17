//! The marks file: who speaks, and how.
//!
//! An external agent reads the book through `abg-cli`, decides who speaks and
//! with which voice (and, where the engine allows it, with which direction), and
//! writes `<book_dir>/direction.json`. This module holds that model and the
//! validator; nothing here generates audio.
//!
//! Two rules decided for this project shape everything below:
//!   * marks are anchored to **quotations** of the extracted text, never to
//!     character positions, so they survive a re-extraction;
//!   * the direction is written **in the language of the engine the file was
//!     written for** (Zonos numeric controls, Qwen natural-language instruct,
//!     nothing at all on the engines that have no such control). A direction the
//!     engine cannot apply is an error, never a silent drop.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Folder inside the book folder holding the cast and the marks.
pub const CAST_DIR: &str = "cast";
/// The characters, written once.
pub const CAST_FILE: &str = "cast.json";
/// One file per chapter, so nothing grows to the size of the book.
pub const MARKS_DIR: &str = "marks";
/// Legacy single-file layout, still readable to migrate it.
pub const LEGACY_FILE: &str = "direction.json";
/// Bump when the on-disk shape changes in a way older files cannot express.
pub const CURRENT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectionDocument {
    pub version: u32,
    #[serde(default)]
    pub meta: Meta,
    #[serde(default)]
    pub cast: Vec<CastMember>,
    #[serde(default)]
    pub default_speaker: Option<String>,
    #[serde(default)]
    pub marks: Vec<Mark>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Meta {
    /// Variant the marks were written for, e.g. "ZONOS3-Mini".
    #[serde(default)]
    pub engine_id: Option<String>,
    /// Free-form stamp (seconds since epoch), informative only.
    #[serde(default)]
    pub created_at: Option<String>,
    /// Extraction/chunking generation the marks refer to.
    #[serde(default)]
    pub chunker_version: Option<u32>,
    /// Chapter lengths when the file was written, to notice a different edition.
    #[serde(default)]
    pub chapters: Vec<ChapterLength>,
    /// How far the reading/scansion got, so it can be resumed later.
    #[serde(default)]
    pub reading: Option<ReadingProgress>,
}

/// A free reminder of where the chapter-by-chapter reading arrived.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadingProgress {
    /// Chapter title the reading reached.
    #[serde(default)]
    pub chapter: Option<String>,
    /// Free note the agent leaves for itself about where it got to.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterLength {
    pub title: String,
    pub total_chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CastMember {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// TTS engine variant this character speaks with (e.g. "ZONOS3-Mini").
    /// Empty means the book's `meta.engine_id`, then the session engine.
    #[serde(default)]
    pub engine: Option<String>,
    /// Language passed to the engine for this character (empty = book language).
    #[serde(default)]
    pub language: Option<String>,
    /// Engine parameters for this character, same key/value form as the session's
    /// `extra`. Empty = the session's parameters when the engine matches.
    #[serde(default)]
    pub params: Option<std::collections::HashMap<String, String>>,
    /// Character sheet (filled by the agent while it reads): what the role is,
    /// a description of the voice/person, free notes, and the colour the UI
    /// uses to tell characters apart.
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    /// Who picked this character's voice: "user" (a decision the agent must
    /// not re-discuss) or "agent".
    #[serde(default)]
    pub voice_set_by: Option<String>,
    /// Id of an entry in the reusable voice archive. Resolved to `voice` or
    /// `reference_audio` before validation, so the archive stays the single
    /// place a voice is described and reused.
    #[serde(default)]
    pub voice_ref: Option<String>,
    /// Preset voice id the engine knows.
    #[serde(default)]
    pub voice: Option<String>,
    /// Path to a reference recording, for cloning engines.
    #[serde(default)]
    pub reference_audio: Option<String>,
    /// Default direction for this character; a mark may override it.
    #[serde(default)]
    pub direction: Option<Direction>,
    /// Voice proposals for this character (from an audition round): shown in the
    /// Characters panel under the character until the user chooses or removes them.
    #[serde(default)]
    pub candidates: Option<Vec<CastCandidate>>,
}

/// One voice proposal for a character: a preset, an archive voice or a clip,
/// with the audition sample and its measures.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CastCandidate {
    pub id: String,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default)]
    pub voice_ref: Option<String>,
    #[serde(default)]
    pub reference_audio: Option<String>,
    /// Audition sample file (full path).
    #[serde(default)]
    pub file: Option<String>,
    /// Short description of the proposal (words, not measured).
    #[serde(default)]
    pub note: Option<String>,
    /// Measures of the sample: seconds, chars_per_second, level, pitch.
    #[serde(default)]
    pub measures: Option<serde_json::Value>,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mark {
    /// Chapter title as returned by extraction.
    #[serde(default)]
    pub chapter: Option<String>,
    /// Exact text of the passage, as it appears in the extracted text.
    pub quote: String,
    /// Which occurrence of the quote (1 = first).
    #[serde(default = "first_occurrence")]
    pub occurrence: usize,
    #[serde(default)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub direction: Option<Direction>,
}

fn first_occurrence() -> usize {
    1
}

/// A direction expressed in one engine's own terms. Which field is legal
/// depends on the engine the document declares; the validator enforces it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Direction {
    /// ZONOS3-Mini: doses on the cursors the engine declares, e.g. {"gender": 2}.
    #[serde(default)]
    pub controls: Option<serde_json::Map<String, serde_json::Value>>,
    /// ZONOS3-Mini: regional accents, e.g. {"irish": 1.5}.
    #[serde(default)]
    pub accents: Option<serde_json::Map<String, serde_json::Value>>,
    /// Qwen3-TTS Custom Voice / Voice Design: natural-language instruction.
    #[serde(default)]
    pub instruct: Option<String>,
}

/// What the validator needs to know about the world. Passed in so the rules are
/// testable without a book, an engine or a GPU.
pub struct ValidationContext {
    /// Session engine (variant name): the fallback for a cast that names none.
    pub engine_id: Option<String>,
    /// Preset voices installed for each engine variant: engine id → voices.
    /// An engine without presets has no entry.
    pub voices_by_engine: std::collections::HashMap<String, Vec<String>>,
    /// Engine variants the app knows. Empty = the check is skipped.
    pub known_engines: Vec<String>,
    /// Extracted chapters: (title, text). None when no book is loaded.
    pub chapters: Option<Vec<(String, String)>>,
    /// Chunker generation of the running code, to compare with the file.
    pub chunker_version: u32,
    /// Archive voices that carry the text of their recording: archive id →
    /// transcript. A cast member reaches the transcript only through the
    /// archive, so an engine that cannot speak without one (Audio8) can be
    /// refused here instead of failing mid-book.
    pub archive_transcripts: std::collections::HashMap<String, String>,
}

pub struct Report {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Validate a document. Returns **every** problem found: an agent that has to
/// fix one error per round trip gives up long before the file is usable.
pub fn validate(doc: &DirectionDocument, ctx: &ValidationContext) -> Report {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if doc.version != CURRENT_VERSION {
        errors.push(format!(
            "the file is version {} but this build reads version {CURRENT_VERSION}: rewrite it for the current version",
            doc.version ));
    }

    // One engine per character: a member that names no engine falls back to the
    // book's declared engine and then to the session engine.
    let default_engine = doc.meta.engine_id.clone().or_else(|| ctx.engine_id.clone());
    if default_engine.is_none() && doc.cast.iter().any(|m| !has_engine(m)) {
        warnings.push(
            "meta.engine_id is missing and no engine is configured: characters that name no engine cannot be checked against an engine".into(), );
    }
    if let Some(declared) = doc.meta.chunker_version {
        if declared != ctx.chunker_version {
            warnings.push(format!(
                "the file was written with chunker version {declared}, this build uses {}: quotations were re-checked, so the marks still apply if the text is unchanged",
                ctx.chunker_version ));
        }
    }

    // --- cast -------------------------------------------------------------
    if doc.cast.is_empty() {
        errors.push("the cast is empty: at least one character is required".into());
    }
    let mut seen: Vec<&str> = Vec::new();
    for member in &doc.cast {
        let id = member.id.trim();
        if id.is_empty() {
            errors.push("a cast entry has an empty id".into());
            continue;
        }
        if seen.contains(&id) {
            errors.push(format!("cast id '{id}' is declared twice"));
        } else {
            seen.push(id);
        }
        let engine = member_engine(member, &default_engine);
        if let Some(named) = engine.as_deref() {
            if !ctx.known_engines.is_empty() && !ctx.known_engines.iter().any(|k| k == named) {
                errors.push(format!(
                    "cast '{id}' names engine '{named}', which is not a known engine variant: {}",
                    ctx.known_engines.join(", ") ));
            }
        }
        let member_voices: &[String] = engine
            .as_deref()
            .and_then(|e| ctx.voices_by_engine.get(e))
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let has_voice = member .voice .as_deref() .map(|v| !v.trim().is_empty()) .unwrap_or(false);
        let has_reference = member .reference_audio .as_deref() .map(|p| !p.trim().is_empty()) .unwrap_or(false);
        // VoxCPM2 can build a voice from a description alone (Voice Design),
        // so a description counts as a voice for that engine.
        let has_description = member .direction .as_ref() .and_then(|d| d.instruct.as_deref()) .map(|i| !i.trim().is_empty()) .unwrap_or(false);
        if !has_voice && !has_reference && !(engine.as_deref().map(is_voxcpm2).unwrap_or(false) && has_description) {
            errors.push(format!(
                "cast '{id}' has neither a voice nor a reference_audio: it cannot be spoken" ));
        }
        if has_voice && !member_voices.is_empty() {
            let voice = member.voice.clone().unwrap_or_default();
            if !member_voices.iter().any(|v| v == &voice) {
                let mut sample: Vec<&str> = member_voices.iter().take(8).map(|v| v.as_str()).collect();
                sample.sort();
                errors.push(format!(
                    "cast '{id}' uses voice '{voice}', which engine '{}' does not have; installed voices include: {}",
                    engine.clone().unwrap_or_default(),
                    sample.join(", ") ));
            }
        }
        // Voice Design builds the voice from a description: it has no presets,
        // and it ignores a reference clip. Saying so now is cheaper than
        // generating a chapter with a voice nobody chose.
        if engine.as_deref().map(is_voice_design).unwrap_or(false) {
            if has_voice {
                errors.push(format!(
                    "cast '{id}' uses the preset voice '{}', but the Voice Design variant has no preset voices: describe the character's voice in direction.instruct",
                    member.voice.clone().unwrap_or_default() ));
            } else if has_reference {
                warnings.push(format!(
                    "cast '{id}' points at a reference clip, but the Voice Design variant builds the voice from its description: the clip is ignored" ));
            }
        }
        // Each Qwen variant takes one kind of voice, and using the other kind is
        // not an error in the file (it may have been written for another
        // engine): it is a warning, because the voice cannot be honoured.
        if let Some(engine) = engine.as_deref() {
            if is_voice_clone(engine) && has_voice && !has_reference {
                warnings.push(format!(
                    "cast '{id}' uses the preset voice '{}', but the Base variant clones a clip and has no presets: the session reference is used instead",
                    member.voice.clone().unwrap_or_default() ));
            }
            if is_custom_voice(engine) && has_reference && !has_voice {
                warnings.push(format!(
                    "cast '{id}' points at a reference clip, but the Custom Voice variant has no cloning: the clip is ignored, so give this character a preset voice" ));
            }
        }
        // Audio8 clones a recording and cannot speak without its exact text.
        // The transcript can only reach the engine through the voice archive, so
        // a bare path is refused here rather than failing on the first block.
        if engine.as_deref().map(is_audio8).unwrap_or(false) {
            if has_voice {
                errors.push(format!(
                    "cast '{id}' uses the preset voice '{}', but Audio8 has no preset voices: it clones a reference recording, so give this character a voice_ref from the archive (or reference_audio plus its transcript in the archive)",
                    member.voice.clone().unwrap_or_default() ));
            }
            if has_reference {
                let transcript_known = member .voice_ref .as_deref() .map(|r| ctx.archive_transcripts.contains_key(r)) .unwrap_or(false);
                if !transcript_known {
                    errors.push(format!(
                        "cast '{id}' gives Audio8 a recording without its text: the runtime refuses to start without the transcript. Register the clip in the voice archive with its transcript (voice action=add) and point this character at it with voice_ref" ));
                }
            }
        }
        // VoxCPM2 has no preset voices at all: a clip (cloning) or a description
        // (Voice Design). A preset name would be silently dropped.
        if engine.as_deref().map(is_voxcpm2).unwrap_or(false) {
            if has_voice {
                errors.push(format!(
                    "cast '{id}' uses the preset voice '{}', but VoxCPM2 has no preset voices: give this character a reference_audio (cloning) or describe the voice in direction.instruct (Voice Design)",
                    member.voice.clone().unwrap_or_default() ));
            }
            if has_reference && has_description {
                warnings.push(format!(
                    "cast '{id}' has both a reference clip and a description: VoxCPM2 applies the description as style and the clip as the voice, which is allowed but makes the result harder to predict" ));
            }
        }
        // OuteTTS reads a speaker profile it already has; the runtime has no
        // cloning, so a raw recording is not a voice for it.
        if engine.as_deref().map(is_outetts).unwrap_or(false) {
            if has_reference && !has_voice {
                errors.push(format!(
                    "cast '{id}' points at a reference recording, but OuteTTS cannot clone at runtime: it reads a speaker profile on disk, so give this character voice = one of the installed profiles{}",
                    if member_voices.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", member_voices.join(", "))
                    } ));
            }
            if has_reference && has_voice {
                warnings.push(format!(
                    "cast '{id}' has both a speaker profile and a reference clip: OuteTTS speaks with the profile and ignores the clip" ));
            }
        }
        if has_reference {
            let path = Path::new(member.reference_audio.as_deref().unwrap_or_default());
            if !path.exists() {
                errors.push(format!(
                    "cast '{id}' points at reference audio '{}', which does not exist on this machine",
                    path.display() ));
            }
        }
        if let Some(direction) = &member.direction {
            validate_direction(direction, &format!("cast '{}'", id), engine.as_deref(), &mut errors);
        }
    }

    if let Some(default_speaker) = &doc.default_speaker {
        if !doc.cast.iter().any(|m| m.id == *default_speaker) {
            errors.push(format!(
                "default_speaker '{default_speaker}' is not one of the cast ids" ));
        }
    }

    // --- marks ------------------------------------------------------------
    if doc.marks.is_empty() {
        warnings.push("there are no marks: the book would be read by default_speaker only".into());
    }
    for (index, mark) in doc.marks.iter().enumerate() {
        let where_ = match &mark.chapter {
            Some(c) => format!("mark {} (chapter '{c}')", index + 1),
            None => format!("mark {}", index + 1),
        };
        if mark.quote.trim().is_empty() {
            errors.push(format!("{where_} has an empty quote"));
            continue;
        }
        if let Some(speaker) = &mark.speaker {
            if !doc.cast.iter().any(|m| m.id == *speaker) {
                errors.push(format!(
                    "{where_} names speaker '{speaker}', which is not in the cast" ));
            }
        } else {
            errors.push(format!(
                "{where_} does not declare a speaker (no default is applied to a mark)" ));
        }
        if mark.occurrence == 0 {
            errors.push(format!(
                "{where_} has occurrence 0: occurrences start at 1" ));
        }
        if let Some(direction) = &mark.direction {
            // A mark's direction is written in the language of the engine that
            // speaks it: the mark's own speaker's engine.
            let speaker_engine = mark
                .speaker
                .as_deref()
                .and_then(|sid| doc.cast.iter().find(|m| m.id == sid))
                .and_then(|m| member_engine(m, &default_engine));
            let mark_engine = speaker_engine.or_else(|| default_engine.clone());
            validate_direction(direction, &where_, mark_engine.as_deref(), &mut errors);
        }

        let Some(chapter_title) = &mark.chapter else {
            errors.push(format!(
                "{where_} does not declare a chapter: every mark must name one" ));
            continue;
        };
        match &ctx.chapters {
            None => warnings.push(format!(
                "{where_}: quotations were not checked because no book is loaded" )),
            Some(chapters) => {
                match chapters.iter().find(|(title, _)| title == chapter_title) {
                    None => {
                        let names: Vec<&str> = chapters.iter().map(|(t, _)| t.as_str()).collect();
                        errors.push(format!(
                            "{where_} refers to a chapter that does not exist in this book; chapters: {}",
                            names.join(", ") ));
                    }
                    Some((_, text)) => {
                        let found = text.matches(mark.quote.as_str()).count();
                        if found == 0 {
                            errors.push(format!(
                                "{where_}: the quotation \"{}\" is not in the extracted text of that chapter (the match is literal)",
                                mark.quote ));
                        } else if mark.occurrence > found {
                            errors.push(format!(
                                "{where_}: the quotation occurs {found} time(s) in that chapter, so occurrence {} cannot be selected",
                                mark.occurrence ));
                        }
                    }
                }
            }
        }
    }

    let any_zonos = default_engine.as_deref().map(is_zonos).unwrap_or(false)
        || doc
            .cast
            .iter()
            .filter_map(|m| member_engine(m, &default_engine))
            .any(|e| is_zonos(&e));
    if errors.is_empty() && any_zonos {
        warnings.push(
            "ZONOS3-Mini cursor names and ranges are checked when the engine runs, not here: validation never starts a GPU engine".into(), );
    }

    Report { errors, warnings }
}

/// True when the cast of this book asks for an engine other than `book_engine`:
/// the generation then routes every block to its speaker's engine.
pub fn cast_uses_other_engine(book_dir: &Path, book_engine: &str) -> bool {
    let Ok(cast) = load_cast(book_dir) else {
        return false;
    };
    let default_engine = cast.meta.engine_id.clone();
    cast.cast.iter().any(|member| {
        let engine = member
            .engine
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_string)
            .or_else(|| default_engine.clone());
        engine.as_deref().map(|e| e != book_engine).unwrap_or(false)
    })
}

fn has_engine(member: &CastMember) -> bool {
    member.engine.as_deref().map(str::trim).map(|e| !e.is_empty()).unwrap_or(false)
}

/// The engine a character speaks with: its own, else the book default, else the
/// session engine.
fn member_engine(member: &CastMember, default_engine: &Option<String>) -> Option<String> {
    member
        .engine
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .or_else(|| default_engine.clone())
}

pub(crate) fn is_zonos(engine: &str) -> bool {
    engine.starts_with("ZONOS3")
}

pub(crate) fn is_qwen(engine: &str) -> bool {
    engine.starts_with("Qwen3-TTS")
}

pub(crate) fn is_voice_design(engine: &str) -> bool {
    engine.contains("VoiceDesign")
}

pub(crate) fn is_custom_voice(engine: &str) -> bool {
    engine.contains("CustomVoice")
}

/// Qwen's voice-cloning variant: it speaks a clip and knows no presets.
pub(crate) fn is_voice_clone(engine: &str) -> bool {
    is_qwen(engine) && !is_custom_voice(engine) && !is_voice_design(engine)
}

pub(crate) fn is_audio8(engine: &str) -> bool {
    engine.starts_with("Audio8")
}

pub(crate) fn is_voxcpm2(engine: &str) -> bool {
    engine.starts_with("VoxCPM2")
}

pub(crate) fn is_outetts(engine: &str) -> bool {
    engine.starts_with("OuteTTS")
}

/// The `extra` key that carries the transcript of a reference clip. Qwen Base
/// and Audio8 read `ref_text`, VoxCPM2 reads `prompt_text`; Zonos and OuteTTS
/// take no transcript at all.
pub fn transcript_key(engine: &str) -> Option<&'static str> {
    if is_voxcpm2(engine) {
        Some("prompt_text")
    } else if is_audio8(engine) || is_qwen(engine) {
        Some("ref_text")
    } else {
        None
    }
}

/// The `extra` key that carries the numeric cursor doses (Zonos only).
pub fn controls_key(engine: &str) -> Option<&'static str> {
    if is_zonos(engine) {
        Some("steer")
    } else {
        None
    }
}

/// The `extra` key that carries a direction written as language: Qwen reads
/// `instruct`, VoxCPM2 reads `voice_description` (prefixed to the text).
pub fn instruct_key(engine: &str) -> Option<&'static str> {
    if is_qwen(engine) {
        Some("instruct")
    } else if is_voxcpm2(engine) {
        Some("voice_description")
    } else {
        None
    }
}

/// The `extra` key that carries a voice the engine already has by name
/// (OuteTTS speaker profiles).
pub fn preset_voice_key(engine: &str) -> Option<&'static str> {
    if is_outetts(engine) {
        Some("speaker")
    } else {
        None
    }
}

fn validate_direction(
    direction: &Direction,
    context: &str,
    engine: Option<&str>,
    errors: &mut Vec<String>,
) {
    let has_controls = direction.controls.is_some();
    let has_accents = direction.accents.is_some();
    let has_instruct = direction .instruct .as_deref() .map(|i| !i.trim().is_empty()) .unwrap_or(false);

    let Some(engine) = engine else {
        errors.push(format!(
            "{context} declares a direction but no engine is known: write the character's engine or meta.engine_id" ));
        return;
    };

    if is_zonos(engine) {
        if has_instruct {
            errors.push(format!(
                "{context}: 'instruct' is not a ZONOS3-Mini control; use 'controls' (numeric doses) and/or 'accents'" ));
        }
        for (label, block) in [("controls", &direction.controls), ("accents", &direction.accents)] {
            let Some(block) = block else { continue };
            for (name, value) in block {
                if !value.is_number() {
                    errors.push(format!(
                        "{context}: '{label}.{name}' must be a number, got {value}" ));
                }
            }
        }
        return;
    }

    if is_qwen(engine) {
        if has_controls || has_accents {
            errors.push(format!(
                "{context}: 'controls' and 'accents' are ZONOS3-Mini controls; Qwen3-TTS takes a natural-language 'instruct'" ));
        }
        if engine.contains("Base") {
            if has_instruct {
                errors.push(format!(
                    "{context}: the Qwen3-TTS Base variant clones a voice and has no 'instruct'; use a Custom Voice or Voice Design variant" ));
            }
            return;
        }
        if !has_instruct {
            errors.push(format!(
                "{context}: Qwen3-TTS needs an 'instruct' string, e.g. \"Read this angrily, raising the voice at the end\"" ));
        }
        return;
    }

    if is_voxcpm2(engine) {
        if has_controls || has_accents {
            errors.push(format!(
                "{context}: 'controls' and 'accents' are ZONOS3-Mini controls; VoxCPM2 takes a natural-language 'instruct' describing the voice, e.g. \"A calm middle-aged male narrator with a deep voice\"" ));
        }
        return;
    }

    if has_controls || has_accents || has_instruct {
        errors.push(format!(
            "{context}: '{engine}' has no direction control; only ZONOS3-Mini (controls/accents), Qwen3-TTS (instruct) and VoxCPM2 (instruct, as a description of the voice) do — remove the direction block" ));
    }
}

/// Where the cast lives for a given book folder.
pub fn cast_dir(book_dir: &Path) -> PathBuf {
    book_dir.join(CAST_DIR)
}

pub fn cast_path(book_dir: &Path) -> PathBuf {
    cast_dir(book_dir).join(CAST_FILE)
}

/// Marks file of one chapter. The file name is derived from the chapter title,
/// but the true title is stored inside the file: a rename of the slug must never
/// silently re-point a chapter.
pub fn marks_path(book_dir: &Path, chapter: &str) -> PathBuf {
    cast_dir(book_dir) .join(MARKS_DIR) .join(format!("{}.json", slug(chapter)))
}

/// Same rule as the voice archive: lowercase ASCII words joined by dashes.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in name.chars() {
        let folded = match ch.to_lowercase().next().unwrap_or(ch) {
            'a'..='z' | '0'..='9' => ch.to_lowercase().next().unwrap_or(ch),
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            'ý' | 'ÿ' => 'y',
            _ => '-',
        };
        if folded.is_ascii_alphanumeric() {
            out.push(folded);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "capitolo".to_string()
    } else {
        out
    }
}

/// The characters of one book, plus the shared metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CastFile {
    pub version: u32,
    #[serde(default)]
    pub meta: Meta,
    #[serde(default)]
    pub default_speaker: Option<String>,
    #[serde(default)]
    pub cast: Vec<CastMember>,
}

/// The marks of one chapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterMarks {
    pub version: u32,
    /// Exact chapter title as extraction returns it.
    pub chapter: String,
    #[serde(default)]
    pub marks: Vec<Mark>,
}

/// Write the cast, creating the folder when needed.
pub fn save_cast(book_dir: &Path, cast: &CastFile) -> Result<PathBuf> {
    let dir = cast_dir(book_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let path = cast_path(book_dir);
    std::fs::write(&path, serde_json::to_string_pretty(cast)?) .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

pub fn load_cast(book_dir: &Path) -> Result<CastFile> {
    let path = cast_path(book_dir);
    let text = std::fs::read_to_string(&path) .with_context(|| format!("no {} in {}", CAST_FILE, cast_dir(book_dir).display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
}

/// Write one chapter's marks, replacing that chapter only.
pub fn save_marks(book_dir: &Path, marks: &ChapterMarks) -> Result<PathBuf> {
    let path = marks_path(book_dir, &marks.chapter);
    let dir = path.parent().unwrap_or(book_dir);
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    std::fs::write(&path, serde_json::to_string_pretty(marks)?) .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

pub fn load_marks(book_dir: &Path, chapter: &str) -> Result<ChapterMarks> {
    let path = marks_path(book_dir, chapter);
    let text = std::fs::read_to_string(&path) .with_context(|| format!("no marks for chapter '{chapter}'"))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
}

/// Every chapter that has a marks file, in the order the files were written.
pub fn all_marks(book_dir: &Path) -> Result<Vec<ChapterMarks>> {
    let dir = cast_dir(book_dir).join(MARKS_DIR);
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(out);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path) .with_context(|| format!("cannot read {}", path.display()))?;
        let marks: ChapterMarks = serde_json::from_str(&text) .with_context(|| format!("{} is not valid", path.display()))?;
        out.push(marks);
    }
    out.sort_by(|a, b| a.chapter.cmp(&b.chapter));
    Ok(out)
}

/// Assemble the in-memory document the validator wants from the folder layout.
pub fn assemble(book_dir: &Path) -> Result<(CastFile, Vec<ChapterMarks>)> {
    let cast = load_cast(book_dir)?;
    let marks = all_marks(book_dir)?;
    Ok((cast, marks))
}

pub fn document_from(cast: &CastFile, marks: &[ChapterMarks]) -> DirectionDocument {
    let mut all = Vec::new();
    for chapter in marks {
        for mark in &chapter.marks {
            let mut mark = mark.clone();
            if mark.chapter.is_none() {
                mark.chapter = Some(chapter.chapter.clone());
            }
            all.push(mark);
        }
    }
    DirectionDocument {
        version: cast.version,
        meta: cast.meta.clone(),
        cast: cast.cast.clone(),
        default_speaker: cast.default_speaker.clone(),
        marks: all,
    }
}

/// Chapter titles and lengths, for `meta.chapters`.
pub fn chapter_lengths(chapters: &[(String, String)]) -> Vec<ChapterLength> {
    chapters .iter() .map(|(title, text)| ChapterLength {
            title: title.clone(),
            total_chars: text.chars().count(),
        }) .collect()
}

/// Which chapters already have marks. A book with two marks out of thirty
/// chapters must not look finished.
pub struct CoverageRow {
    pub chapter: String,
    pub marks: usize,
}

pub fn coverage(chapters: &[String], marks: &[ChapterMarks]) -> Vec<CoverageRow> {
    chapters .iter() .map(|title| CoverageRow {
            chapter: title.clone(),
            marks: marks .iter() .find(|m| &m.chapter == title) .map(|m| m.marks.len()) .unwrap_or(0),
        }) .collect()
}

/// Read the legacy single-file layout, if it is still there. Callers migrate it
/// by writing `cast/` and then removing the old file themselves, so no user data
/// disappears without a trace.
pub fn load_legacy(book_dir: &Path) -> Result<DirectionDocument> {
    let path = book_dir.join(LEGACY_FILE);
    let text = std::fs::read_to_string(&path) .with_context(|| format!("no {} in {}", LEGACY_FILE, book_dir.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
}

/// Split a legacy document into the folder layout (in memory only).
pub fn split_legacy(doc: &DirectionDocument) -> (CastFile, Vec<ChapterMarks>) {
    let cast = CastFile {
        version: doc.version,
        meta: doc.meta.clone(),
        default_speaker: doc.default_speaker.clone(),
        cast: doc.cast.clone(),
    };
    let mut chapters: Vec<ChapterMarks> = Vec::new();
    for mark in &doc.marks {
        let title = mark.chapter.clone().unwrap_or_default();
        match chapters.iter_mut().find(|c| c.chapter == title) {
            Some(existing) => existing.marks.push(mark.clone()),
            None => chapters.push(ChapterMarks {
                version: doc.version,
                chapter: title,
                marks: vec![mark.clone()],
            }),
        }
    }
    (cast, chapters)
}

// ---------------------------------------------------------------------------
// Execution: turning marks into segments the engines can speak
// ---------------------------------------------------------------------------

/// True when two paths point at the same recording, as far as we can tell: the
/// canonical path when both exist, a plain comparison otherwise.
///
/// It matters because the transcript belongs to the recording: the same clip
/// carries the same text, a different clip does not.
pub fn same_recording(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => a == b,
    }
}

/// A character with its voice already resolved against the archive.
#[derive(Debug, Clone, Default)]
pub struct Speaker {
    pub id: String,
    /// Engine variant this character speaks with, when the cast names one (or
    /// the book declares a default). None = the session engine.
    pub engine: Option<String>,
    /// Language the character's engine should receive (None = session language).
    pub language: Option<String>,
    /// The character's own engine parameters (None = session parameters).
    pub params: Option<std::collections::HashMap<String, String>>,
    pub voice: Option<String>,
    pub reference_audio: Option<String>,
    /// Transcript of `reference_audio`, when the archive knows it. Cloning
    /// engines that read the reference text (Qwen Base in ICL mode) need it
    /// paired with the right clip, so it travels with the speaker and never
    /// with the book.
    pub transcript: Option<String>,
    pub direction: Option<Direction>,
}

/// Everything one generation needs to speak a book with several voices.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub default_speaker: String,
    pub speakers: std::collections::HashMap<String, Speaker>,
    pub chapters: std::collections::HashMap<String, Vec<Mark>>,
}

impl Plan {
    pub fn speaker(&self, id: &str) -> Option<&Speaker> {
        self.speakers.get(id)
    }
    pub fn marks_for(&self, chapter: &str) -> &[Mark] {
        self.chapters .get(chapter) .map(|v| v.as_slice()) .unwrap_or(&[])
    }
}

/// One stretch of a chapter with a single voice: the unit the engine speaks.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub text: String,
    pub speaker: String,
    pub direction: Option<Direction>,
}

/// Cut a chapter at its marks. Every mark covers its quotation with exactly that
/// speaker; everything outside a mark belongs to `default_speaker`. Two marks
/// whose quotations overlap cannot both be honoured: the later one is skipped,
/// because guessing which wins would produce a voice nobody asked for.
pub fn segments(text: &str, marks: &[Mark], default_speaker: &str) -> Vec<Segment> {
    let mut spans: Vec<(usize, usize, &Mark)> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    for mark in marks {
        let quote: Vec<char> = mark.quote.chars().collect();
        if quote.is_empty() {
            continue;
        }
        let Some((start, _)) = quote_range(&chars, &quote, mark.occurrence) else {
            continue;
        };
        let end = start + quote.len();
        if spans.iter().any(|(s, e, _)| start < *e && *s < end) {
            continue;
        }
        spans.push((start, end, mark));
    }
    spans.sort_by_key(|(start, _, _)| *start);

    let mut out = Vec::new();
    let mut cursor = 0usize;
    let push_gap = |from: usize, to: usize, out: &mut Vec<Segment>| {
        if from >= to {
            return;
        }
        let text: String = chars[from..to].iter().collect();
        if text.trim().is_empty() {
            return;
        }
        out.push(Segment {
            text,
            speaker: default_speaker.to_string(),
            direction: None,
        });
    };
    for (start, end, mark) in spans {
        push_gap(cursor, start, &mut out);
        let text: String = chars[start..end].iter().collect();
        out.push(Segment {
            text,
            speaker: mark.speaker.clone().unwrap_or_else(|| default_speaker.to_string()),
            direction: mark.direction.clone(),
        });
        cursor = end;
    }
    push_gap(cursor, chars.len(), &mut out);
    tidy(out)
}

/// Remove segments that would be spoken on their own without saying anything:
/// punctuation left between two quotations (a lonely closing quote, a dash) and
/// consecutive segments with the same voice. Both keep the text in reading
/// order, so nothing is lost — a one-character block would otherwise reach the
/// engine and come back as seconds of noise.
fn tidy(segments: Vec<Segment>) -> Vec<Segment> {
    // Punctuation-only pieces join a neighbour, preferring the one before.
    let mut merged: Vec<Segment> = Vec::new();
    let mut carry: Option<Segment> = None;
    for segment in segments {
        let speaks = segment.text.chars().any(|c| c.is_alphanumeric());
        if speaks {
            if let Some(previous) = carry.take() {
                // The punctuation came first: it belongs to the segment that follows.
                let mut segment = segment;
                segment.text = format!("{}{}", previous.text, segment.text);
                merged.push(segment);
            } else {
                merged.push(segment);
            }
        } else {
            match merged.last_mut() {
                Some(previous) => previous.text.push_str(&segment.text),
                None => carry = Some(segment),
            }
        }
    }
    if let Some(tail) = carry {
        match merged.last_mut() {
            Some(previous) => previous.text.push_str(&tail.text),
            None => merged.push(tail),
        }
    }

    // Adjacent segments with the same voice are one segment.
    let mut out: Vec<Segment> = Vec::new();
    for segment in merged {
        match out.last_mut() {
            Some(previous) if previous.speaker == segment.speaker => {
                previous.text.push_str(&segment.text);
                if previous.direction.is_none() {
                    previous.direction = segment.direction;
                }
            }
            _ => out.push(segment),
        }
    }
    out
}

/// Character range of the `occurrence`-th appearance of `quote`.
fn quote_range(chars: &[char], quote: &[char], occurrence: usize) -> Option<(usize, usize)> {
    if quote.is_empty() || occurrence == 0 {
        return None;
    }
    let mut found = 0usize;
    for start in 0..=chars.len().saturating_sub(quote.len()) {
        if chars[start..start + quote.len()] == *quote {
            found += 1;
            if found == occurrence {
                return Some((start, start + quote.len()));
            }
        }
    }
    None
}

/// Load the plan for a book folder, if it has one. Returns Ok(None) when there
/// is no cast: the caller then behaves exactly as before, with a single voice.
pub fn load_plan(book_dir: &Path, archive_dir: &Path) -> Result<Option<Plan>> {
    let Ok(mut cast) = load_cast(book_dir) else {
        return Ok(None);
    };
    let Ok(archive) = crate::voice_archive::load(archive_dir) else {
        return Ok(None);
    };
    // Resolve archive references; a broken reference is left as it is and the
    // engine will report it, rather than silently dropping the character.
    for member in cast.cast.iter_mut() {
        if let Some(reference) = member.voice_ref.clone() {
            if member.voice.is_none() && member.reference_audio.is_none() {
                if let Some(entry) = crate::voice_archive::find(&archive, &reference) {
                    member.voice = entry.voice.clone();
                    member.reference_audio = entry .reference_audio .as_ref() .map(|rel| archive_dir.join(rel).to_string_lossy().to_string());
                }
            }
        }
    }
    // The transcript belongs to the clip, not to the character: it is read from
    // the archive entry, and only for characters that actually came from there.
    let mut transcripts: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for member in &cast.cast {
        let Some(reference) = member.voice_ref.as_deref() else { continue };
        let Some(entry) = crate::voice_archive::find(&archive, reference) else { continue };
        if let Some(text) = entry.transcript.as_deref().map(str::trim) {
            if !text.is_empty() {
                transcripts.insert(member.id.clone(), text.to_string());
            }
        }
    }
    let mut speakers = std::collections::HashMap::new();
    for member in &cast.cast {
        speakers.insert(
            member.id.clone(),
            Speaker {
                id: member.id.clone(),
                engine: member
                    .engine
                    .as_deref()
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .map(str::to_string)
                    .or_else(|| cast.meta.engine_id.clone()),
                language: member
                    .language
                    .as_deref()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string),
                params: member.params.clone(),
                voice: member.voice.clone(),
                reference_audio: member.reference_audio.clone(),
                transcript: transcripts.get(&member.id).cloned(),
                direction: member.direction.clone(),
            }, );
    }
    let default_speaker = cast .default_speaker .clone() .or_else(|| cast.cast.first().map(|m| m.id.clone())) .unwrap_or_default();
    let mut chapters = std::collections::HashMap::new();
    for chapter in all_marks(book_dir)? {
        chapters.insert(chapter.chapter, chapter.marks);
    }
    Ok(Some(Plan {
        default_speaker,
        speakers,
        chapters,
    }))
}

/// One generated block, recorded so a retry reproduces the same voice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Piece {
    pub index: usize,
    pub speaker: String,
    /// Engine variant that spoke this block (empty = the book engine).
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub direction: Option<Direction>,
    pub chars: usize,
    #[serde(default)]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PieceList {
    pub version: u32,
    pub chapter: String,
    #[serde(default)]
    pub pieces: Vec<Piece>,
}

pub fn pieces_path(book_dir: &Path, chapter: &str) -> PathBuf {
    cast_dir(book_dir) .join("pieces") .join(format!("{}.json", slug(chapter)))
}

pub fn save_pieces(book_dir: &Path, list: &PieceList) -> Result<PathBuf> {
    let path = pieces_path(book_dir, &list.chapter);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(list)?) .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

pub fn load_pieces(book_dir: &Path, chapter: &str) -> Option<PieceList> {
    let path = pieces_path(book_dir, chapter);
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// The piece with this index in a chapter, for a retry that must not change
/// voice.
pub fn piece_for(book_dir: &Path, chapter: &str, index: usize) -> Option<Piece> {
    load_pieces(book_dir, chapter)? .pieces .into_iter() .find(|p| p.index == index)
}

/// The voice a single block must be re-synthesized with, read back from the
/// piece list and the cast. None when the book has no cast, or when the block
/// was produced before the cast existed: the caller then keeps the single voice
/// from the recovery metadata.
pub struct PieceVoice {
    /// Engine variant that spoke this block: the piece's own, else the speaker's.
    pub engine: Option<String>,
    /// The character's own engine parameters, when it carries any.
    pub params: Option<std::collections::HashMap<String, String>>,
    /// The character's own language, when it carries one.
    pub language: Option<String>,
    pub voice: Option<String>,
    pub reference_audio: Option<String>,
    /// Transcript of `reference_audio`, so a retry feeds the clone exactly what
    /// the first run did.
    pub transcript: Option<String>,
    /// ZONOS3-Mini cursor doses.
    pub steer: Option<String>,
    /// Qwen3-TTS natural-language instruction.
    pub instruct: Option<String>,
}

impl PieceVoice {
    /// The engine settings a retry must use, written into `extra` so the block
    /// comes back exactly as it was first spoken.
    ///
    /// The keys are the engine's own (`direction::transcript_key` and friends):
    /// Qwen and Audio8 read the transcript as `ref_text`, VoxCPM2 as
    /// `prompt_text`; the direction is `steer` on Zonos, `instruct` on Qwen and
    /// `voice_description` on VoxCPM2; OuteTTS finds its voice under `speaker`.
    ///
    /// A retry of a cast block must not inherit the book-wide direction: the
    /// instruction and the cursor doses are the character's, so when the piece
    /// has none the session's are removed rather than kept. The transcript goes
    /// with the clip it belongs to.
    /// `session_clip` is the recording the run itself carries: when it is the
    /// same file the piece names, its transcript describes this very clip and
    /// stays, instead of being dropped as belonging to something else.
    pub fn apply_to(
        &self,
        extra: &mut std::collections::HashMap<String, String>,
        engine_id: &str,
        session_clip: Option<&str>, ) {
        // Every direction key is decided together: the engine's own is filled
        // from the piece, the others are cleared, so a parameter left over from
        // another engine can never speak for this character.
        let engine_controls = controls_key(engine_id);
        let engine_instruct = instruct_key(engine_id);
        for key in ["steer", "instruct", "voice_description"] {
            let value = if Some(key) == engine_controls {
                self.steer.as_ref()
            } else if Some(key) == engine_instruct {
                self.instruct.as_ref()
            } else {
                None
            };
            match value {
                Some(value) => {
                    extra.insert(key.into(), value.clone());
                }
                None => {
                    extra.remove(key);
                }
            }
        }
        if let Some(key) = preset_voice_key(engine_id) {
            match self.voice.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                Some(value) => {
                    extra.insert(key.into(), value.to_string());
                }
                None => {
                    extra.remove(key);
                }
            }
        }
        if let Some(key) = transcript_key(engine_id) {
            if let Some(clip) = self.reference_audio.as_deref() {
                let same = session_clip .map(|session| same_recording(Path::new(session), Path::new(clip))) .unwrap_or(false);
                match &self.transcript {
                    Some(value) => {
                        extra.insert(key.into(), value.clone());
                    }
                    None if same => {}
                    None => {
                        extra.remove(key);
                    }
                }
            }
        }
    }
}

pub fn piece_voice(
    book_dir: &Path,
    archive_dir: &Path,
    chapter: &str,
    index: usize,
) -> Option<PieceVoice> {
    let piece = piece_for(book_dir, chapter, index)?;
    let plan = load_plan(book_dir, archive_dir).ok().flatten()?;
    let speaker = plan.speaker(&piece.speaker)?;
    let steer = piece .direction .as_ref() .or(speaker.direction.as_ref()) .and_then(|direction| {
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
        });
    Some(PieceVoice {
        engine: piece.engine.clone().or_else(|| speaker.engine.clone()),
        params: speaker.params.clone(),
        language: speaker.language.clone(),
        voice: speaker.voice.clone(),
        reference_audio: speaker.reference_audio.clone(),
        transcript: speaker.transcript.clone(),
        steer,
        instruct: piece .direction .as_ref() .or(speaker.direction.as_ref()) .and_then(|direction| direction.instruct.clone()) .filter(|text| !text.trim().is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chapter(title: &str, text: &str) -> (String, String) {
        (title.to_string(), text.to_string())
    }

    /// A book with two chapters and a quote that occurs twice in the first.
    fn book() -> Vec<(String, String)> {
        vec![
            chapter(
                "Canto I",
                "Nel mezzo del cammin di nostra vita. Poi disse: il vento. E ancora il vento.", ),
            chapter("Canto II", "Altro testo, senza la frase cercata."),
        ]
    }

    fn doc(value: serde_json::Value) -> DirectionDocument {
        serde_json::from_value(value).expect("document must parse")
    }

    fn ctx(engine: &str, chapters: Option<Vec<(String, String)>>) -> ValidationContext {
        let mut voices_by_engine = std::collections::HashMap::new();
        voices_by_engine.insert(
            engine.to_string(),
            vec!["Ginevra_it_F_1".into(), "Lorenzo_it_M_1".into()],
        );
        ValidationContext {
            engine_id: Some(engine.to_string()),
            voices_by_engine,
            known_engines: Vec::new(),
            chapters,
            chunker_version: 2,
            archive_transcripts: std::collections::HashMap::new(),
        }
    }

    fn valid_zonos() -> DirectionDocument {
        doc(json!({
            "version": 1,
            "meta": { "engine_id": "ZONOS3-Mini", "chunker_version": 2 },
            "cast": [
                { "id": "narratore", "voice": "Ginevra_it_F_1" },
                { "id": "dante", "voice": "Lorenzo_it_M_1",
                  "direction": { "controls": { "gender": -2 } } }
            ],
            "default_speaker": "narratore",
            "marks": [
                { "chapter": "Canto I", "quote": "Nel mezzo del cammin di nostra vita",
                  "occurrence": 1, "speaker": "narratore" },
                { "chapter": "Canto I", "quote": "il vento", "occurrence": 2,
                  "speaker": "dante", "direction": { "controls": { "pace": 1 } } }
            ]
        }))
    }

    #[test]
    fn a_valid_document_passes_and_round_trips() {
        let document = valid_zonos();
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(report.ok(), "errors: {:?}", report.errors);

        let text = serde_json::to_string(&document).unwrap();
        let again: DirectionDocument = serde_json::from_str(&text).unwrap();
        assert_eq!(again.marks.len(), 2);
        assert_eq!(again.cast.len(), 2);
        assert_eq!(again.marks[1].occurrence, 2);
    }

    #[test]
    fn duplicate_cast_ids_are_reported() {
        let mut document = valid_zonos();
        document.cast.push(CastMember {
            id: "dante".into(),
            name: None,
            engine: None,
            language: None,
            params: None,
            color: None,
            role: None,
            description: None,
            notes: None,
            voice_set_by: None,
            candidates: None,
            voice_ref: None,
            voice: Some("Ginevra_it_F_1".into()),
            reference_audio: None,
            direction: None,
        });
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(report.errors.iter().any(|e| e.contains("declared twice")), "{:?}", report.errors);
    }

    #[test]
    fn a_cast_member_without_voice_or_reference_is_reported() {
        let mut document = valid_zonos();
        document.cast[0].voice = None;
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("neither a voice nor a reference_audio")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn an_unknown_voice_is_reported_with_examples() {
        let mut document = valid_zonos();
        document.cast[0].voice = Some("Voce_Inventata".into());
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("Voce_Inventata") && e.contains("installed voices")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn a_default_speaker_outside_the_cast_is_reported() {
        let mut document = valid_zonos();
        document.default_speaker = Some("nessuno".into());
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("default_speaker 'nessuno'")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn an_unknown_chapter_is_reported_with_the_real_titles() {
        let mut document = valid_zonos();
        document.marks[0].chapter = Some("Canto IX".into());
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("Canto IX") && e.contains("Canto I")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn an_invented_quotation_is_reported() {
        let mut document = valid_zonos();
        document.marks[0].quote = "Una frase che non esiste".into();
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("is not in the extracted text")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn an_occurrence_beyond_the_real_count_is_reported() {
        let mut document = valid_zonos();
        document.marks[1].occurrence = 3; // "il vento" occurs twice
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("occurs 2 time(s)")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn a_mark_without_speaker_is_reported() {
        let mut document = valid_zonos();
        document.marks[0].speaker = None;
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("does not declare a speaker")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn an_undeclared_speaker_is_reported() {
        let mut document = valid_zonos();
        document.marks[0].speaker = Some("paolo".into());
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("speaker 'paolo'")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn instruct_on_zonos_is_an_error_and_controls_on_qwen_too() {
        let mut zonos_doc = valid_zonos();
        zonos_doc.marks[0].direction = Some(Direction {
            controls: None,
            accents: None,
            instruct: Some("read angrily".into()),
        });
        let report = validate(&zonos_doc, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("'instruct' is not a ZONOS3-Mini control")),
            "{:?}",
            report.errors );

        let qwen_doc = doc(json!({
            "version": 1,
            "meta": { "engine_id": "Qwen3-TTS-12Hz-0.6B-CustomVoice" },
            "cast": [{ "id": "narratore", "name": "Serena" }],
            "marks": [{ "chapter": "Canto I", "quote": "Nel mezzo", "speaker": "narratore",
                        "direction": { "controls": { "pace": 1 } } }]
        }));
        let report = validate(&qwen_doc, &ctx("Qwen3-TTS-12Hz-0.6B-CustomVoice", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("ZONOS3-Mini controls")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn qwen_needs_an_instruct_and_base_cannot_take_one() {
        let qwen = doc(json!({
            "version": 1,
            "meta": { "engine_id": "Qwen3-TTS-12Hz-0.6B-CustomVoice" },
            "cast": [{ "id": "narratore", "name": "Serena" }],
            "marks": [{ "chapter": "Canto I", "quote": "Nel mezzo", "speaker": "narratore",
                        "direction": {} }]
        }));
        let report = validate(&qwen, &ctx("Qwen3-TTS-12Hz-0.6B-CustomVoice", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("needs an 'instruct'")),
            "{:?}",
            report.errors );

        let base = doc(json!({
            "version": 1,
            "meta": { "engine_id": "Qwen3-TTS-12Hz-0.6B-Base" },
            "cast": [{ "id": "narratore", "reference_audio": "x.wav" }],
            "marks": [{ "chapter": "Canto I", "quote": "Nel mezzo", "speaker": "narratore",
                        "direction": { "instruct": "calm" } }]
        }));
        let report = validate(&base, &ctx("Qwen3-TTS-12Hz-0.6B-Base", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("Base variant")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn a_direction_on_an_engine_without_controls_is_an_error() {
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "Audio8-TTS-Realistic Q8_0" },
            "cast": [{ "id": "narratore", "reference_audio": "x.wav" }],
            "marks": [{ "chapter": "Canto I", "quote": "Nel mezzo", "speaker": "narratore",
                        "direction": { "instruct": "whisper" } }]
        }));
        let report = validate(&document, &ctx("Audio8-TTS-Realistic Q8_0", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("has no direction control")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn every_problem_is_reported_in_one_answer() {
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "ZONOS3-Mini" },
            "cast": [{ "id": "narratore", "voice": "Ginevra_it_F_1" }],
            "marks": [
                { "chapter": "Canto I", "quote": "frase inventata", "speaker": "paolo",
                  "direction": { "instruct": "calm" } }
            ]
        }));
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(report.errors.len() >= 3, "errors: {:?}", report.errors);
        assert!(report.errors.iter().any(|e| e.contains("is not in the extracted text")));
        assert!(report.errors.iter().any(|e| e.contains("speaker 'paolo'")));
        assert!(report.errors.iter().any(|e| e.contains("'instruct' is not a ZONOS3-Mini control")));
    }

    #[test]
    fn without_a_book_quotations_are_skipped_with_a_warning() {
        let report = validate(&valid_zonos(), &ctx("ZONOS3-Mini", None));
        assert!(report.ok(), "errors: {:?}", report.errors);
        assert!(
            report.warnings.iter().any(|w| w.contains("no book is loaded")),
            "{:?}",
            report.warnings );
    }

    /// A Zonos book with a second character who speaks with Qwen CustomVoice.
    fn qwen_voices_ctx() -> ValidationContext {
        let mut c = ctx("ZONOS3-Mini", Some(book()));
        c.voices_by_engine.insert(
            "Qwen3-TTS-12Hz-0.6B-CustomVoice".into(),
            vec!["Serena".into(), "Vivian".into()],
        );
        c
    }

    #[test]
    fn a_character_with_its_own_engine_is_checked_against_that_engine() {
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "ZONOS3-Mini", "chunker_version": 2 },
            "cast": [
                { "id": "narratore", "voice": "Ginevra_it_F_1" },
                { "id": "marta", "engine": "Qwen3-TTS-12Hz-0.6B-CustomVoice", "voice": "Serena",
                  "direction": { "instruct": "Read slowly." } }
            ],
            "default_speaker": "narratore",
            "marks": [
                { "chapter": "Canto I", "quote": "Nel mezzo del cammin di nostra vita",
                  "occurrence": 1, "speaker": "narratore" },
                { "chapter": "Canto I", "quote": "il vento", "occurrence": 2,
                  "speaker": "marta", "direction": { "instruct": "Whisper." } }
            ]
        }));
        let report = validate(&document, &qwen_voices_ctx());
        assert!(report.ok(), "errors: {:?}", report.errors);
    }

    #[test]
    fn a_voice_belonging_to_another_engine_is_reported_on_that_character() {
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "ZONOS3-Mini", "chunker_version": 2 },
            "cast": [
                { "id": "narratore", "voice": "Ginevra_it_F_1" },
                { "id": "marta", "engine": "Qwen3-TTS-12Hz-0.6B-CustomVoice",
                  "voice": "Ginevra_it_F_1" }
            ],
            "default_speaker": "narratore"
        }));
        let report = validate(&document, &qwen_voices_ctx());
        assert!(
            report.errors.iter().any(|e| {
                e.contains("cast 'marta'")
                    && e.contains("Qwen3-TTS-12Hz-0.6B-CustomVoice")
                    && e.contains("Serena")
            }),
            "{:?}",
            report.errors );
    }

    #[test]
    fn a_mark_direction_follows_the_engine_of_its_speaker() {
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "ZONOS3-Mini", "chunker_version": 2 },
            "cast": [
                { "id": "narratore", "voice": "Ginevra_it_F_1" },
                { "id": "marta", "engine": "Qwen3-TTS-12Hz-0.6B-CustomVoice",
                  "voice": "Serena" }
            ],
            "default_speaker": "narratore",
            "marks": [
                { "chapter": "Canto I", "quote": "il vento", "occurrence": 2,
                  "speaker": "marta", "direction": { "controls": { "gender": 1 } } }
            ]
        }));
        let report = validate(&document, &qwen_voices_ctx());
        assert!(
            report.errors.iter().any(|e| e.contains("'controls' and 'accents' are ZONOS3-Mini controls")),
            "{:?}",
            report.errors );
    }

    #[test]
    fn a_character_without_engine_falls_back_to_the_book_then_to_the_session() {
        // Book declares Zonos; the character names none, so the Zonos voice is
        // checked against Zonos even when the session engine is Qwen.
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "ZONOS3-Mini", "chunker_version": 2 },
            "cast": [{ "id": "narratore", "voice": "Ginevra_it_F_1" }],
            "default_speaker": "narratore"
        }));
        let report = validate(&document, &ctx("Qwen3-TTS-12Hz-0.6B-CustomVoice", Some(book())));
        assert!(report.ok(), "errors: {:?}", report.errors);
        // No book engine: the session engine is the fallback.
        let document = doc(json!({
            "version": 1,
            "cast": [{ "id": "narratore", "voice": "Ginevra_it_F_1" }],
            "default_speaker": "narratore"
        }));
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(report.ok(), "errors: {:?}", report.errors);
    }

    #[test]
    fn a_document_without_version_is_rejected() {
        let mut document = valid_zonos();
        document.version = 99;
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("version 99")),
            "{:?}",
            report.errors );
    }

    fn temp_book(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "abg-cast-{tag}-{}",
            std::process::id() ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_cast_is_written_once_and_read_back() {
        let dir = temp_book("cast");
        let cast = CastFile {
            version: 1,
            meta: Meta {
                engine_id: Some("ZONOS3-Mini".into()),
                ..Meta::default()
            },
            default_speaker: Some("narratore".into()),
            cast: vec![CastMember {
                id: "narratore".into(),
                name: Some("Narratore".into()),
                engine: None,
                language: None,
                params: None,
                color: None,
                role: None,
                description: None,
                notes: None,
                voice_set_by: None,
                candidates: None,
                voice_ref: Some("anziano-solenne".into()),
                voice: None,
                reference_audio: None,
                direction: None,
            }],
        };
        save_cast(&dir, &cast).unwrap();
        assert!(dir.join("cast/cast.json").exists());
        let back = load_cast(&dir).unwrap();
        assert_eq!(back.cast.len(), 1);
        assert_eq!(back.cast[0].voice_ref.as_deref(), Some("anziano-solenne"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_sheet_and_the_reading_position_round_trip() {
        let dir = temp_book("sheet");
        let cast = CastFile {
            version: 1,
            meta: Meta {
                reading: Some(ReadingProgress {
                    chapter: Some("Canto III".into()),
                    note: Some("letto fino a capitolo 3".into()),
                }),
                ..Meta::default()
            },
            default_speaker: Some("marta".into()),
            cast: vec![CastMember {
                id: "marta".into(),
                name: Some("Marta".into()),
                engine: None,
                language: None,
                params: None,
                color: Some("#c0504d".into()),
                role: Some("Protagonista".into()),
                description: Some("giovane, voce chiara".into()),
                notes: Some("parla piano".into()),
                voice_set_by: Some("user".into()),
                candidates: Some(vec![CastCandidate {
                    id: "cand-1".into(),
                    engine: Some("ZONOS3-Mini".into()),
                    voice: Some("Lorenzo_it_M_1".into()),
                    voice_ref: None,
                    reference_audio: None,
                    file: Some("/tmp/cand-1.wav".into()),
                    note: Some("Lorenzo".into()),
                    measures: Some(serde_json::json!({ "seconds": 4.2, "chars_per_second": 14.1 })),
                    created_at: Some("now".into()),
                }]),
                voice_ref: None,
                voice: Some("Ginevra_it_F_1".into()),
                reference_audio: None,
                direction: None,
            }],
        };
        save_cast(&dir, &cast).unwrap();
        let back = load_cast(&dir).unwrap();
        assert_eq!(back.cast[0].role.as_deref(), Some("Protagonista"));
        let candidates = back.cast[0].candidates.as_ref().expect("candidates survive the save");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].voice.as_deref(), Some("Lorenzo_it_M_1"));
        assert_eq!(candidates[0].file.as_deref(), Some("/tmp/cand-1.wav"));
        assert_eq!(back.cast[0].color.as_deref(), Some("#c0504d"));
        assert_eq!(back.cast[0].description.as_deref(), Some("giovane, voce chiara"));
        assert_eq!(back.cast[0].notes.as_deref(), Some("parla piano"));
        assert_eq!(back.cast[0].voice_set_by.as_deref(), Some("user"));
        assert_eq!(
            back.meta
                .reading
                .as_ref()
                .and_then(|r| r.chapter.as_deref()),
            Some("Canto III")
        );
        assert_eq!(
            back.meta
                .reading
                .as_ref()
                .and_then(|r| r.note.as_deref()),
            Some("letto fino a capitolo 3")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn marks_are_stored_per_chapter_and_do_not_overwrite_each_other() {
        let dir = temp_book("marks");
        save_cast(
            &dir,
            &CastFile {
                version: 1,
                meta: Meta::default(),
                default_speaker: None,
                cast: vec![],
            }, ) .unwrap();
        for title in ["Canto I", "Canto II"] {
            save_marks(
                &dir,
                &ChapterMarks {
                    version: 1,
                    chapter: title.into(),
                    marks: vec![Mark {
                        chapter: None,
                        quote: format!("frase di {title}"),
                        occurrence: 1,
                        speaker: Some("narratore".into()),
                        direction: None,
                    }],
                }, ) .unwrap();
        }
        let all = all_marks(&dir).unwrap();
        assert_eq!(all.len(), 2);
        let rows = coverage(&["Canto I".to_string(), "Canto II".to_string(), "Canto III".to_string()], &all);
        assert_eq!(rows[0].marks, 1);
        assert_eq!(rows[1].marks, 1);
        assert_eq!(rows[2].marks, 0, "a chapter without marks must be visible");

        // Writing a chapter again replaces only that chapter.
        save_marks(
            &dir,
            &ChapterMarks {
                version: 1,
                chapter: "Canto I".into(),
                marks: vec![],
            }, ) .unwrap();
        let all = all_marks(&dir).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all.iter().find(|c| c.chapter == "Canto I").unwrap().marks.len(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_legacy_single_file_is_split_per_chapter() {
        let legacy = valid_zonos();
        let (cast, chapters) = split_legacy(&legacy);
        assert_eq!(cast.cast.len(), 2);
        assert_eq!(chapters.len(), 1, "both marks belong to Canto I");
        assert_eq!(chapters[0].chapter, "Canto I");
        assert_eq!(chapters[0].marks.len(), 2);

        // The assembled document is equivalent to the legacy one.
        let rebuilt = document_from(&cast, &chapters);
        let report = validate(&rebuilt, &ctx("ZONOS3-Mini", Some(book())));
        assert!(report.ok(), "errors: {:?}", report.errors);
    }

    #[test]
    fn chapter_file_names_are_safe_slugs() {
        assert_eq!(slug("Canto I"), "canto-i");
        assert_eq!(slug("Chapter_01_Documento_senza_titolo"), "chapter-01-documento-senza-titolo");
        assert_eq!(slug("Città e dintorni"), "citta-e-dintorni");
        assert_eq!(slug("???"), "capitolo", "a title with no letters still gets a usable name");
    }

    #[test]
    fn a_chapter_is_cut_at_its_marks() {
        let text = "Il narratore parla. Poi Dante dice: io sono. E il narratore chiude.";
        let marks = vec![
            Mark {
                chapter: Some("Canto I".into()),
                quote: "io sono".into(),
                occurrence: 1,
                speaker: Some("dante".into()),
                direction: None,
            },
        ];
        let out = segments(text, &marks, "narratore");
        assert_eq!(out.len(), 3, "gap, mark, gap: {out:?}");
        assert_eq!(out[0].speaker, "narratore");
        assert_eq!(out[1].speaker, "dante");
        assert_eq!(out[1].text, "io sono");
        assert_eq!(out[2].speaker, "narratore");
        // Nothing is lost or duplicated: the segments rebuild the chapter.
        let rebuilt: String = out.iter().map(|s| s.text.clone()).collect();
        assert_eq!(rebuilt, text);
    }

    #[test]
    fn the_occurrence_selects_which_quotation_is_marked() {
        let text = "primo vento, secondo vento, terzo vento";
        let marks = vec![Mark {
            chapter: None,
            quote: "vento".into(),
            occurrence: 2,
            speaker: Some("dante".into()),
            direction: None,
        }];
        let out = segments(text, &marks, "narratore");
        let marked: Vec<&Segment> = out.iter().filter(|s| s.speaker == "dante").collect();
        assert_eq!(marked.len(), 1);
        assert_eq!(
            text.chars().collect::<String>().matches("vento").count(),
            3,
            "the book must still contain all three" );
        // The second occurrence is the marked one: it follows "secondo ".
        let index = out.iter().position(|s| s.speaker == "dante").unwrap();
        assert!(out[index].text.contains("vento"));
        assert!(out[index - 1].text.ends_with("secondo "), "{:?}", out);
    }

    #[test]
    fn punctuation_between_two_quotations_never_becomes_its_own_block() {
        // The book wraps the handwritten line in quotes: marking the line leaves
        // the closing quote alone between two marks, and a one-character block
        // comes back from the engine as seconds of noise.
        let text = "Poi lesse: \"L'ultima volta. Portami a casa.\" E chiuse il taccuino.";
        let marks = vec![Mark {
            chapter: None,
            quote: "L'ultima volta. Portami a casa.".into(),
            occurrence: 1,
            speaker: Some("nonno".into()),
            direction: None,
        }];
        let out = segments(text, &marks, "narratore");
        assert!(
            out.iter().all(|s| s.text.chars().filter(|c| c.is_alphanumeric()).count() > 0),
            "no silent block: {out:?}" );
        let rebuilt: String = out.iter().map(|s| s.text.clone()).collect();
        assert_eq!(rebuilt, text, "nothing may be lost");

        // Two marks of the same speaker with a short narrator gap keep both.
        let text = "Uno. Il diario. Due. La riga.";
        let marks = vec![
            Mark {
                chapter: None,
                quote: "Il diario.".into(),
                occurrence: 1,
                speaker: Some("nonno".into()),
                direction: None,
            },
            Mark {
                chapter: None,
                quote: "La riga.".into(),
                occurrence: 1,
                speaker: Some("nonno".into()),
                direction: None,
            },
        ];
        let out = segments(text, &marks, "narratore");
        let speakers: Vec<&str> = out.iter().map(|s| s.speaker.as_str()).collect();
        assert_eq!(speakers, vec!["narratore", "nonno", "narratore", "nonno"], "{out:?}");
    }

    #[test]
    fn a_chapter_without_marks_stays_one_voice() {
        let out = segments("Solo testo.", &[], "narratore");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].speaker, "narratore");
        assert_eq!(out[0].text, "Solo testo.");
    }

    #[test]
    fn overlapping_marks_keep_the_first_and_skip_the_second() {
        let text = "Nel mezzo del cammin di nostra vita";
        let marks = vec![
            Mark {
                chapter: None,
                quote: "Nel mezzo del cammin".into(),
                occurrence: 1,
                speaker: Some("dante".into()),
                direction: None,
            },
            Mark {
                chapter: None,
                quote: "del cammin di nostra".into(),
                occurrence: 1,
                speaker: Some("virgilio".into()),
                direction: None,
            },
        ];
        let out = segments(text, &marks, "narratore");
        assert!(
            out.iter().all(|s| s.speaker != "virgilio"),
            "the overlapping mark must be skipped: {out:?}" );
        let rebuilt: String = out.iter().map(|s| s.text.clone()).collect();
        assert_eq!(rebuilt, text);
    }

    #[test]
    fn a_plan_carries_the_default_speaker_and_the_chapter_marks() {
        let dir = temp_book("plan");
        save_cast(
            &dir,
            &CastFile {
                version: 1,
                meta: Meta::default(),
                default_speaker: Some("narratore".into()),
                cast: vec![
                    CastMember {
                        id: "narratore".into(),
                        name: None,
                        engine: None,
                        language: None,
                        params: None,
                        color: None,
                        role: None,
                        description: None,
                        notes: None,
                        voice_set_by: None,
                        candidates: None,
                        voice_ref: None,
                        voice: Some("Ginevra_it_F_1".into()),
                        reference_audio: None,
                        direction: None,
                    },
                    CastMember {
                        id: "dante".into(),
                        name: None,
                        engine: None,
                        language: None,
                        params: None,
                        color: None,
                        role: None,
                        description: None,
                        notes: None,
                        voice_set_by: None,
                        candidates: None,
                        voice_ref: None,
                        voice: Some("Lorenzo_it_M_1".into()),
                        reference_audio: None,
                        direction: Some(Direction {
                            controls: Some({
                                let mut m = serde_json::Map::new();
                                m.insert("gender".into(), json!(-2));
                                m
                            }),
                ..Direction::default()
                        }),
                    },
                ],
            }, ) .unwrap();
        save_marks(
            &dir,
            &ChapterMarks {
                version: 1,
                chapter: "Canto I".into(),
                marks: vec![Mark {
                    chapter: None,
                    quote: "io sono".into(),
                    occurrence: 1,
                    speaker: Some("dante".into()),
                    direction: None,
                }],
            }, ) .unwrap();
        let archive = temp_book("plan-archive");
        let plan = load_plan(&dir, &archive).unwrap().expect("a cast exists");
        assert_eq!(plan.default_speaker, "narratore");
        assert_eq!(plan.speakers.len(), 2);
        assert_eq!(plan.marks_for("Canto I").len(), 1);
        assert_eq!(plan.marks_for("Canto II").len(), 0);
        // The character's own direction is kept for the segments that use it.
        let dante = plan.speaker("dante").unwrap();
        assert!(dante.direction.is_some());
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&archive).ok();
    }

    #[test]
    fn a_plan_reads_the_transcript_of_an_archived_voice() {
        let dir = temp_book("plan-transcript");
        save_cast(
            &dir,
            &CastFile {
                version: 1,
                meta: Meta::default(),
                default_speaker: Some("nonno".into()),
                cast: vec![CastMember {
                    id: "nonno".into(),
                    name: None,
                    engine: None,
                    language: None,
                    params: None,
                    color: None,
                    role: None,
                    description: None,
                    notes: None,
                    voice_set_by: None,
                    candidates: None,
                    voice_ref: Some("nonno-solenne".into()),
                    voice: None,
                    reference_audio: None,
                    direction: None,
                }],
            }, ) .unwrap();
        let archive = temp_book("plan-transcript-archive");
        let mut voices = crate::voice_archive::Archive::default();
        voices.voices.push(crate::voice_archive::VoiceEntry {
            id: "nonno-solenne".into(),
            name: "Nonno solenne".into(),
            description: None,
            engine_id: Some("Qwen3-TTS-12Hz-0.6B-Base".into()),
            language: Some("Italian".into()),
            voice: None,
            reference_audio: None,
            transcript: Some("Cinquant'anni fa, in questo cortile.".into()),
            tags: Vec::new(),
            created_at: None,
            used_in: Vec::new(),
        });
        crate::voice_archive::save(&archive, &voices).unwrap();

        let plan = load_plan(&dir, &archive).unwrap().expect("a cast exists");
        let speaker = plan.speaker("nonno").unwrap();
        assert_eq!(
            speaker.transcript.as_deref(),
            Some("Cinquant'anni fa, in questo cortile.") );
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&archive).ok();
    }

    fn cast_with_direction(id: &str, direction: Option<Direction>) -> CastMember {
        CastMember {
            id: id.into(),
            name: None,
            engine: None,
            language: None,
            params: None,
            color: None,
            role: None,
            description: None,
            notes: None,
            voice_set_by: None,
            candidates: None,
            voice_ref: None,
            voice: Some("serena".into()),
            reference_audio: None,
            direction,
        }
    }

    fn qwen_instruct(text: &str) -> Direction {
        Direction {
            instruct: Some(text.into()),
                ..Direction::default()
        }
    }

    #[test]
    fn a_retry_gives_back_the_instruction_of_the_character() {
        let dir = temp_book("pieces-instruct");
        save_cast(
            &dir,
            &CastFile {
                version: 1,
                meta: Meta::default(),
                default_speaker: Some("narratore".into()),
                cast: vec![
                    cast_with_direction("narratore", None),
                    cast_with_direction("dante", Some(qwen_instruct("Read this angrily"))),
                ],
            }, ) .unwrap();
        save_pieces(
            &dir,
            &PieceList {
                version: 1,
                chapter: "Canto I".into(),
                pieces: vec![Piece {
                    index: 0,
                    speaker: "dante".into(),
                    engine: None,
                    direction: None,
                    chars: 10,
                    file: None,
                }],
            }, ) .unwrap();
        let archive = temp_book("pieces-instruct-archive");
        let piece = piece_voice(&dir, &archive, "Canto I", 0).expect("the piece exists");
        assert_eq!(
            piece.instruct.as_deref(),
            Some("Read this angrily"),
            "the character's instruction must survive a retry" );

        let mut extra = std::collections::HashMap::new();
        extra.insert("instruct".into(), "Read calmly".into());
        extra.insert("steer".into(), "{\"pace\":1}".into());
        extra.insert("ref_text".into(), "the session transcript".into());
        piece.apply_to(&mut extra, "Qwen3-TTS-12Hz-1.7B-CustomVoice", None);
        assert_eq!(
            extra.get("instruct").map(String::as_str),
            Some("Read this angrily") );
        assert!(extra.get("steer").is_none(), "Qwen has no cursor doses: {extra:?}");
        // No clip of its own: the session's transcript stays with the session's clip.
        assert_eq!(
            extra.get("ref_text").map(String::as_str),
            Some("the session transcript") );
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&archive).ok();
    }

    #[test]
    fn a_piece_speaking_the_same_clip_keeps_the_session_transcript() {
        // The character speaks the very recording the session carries, so the
        // session transcript describes it: dropping it would make the clone less
        // faithful for no reason.
        let dir = temp_book("same-clip");
        let clip = dir.join("voce.wav");
        std::fs::write(&clip, b"RIFFfake").unwrap();
        let voice = PieceVoice {
            engine: None,
            params: None,
            language: None,
            voice: None,
            reference_audio: Some(clip.to_string_lossy().to_string()),
            transcript: None,
            steer: None,
            instruct: None,
        };
        let mut extra = std::collections::HashMap::new();
        extra.insert("ref_text".into(), "il testo della registrazione".into());
        voice.apply_to(&mut extra, "Qwen3-TTS-12Hz-0.6B-Base", Some(&clip.to_string_lossy()));
        assert_eq!(
            extra.get("ref_text").map(String::as_str),
            Some("il testo della registrazione") );
        // A different clip must not inherit it.
        let other = dir.join("altra.wav");
        std::fs::write(&other, b"RIFFfake").unwrap();
        let mut extra2 = std::collections::HashMap::new();
        extra2.insert("ref_text".into(), "il testo della registrazione".into());
        voice.apply_to(&mut extra2, "Qwen3-TTS-12Hz-0.6B-Base", Some(&other.to_string_lossy()));
        assert!(
            extra2.get("ref_text").is_none(),
            "a different recording must not carry the previous transcript: {extra2:?}" );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_retry_of_a_character_without_a_direction_drops_the_book_wide_instruction() {
        let dir = temp_book("pieces-no-instruct");
        save_cast(
            &dir,
            &CastFile {
                version: 1,
                meta: Meta::default(),
                default_speaker: Some("narratore".into()),
                cast: vec![cast_with_direction("narratore", None)],
            }, ) .unwrap();
        save_pieces(
            &dir,
            &PieceList {
                version: 1,
                chapter: "Canto I".into(),
                pieces: vec![Piece {
                    index: 0,
                    speaker: "narratore".into(),
                    engine: None,
                    direction: None,
                    chars: 10,
                    file: None,
                }],
            }, ) .unwrap();
        let archive = temp_book("pieces-no-instruct-archive");
        let piece = piece_voice(&dir, &archive, "Canto I", 0).unwrap();
        let mut extra = std::collections::HashMap::new();
        extra.insert("instruct".into(), "Read with a whisper".into());
        piece.apply_to(&mut extra, "Qwen3-TTS-12Hz-1.7B-CustomVoice", None);
        assert!(
            extra.get("instruct").is_none(),
            "a character with no direction must not inherit the narrator's: {extra:?}" );
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&archive).ok();
    }

    #[test]
    fn voice_design_rejects_a_preset_voice_and_warns_about_a_clip() {
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "Qwen3-TTS-12Hz-1.7B-VoiceDesign" },
            "cast": [
                { "id": "narratore", "voice": "serena" },
                { "id": "dante", "reference_audio": "x.wav" }
            ],
            "marks": []
        }));
        let mut context = ctx("Qwen3-TTS-12Hz-1.7B-VoiceDesign", Some(book()));
        context.voices_by_engine.remove("Qwen3-TTS-12Hz-1.7B-VoiceDesign");
        let report = validate(&document, &context);
        assert!(
            report .errors .iter() .any(|e| e.contains("has no preset voices")),
            "{:?}",
            report.errors );
        assert!(
            report .warnings .iter() .any(|w| w.contains("the clip is ignored")),
            "{:?}",
            report.warnings );
    }

    #[test]
    fn a_book_without_a_cast_has_no_plan() {
        let dir = temp_book("noplan");
        std::fs::create_dir_all(&dir).unwrap();
        let archive = temp_book("noplan-archive");
        assert!(load_plan(&dir, &archive).unwrap().is_none());
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&archive).ok();
    }

    #[test]
    fn pieces_are_recorded_and_found_by_index() {
        let dir = temp_book("pieces");
        let list = PieceList {
            version: 1,
            chapter: "Canto I".into(),
            pieces: vec![
                Piece {
                    index: 0,
                    speaker: "narratore".into(),
                    engine: None,
                    direction: None,
                    chars: 120,
                    file: Some("chunk_0001.wav".into()),
                },
                Piece {
                    index: 1,
                    speaker: "dante".into(),
                    engine: None,
                    direction: None,
                    chars: 80,
                    file: Some("chunk_0002.wav".into()),
                },
            ],
        };
        save_pieces(&dir, &list).unwrap();
        let found = piece_for(&dir, "Canto I", 1).expect("piece 1");
        assert_eq!(found.speaker, "dante");
        assert!(piece_for(&dir, "Canto I", 7).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_block_is_retried_with_the_voice_it_was_spoken_with() {
        let dir = temp_book("piece-voice");
        let archive = temp_book("piece-voice-archive");
        save_cast(
            &dir,
            &CastFile {
                version: 1,
                meta: Meta::default(),
                default_speaker: Some("narratore".into()),
                cast: vec![
                    CastMember {
                        id: "narratore".into(),
                        name: None,
                        engine: None,
                        language: None,
                        params: None,
                        color: None,
                        role: None,
                        description: None,
                        notes: None,
                        voice_set_by: None,
                        candidates: None,
                        voice_ref: None,
                        voice: Some("Ginevra_it_F_1".into()),
                        reference_audio: None,
                        direction: None,
                    },
                    CastMember {
                        id: "dante".into(),
                        name: None,
                        engine: None,
                        language: None,
                        params: None,
                        color: None,
                        role: None,
                        description: None,
                        notes: None,
                        voice_set_by: None,
                        candidates: None,
                        voice_ref: None,
                        voice: Some("Lorenzo_it_M_1".into()),
                        reference_audio: None,
                        direction: None,
                    },
                ],
            }, ) .unwrap();
        save_pieces(
            &dir,
            &PieceList {
                version: 1,
                chapter: "Canto I".into(),
                pieces: vec![
                    Piece {
                        index: 3,
                        speaker: "narratore".into(),
                        engine: None,
                        direction: None,
                        chars: 10,
                        file: None,
                    },
                    Piece {
                        index: 4,
                        speaker: "dante".into(),
                        engine: None,
                        direction: Some(Direction {
                            controls: Some({
                                let mut m = serde_json::Map::new();
                                m.insert("pace".into(), json!(1));
                                m
                            }),
                ..Direction::default()
                        }),
                        chars: 10,
                        file: None,
                    },
                ],
            }, ) .unwrap();

        let narrator = piece_voice(&dir, &archive, "Canto I", 3).expect("piece 3");
        assert_eq!(narrator.voice.as_deref(), Some("Ginevra_it_F_1"));
        assert!(narrator.steer.is_none());

        let dante = piece_voice(&dir, &archive, "Canto I", 4).expect("piece 4");
        assert_eq!(dante.voice.as_deref(), Some("Lorenzo_it_M_1"));
        assert_eq!(
            dante.steer.as_deref(),
            Some("{\"pace\":1}"),
            "the direction travels with the block, so the retry keeps the tone" );

        assert!(piece_voice(&dir, &archive, "Canto I", 9).is_none());
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&archive).ok();
    }

    #[test]
    fn a_retry_reads_the_engine_the_block_was_spoken_with() {
        let dir = temp_book("piece-engine");
        let archive = temp_book("piece-engine-archive");
        save_cast(
            &dir,
            &CastFile {
                version: 1,
                meta: Meta {
                    engine_id: Some("ZONOS3-Mini".into()),
                    ..Meta::default()
                },
                default_speaker: Some("narratore".into()),
                cast: vec![CastMember {
                    id: "narratore".into(),
                    name: None,
                    engine: None,
                    language: Some("Italian".into()),
                    params: Some({
                        let mut m = std::collections::HashMap::new();
                        m.insert("temperature".to_string(), "0.4".to_string());
                        m
                    }),
                    color: None,
                    role: None,
                    description: None,
                    notes: None,
                    voice_set_by: None,
                    candidates: None,
                    voice_ref: None,
                    voice: Some("Ginevra_it_F_1".into()),
                    reference_audio: None,
                    direction: None,
                }],
            }, ) .unwrap();
        save_pieces(
            &dir,
            &PieceList {
                version: 1,
                chapter: "Canto I".into(),
                pieces: vec![Piece {
                    index: 0,
                    speaker: "narratore".into(),
                    engine: Some("Qwen3-TTS-12Hz-0.6B-CustomVoice".into()),
                    direction: None,
                    chars: 10,
                    file: None,
                }],
            }, ) .unwrap();
        let pv = piece_voice(&dir, &archive, "Canto I", 0).expect("the piece");
        assert_eq!(
            pv.engine.as_deref(),
            Some("Qwen3-TTS-12Hz-0.6B-CustomVoice"),
            "a retry must go back to the engine the block was spoken with"
        );
        assert_eq!(pv.language.as_deref(), Some("Italian"));
        assert_eq!(
            pv.params
                .as_ref()
                .and_then(|p| p.get("temperature"))
                .map(String::as_str),
            Some("0.4")
        );
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&archive).ok();
    }

    #[test]
    fn chapter_lengths_are_character_counts() {
        let lengths = chapter_lengths(&book());
        assert_eq!(lengths.len(), 2);
        let first = &lengths[0];
        assert_eq!(first.title, "Canto I");
        // Counted in characters, not bytes: the book text has no multi-byte
        // characters here, but the unit must be the one pages use.
        assert_eq!(first.total_chars, book()[0].1.chars().count());
    }

    // --- One cast, five engines: the same model, expressed in each engine's
    // own keys. These tests are the place where that mapping is written down.

    const ENGINES: [&str; 6] = [
        "ZONOS3-Mini",
        "Qwen3-TTS-12Hz-0.6B-Base",
        "Qwen3-TTS-12Hz-1.7B-CustomVoice",
        "VoxCPM2",
        "Audio8-TTS-Realistic",
        "OuteTTS-1.0-0.6B",
    ];

    #[test]
    fn each_engine_is_told_a_voice_in_its_own_keys() {
        let table: Vec<(&str, Option<&str>, Option<&str>, Option<&str>)> = ENGINES .iter() .map(|e| (*e, transcript_key(e), instruct_key(e), preset_voice_key(e))) .collect();
        assert_eq!(
            table,
            vec![
                ("ZONOS3-Mini", None, None, None),
                ("Qwen3-TTS-12Hz-0.6B-Base", Some("ref_text"), Some("instruct"), None),
                ("Qwen3-TTS-12Hz-1.7B-CustomVoice", Some("ref_text"), Some("instruct"), None),
                ("VoxCPM2", Some("prompt_text"), Some("voice_description"), None),
                ("Audio8-TTS-Realistic", Some("ref_text"), None, None),
                ("OuteTTS-1.0-0.6B", None, None, Some("speaker")),
            ] );
        assert_eq!(controls_key("ZONOS3-Mini"), Some("steer"));
        for engine in ENGINES {
            if engine != "ZONOS3-Mini" {
                assert_eq!(controls_key(engine), None, "{engine} has no cursor doses");
            }
        }
    }

    #[test]
    fn a_retry_on_voxcpm2_feeds_the_transcript_as_prompt_text() {
        let piece = PieceVoice {
            engine: None,
            params: None,
            language: None,
            voice: None,
            reference_audio: Some("/clips/voce.wav".into()),
            transcript: Some("il testo della registrazione".into()),
            steer: None,
            instruct: Some("A calm middle-aged male narrator".into()),
        };
        let mut extra = std::collections::HashMap::new();
        extra.insert("ref_text".into(), "the session transcript".into());
        extra.insert("voice_description".into(), "the book-wide description".into());
        piece.apply_to(&mut extra, "VoxCPM2", None);
        assert_eq!(
            extra.get("prompt_text").map(String::as_str),
            Some("il testo della registrazione"),
            "VoxCPM2 reads the transcript under prompt_text: {extra:?}" );
        assert_eq!(
            extra.get("voice_description").map(String::as_str),
            Some("A calm middle-aged male narrator") );
        assert!(
            extra.get("instruct").is_none(),
            "the Qwen key must not appear on VoxCPM2: {extra:?}" );
    }

    #[test]
    fn a_retry_on_outetts_restores_the_speaker_profile() {
        let piece = PieceVoice {
            engine: None,
            params: None,
            language: None,
            voice: Some("it-male-narrator".into()),
            reference_audio: None,
            transcript: None,
            steer: None,
            instruct: None,
        };
        let mut extra = std::collections::HashMap::new();
        extra.insert("speaker".into(), "en-female-1-neutral".into());
        piece.apply_to(&mut extra, "OuteTTS-1.0-0.6B", None);
        assert_eq!(
            extra.get("speaker").map(String::as_str),
            Some("it-male-narrator"),
            "the block comes back with the profile it was spoken with: {extra:?}" );
    }

    #[test]
    fn audio8_refuses_a_character_without_the_transcript_of_its_clip() {
        let dir = temp_book("audio8-no-transcript");
        let clip = dir.join("voce.wav");
        std::fs::write(&clip, b"RIFFfake").unwrap();
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "Audio8-TTS-Realistic" },
            "cast": [
                { "id": "narratore", "reference_audio": clip.to_string_lossy() }
            ],
            "marks": []
        }));
        let mut context = ctx("Audio8-TTS-Realistic", None);
        context.voices_by_engine.remove("Audio8-TTS-Realistic");
        let report = validate(&document, &context);
        assert!(
            report.errors.iter().any(|e| e.contains("without its text")),
            "a clip without a transcript cannot be spoken by Audio8: {:#?}",
            report.errors );

        // The same character, coming from the archive with its text, is accepted.
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "Audio8-TTS-Realistic" },
            "cast": [
                { "id": "narratore", "voice_ref": "narratore-anziano",
                  "reference_audio": clip.to_string_lossy() }
            ],
            "marks": []
        }));
        let mut context = ctx("Audio8-TTS-Realistic", None);
        context.voices_by_engine.remove("Audio8-TTS-Realistic");
        context.archive_transcripts.insert(
            "narratore-anziano".into(),
            "Pochi minuti dopo, Richard saliva di corsa".into(), );
        let report = validate(&document, &context);
        assert!(
            !report.errors.iter().any(|e| e.contains("without its text")),
            "an archived voice carries its transcript: {:#?}",
            report.errors );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn outetts_wants_a_profile_name_and_not_a_recording() {
        let dir = temp_book("outetts-cast");
        let clip = dir.join("voce.wav");
        std::fs::write(&clip, b"RIFFfake").unwrap();
        let mut context = ctx("OuteTTS-1.0-0.6B", None);
        context.voices_by_engine.insert("OuteTTS-1.0-0.6B".into(), vec!["it-male-narrator".into(), "en-female-1-neutral".into()]);

        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "OuteTTS-1.0-0.6B" },
            "cast": [
                { "id": "narratore", "reference_audio": clip.to_string_lossy() }
            ],
            "marks": []
        }));
        let report = validate(&document, &context);
        assert!(
            report.errors.iter().any(|e| e.contains("cannot clone at runtime")),
            "a raw recording is not a voice for OuteTTS: {:#?}",
            report.errors );

        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "OuteTTS-1.0-0.6B" },
            "cast": [
                { "id": "narratore", "voice": "it-male-narrator" },
                { "id": "sorella", "voice": "una-voce-inventata" }
            ],
            "marks": []
        }));
        let report = validate(&document, &context);
        assert!(
            report .errors .iter() .any(|e| e.contains("una-voce-inventata")),
            "a profile that is not on disk is refused with the installed list: {:#?}",
            report.errors );
        assert!(
            report.errors.len() == 1 && report.errors[0].contains("una-voce-inventata"),
            "only the invented profile is refused: {:#?}",
            report.errors );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn voxcpm2_takes_a_clip_or_a_description_but_never_a_preset_name() {
        let dir = temp_book("voxcpm2-cast");
        let clip = dir.join("voce.wav");
        std::fs::write(&clip, b"RIFFfake").unwrap();
        let context = ctx("VoxCPM2", None);

        // A description alone is a voice on Voice Design.
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "VoxCPM2" },
            "cast": [
                { "id": "narratore",
                  "direction": { "instruct": "A calm middle-aged male narrator with a deep voice" } }
            ],
            "marks": []
        }));
        let report = validate(&document, &context);
        assert!(
            !report.errors.iter().any(|e| e.contains("neither a voice")),
            "a description is a voice on VoxCPM2: {:#?}",
            report.errors );

        // A preset name is not: this engine has none.
        let document = doc(json!({
            "version": 1,
            "meta": { "engine_id": "VoxCPM2" },
            "cast": [ { "id": "narratore", "voice": "Ginevra_it_F_1" } ],
            "marks": []
        }));
        let report = validate(&document, &context);
        assert!(
            report.errors.iter().any(|e| e.contains("has no preset voices")),
            "a preset name cannot be honoured by VoxCPM2: {:#?}",
            report.errors );
        std::fs::remove_dir_all(&dir).ok();
    }
}