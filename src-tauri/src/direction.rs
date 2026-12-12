//! The marks file: who speaks, and how.
//!
//! An external agent reads the book through `abg-cli`, decides who speaks and
//! with which voice (and, where the engine allows it, with which direction), and
//! writes `<book_dir>/direction.json`. This module holds that model and the
//! validator; nothing here generates audio.
//!
//! Two rules decided with Carlo on 2026-12-08 shape everything below:
//!   * marks are anchored to **quotations** of the extracted text, never to
//!     character positions, so they survive a re-extraction;
//!   * the direction is written **in the language of the engine the file was
//!     written for** (Zonos numeric controls, Qwen natural-language instruct,
//!     nothing at all on the engines that have no such control). A direction the
//!     engine cannot apply is an error, never a silent drop.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// File name inside the book folder, next to `failed_chunks.json`.
pub const DIRECTION_FILE: &str = "direction.json";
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
    /// Preset voice id the engine knows.
    #[serde(default)]
    pub voice: Option<String>,
    /// Path to a reference recording, for cloning engines.
    #[serde(default)]
    pub reference_audio: Option<String>,
    /// Default direction for this character; a mark may override it.
    #[serde(default)]
    pub direction: Option<Direction>,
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    /// Engine the marks will be applied with (variant name).
    pub engine_id: Option<String>,
    /// Preset voices actually installed for that engine.
    pub voices: Vec<String>,
    /// Extracted chapters: (title, text). None when no book is loaded.
    pub chapters: Option<Vec<(String, String)>>,
    /// Chunker generation of the running code, to compare with the file.
    pub chunker_version: u32,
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
            doc.version
        ));
    }

    let engine = doc
        .meta
        .engine_id
        .clone()
        .or_else(|| ctx.engine_id.clone());
    match &engine {
        None => warnings.push(
            "meta.engine_id is missing and no engine is configured: the direction cannot be checked against an engine".into(),
        ),
        Some(e) if ctx.engine_id.as_deref().map(|c| c != e).unwrap_or(false) => {
            warnings.push(format!(
                "the file was written for '{e}' but the session engine is '{}': the marks will be rejected at generation time",
                ctx.engine_id.clone().unwrap_or_default()
            ));
        }
        _ => {}
    }
    if let Some(declared) = doc.meta.chunker_version {
        if declared != ctx.chunker_version {
            warnings.push(format!(
                "the file was written with chunker version {declared}, this build uses {}: quotations were re-checked, so the marks still apply if the text is unchanged",
                ctx.chunker_version
            ));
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
        let has_voice = member
            .voice
            .as_deref()
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        let has_reference = member
            .reference_audio
            .as_deref()
            .map(|p| !p.trim().is_empty())
            .unwrap_or(false);
        if !has_voice && !has_reference {
            errors.push(format!(
                "cast '{id}' has neither a voice nor a reference_audio: it cannot be spoken"
            ));
        }
        if has_voice && !ctx.voices.is_empty() {
            let voice = member.voice.clone().unwrap_or_default();
            if !ctx.voices.iter().any(|v| v == &voice) {
                let mut sample: Vec<&str> = ctx.voices.iter().take(8).map(|v| v.as_str()).collect();
                sample.sort();
                errors.push(format!(
                    "cast '{id}' uses voice '{voice}', which the configured engine does not have; installed voices include: {}",
                    sample.join(", ")
                ));
            }
        }
        if has_reference {
            let path = Path::new(member.reference_audio.as_deref().unwrap_or_default());
            if !path.exists() {
                errors.push(format!(
                    "cast '{id}' points at reference audio '{}', which does not exist on this machine",
                    path.display()
                ));
            }
        }
        if let Some(direction) = &member.direction {
            validate_direction(direction, &format!("cast '{}'", id), engine.as_deref(), &mut errors);
        }
    }

    if let Some(default_speaker) = &doc.default_speaker {
        if !doc.cast.iter().any(|m| m.id == *default_speaker) {
            errors.push(format!(
                "default_speaker '{default_speaker}' is not one of the cast ids"
            ));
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
                    "{where_} names speaker '{speaker}', which is not in the cast"
                ));
            }
        } else {
            errors.push(format!(
                "{where_} does not declare a speaker (no default is applied to a mark)"
            ));
        }
        if mark.occurrence == 0 {
            errors.push(format!(
                "{where_} has occurrence 0: occurrences start at 1"
            ));
        }
        if let Some(direction) = &mark.direction {
            validate_direction(direction, &where_, engine.as_deref(), &mut errors);
        }

        let Some(chapter_title) = &mark.chapter else {
            errors.push(format!(
                "{where_} does not declare a chapter: every mark must name one"
            ));
            continue;
        };
        match &ctx.chapters {
            None => warnings.push(format!(
                "{where_}: quotations were not checked because no book is loaded"
            )),
            Some(chapters) => {
                match chapters.iter().find(|(title, _)| title == chapter_title) {
                    None => {
                        let names: Vec<&str> = chapters.iter().map(|(t, _)| t.as_str()).collect();
                        errors.push(format!(
                            "{where_} refers to a chapter that does not exist in this book; chapters: {}",
                            names.join(", ")
                        ));
                    }
                    Some((_, text)) => {
                        let found = text.matches(mark.quote.as_str()).count();
                        if found == 0 {
                            errors.push(format!(
                                "{where_}: the quotation \"{}\" is not in the extracted text of that chapter (the match is literal)",
                                mark.quote
                            ));
                        } else if mark.occurrence > found {
                            errors.push(format!(
                                "{where_}: the quotation occurs {found} time(s) in that chapter, so occurrence {} cannot be selected",
                                mark.occurrence
                            ));
                        }
                    }
                }
            }
        }
    }

    if errors.is_empty() && engine.as_deref().map(is_zonos).unwrap_or(false) {
        warnings.push(
            "ZONOS3-Mini cursor names and ranges are checked when the engine runs, not here: validation never starts a GPU engine".into(),
        );
    }

    Report { errors, warnings }
}

