//! voice tools of abg-cli.
use super::*;

/// The reusable voice archive: a voice chosen once, described, reused across
/// books. Lives in the app data folder (`Reference_Voices/`), next to the clips
/// it owns. Purely additive: nothing in the generation path depends on it yet.
pub(crate) async fn tool_voice(args: &serde_json::Value) -> Result<String> {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
    let dir = audiobook_generator_lib::config::paths::reference_voices_dir();
    match action {
        "audition" => run_audition(args).await,
        "add" => {
            let name = args .get("name") .and_then(|v| v.as_str()) .map(str::trim) .filter(|n| !n.is_empty()) .context("missing 'name': give the voice a display name")?;
            let engine = args .get("engine") .and_then(|v| v.as_str()) .map(String::from);
            // Voices actually installed for that engine: the archive must not
            // accept a preset the engine cannot speak with.
            let installed: Vec<String> = engine .as_deref() .map(|e| defaults_for(e).voices.into_iter().map(|v| v.id).collect()) .unwrap_or_default();
            let needs_transcript = engine .as_deref() .map(|e| defaults_for(e).needs_reference_transcript);
            let tags: Vec<String> = args .get("tags") .and_then(|v| v.as_array()) .map(|a| {
                    a.iter() .filter_map(|t| t.as_str().map(str::to_string)) .collect()
                }) .unwrap_or_default();
            let reference = args .get("reference_audio") .and_then(|v| v.as_str()) .map(PathBuf::from);
            let new = voice_archive::NewVoice {
                name,
                description: args.get("description").and_then(|v| v.as_str()),
                engine_id: engine.as_deref(),
                language: args.get("language").and_then(|v| v.as_str()),
                voice: args.get("voice").and_then(|v| v.as_str()),
                reference_audio: reference.as_deref(),
                transcript: args.get("transcript").and_then(|v| v.as_str()),
                tags: &tags,
                replace: args .get("replace") .and_then(|v| v.as_bool()) .unwrap_or(false),
            };
            let (entry, report, file) =
                voice_archive::add(&dir, new, &installed, needs_transcript)?;
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "ok": report.ok(),
                "id": entry.id,
                "file": file.map(|p| p.to_string_lossy().to_string()),
                "archive": voice_archive::archive_path(&dir).to_string_lossy().to_string(),
                "errors": report.errors,
                "warnings": report.warnings,
            }))?)
        }
        "list" => {
            let archive = voice_archive::load(&dir)?;
            let engine = args.get("engine").and_then(|v| v.as_str());
            let tag = args.get("tag").and_then(|v| v.as_str());
            let voices: Vec<serde_json::Value> = archive .voices .iter() .filter(|v| engine.map(|e| v.engine_id.as_deref() == Some(e)).unwrap_or(true)) .filter(|v| tag.map(|t| v.tags.iter().any(|x| x == t)).unwrap_or(true)) .map(|v| {
                    serde_json::json!({
                        "id": v.id,
                        "name": v.name,
                        "description": v.description,
                        "engine": v.engine_id,
                        "language": v.language,
                        "kind": if v.voice.is_some() { "preset" } else { "reference" },
                        "tags": v.tags,
                        "used_in": v.used_in.len(),
                    })
                }) .collect();
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "archive": voice_archive::archive_path(&dir).to_string_lossy().to_string(),
                "count": voices.len(),
                "voices": voices,
            }))?)
        }
        "show" => {
            let id = args .get("id") .and_then(|v| v.as_str()) .context("missing 'id'")?;
            let archive = voice_archive::load(&dir)?;
            let entry = voice_archive::find(&archive, id).with_context(|| {
                let ids: Vec<&str> = archive.voices.iter().map(|v| v.id.as_str()).collect();
                format!("no voice '{id}' in the archive; voices: {}", ids.join(", "))
            })?;
            Ok(serde_json::to_string_pretty(entry)?)
        }
        "remove" => {
            let id = args .get("id") .and_then(|v| v.as_str()) .context("missing 'id'")?;
            let removed = voice_archive::remove(&dir, id)?;
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "ok": removed.is_some(),
                "removed": id,
                "note": if removed.is_some() { "the voice and its own clip were deleted" } else { "no voice with that id" },
            }))?)
        }
        // One row of the user's personal quality register: written after the user
        // has listened to something, never on the app's own behalf.
        "note" => {
            let row = quality_note_row(args)?;
            let entry = audiobook_generator_lib::plugin_manager::append_quality_note(row)
                .map_err(|e| anyhow::anyhow!(e))?;
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "file": audiobook_generator_lib::plugin_manager::quality_notes_path().to_string_lossy().to_string(),
                "entry": entry,
            }))?)
        }
        other => bail!("unknown voice action '{other}'"),
    }
}

