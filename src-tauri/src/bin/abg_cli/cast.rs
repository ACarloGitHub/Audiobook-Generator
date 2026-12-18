//! cast tools of abg-cli.
use super::*;

/// Everything the marks validator needs, taken from the current session: the
/// engine, the voices it actually has installed, and the extracted chapters.
/// Extraction failing (no book loaded) is not fatal: quotations are skipped
/// with a warning instead of blocking the whole check.
pub(crate) fn validation_context(s: &Session, pm: &PluginManager) -> direction::ValidationContext {
    let chapters = s .book_path .as_deref() .and_then(|p| input::extract_chapters_from(Path::new(p)).ok()) .map(|chapters| {
            chapters .into_iter() .map(|c| (c.title, c.text)) .collect::<Vec<(String, String)>>()
        });
    let engine = s.engine.clone();
    // One engine per character: every variant's voices are available so each
    // member is checked against the engine it names.
    let known_engines = pm.list_available_models();
    let mut voices_by_engine: HashMap<String, Vec<String>> = HashMap::new();
    for id in &known_engines {
        let voices: Vec<String> = defaults_for(id).voices.into_iter().map(|v| v.id).collect();
        if !voices.is_empty() {
            voices_by_engine.insert(id.clone(), voices);
        }
    }
    direction::ValidationContext {
        engine_id: engine,
        voices_by_engine,
        known_engines,
        chapters,
        chunker_version: recovery::CURRENT_CHUNKER_VERSION,
        archive_transcripts: archive_transcripts(),
    }
}

/// Archive voices that carry the text of their recording, by archive id. The
/// cast cannot hold a transcript itself: an engine that refuses to speak without
/// one (Audio8) is checked against this map before a book is started.
pub(crate) fn archive_transcripts() -> HashMap<String, String> {
    let dir = audiobook_generator_lib::config::paths::reference_voices_dir();
    let mut out = HashMap::new();
    if let Ok(archive) = voice_archive::load(&dir) {
        for entry in &archive.voices {
            if let Some(text) = entry.transcript.as_deref().map(str::trim) {
                if !text.is_empty() {
                    out.insert(entry.id.clone(), text.to_string());
                }
            }
        }
    }
    out
}

/// Resolve every `voice_ref` against the reusable voice archive, filling in the
/// preset voice or the reference clip so the validator sees a concrete voice.
/// An id that is not in the archive is an error: a cast that points nowhere must
/// not reach generation.
pub(crate) fn resolve_voice_refs(
    cast: &mut direction::CastFile,
    archive_dir: &Path,
) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let archive = match voice_archive::load(archive_dir) {
        Ok(archive) => archive,
        Err(e) => {
            warnings.push(format!("the voice archive could not be read: {e}"));
            return (errors, warnings);
        }
    };
    if archive.voices.is_empty() && !cast.cast.is_empty() {
        warnings.push(
            "the voice archive is empty: no character uses a voice_ref yet, so every voice must be written in full in the cast" .into(), );
    }
    for member in cast.cast.iter_mut() {
        let Some(reference) = member.voice_ref.clone() else {
            continue;
        };
        match voice_archive::find(&archive, &reference) {
            Some(entry) => {
                if member.voice.is_none() && member.reference_audio.is_none() {
                    member.voice = entry.voice.clone();
                    member.reference_audio = entry .reference_audio .as_ref() .map(|relative| archive_dir.join(relative).to_string_lossy().to_string());
                }
            }
            None => {
                let ids: Vec<&str> = archive.voices.iter().map(|v| v.id.as_str()).collect();
                errors.push(format!(
                    "cast '{}' points at archive voice '{}', which does not exist; archive voices: {}",
                    member.id,
                    reference,
                    if ids.is_empty() { "(none)".to_string() } else { ids.join(", ") } ));
            }
        }
    }
    (errors, warnings)
}

