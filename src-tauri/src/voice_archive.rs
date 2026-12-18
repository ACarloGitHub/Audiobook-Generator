//! The reusable voice archive.
//!
//! A voice is chosen once, described, and reused across books: a preset voice of
//! an engine, or a reference recording with its transcript. The archive lives in
//! the app data folder (`Reference_Voices/`), next to the clips it owns, and is
//! referenced from the marks file instead of carrying raw paths.
//!
//! Nothing here generates audio: the archive exists so the cast can point at an
//! id ("anziano-solenne") rather than at a file path that breaks when the folder
//! moves. Usage records (`used_in`) are written by the generation path, never by
//! hand, so "the books where I used this voice" stays a fact instead of a claim.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// File holding the archive, inside the app data folder.
pub const ARCHIVE_FILE: &str = "voices.json";
/// Clips imported into the archive are copied here, so the archive is portable.
pub const CLIPS_DIR: &str = "clips";
pub const CURRENT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Archive {
    pub version: u32,
    #[serde(default)]
    pub voices: Vec<VoiceEntry>,
}

impl Default for Archive {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            voices: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceEntry {
    /// Stable, human-readable id used by the marks file.
    pub id: String,
    /// Display name.
    pub name: String,
    /// What kind of character this voice suits. An agent chooses with this.
    #[serde(default)]
    pub description: Option<String>,
    /// Variant the voice was chosen for, e.g. "ZONOS3-Mini".
    #[serde(default)]
    pub engine_id: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    /// Preset voice of the engine. Mutually exclusive with `reference_audio`.
    #[serde(default)]
    pub voice: Option<String>,
    /// Reference clip, stored relative to the archive folder ("clips/x.wav").
    #[serde(default)]
    pub reference_audio: Option<String>,
    /// Transcript of the reference clip; required by the engines that need it.
    #[serde(default)]
    pub transcript: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    /// Books the voice was actually used in. Written by the generation path.
    #[serde(default)]
    pub used_in: Vec<Usage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Usage {
    pub book: String,
    #[serde(default)]
    pub book_dir: Option<String>,
    pub at: String,
}

/// What an import needs from the caller.
pub struct NewVoice<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub engine_id: Option<&'a str>,
    pub language: Option<&'a str>,
    pub voice: Option<&'a str>,
    pub reference_audio: Option<&'a Path>,
    pub transcript: Option<&'a str>,
    pub tags: &'a [String],
    /// Whether an existing entry with the same id may be overwritten.
    pub replace: bool,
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

pub fn archive_path(dir: &Path) -> PathBuf {
    dir.join(ARCHIVE_FILE)
}

/// Load the archive; a missing file is an empty archive, not an error.
pub fn load(dir: &Path) -> Result<Archive> {
    let path = archive_path(dir);
    if !path.exists() {
        return Ok(Archive::default());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let archive: Archive = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a valid voice archive", path.display()))?;
    Ok(archive)
}

pub fn save(dir: &Path, archive: &Archive) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let path = archive_path(dir);
    let text = serde_json::to_string_pretty(archive)?;
    std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

/// Turn a display name into a stable id: lowercase ASCII words joined by
/// dashes. Accented letters are folded (à -> a) instead of dropped, so
/// "Città" becomes "citta" and not "citt".
pub fn slug(name: &str) -> String {
    fn fold(ch: char) -> Option<char> {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        Some(match lower {
            'a'..='z' | '0'..='9' => lower,
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            'ý' | 'ÿ' => 'y',
            'ß' => 's',
            _ => return None,
        })
    }

    let mut out = String::new();
    let mut last_dash = true;
    for ch in name.chars() {
        match fold(ch) {
            Some(ch) => {
                out.push(ch);
                last_dash = false;
            }
            None => {
                if !last_dash {
                    out.push('-');
                    last_dash = true;
                }
            }
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Check an entry without touching the disk. `installed_voices` are the preset
/// voices the configured engine actually has; pass an empty slice when the
/// engine is unknown, and the check is skipped with a warning.
pub fn validate_entry(
    entry: &VoiceEntry,
    installed_voices: &[String],
    engine_needs_transcript: Option<bool>,
) -> Report {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if entry.name.trim().is_empty() {
        errors.push("the voice needs a name".into());
    }
    if entry.id.trim().is_empty() {
        errors.push("the voice needs an id (derived from the name)".into());
    }
    let has_voice = entry
        .voice
        .as_deref()
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let has_reference = entry
        .reference_audio
        .as_deref()
        .map(|p| !p.trim().is_empty())
        .unwrap_or(false);
    match (has_voice, has_reference) {
        (false, false) => errors.push(
            "the voice needs either a preset voice or a reference clip: without one it cannot speak".into(),
        ),
        (true, true) => errors.push(
            "a voice is either a preset voice or a reference clip, not both: pick one".into(),
        ),
        _ => {}
    }
    if has_voice && !installed_voices.is_empty() {
        let voice = entry.voice.clone().unwrap_or_default();
        if !installed_voices.iter().any(|v| v == &voice) {
            let mut sample: Vec<&str> = installed_voices.iter().take(8).map(|v| v.as_str()).collect();
            sample.sort();
            errors.push(format!(
                "voice '{voice}' is not among the voices installed for this engine; installed voices include: {}",
                sample.join(", ")
            ));
        }
    }
    if has_voice && installed_voices.is_empty() {
        warnings.push(
            "the preset voice was not checked: no installed engine to check it against".into(),
        );
    }
    if has_reference {
        let transcript = entry.transcript.as_deref().unwrap_or("").trim();
        if transcript.is_empty() {
            if engine_needs_transcript == Some(true) {
                errors.push(
                    "this engine needs the transcript of the reference clip: without it the clone is unintelligible".into(),
                );
            } else {
                warnings.push(
                    "no transcript for the reference clip: a clone without the text imitates only the timbre and is less faithful. Ask the user for the text of the recording, or generate the clip from a voice of the app so its text is known".into(),
                );
            }
        }
    }
    if entry.description.as_deref().unwrap_or("").trim().is_empty() {
        warnings.push(
            "no description: an agent chooses voices by description, so without one this voice will never be picked".into(),
        );
    }
    Report { errors, warnings }
}

/// Import a voice: copy any reference clip into the archive, then save the entry.
/// A file that does not pass validation is not imported at all.
/// The transcript of a clip: the one handed in, or the text file sitting next to
/// the recording.
///
/// A transcript is what lets a cloning engine imitate the delivery and not only
/// the timbre, so bringing it along is the default rather than an extra step. The
/// lookup is deliberately local and obvious: same file name, `.txt` extension,
/// which is how recordings already come in from a user.
fn resolve_transcript(
    given: Option<&str>,
    reference: Option<&Path>,
) -> (Option<String>, Option<String>) {
    if let Some(text) = given.map(str::trim).filter(|text| !text.is_empty()) {
        return (Some(text.to_string()), None);
    }
    let Some(clip) = reference else {
        return (None, None);
    };
    let sidecar = clip.with_extension("txt");
    let Ok(text) = std::fs::read_to_string(&sidecar) else {
        return (None, None);
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        return (None, None);
    }
    let name = sidecar
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    (
        Some(text),
        Some(format!(
            "transcript read from '{name}', the text file next to the recording"
        )),
    )
}

pub fn add(dir: &Path, new: NewVoice<'_>, installed_voices: &[String], engine_needs_transcript: Option<bool>) -> Result<(VoiceEntry, Report, Option<PathBuf>)> {
    let id = slug(new.name);
    let (transcript, transcript_note) = resolve_transcript(new.transcript, new.reference_audio);
    let mut archive = load(dir)?;
    let existing = archive.voices.iter().position(|v| v.id == id);
    if existing.is_some() && !new.replace {
        let entry = VoiceEntry {
            id: id.clone(),
            name: new.name.to_string(),
            description: new.description.map(str::to_string),
            engine_id: new.engine_id.map(str::to_string),
            language: new.language.map(str::to_string),
            voice: new.voice.map(str::to_string),
            reference_audio: None,
            transcript: transcript.clone(),
            tags: new.tags.to_vec(),
            created_at: Some(crate::recovery::now_stamp()),
            used_in: Vec::new(),
        };
        let report = Report {
            errors: vec![format!(
                "a voice with id '{id}' already exists; pass replace: true to overwrite it"
            )],
            warnings: Vec::new(),
        };
        return Ok((entry, report, None));
    }

    // Copy the clip inside the archive before storing the relative path, so the
    // archive works even if the original file is later moved or deleted.
    let stored_clip = match new.reference_audio {
        Some(source) => {
            if !source.exists() {
                let entry = VoiceEntry {
                    id,
                    name: new.name.to_string(),
                    description: new.description.map(str::to_string),
                    engine_id: new.engine_id.map(str::to_string),
                    language: new.language.map(str::to_string),
                    voice: new.voice.map(str::to_string),
                    reference_audio: Some(source.to_string_lossy().to_string()),
                    transcript: transcript.clone(),
                    tags: new.tags.to_vec(),
                    created_at: Some(crate::recovery::now_stamp()),
                    used_in: Vec::new(),
                };
                let report = Report {
                    errors: vec![format!(
                        "reference clip '{}' does not exist on this machine",
                        source.display()
                    )],
                    warnings: Vec::new(),
                };
                return Ok((entry, report, None));
            }
            let clips = dir.join(CLIPS_DIR);
            std::fs::create_dir_all(&clips)
                .with_context(|| format!("cannot create {}", clips.display()))?;
            let extension = source
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("wav")
                .to_lowercase();
            let file_name = format!("{id}.{extension}");
            let destination = clips.join(&file_name);
            std::fs::copy(source, &destination).with_context(|| {
                format!(
                    "cannot copy {} into the archive ({})",
                    source.display(),
                    destination.display()
                )
            })?;
            Some(format!("{CLIPS_DIR}/{file_name}"))
        }
        None => None,
    };

    let entry = VoiceEntry {
        id: id.clone(),
        name: new.name.to_string(),
        description: new.description.map(str::to_string),
        engine_id: new.engine_id.map(str::to_string),
        language: new.language.map(str::to_string),
        voice: new.voice.map(str::to_string),
        reference_audio: stored_clip,
        transcript: transcript.clone(),
        tags: new.tags.to_vec(),
        created_at: Some(crate::recovery::now_stamp()),
        used_in: existing
            .and_then(|index| archive.voices.get(index))
            .map(|v| v.used_in.clone())
            .unwrap_or_default(),
    };

    let mut report = validate_entry(&entry, installed_voices, engine_needs_transcript);
    if let Some(note) = transcript_note {
        report.warnings.push(note);
    }
    if !report.ok() {
        // Remove the clip we just copied: nothing half-imported is left behind.
        if let Some(clip) = entry.reference_audio.as_deref() {
            let _ = std::fs::remove_file(dir.join(clip));
        }
        return Ok((entry, report, None));
    }

    match existing {
        Some(index) => archive.voices[index] = entry.clone(),
        None => archive.voices.push(entry.clone()),
    }
    let path = save(dir, &archive)?;
    Ok((entry, report, Some(path)))
}

pub fn find<'a>(archive: &'a Archive, id: &str) -> Option<&'a VoiceEntry> {
    archive.voices.iter().find(|v| v.id == id)
}

/// Remove a voice and its own clip (only if no other entry still points at it).
pub fn remove(dir: &Path, id: &str) -> Result<Option<PathBuf>> {
    let mut archive = load(dir)?;
    let Some(index) = archive.voices.iter().position(|v| v.id == id) else {
        return Ok(None);
    };
    let removed = archive.voices.remove(index);
    save(dir, &archive)?;
    if let Some(clip) = removed.reference_audio.as_deref() {
        let still_used = archive
            .voices
            .iter()
            .any(|v| v.reference_audio.as_deref() == Some(clip));
        if !still_used {
            let _ = std::fs::remove_file(dir.join(clip));
        }
    }
    Ok(Some(archive_path(dir)))
}

/// Record that a voice was used in a book. Called by the generation path only;
/// repeated uses of the same book update the date instead of piling up.
pub fn record_use(dir: &Path, id: &str, book: &str, book_dir: Option<&Path>) -> Result<bool> {
    let mut archive = load(dir)?;
    let Some(entry) = archive.voices.iter_mut().find(|v| v.id == id) else {
        return Ok(false);
    };
    let stamp = crate::recovery::now_stamp();
    match entry.used_in.iter_mut().find(|u| u.book == book) {
        Some(existing) => existing.at = stamp,
        None => entry.used_in.push(Usage {
            book: book.to_string(),
            book_dir: book_dir.map(|d| d.to_string_lossy().to_string()),
            at: stamp,
        }),
    }
    save(dir, &archive)?;
    Ok(true)
}

#[cfg(all(test, feature = "local-tests"))]
#[path = "../../AudiobookGenerator-Tests/rust/voice_archive_tests.rs"]
mod tests;