/// File name of one sample: numbered, so the order the agent proposed survives,
/// and carrying the label, so a folder full of samples is readable by hand.
pub(crate) fn sample_file_name(index: usize, label: &str) -> String {
    format!("{:02}-{}.wav", index + 1, utils::sanitize_filename(label))
}

/// Read the candidates of an audition round: 2-4 of them, each either a preset
/// voice id as a bare string, or an object with `voice`, `voice_ref` (archive id)
/// or `reference_audio`. Every name is checked against what actually exists, and
/// a rejection names the accepted ids: an agent that cannot listen must not be
/// left guessing why a voice was refused.
pub(crate) fn audition_candidates(
    value: &serde_json::Value,
    installed: &[String],
    archive: &voice_archive::Archive,
    archive_dir: &Path,
) -> Result<Vec<Candidate>> {
    let list = value .as_array() .context("'candidates' must be an array of 2-4 voices")?;
    if list.len() < AUDITION_MIN_CANDIDATES || list.len() > AUDITION_MAX_CANDIDATES {
        bail!(
            "give {} to {} candidates, not {}: the point is to compare a few voices, not to fill a page",
            AUDITION_MIN_CANDIDATES,
            AUDITION_MAX_CANDIDATES,
            list.len() );
    }
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let candidate = match item {
            serde_json::Value::String(voice) => {
                check_preset_voice(voice, installed)?;
                Candidate {
                    label: voice.clone(),
                    voice: Some(voice.clone()),
                    reference_audio: None,
                    transcript: None,
                }
            }
            serde_json::Value::Object(map) => {
                let voice = map.get("voice").and_then(|v| v.as_str());
                let voice_ref = map.get("voice_ref").and_then(|v| v.as_str());
                let reference = map.get("reference_audio").and_then(|v| v.as_str());
                match (voice, voice_ref, reference) {
                    (Some(voice), None, None) => {
                        check_preset_voice(voice, installed)?;
                        Candidate {
                            label: voice.to_string(),
                            voice: Some(voice.to_string()),
                            reference_audio: None,
                            transcript: None,
                        }
                    }
                    (None, Some(id), None) => {
                        let entry = voice_archive::find(archive, id).with_context(|| {
                            let ids: Vec<&str> = archive.voices.iter().map(|v| v.id.as_str()).collect();
                            format!(
                                "candidate '{id}' is not in the voice archive; archive voices: {}",
                                if ids.is_empty() { "(none)".to_string() } else { ids.join(", ") } )
                        })?;
                        let reference = entry .reference_audio .as_ref() .map(|relative| archive_dir.join(relative).to_string_lossy().to_string());
                        if entry.voice.is_none() && reference.is_none() {
                            bail!(
                                "archive voice '{id}' carries neither a preset voice nor a reference clip" );
                        }
                        Candidate {
                            label: id.to_string(),
                            voice: entry.voice.clone(),
                            reference_audio: reference,
                            transcript: entry.transcript.clone(),
                        }
                    }
                    (None, None, Some(reference)) => {
                        let path = PathBuf::from(reference);
                        if !path.is_file() {
                            bail!("candidate '{reference}': no such file");
                        }
                        Candidate {
                            label: path .file_stem() .map(|s| s.to_string_lossy().to_string()) .unwrap_or_else(|| "reference".to_string()),
                            voice: None,
                            reference_audio: Some(reference.to_string()),
                            transcript: map .get("transcript") .and_then(|v| v.as_str()) .map(String::from),
                        }
                    }
                    _ => bail!(
                        "each candidate needs exactly one of 'voice' (a preset of the engine), 'voice_ref' (an id from the voice archive) or 'reference_audio' (a WAV file)" ),
                }
            }
            other => bail!("a candidate must be a voice id or an object, not {other}"),
        };
        out.push(candidate);
    }
    Ok(out)
}