pub(crate) fn cast_coverage_json(rows: &[direction::CoverageRow]) -> serde_json::Value {
    let missing: Vec<&str> = rows .iter() .filter(|r| r.marks == 0) .map(|r| r.chapter.as_str()) .collect();
    serde_json::json!({
        "chapters": rows.len(),
        "with_marks": rows.iter().filter(|r| r.marks > 0).count(),
        "marks_per_chapter": rows .iter() .map(|r| serde_json::json!({ "chapter": r.chapter, "marks": r.marks })) .collect::<Vec<_>>(),
        "chapters_without_marks": missing,
        "complete": missing.is_empty(),
    })
}

/// The marks tool: who speaks, anchored to quotations, stored per chapter.
///
/// Layout: `<book>/cast/cast.json` (the characters, written once),
/// `<book>/cast/marks/<chapter>.json` (one chapter at a time). Splitting the
/// file matters because an agent reads the book chapter by chapter: a single
/// file would grow to the size of the book and be neither readable nor
/// re-writable in one go.
pub(crate) fn tool_cast(pm: &PluginManager, args: &serde_json::Value) -> Result<String> {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("show");
    let s = session_load();
    let dir: Option<PathBuf> = args .get("dir") .and_then(|v| v.as_str()) .map(PathBuf::from) .or_else(|| s.output_dir.as_ref().map(PathBuf::from));
    let ctx = validation_context(&s, pm);
    let archive_dir = audiobook_generator_lib::config::paths::reference_voices_dir();

    match action {
        // The characters, written once for the whole book.
        "set" => {
            let dir = dir.context(
                "no 'dir' given and no output_dir in the session: say where the book folder is", )?;
            let mut cast = if let Some(value) = args.get("cast") {
                let mut members: Vec<direction::CastMember> =
                    serde_json::from_value(value.clone()).context("'cast' must be an array of characters")?;
                // A repeated `set` must not wipe what is already known about a
                // character: fields omitted in the call keep the existing ones.
                if let Ok(existing) = direction::load_cast(&dir) {
                    for member in members.iter_mut() {
                        let Some(old) = existing.cast.iter().find(|m| m.id == member.id) else {
                            continue;
                        };
                        if member.name.is_none() { member.name = old.name.clone(); }
                        if member.engine.is_none() { member.engine = old.engine.clone(); }
                        if member.language.is_none() { member.language = old.language.clone(); }
                        if member.params.is_none() { member.params = old.params.clone(); }
                        if member.role.is_none() { member.role = old.role.clone(); }
                        if member.description.is_none() { member.description = old.description.clone(); }
                        if member.notes.is_none() { member.notes = old.notes.clone(); }
                        if member.color.is_none() { member.color = old.color.clone(); }
                        if member.voice_set_by.is_none() { member.voice_set_by = old.voice_set_by.clone(); }
                        if member.voice_ref.is_none() { member.voice_ref = old.voice_ref.clone(); }
                        if member.voice.is_none() { member.voice = old.voice.clone(); }
                        if member.reference_audio.is_none() { member.reference_audio = old.reference_audio.clone(); }
                        if member.direction.is_none() { member.direction = old.direction.clone(); }
                        if member.candidates.is_none() { member.candidates = old.candidates.clone(); }
                    }
                }
                direction::CastFile {
                    version: direction::CURRENT_VERSION,
                    meta: direction::Meta::default(),
                    default_speaker: args .get("default_speaker") .and_then(|v| v.as_str()) .map(String::from),
                    cast: members,
                }
            } else if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                let text = std::fs::read_to_string(path) .with_context(|| format!("cannot read {path}"))?;
                let document: direction::DirectionDocument = serde_json::from_str(&text) .with_context(|| format!("{path} is not a valid marks document"))?;
                let (cast, chapters) = direction::split_legacy(&document);
                for chapter in &chapters {
                    direction::save_marks(&dir, chapter)?;
                }
                cast
            } else {
                bail!("missing 'cast' (array of characters) or 'path' (a document to migrate)")
            };
            // The book default engine is only needed for characters that name none.
            let some_member_has_no_engine = cast
                .cast
                .iter()
                .any(|m| m.engine.as_deref().map(str::trim).unwrap_or("").is_empty());
            if cast.meta.engine_id.is_none() && some_member_has_no_engine {
                cast.meta.engine_id = ctx.engine_id.clone();
            }
            if cast.meta.created_at.is_none() {
                cast.meta.created_at = Some(recovery::now_stamp());
            }
            if cast.meta.chunker_version.is_none() {
                cast.meta.chunker_version = Some(ctx.chunker_version);
            }
            if cast.meta.chapters.is_empty() {
                if let Some(chapters) = ctx.chapters.as_deref() {
                    cast.meta.chapters = direction::chapter_lengths(chapters);
                }
            }
            let (ref_errors, ref_warnings) = resolve_voice_refs(&mut cast, &archive_dir);
            // Validate the cast alone: marks are checked chapter by chapter.
            // A character without a voice is a DRAFT state, not a blocker: the
            // cast is written so the Characters panel shows the names, and the
            // missing voices are reported again by `validate` before generating.
            let document = direction::document_from(&cast, &[]);
            let report = direction::validate(&document, &ctx);
            let mut errors: Vec<String> = ref_errors;
            let mut draft_warnings: Vec<String> = Vec::new();
            for e in report.errors {
                if e.contains("there are no marks") {
                    continue;
                }
                if e.contains("has neither a voice nor a reference_audio") {
                    draft_warnings.push(format!("{e} (draft cast: the cast IS saved; assign voices before generating)"));
                } else {
                    errors.push(e);
                }
            }
            if !errors.is_empty() {
                return Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "ok": false,
                    "saved": false,
                    "file": null,
                    "errors": errors,
                    "warnings": report.warnings,
                    "cast": cast.cast.len(),
                    "marks": 0,
                    "note": "ok:false means NOTHING was written. Fix the errors and call cast action=set again.",
                }))?);
            }
            let path = direction::save_cast(&dir, &cast)?;
            let mut warnings = ref_warnings;
            warnings.extend(report.warnings);
            warnings.extend(draft_warnings);
            let empty_sheets: Vec<String> = cast
                .cast
                .iter()
                .filter(|m| {
                    m.role.as_deref().map(str::trim).unwrap_or("").is_empty()
                        && m.description.as_deref().map(str::trim).unwrap_or("").is_empty()
                        && m.notes.as_deref().map(str::trim).unwrap_or("").is_empty()
                })
                .map(|m| m.id.clone())
                .collect();
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "saved": true,
                "file": path.to_string_lossy().to_string(),
                "errors": [],
                "warnings": warnings,
                "cast": cast.cast.len(),
                "empty_sheets": empty_sheets,
                "hint": "the cast is saved. Fill the empty sheets with cast action=sheet (role, description, notes, colour), then add marks with action=add; validate reports the characters that still have no voice",
            }))?)
        }
        // One chapter at a time: never rewrites the other chapters.
        "add" => {
            let dir = dir.context(
                "no 'dir' given and no output_dir in the session: say where the book folder is", )?;
            let chapter = args .get("chapter") .and_then(|v| v.as_str()) .map(str::trim) .filter(|c| !c.is_empty()) .context("missing 'chapter': the exact chapter title")?;
            let marks: Vec<direction::Mark> = match args.get("marks") {
                Some(value) => serde_json::from_value(value.clone()) .context("'marks' must be an array of marks")?,
                None => bail!("missing 'marks': an array of marks for this chapter"),
            };
            // The chapter must exist in the book: a typo would otherwise create
            // a file nobody reads and look like progress.
            if let Some(chapters) = ctx.chapters.as_deref() {
                if !chapters.iter().any(|(title, _)| title == chapter) {
                    let names: Vec<&str> = chapters.iter().map(|(t, _)| t.as_str()).collect();
                    bail!(
                        "chapter '{chapter}' does not exist in this book; chapters: {}",
                        names.join(", ") );
                }
            }
            let mut cast = direction::load_cast(&dir).with_context(|| {
                "no cast yet: run action=set with the characters before adding marks"
            })?;
            let (ref_errors, ref_warnings) = resolve_voice_refs(&mut cast, &archive_dir);
            let chapter_marks = direction::ChapterMarks {
                version: direction::CURRENT_VERSION,
                chapter: chapter.to_string(),
                marks: marks.clone(),
            };
            let document = direction::document_from(&cast, &[chapter_marks.clone()]);
            let report = direction::validate(&document, &ctx);
            let mut errors = ref_errors;
            errors.extend(report.errors);
            if !errors.is_empty() {
                return Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "ok": false,
                    "saved": false,
                    "file": null,
                    "chapter": chapter,
                    "errors": errors,
                    "warnings": report.warnings,
                    "coverage": serde_json::Value::Null,
                }))?);
            }
            let path = direction::save_marks(&dir, &chapter_marks)?;
            let all = direction::all_marks(&dir)?;
            let titles: Vec<String> = ctx .chapters .as_deref() .map(|c| c.iter().map(|(t, _)| t.clone()).collect()) .unwrap_or_else(|| all.iter().map(|m| m.chapter.clone()).collect());
            let rows = direction::coverage(&titles, &all);
            let mut warnings = ref_warnings;
            warnings.extend(report.warnings);
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "file": path.to_string_lossy().to_string(),
                "chapter": chapter,
                "marks": marks.len(),
                "errors": [],
                "warnings": warnings,
                "coverage": cast_coverage_json(&rows),
            }))?)
        }
        // Voice proposals under a character: remove a discarded candidate or
        // clear them all once the voice is chosen.
        "candidates" => {
            let dir = dir.context("no 'dir' given and no output_dir in the session")?;
            let id = args .get("id") .and_then(|v| v.as_str()) .map(str::trim) .filter(|s| !s.is_empty()) .context("missing 'id': the character")?;
            let mut cast = direction::load_cast(&dir).with_context(|| "no cast yet")?;
            let Some(index) = cast.cast.iter().position(|m| m.id == id) else {
                bail!("cast '{id}' is not in the cast");
            };
            {
                let member = &mut cast.cast[index];
                if args.get("clear").and_then(|v| v.as_bool()).unwrap_or(false) {
                    member.candidates = None;
                } else if let Some(remove) = args.get("remove").and_then(|v| v.as_str()) {
                    if let Some(list) = member.candidates.as_mut() {
                        list.retain(|c| c.id != remove);
                        if list.is_empty() {
                            member.candidates = None;
                        }
                    }
                } else {
                    bail!("say what to do: 'remove' a candidate id, or 'clear': true");
                }
            }
            direction::save_cast(&dir, &cast)?;
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "id": id,
                "candidates": cast.cast[index].candidates.clone().unwrap_or_default(),
            }))?)
        }
        // A character's sheet and the reading reminder, filled while reading.
        // Kept apart from `set` so the agent can update one sheet without
        // rewriting the whole cast.
        "sheet" => {
            let dir = dir.context(
                "no 'dir' given and no output_dir in the session: say where the book folder is", )?;
            let mut cast = direction::load_cast(&dir).with_context(|| {
                "no cast yet: run action=set with the characters before filling the sheets"
            })?;
            let mut touched = false;
            if let Some(reading) = args.get("reading") {
                let chapter = reading .get("chapter") .and_then(|v| v.as_str()) .map(str::trim) .filter(|s| !s.is_empty()) .map(str::to_string);
                let note = reading .get("note") .and_then(|v| v.as_str()) .map(str::to_string);
                cast.meta.reading = Some(direction::ReadingProgress { chapter, note });
                touched = true;
            }
            let sheets: Vec<serde_json::Value> = match args.get("sheets") {
                Some(v) => v .as_array() .cloned() .context("'sheets' must be an array of sheets")?,
                None => match args.get("id").and_then(|v| v.as_str()) {
                    Some(_) => vec![args.clone()],
                    None => Vec::new(),
                },
            };
            for fields in &sheets {
                let Some(id) = fields .get("id") .and_then(|v| v.as_str()) .map(str::trim) .filter(|s| !s.is_empty()) else {
                    bail!("each sheet needs its character 'id'");
                };
                let Some(index) = cast.cast.iter().position(|m| m.id == id) else {
                    let ids: Vec<&str> = cast.cast.iter().map(|m| m.id.as_str()).collect();
                    bail!("cast '{id}' is not in the cast; ids: {}", ids.join(", "));
                };
                let member = &mut cast.cast[index];
                let text_field = |key: &str| {
                    fields .get(key) .and_then(|v| v.as_str()) .map(|s| s.trim().to_string()) .filter(|s| !s.is_empty())
                };
                if let Some(name) = text_field("name") {
                    member.name = Some(name);
                }
                if let Some(role) = text_field("role") {
                    member.role = Some(role);
                }
                if let Some(description) = text_field("description") {
                    member.description = Some(description);
                }
                if let Some(notes) = text_field("notes") {
                    member.notes = Some(notes);
                }
                if let Some(color) = text_field("color") {
                    member.color = Some(color);
                }
                touched = true;
            }
            if !touched {
                bail!(
                    "nothing to write: give a character 'id' with its sheet fields, or 'reading'"
                );
            }
            direction::save_cast(&dir, &cast)?;
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "file": direction::cast_path(&dir).to_string_lossy().to_string(),
                "cast": cast.cast,
                "reading": cast.meta.reading,
            }))?)
        }
        "show" => {
            let dir = dir.context("no 'dir' given and no output_dir in the session")?;
            if let Some(chapter) = args.get("chapter").and_then(|v| v.as_str()) {
                let marks = direction::load_marks(&dir, chapter)?;
                return Ok(serde_json::to_string_pretty(&marks)?);
            }
            let (cast, marks) = direction::assemble(&dir)?;
            let titles: Vec<String> = ctx .chapters .as_deref() .map(|c| c.iter().map(|(t, _)| t.clone()).collect()) .unwrap_or_else(|| marks.iter().map(|m| m.chapter.clone()).collect());
            let rows = direction::coverage(&titles, &marks);
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "cast_file": direction::cast_path(&dir).to_string_lossy().to_string(),
                "cast": cast,
                "coverage": cast_coverage_json(&rows),
            }))?)
        }
        "validate" => {
            let dir = dir.context("no 'dir' given and no output_dir in the session")?;
            let (mut cast, marks) = match direction::assemble(&dir) {
                Ok(pair) => pair,
                Err(_) => {
                    // Legacy single file: read it, say so, and let the caller migrate.
                    let document = direction::load_legacy(&dir)?;
                    return Ok(serde_json::to_string_pretty(&serde_json::json!({
                        "ok": false,
                        "file": direction::cast_path(&dir).to_string_lossy().to_string(),
                        "errors": [format!(
                            "this book still uses the old single file {}: import it with action=set and a 'path'",
                            direction::LEGACY_FILE )],
                        "warnings": [],
                        "coverage": serde_json::Value::Null,
                        "marks": document.marks.len(),
                    }))?);
                }
            };
            let (ref_errors, ref_warnings) = resolve_voice_refs(&mut cast, &archive_dir);
            let document = direction::document_from(&cast, &marks);
            let report = direction::validate(&document, &ctx);
            let mut errors = ref_errors;
            errors.extend(report.errors);
            let titles: Vec<String> = ctx .chapters .as_deref() .map(|c| c.iter().map(|(t, _)| t.clone()).collect()) .unwrap_or_else(|| marks.iter().map(|m| m.chapter.clone()).collect());
            let rows = direction::coverage(&titles, &marks);
            let mut warnings = ref_warnings;
            warnings.extend(report.warnings);
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "ok": errors.is_empty(),
                "file": direction::cast_path(&dir).to_string_lossy().to_string(),
                "errors": errors,
                "warnings": warnings,
                "cast": cast.cast.len(),
                "marks": document.marks.len(),
                "coverage": cast_coverage_json(&rows),
            }))?)
        }
        other => bail!("unknown cast action '{other}'"),
    }
}