fn is_zonos(engine: &str) -> bool {
    engine.starts_with("ZONOS3")
}

fn is_qwen(engine: &str) -> bool {
    engine.starts_with("Qwen3-TTS")
}

fn validate_direction(
    direction: &Direction,
    context: &str,
    engine: Option<&str>,
    errors: &mut Vec<String>,
) {
    let has_controls = direction.controls.is_some();
    let has_accents = direction.accents.is_some();
    let has_instruct = direction
        .instruct
        .as_deref()
        .map(|i| !i.trim().is_empty())
        .unwrap_or(false);

    let Some(engine) = engine else {
        errors.push(format!(
            "{context} declares a direction but no engine is known: write meta.engine_id"
        ));
        return;
    };

    if is_zonos(engine) {
        if has_instruct {
            errors.push(format!(
                "{context}: 'instruct' is not a ZONOS3-Mini control; use 'controls' (numeric doses) and/or 'accents'"
            ));
        }
        for (label, block) in [("controls", &direction.controls), ("accents", &direction.accents)] {
            let Some(block) = block else { continue };
            for (name, value) in block {
                if !value.is_number() {
                    errors.push(format!(
                        "{context}: '{label}.{name}' must be a number, got {value}"
                    ));
                }
            }
        }
        return;
    }

    if is_qwen(engine) {
        if has_controls || has_accents {
            errors.push(format!(
                "{context}: 'controls' and 'accents' are ZONOS3-Mini controls; Qwen3-TTS takes a natural-language 'instruct'"
            ));
        }
        if engine.contains("Base") {
            if has_instruct {
                errors.push(format!(
                    "{context}: the Qwen3-TTS Base variant clones a voice and has no 'instruct'; use a Custom Voice or Voice Design variant"
                ));
            }
            return;
        }
        if !has_instruct {
            errors.push(format!(
                "{context}: Qwen3-TTS needs an 'instruct' string, e.g. \"Read this angrily, raising the voice at the end\""
            ));
        }
        return;
    }

    if has_controls || has_accents || has_instruct {
        errors.push(format!(
            "{context}: '{engine}' has no direction control; only ZONOS3-Mini (controls/accents) and Qwen3-TTS (instruct) do — remove the direction block"
        ));
    }
}