pub(crate) fn check_preset_voice(voice: &str, installed: &[String]) -> Result<()> {
    if installed.is_empty() {
        bail!(
            "this engine has no preset voices; give the candidates as archive voices (voice_ref) or reference clips (reference_audio)" );
    }
    if !installed.iter().any(|v| v == voice) {
        bail!(
            "'{voice}' is not a voice of this engine; available: {}",
            installed.join(", ") );
    }
    Ok(())
}

/// `voice action=audition`: the same short passage spoken by two to four
/// candidates, in ONE engine start, with the measures an agent can compare.
///
/// The command deliberately records no verdict: the numbers narrow the choice
/// down, the ear decides, and the judgement is written into the archive by the
/// agent with `voice action=add` once the user has said which one they liked.
///
/// Append the audition results to a character's candidates and save the cast.
/// Returns the character they were recorded under (None when not recorded)
/// and any warning to hand back to the caller.
pub(crate) fn record_audition_candidates(
    base: &Path,
    character_id: &str,
    engine: &str,
    rows: &[serde_json::Value],
) -> (Option<String>, Vec<String>) {
    let mut notes: Vec<String> = Vec::new();
    let mut cast = match direction::load_cast(base) {
        Ok(cast) => cast,
        Err(_) => {
            notes.push(format!(
                "no cast in {}: the candidates were not recorded under a character (write the cast first with cast action=set)",
                base.display() ));
            return (None, notes);
        }
    };
    let Some(index) = cast.cast.iter().position(|m| m.id == character_id) else {
        notes.push(format!(
            "character '{character_id}' is not in the cast of {}: the candidates were not recorded under a character",
            base.display() ));
        return (None, notes);
    };
    let stamp = recovery::now_stamp();
    {
        let member = &mut cast.cast[index];
        let list = member.candidates.get_or_insert_with(Vec::new);
        for (i, row) in rows.iter().enumerate() {
            let label = row.get("candidate").and_then(|v| v.as_str()).unwrap_or("candidate");
            list.push(direction::CastCandidate {
                id: format!("cand-{stamp}-{}", i + 1),
                engine: Some(engine.to_string()),
                voice: row.get("voice").and_then(|v| v.as_str()).map(str::to_string),
                voice_ref: None,
                reference_audio: row.get("reference_audio").and_then(|v| v.as_str()).map(str::to_string),
                file: row.get("file").and_then(|v| v.as_str()).map(str::to_string),
                note: Some(label.to_string()),
                measures: Some(serde_json::json!({
                    "seconds": row.get("seconds"),
                    "chars_per_second": row.get("chars_per_second"),
                    "level_dbfs": row.get("level_dbfs"),
                    "median_f0_hz": row.get("median_f0_hz"),
                })),
                created_at: Some(stamp.clone()),
            });
        }
    }
    match direction::save_cast(base, &cast) {
        Ok(_) => (Some(character_id.to_string()), notes),
        Err(e) => {
            notes.push(format!("the candidates could not be saved under '{character_id}': {e:#}"));
            (None, notes)
        }
    }
}

pub(crate) async fn run_audition(args: &serde_json::Value) -> Result<String> {
    let s = session_load();
    let engine = args .get("engine") .and_then(|v| v.as_str()) .map(String::from) .or(s.engine.clone()) .context("missing 'engine' (none configured in the session)")?;
    // The language must be declared by the caller: the app does not fill it in.
    let language = args .get("language") .and_then(|v| v.as_str()) .map(str::trim) .filter(|l| !l.is_empty()) .map(String::from) .context("missing 'language': say the language of the audition (e.g. \"Italian\") — always declare it")?;
    if engine.contains("VoiceDesign") {
        bail!(
            "Voice Design builds the voice from a description and cannot be auditioned: an audition needs existing voices (a preset, an archive id or a clip). Use a Custom Voice variant with params.instruct, or synthesize a sample and register it in the archive" );
    }

    let text = match (
        args.get("text").and_then(|v| v.as_str()),
        args.get("text_file").and_then(|v| v.as_str()), ) {
        (Some(t), _) => t.to_string(),
        (None, Some(f)) => std::fs::read_to_string(f) .with_context(|| format!("reading text file {f}"))?,
        (None, None) => bail!("either 'text' or 'text_file' is required: the passage to audition"),
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        bail!("the passage to audition is empty");
    }
    let chars = text.chars().count();
    if chars < AUDITION_MIN_CHARS || chars > AUDITION_MAX_CHARS {
        bail!(
            "the passage is {chars} characters: give a short passage of {} to {} characters, the same one for every candidate",
            AUDITION_MIN_CHARS,
            AUDITION_MAX_CHARS );
    }
    // One request per candidate, never chunked: a chunked sample would show the
    // engine's seams instead of its voice.
    let engine_limit = defaults_for(&engine).chunk_max_chars as usize;
    if chars > engine_limit {
        bail!(
            "this engine synthesizes at most {engine_limit} characters in one request; shorten the passage" );
    }

    let installed: Vec<String> = defaults_for(&engine).voices.into_iter().map(|v| v.id).collect();
    let archive_dir = audiobook_generator_lib::config::paths::reference_voices_dir();
    let archive = voice_archive::load(&archive_dir)?;
    let candidates = audition_candidates(&args["candidates"], &installed, &archive, &archive_dir) .context("'candidates' is missing or unusable")?;

    // Samples are a listening folder, not book data: same shape everywhere
    // (`<base>/cast/auditions/<stamp>/`), where the base is the book folder when
    // there is one, the session output folder, or the default output folder.
    let base = args .get("dir") .and_then(|v| v.as_str()) .map(PathBuf::from) .or_else(|| s.output_dir.as_ref().map(PathBuf::from)) .unwrap_or_else(config::paths::output_base_dir);
    let folder = base .join("cast") .join("auditions") .join(recovery::now_stamp());
    std::fs::create_dir_all(&folder) .with_context(|| format!("cannot create {}", folder.display()))?;

    // GPU-only rule and one job at a time: same guards as synthesis.
    gpu_guard::ensure_gpu()?;
    ensure_no_concurrent_job()?;
    let plugin = create_plugin(&engine).ok_or_else(|| {
        anyhow::anyhow!("engine '{engine}' is not installed or its model files are missing")
    })?;
    let mut extra = s.params.clone();
    if let Some(obj) = args.get("params").and_then(|v| v.as_object()) {
        validate_parameter_payload(&engine, obj)?;
        merge_params(&mut extra, obj);
    }

    let handle = plugin.load_model(&engine).await?;
    let mut rows: Vec<serde_json::Value> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let file = folder.join(sample_file_name(index, &candidate.label));
        let mut candidate_extra = extra.clone();
        // A preset voice never travels with a clip: the engines prefer the
        // recording, so a session reference left in place would turn "hear the
        // preset" into "hear a clone of the session's clip" — the one mistake a
        // casting round cannot afford. The same rule applies to the transcript,
        // which describes one recording and no other.
        let reference = match (&candidate.voice, &candidate.reference_audio) {
            (None, None) => s.reference_audio.clone(),
            (_, Some(clip)) => Some(clip.clone()),
            (Some(_), None) => None,
        };
        let transcript: Option<&str> = match (
            candidate.voice.as_ref(),
            candidate.reference_audio.as_deref(),
            candidate.transcript.as_deref(), ) {
            (Some(_), _, _) => None,
            (None, Some(_), Some(text)) => Some(text),
            (None, Some(clip), None) => {
                let same_clip = s .reference_audio .as_deref() .map(|session| direction::same_recording(Path::new(clip), Path::new(session))) .unwrap_or(false);
                if same_clip {
                    s.reference_transcript.as_deref()
                } else {
                    None
                }
            }
            (None, None, _) => s.reference_transcript.as_deref(),
        };
        inject_transcript(&engine, transcript, &mut candidate_extra);
        let request = SynthesizeRequest {
            text: text.clone(),
            output_path: file.to_string_lossy().to_string(),
            reference_audio: reference,
            language: Some(language.clone()),
            voice: candidate.voice.clone(),
            extra: candidate_extra,
        };
        match plugin.synthesize(&handle, &request).await {
            Ok(()) => match voice_audition::measure_file(&file, chars) {
                Ok(sample) => {
                    if sample.chars_per_second < audiobook_generator_lib::audio_check::MIN_CHARS_PER_SECOND
                        || sample.chars_per_second > audiobook_generator_lib::audio_check::MAX_CHARS_PER_SECOND
                    {
                        warnings.push(format!(
                            "candidate '{}' came out at {:.1} characters per second, outside the plausible range: the engine may have dropped or looped text, so listen to it before trusting it",
                            candidate.label, sample.chars_per_second ));
                    }
                    rows.push(serde_json::json!({
                        "candidate": candidate.label,
                        "voice": candidate.voice,
                        "reference_audio": candidate.reference_audio,
                        "file": file.to_string_lossy().to_string(),
                        "seconds": (sample.seconds * 10.0).round() / 10.0,
                        "chars_per_second": (sample.chars_per_second * 10.0).round() / 10.0,
                        "level_dbfs": sample.level_dbfs.map(|v| (v * 10.0).round() / 10.0),
                        "median_f0_hz": sample.median_f0_hz.map(|v| v.round()),
                        "voiced_frames": sample.voiced_frames,
                    }));
                }
                Err(e) => errors.push(format!(
                    "candidate '{}': the sample was written but cannot be measured: {e:#}",
                    candidate.label )),
            },
            Err(e) => errors.push(format!("candidate '{}': {e:#}", candidate.label)),
        }
    }
    let _ = plugin.unload(&handle).await;

    // A proposal for a character stays with the character: the Characters panel
    // shows it under that character until the user chooses or removes it.
    let mut recorded_under: Option<String> = None;
    if let Some(character_id) = args .get("character") .and_then(|v| v.as_str()) .map(str::trim) .filter(|c| !c.is_empty()) {
        let (recorded, notes) = record_audition_candidates(&base, character_id, &engine, &rows);
        recorded_under = recorded;
        warnings.extend(notes);
    }

    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "ok": errors.is_empty(),
        "engine": engine,
        "language": language,
        "folder": folder.to_string_lossy().to_string(),
        "passage": { "characters": chars },
        "candidates": rows,
        "recorded_under": recorded_under,
        "errors": errors,
        "warnings": warnings,
        "next_step": "Play these files for the user and let them choose: the measures narrow the choice, the ear decides. Record the verdict with voice action=note (the user's personal quality register); when the chosen voice must stay in the archive, add it with voice action=add and put the user's words in the description. This command never writes a verdict on its own.",
    }))?)
}