/// Where the marks live for a given book folder.
pub fn path_in(book_dir: &Path) -> PathBuf {
    book_dir.join(DIRECTION_FILE)
}

/// Read a document from disk.
pub fn load(book_dir: &Path) -> Result<DirectionDocument> {
    let path = path_in(book_dir);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("no {} in {}", DIRECTION_FILE, book_dir.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
}

/// Write a document, creating the folder when needed.
pub fn save(book_dir: &Path, doc: &DirectionDocument) -> Result<PathBuf> {
    std::fs::create_dir_all(book_dir)
        .with_context(|| format!("cannot create {}", book_dir.display()))?;
    let path = path_in(book_dir);
    let text = serde_json::to_string_pretty(doc)?;
    std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

/// Chapter titles and lengths, for `meta.chapters`.
pub fn chapter_lengths(chapters: &[(String, String)]) -> Vec<ChapterLength> {
    chapters
        .iter()
        .map(|(title, text)| ChapterLength {
            title: title.clone(),
            total_chars: text.chars().count(),
        })
        .collect()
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
                "Nel mezzo del cammin di nostra vita. Poi disse: il vento. E ancora il vento.",
            ),
            chapter("Canto II", "Altro testo, senza la frase cercata."),
        ]
    }

    fn doc(value: serde_json::Value) -> DirectionDocument {
        serde_json::from_value(value).expect("document must parse")
    }

    fn ctx(engine: &str, chapters: Option<Vec<(String, String)>>) -> ValidationContext {
        ValidationContext {
            engine_id: Some(engine.to_string()),
            voices: vec!["Ginevra_it_F_1".into(), "Lorenzo_it_M_1".into()],
            chapters,
            chunker_version: 2,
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
            report.errors
        );
    }

    #[test]
    fn an_unknown_voice_is_reported_with_examples() {
        let mut document = valid_zonos();
        document.cast[0].voice = Some("Voce_Inventata".into());
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("Voce_Inventata") && e.contains("installed voices")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn a_default_speaker_outside_the_cast_is_reported() {
        let mut document = valid_zonos();
        document.default_speaker = Some("nessuno".into());
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("default_speaker 'nessuno'")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn an_unknown_chapter_is_reported_with_the_real_titles() {
        let mut document = valid_zonos();
        document.marks[0].chapter = Some("Canto IX".into());
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("Canto IX") && e.contains("Canto I")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn an_invented_quotation_is_reported() {
        let mut document = valid_zonos();
        document.marks[0].quote = "Una frase che non esiste".into();
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("is not in the extracted text")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn an_occurrence_beyond_the_real_count_is_reported() {
        let mut document = valid_zonos();
        document.marks[1].occurrence = 3; // "il vento" occurs twice
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("occurs 2 time(s)")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn a_mark_without_speaker_is_reported() {
        let mut document = valid_zonos();
        document.marks[0].speaker = None;
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("does not declare a speaker")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn an_undeclared_speaker_is_reported() {
        let mut document = valid_zonos();
        document.marks[0].speaker = Some("paolo".into());
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("speaker 'paolo'")),
            "{:?}",
            report.errors
        );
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
            report.errors
        );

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
            report.errors
        );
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
            report.errors
        );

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
            report.errors
        );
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
            report.errors
        );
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
            report.warnings
        );
    }

    #[test]
    fn the_engine_mismatch_is_a_warning_not_a_blocker() {
        let report = validate(&valid_zonos(), &ctx("Qwen3-TTS-12Hz-0.6B-CustomVoice", Some(book())));
        assert!(
            report.warnings.iter().any(|w| w.contains("was written for 'ZONOS3-Mini'")),
            "{:?}",
            report.warnings
        );
    }

    #[test]
    fn a_document_without_version_is_rejected() {
        let mut document = valid_zonos();
        document.version = 99;
        let report = validate(&document, &ctx("ZONOS3-Mini", Some(book())));
        assert!(
            report.errors.iter().any(|e| e.contains("version 99")),
            "{:?}",
            report.errors
        );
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
}