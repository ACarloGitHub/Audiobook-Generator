//! configure tools of abg-cli.
use super::*;

pub(crate) async fn tool_configure(pm: &PluginManager, args: &serde_json::Value) -> Result<String> {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("set");
    match action {
        "list_engines" => {
            let engines: Vec<serde_json::Value> = pm .catalogue() .into_iter() .filter(|e| e.installed) .map(|e| {
                    serde_json::json!({
                        "id": e.id,
                        "name": e.display_name,
                        "voice_cloning": e.voice_cloning,
                        "languages": e.languages,
                        "preset_voices": e.voices.len(),
                    })
                }) .collect();
            Ok(serde_json::to_string_pretty(&engines)?)
        }
        "list_voices" => {
            let engine = args .get("engine") .and_then(|v| v.as_str()) .context("missing 'engine'")?;
            let d = defaults_for(engine);
            if d.voices.is_empty() {
                return Ok(format!(
                    "Engine '{engine}' has no preset voices (voice cloning / design mode)." ));
            }
            let voices: Vec<serde_json::Value> = d .voices .iter() .map(|v| {
                    serde_json::json!({
                        "id": v.id,
                        "name": v.display_name,
                        "native_language": v.language,
                    })
                }) .collect();
            Ok(serde_json::to_string_pretty(&voices)?)
        }
        "get_parameters" => {
            let engine = args .get("engine") .and_then(|v| v.as_str()) .context("missing 'engine'")?;
            let detail = args.get("detail").and_then(|v| v.as_str()).unwrap_or("compact");
            let session = session_load();
            let device = args .get("device") .and_then(|v| v.as_str()) .map(String::from) .or_else(|| session.params.get("device").cloned());
            let payload = parameters_payload(pm, engine, detail, device).await;
            // Compact JSON on purpose: the indentation of the pretty form is about
            // a fifth of the response and an agent pays for every character.
            Ok(serde_json::to_string(&payload)?)
        }
        "ctx" => {
            let engines: Vec<String> = match args.get("engine").and_then(|v| v.as_str()) {
                Some(one) => vec![one.to_string()],
                None => pm .catalogue() .iter() .filter(|c| c.installed) .map(|c| c.id.clone()) .collect(),
            };
            let device = args.get("device").and_then(|v| v.as_str()).map(String::from);
            Ok(ctx_report(pm, &engines, device).await)
        }
        "guide" => Ok(AGENT_GUIDE.to_string()),
        "describe" => {
            let engine = args .get("engine") .and_then(|v| v.as_str()) .context("missing 'engine'")?;
            let session = session_load();
            let d = defaults_for(engine);
            Ok(describe_engine(pm, engine, &d, &session))
        }
        "set" => {
            let mut s = session_load();
            let mut notes: Vec<String> = Vec::new();
            if let Some(e) = args.get("engine").and_then(|v| v.as_str()) {
                let installed = pm.catalogue().iter().any(|c| c.id == e && c.installed);
                if !installed {
                    bail!("engine '{e}' is not installed; run configure list_engines");
                }
                if s.engine.as_deref() != Some(e) {
                    s.voice = None;
                    notes.push("voice reset (engine changed)".to_string());
                    // Parameters are the engine's, not the session's: they differ
                    // between engines (Qwen's top-p is not Zonos's), and carrying
                    // them over silently changed the sound of a run. Only the
                    // device survives, because it means the same thing everywhere.
                    let mut dropped = clear_engine_params(&mut s.params);
                    if !dropped.is_empty() {
                        dropped.sort();
                        notes.push(format!(
                            "parameters reset (they belong to the previous engine): {}",
                            dropped.join(", ") ));
                    }
                }
                s.engine = Some(e.to_string());
            }
            if let Some(v) = args.get("voice").and_then(|v| v.as_str()) {
                s.voice = Some(v.to_string());
            }
            if let Some(v) = args.get("language").and_then(|v| v.as_str()) {
                s.language = Some(v.to_string());
            }
            if let Some(v) = args.get("reference_audio").and_then(|v| v.as_str()) {
                s.reference_audio = Some(v.to_string());
            }
            if let Some(v) = args.get("reference_transcript").and_then(|v| v.as_str()) {
                s.reference_transcript = Some(v.to_string());
            }
            if let Some(v) = args.get("output_dir").and_then(|v| v.as_str()) {
                s.output_dir = Some(v.to_string());
            }
            if let Some(obj) = args.get("params").and_then(|v| v.as_object()) {
                let engine_for_validation = s .engine .clone() .or_else(|| args.get("engine").and_then(|v| v.as_str()).map(String::from)) .context("missing 'engine': set it before sending parameters")?;
                validate_parameter_payload(&engine_for_validation, obj)?;
                merge_params(&mut s.params, obj);
            }
            // A session written by an older build (or by another engine) can
            // still hold a name this engine does not take: drop it and say so,
            // rather than send a value the engine ignores.
            if let Some(engine) = s.engine.clone() {
                let accepted = accepted_parameters(&engine);
                let mut refused: Vec<String> = s .params .keys() .filter(|k| !accepted.iter().any(|a| a == *k)) .cloned() .collect();
                if !refused.is_empty() {
                    s.params .retain(|k, _| accepted.iter().any(|a| a == k));
                    refused.sort();
                    notes.push(format!(
                        "parameters removed (not accepted by '{engine}'): {}",
                        refused.join(", ") ));
                }
            }
            if let Some(engine) = s.engine.clone() {
                let d = defaults_for(&engine);
                if d.needs_reference_transcript
                    && s.reference_audio.is_some()
                    && s .reference_transcript .as_deref() .unwrap_or("") .trim() .is_empty()
                {
                    notes.push(format!(
                        "WARNING: engine '{engine}' needs the transcript of the reference audio for good quality; ask the user for it and set reference_transcript." ));
                }
                if let Some(note) = language_note(&engine, s.language.as_deref()) {
                    notes.push(note);
                }
            }
            session_save(&s)?;
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "session": s,
                "notes": notes,
            }))?)
        }
        // Library folder: where books and voices live (asked of the user the
        // first time the agent meets them). "library" reads it, "set_library" sets it.
        "set_library" | "library" => {
            if action == "set_library" {
                let dir = args .get("dir") .and_then(|v| v.as_str()) .map(str::trim) .filter(|s| !s.is_empty()) .context("missing 'dir': the folder the user chose for books and audio files")?;
                config::paths::save_library_override(Some(PathBuf::from(dir)))
                    .map_err(|e| anyhow::anyhow!("cannot set the library folder: {e}"))?;
                // An output_dir left in the CLI session by an older run points
                // at a stale place (e.g. the old Documents folder): clear it so
                // default folders follow the library.
                let mut s = session_load();
                if s.output_dir.is_some() {
                    s.output_dir = None;
                    session_save(&s)?;
                }
            }
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "library": config::paths::library_dir().map(|p| p.to_string_lossy().to_string()),
                "books": config::paths::audiobooks_dir().to_string_lossy().to_string(),
                "voices": config::paths::reference_voices_dir().to_string_lossy().to_string(),
            }))?)
        }
        other => bail!("unknown configure action '{other}'"),
    }
}

/// Keys the engine plugins read on their own, outside the registry parameter
/// list (reference transcripts, style instructions, the voice-design doses).
pub(crate) fn engine_specific_keys(engine: &str) -> &'static [&'static str] {
    if engine.starts_with("Qwen3-TTS") {
        // `x_vector_only_mode` is declared by the registry as the way to accept
        // timbre-only cloning; if it is not accepted here, nobody can ask for it.
        &["ref_text", "instruct", "x_vector_only_mode"]
    } else if engine.starts_with("OuteTTS") {
        &["speaker", "speaker_json"]
    } else if engine.starts_with("VoxCPM2") {
        // `voice_mode` selects one of the three declared modes. Without it in this
        // list Voice Design could not be reached at all: it was in the registry
        // and unreachable from every command.
        &["prompt_text", "voice_description", "voice_mode"]
    } else if engine.starts_with("Audio8") {
        // Audio8 refuses to start without the transcript of its reference, and
        // the registry declares it: leaving it out here made the key impossible
        // to set from the CLI, so every Audio8 run through abg-cli failed.
        &["ref_text"]
    } else if engine.starts_with("ZONOS3") {
        &["steer"]
    } else {
        &[]
    }
}

/// Engines that accept a language for the synthesis itself. Same rule the
/// Configuration panel follows (AGENTS.md): Qwen3-TTS (`--lang`), Audio8 (hint)
/// and ZONOS3-Mini (official `language` field) take one; OuteTTS and VoxCPM2
/// auto-detect and must not be given one.
pub(crate) fn in_force_block(engine: &str) -> serde_json::Value {
    let session = session_load();
    let defaults = defaults_for(engine);
    let accepted = accepted_parameters(engine);
    let mut rows = serde_json::Map::new();
    for (name, spec) in &defaults.generation {
        let value = spec .get("default") .cloned() .unwrap_or(serde_json::Value::Null);
        rows.insert(
            name.clone(),
            serde_json::json!({ "value": value, "source": "engine default" }), );
    }
    for (name, value) in &session.params {
        let source = if accepted.iter().any(|a| a == name) {
            "session"
        } else {
            "session, not accepted by this engine"
        };
        rows.insert(
            name.clone(),
            serde_json::json!({ "value": value, "source": source }), );
    }
    serde_json::Value::Object(rows)
}

pub(crate) fn accepted_parameters(engine: &str) -> Vec<String> {
    let defaults = defaults_for(engine);
    let mut accepted: Vec<String> = defaults.generation.keys().cloned().collect();
    let mut startup: Vec<String> = startup_params(engine).keys().cloned().collect();
    accepted.append(&mut startup);
    accepted.extend(engine_specific_keys(engine).iter().map(|k| k.to_string()));
    // The device is not the engine's: it means the same thing everywhere, which
    // is why it is the one value that survives a switch.
    accepted.extend(CROSS_ENGINE_PARAMS.iter().map(|k| k.to_string()));
    accepted.sort();
    accepted.dedup();
    accepted
}

pub(crate) fn validate_parameter_payload(
    engine: &str,
    params: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    if params.is_empty() {
        return Ok(());
    }
    let defaults = defaults_for(engine);
    let accepted = accepted_parameters(engine);

    for (name, value) in params {
        if !accepted.iter().any(|a| a == name) {
            bail!(
                "unknown parameter '{name}' for engine '{engine}'; accepted parameters: {}",
                accepted.join(", ") );
        }

        if name == "steer" {
            let raw = value .as_str() .map(|s| s.to_string()) .unwrap_or_else(|| value.to_string());
            let parsed: serde_json::Value = serde_json::from_str(&raw).with_context(|| {
                format!(
                    "steer must be a JSON object of cursor id -> number, e.g. {{\"identity.gender\": 2}}; got: {raw}" )
            })?;
            let Some(obj) = parsed.as_object() else {
                bail!(
                    "steer must be a JSON object of cursor id -> number, e.g. {{\"identity.gender\": 2}}; got: {raw}" );
            };
            for (cursor, dose) in obj {
                if !dose.is_number() {
                    bail!("voice-design cursor '{cursor}' must be a number, got {dose}");
                }
            }
            continue;
        }

        let Some(spec) = defaults.generation.get(name) else {
            continue;
        };
        let min = spec.get("min").and_then(|v| v.as_f64());
        let max = spec.get("max").and_then(|v| v.as_f64());
        let (Some(min), Some(max)) = (min, max) else {
            continue;
        };
        let raw = value .as_str() .map(|s| s.to_string()) .unwrap_or_else(|| value.to_string());
        let raw = raw.trim();
        let number: f64 = raw.parse().with_context(|| {
            format!("parameter '{name}' must be a number in {min}..{max}; got '{raw}'")
        })?;
        // A declared default may sit outside the sampling range on purpose:
        // Zonos declares min 0, max 4294967295 and default -1, where -1 means
        // "draw a seed for me". The documented sentinel must stay accepted.
        let declared_default = spec.get("default").and_then(|v| v.as_f64());
        if declared_default.map(|d| d == number).unwrap_or(false) {
            continue;
        }
        if number < min || number > max {
            bail!(
                "parameter '{name}' = {number} is out of range: accepted range {min}..{max} (values outside it cannot be predicted without listening)" );
        }
    }
    Ok(())
}

pub(crate) fn engine_takes_language(engine: &str) -> bool {
    engine.starts_with("Qwen3-TTS") || engine.starts_with("Audio8") || engine.starts_with("ZONOS3")
}

/// The warning we owe the caller when an engine that can be told the language
/// is run without one: guessing is what produced an unintelligible reference
/// before, and silence about it is worse than the guess.
pub(crate) fn language_note(engine: &str, language: Option<&str>) -> Option<String> {
    if !engine_takes_language(engine) {
        return None;
    }
    if language.map(|l| !l.trim().is_empty()).unwrap_or(false) {
        return None;
    }
    Some(format!(
        "WARNING: engine '{engine}' accepts an explicit synthesis language and none is set; set language (e.g. \"Italian\") so the engine does not have to guess" ))
}

/// Drop the values that belong to the engine just left, and report them.
///
/// Parameters are not the session's, they are the engine's: Qwen's top-p is not
/// Zonos's, and a value carried across a switch changed the sound of a run with
/// nobody asking for it. Only the names that mean the same thing everywhere are
/// kept.
pub(crate) fn clear_engine_params(params: &mut std::collections::HashMap<String, String>) -> Vec<String> {
    let mut dropped: Vec<String> = params .keys() .filter(|key| !CROSS_ENGINE_PARAMS.contains(&key.as_str())) .cloned() .collect();
    params.retain(|key, _| CROSS_ENGINE_PARAMS.contains(&key.as_str()));
    dropped.sort();
    dropped
}

/// Which of the engine's declared modes is in force right now. A mode is selected
/// by the engine variant itself, by an explicit parameter, or implicitly by what the
/// caller supplied.
pub(crate) fn active_mode(
    engine: &str,
    params: &HashMap<String, String>,
    voice: Option<&str>,
    reference: Option<&str>,
) -> Option<serde_json::Value> {
    let modes = audiobook_generator_lib::plugin_manager::modes(engine);
    let supplied = |name: &str| -> bool {
        match name {
            "ref_audio" => reference.map(|r| !r.trim().is_empty()).unwrap_or(false),
            "voice" => voice.map(|v| !v.trim().is_empty()).unwrap_or(false),
            "ref_text" | "prompt_text" => params .get("ref_text") .or_else(|| params.get("prompt_text")) .map(|v| !v.trim().is_empty()) .unwrap_or(false),
            other => params.get(other).map(|v| !v.trim().is_empty()).unwrap_or(false),
        }
    };
    for mode in &modes {
        let selected = &mode["selected_by"];
        if let Some(needle) = selected.get("engine_id_contains").and_then(|v| v.as_str()) {
            if engine.contains(needle) {
                return Some(mode.clone());
            }
            continue;
        }
        if let (Some(param), Some(value)) = (
            selected.get("parameter").and_then(|v| v.as_str()),
            selected.get("value").and_then(|v| v.as_str()), ) {
            let current = params .get(param) .map(|v| v.trim().to_string()) .or_else(|| default_of(engine, param));
            if current.as_deref() == Some(value) {
                return Some(mode.clone());
            }
            continue;
        }
        if let Some(implicit) = selected.get("implicit") {
            let all = implicit .get("all_of") .and_then(|v| v.as_array()) .map(|a| a.iter().filter_map(|v| v.as_str()).all(supplied)) .unwrap_or(true);
            let none = implicit .get("none_of") .and_then(|v| v.as_array()) .map(|a| a.iter().filter_map(|v| v.as_str()).all(|n| !supplied(n))) .unwrap_or(true);
            if all && none {
                return Some(mode.clone());
            }
        }
    }
    None
}

pub(crate) fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

pub(crate) fn weights_of(pm: &PluginManager, engine: &str) -> u32 {
    pm.catalogue() .iter() .find(|c| c.id == engine) .map(|c| c.size_mb) .unwrap_or(0)
}

/// One parameter on one line: type, default, range, then the first sentence of its
/// description.
pub(crate) fn parameter_line(spec: &serde_json::Value) -> String {
    let kind = spec["type"].as_str().unwrap_or("?");
    let default = match &spec["default"] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "-".to_string(),
        other => other.to_string(),
    };
    let mut range = String::new();
    if let Some(min) = spec.get("min") {
        range.push_str(&format!(" min {}", min));
    }
    if let Some(max) = spec.get("max") {
        range.push_str(&format!(" max {}", max));
    }
    if let Some(options) = spec.get("options").and_then(|o| o.as_array()) {
        let list: Vec<&str> = options.iter().filter_map(|o| o.as_str()).collect();
        range.push_str(&format!(" [{}]", list.join(", ")));
    }
    let description = spec["description"].as_str().unwrap_or("");
    let first = description.split(". ").next().unwrap_or("").trim_end_matches('.');
    format!("{kind:<6} default {default:<10}{range}  {first}")
}

/// The modes the registry declares, with the one in force marked. An agent that
/// cannot see the modes cannot choose one.
pub(crate) fn modes_block(engine: &str, session: &Session) -> serde_json::Value {
    let declared = audiobook_generator_lib::plugin_manager::modes(engine);
    let active = active_mode(
        engine,
        &session.params,
        session.voice.as_deref(),
        session.reference_audio.as_deref(), );
    let active_id = active.as_ref().and_then(|m| m["id"].as_str()).map(str::to_string);
    let list: Vec<serde_json::Value> = declared .iter() .map(|m| {
            let mut mode = m.clone();
            mode["active"] = serde_json::json!(active_id.as_deref() == m["id"].as_str());
            mode
        }) .collect();
    serde_json::json!({
        "active": active_id,
        "available": list,
        "note": "The mode decides what the engine needs before it can speak. Satisfy the active mode's 'requires' first: a mode chosen with something missing is refused before the engine starts. VoxCPM2 and Qwen3-TTS Voice Design descriptions must be written in English."
    })
}

/// One row per model file the registry declares: id, quantisation, size and
/// download URL, and whether this machine has it. No recommendation: the app states
/// what exists, the caller chooses.
pub(crate) fn variants_block(pm: &PluginManager, engine: &str) -> serde_json::Value {
    let catalogue = pm.catalogue();
    let list: Vec<serde_json::Value> = audiobook_generator_lib::plugin_manager::variant_choices(engine) .iter() .map(|v| {
            let mut variant = v.clone();
            let id = v["id"].as_str().unwrap_or_default();
            let installed = catalogue.iter().any(|c| {
                c.installed
                    && (c.id == id
                        || id.starts_with(&format!("{} ", c.id))
                        || c.id.starts_with(id))
            });
            variant["installed"] = serde_json::json!(installed);
            variant
        }) .collect();
    serde_json::json!({
        "available": list,
        "note": "One entry per model file declared in the engine registry: id, quantisation, size in MB, download URL and whether this machine has it. Choose deliberately."
    })
}

/// Generation parameters with or without their prose. The description of every
/// parameter is documentation; the value in force is state. Compact keeps the
/// second.
pub(crate) fn generation_parameters_block(
    generation: &serde_json::Map<String, serde_json::Value>,
    full: bool,
) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for (name, spec) in generation {
        if full {
            out.insert(name.clone(), spec.clone());
            continue;
        }
        let mut compact = serde_json::Map::new();
        for key in ["type", "default", "min", "max", "options", "api_field"] {
            if let Some(value) = spec.get(key) {
                compact.insert(key.to_string(), value.clone());
            }
        }
        out.insert(name.clone(), serde_json::Value::Object(compact));
    }
    serde_json::Value::Object(out)
}

/// The voice-design block without the curves and the prose: the cursors an agent
/// can actually turn, with their range and safe range.
pub(crate) fn compact_voice_design(block: &serde_json::Value) -> serde_json::Value {
    if !block.get("available").and_then(|v| v.as_bool()).unwrap_or(false) {
        return block.clone();
    }
    let controls: Vec<serde_json::Value> = block .get("controls") .and_then(|c| c.as_array()) .map(|list| {
            list.iter() .map(|c| {
                    let mut item = serde_json::Map::new();
                    for key in ["id", "label", "group", "range", "safe"] {
                        if let Some(value) = c.get(key) {
                            item.insert(key.to_string(), value.clone());
                        }
                    }
                    serde_json::Value::Object(item)
                }) .collect()
        }) .unwrap_or_default();
    let accents = block .get("accents") .and_then(|a| a.as_array()) .map(|list| {
            let ids: Vec<&str> = list .iter() .filter_map(|c| c.get("id").and_then(|v| v.as_str())) .collect();
            serde_json::json!({
                "count": ids.len(),
                "ids": ids,
                "note": "ask for detail=full for the measured effect of each accent dose; none of them is Italian"
            })
        }) .unwrap_or(serde_json::Value::Null);
    serde_json::json!({
        "available": true,
        "active": block.get("active").cloned().unwrap_or(serde_json::Value::Null),
        "controls": controls,
        "accents": accents,
        "note": "Doses go in params.steer as {cursor id: number}. Ranges and safe ranges are what the engine declares; detail=full adds the measured effect of every dose."
    })
}

/// The user's complaint map, as it is: the entries the local agent wrote down.
pub(crate) fn compact_complaint_map(map: &serde_json::Value) -> serde_json::Value {
    map.clone()
}

/// The forge block as the registry holds it: measured rows and base voices. It is
/// short enough that the compact and the full view are the same thing.
pub(crate) fn compact_voice_forge(block: &serde_json::Value) -> serde_json::Value {
    block.clone()
}

/// `configure action=ctx`: what each tool response costs, in characters and in
/// estimated tokens. A tool that eats a tenth of an agent's window must be
/// visible, not discovered halfway through a book.
pub(crate) async fn ctx_report(pm: &PluginManager, engines: &[String], device: Option<String>) -> String {
    let mut rows: Vec<(String, usize)> = Vec::new();
    rows.push((
        "tools/list".to_string(),
        serde_json::to_string(&mcp_tools()).map(|s| s.chars().count()).unwrap_or(0), ));
    let engines_json = serde_json::to_string(
        &pm.catalogue() .iter() .map(|c| serde_json::json!({"id": c.id, "display_name": c.display_name, "installed": c.installed})) .collect::<Vec<_>>(), ) .map(|s| s.chars().count()) .unwrap_or(0);
    rows.push(("configure list_engines".to_string(), engines_json));
    for engine in engines {
        for detail in ["compact", "full"] {
            let payload = parameters_payload(pm, engine, detail, device.clone()).await;
            let size = serde_json::to_string(&payload) .map(|s| s.chars().count()) .unwrap_or(0);
            rows.push((format!("get_parameters {engine} ({detail})"), size));
        }
    }
    let mut out = String::new();
    // Every row is checked against its own ceiling and says so: a number nobody
    // compares with anything is not a control.
    let ceiling = |label: &str| -> Option<usize> {
        if label.starts_with("tools/list") {
            Some(13_000)
        } else if label.contains("(compact)") {
            Some(15_000)
        } else {
            None
        }
    };
    out.push_str("CONTEXT COST (characters / estimated tokens, 4 characters per token)\n");
    out.push_str("--------------------------------------------------------------------------\n");
    for (label, chars) in &rows {
        let verdict = match ceiling(label) {
            Some(limit) if *chars > limit => format!("ABOVE CEILING {limit}"),
            Some(limit) => format!("ok (ceiling {limit})"),
            None => "documentation, unbounded".to_string(),
        };
        out.push_str(&format!(
            "{:<52} {:>8}  ~{:>6}  {}\n",
            label,
            chars,
            chars / 4,
            verdict ));
    }
    out.push_str("--------------------------------------------------------------------------\n");
    out.push_str(
        "Ceilings are ratchets: tools/list 13,000 characters (~3,200 tokens) because it is paid on \
         every conversation, get_parameters compact 15,000 (~3,700). detail=full is documentation and \
         the caller asks for it on purpose. An ABOVE CEILING line is a bug to fix, and the tool-list \
         ceiling has its own test.\n", );
    out
}

pub(crate) fn complaint_map_block(_engine: &str, _voice_design: &serde_json::Value) -> serde_json::Value {
    // The complaint map belongs to the user: the app creates it empty and the
    // local agent writes down what this user says about the voices.
    let map = audiobook_generator_lib::plugin_manager::load_complaint_map();
    let entries = map .get("entries") .and_then(|e| e.as_array()) .cloned() .unwrap_or_default();
    serde_json::json!({
        "file": audiobook_generator_lib::plugin_manager::complaint_map_path().to_string_lossy().to_string(),
        "entries": entries,
        "note": "This file is the user's own record: one entry per thing that user said about a voice (engine, the complaint in their words, what was changed, the outcome). It starts empty; nothing is written here on the app's behalf."
    })
}

/// The user's own verdicts on voices, engines and languages. Empty until the user
/// has listened to something; written only with `voice action=note`.
pub(crate) fn quality_notes_block_at(path: &std::path::Path) -> serde_json::Value {
    let notes = audiobook_generator_lib::plugin_manager::load_quality_notes_at(path);
    let entries = notes .get("entries") .and_then(|e| e.as_array()) .cloned() .unwrap_or_default();
    serde_json::json!({
        "file": path.to_string_lossy().to_string(),
        "entries": entries,
        "note": "The user's own verdicts on voices, engines and languages; written only with voice action=note."
    })
}

pub(crate) fn quality_notes_block() -> serde_json::Value {
    quality_notes_block_at(&audiobook_generator_lib::plugin_manager::quality_notes_path())
}

/// Validate and build one row of the personal quality register from the tool
/// arguments. The engine must be one this app ships; the verdict is the user's.
pub(crate) fn quality_note_row(args: &serde_json::Value) -> Result<serde_json::Value> {
    let engine = args .get("engine") .and_then(|v| v.as_str()) .map(str::trim) .filter(|e| !e.is_empty()) .context("missing 'engine': name the engine the verdict is about")?;
    if audiobook_generator_lib::plugin_manager::engine_key(engine).is_none() {
        bail!("unknown engine '{engine}': name one of the engines this app ships");
    }
    let voice = args .get("voice") .and_then(|v| v.as_str()) .map(str::trim) .filter(|v| !v.is_empty());
    let voice_ref = args .get("voice_ref") .and_then(|v| v.as_str()) .map(str::trim) .filter(|v| !v.is_empty());
    if voice.is_none() && voice_ref.is_none() {
        bail!("missing voice: give 'voice' (a preset voice id) or 'voice_ref' (an archive id)");
    }
    let verdict = args .get("verdict") .and_then(|v| v.as_str()) .map(str::trim) .filter(|v| !v.is_empty()) .context("missing 'verdict': write what the user said, in their own words")?;
    let rating = match args.get("rating") {
        Some(value) => {
            let value = value .as_i64() .context("'rating' must be an integer from 1 to 5")?;
            if !(1..=5).contains(&value) {
                bail!("'rating' must be from 1 to 5, not {value}");
            }
            Some(value)
        }
        None => None,
    };
    let mut row = serde_json::Map::new();
    row.insert("engine".to_string(), serde_json::json!(engine));
    if let Some(voice) = voice {
        row.insert("voice".to_string(), serde_json::json!(voice));
    }
    if let Some(voice_ref) = voice_ref {
        row.insert("voice_ref".to_string(), serde_json::json!(voice_ref));
    }
    if let Some(language) = args .get("language") .and_then(|v| v.as_str()) .map(str::trim) .filter(|l| !l.is_empty()) {
        row.insert("language".to_string(), serde_json::json!(language));
    }
    if let Some(params) = args.get("params").filter(|p| !p.is_null()) {
        row.insert("params".to_string(), params.clone());
    }
    row.insert("verdict".to_string(), serde_json::json!(verdict));
    if let Some(rating) = rating {
        row.insert("rating".to_string(), serde_json::json!(rating));
    }
    Ok(serde_json::Value::Object(row))
}

pub(crate) async fn voice_design_block(engine: &str, device: Option<String>) -> serde_json::Value {
    if !engine.starts_with("ZONOS3") {
        return serde_json::json!({
            "available": false,
            "reason": "this engine declares no voice-design controls"
        });
    }
    let plugin = audiobook_generator_lib::plugins::zonos3::ZonosPlugin::new(
        ZonosPaths::from_app_data(&config::paths::storage_dir()),
        engine, );
    if !plugin.is_installed() {
        return serde_json::json!({
            "available": false,
            "reason": "the ZONOS3-Mini model files are not installed"
        });
    }
    if !plugin.steer_installed() {
        return serde_json::json!({
            "available": false,
            "reason": "the voice-design bundle (steer.gguf, 205 KB) is not installed; download \"ZONOS3-Mini voice design\" in the Models panel"
        });
    }
    if let Err(e) = ensure_no_concurrent_job() {
        return serde_json::json!({
            "available": false,
            "reason": format!("controls cannot be read while a job runs: {e}")
        });
    }
    let device = device.unwrap_or_else(|| "auto".to_string());
    let device_for_task = device.clone();
    let result = tokio::task::spawn_blocking(move || plugin.voice_controls(&device_for_task)) .await .unwrap_or_else(|e| {
            Err(anyhow::anyhow!("voice-design task panicked: {e}"))
        });
    match result {
        Ok(ui) => {
            let mut block = match ui {
                serde_json::Value::Object(map) => serde_json::Value::Object(map),
                other => serde_json::json!({ "raw": other }),
            };
            if let Some(obj) = block.as_object_mut() {
                obj.insert("available".into(), serde_json::json!(true));
                obj.insert(
                    "source".into(),
                    serde_json::json!(
                        "GET /v2/controls on the running engine (not copied from our files); \
                         each control carries id, label, group, range and safe range" ), );
                obj.insert("device".into(), serde_json::json!(device));
            }
            block
        }
        Err(e) => serde_json::json!({
            "available": false,
            "reason": format!("the engine could not report its controls: {e:#}")
        }),
    }
}

/// The default the registry declares for one parameter of an engine, if any.
pub(crate) fn default_of(engine: &str, parameter: &str) -> Option<String> {
    let generation = defaults_for(engine).generation;
    if let Some(spec) = generation.get(parameter) {
        return spec.get("default").map(|d| match d {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string().trim_matches('"').to_string(),
        });
    }
    startup_params(engine) .get(parameter) .and_then(|s| s.get("default")) .map(|d| match d {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string().trim_matches('"').to_string(),
        })
}

/// What the active mode is missing, named one by one, so a caller learns it before
/// an engine is started.
pub(crate) fn missing_mode_requirements(
    engine: &str,
    params: &HashMap<String, String>,
    voice: Option<&str>,
    reference: Option<&str>,
) -> Vec<String> {
    let Some(mode) = active_mode(engine, params, voice, reference) else {
        return Vec::new();
    };
    let supplied = |name: &str| -> bool {
        match name {
            "ref_audio" => reference.map(|r| !r.trim().is_empty()).unwrap_or(false),
            "voice" => voice.map(|v| !v.trim().is_empty()).unwrap_or(false),
            "ref_text" | "prompt_text" => params .get("ref_text") .or_else(|| params.get("prompt_text")) .map(|v| !v.trim().is_empty()) .unwrap_or(false),
            other => params.get(other).map(|v| !v.trim().is_empty()).unwrap_or(false),
        }
    };
    let label = mode["label"].as_str().unwrap_or("this mode");
    let mut missing: Vec<String> = Vec::new();
    for requirement in mode["requires"].as_array().cloned().unwrap_or_default() {
        let Some(name) = requirement["parameter"].as_str() else { continue };
        let switched_off = requirement .get("unless") .and_then(|u| u.as_str()) .map(supplied) .unwrap_or(false);
        if switched_off || supplied(name) {
            continue;
        }
        let note = requirement["note"].as_str().unwrap_or("required");
        missing.push(format!("{name} ({note})"));
    }
    for group in mode["either_of"].as_array().cloned().unwrap_or_default() {
        let options: Vec<&str> = group .as_array() .map(|a| a.iter().filter_map(|v| v.as_str()).collect()) .unwrap_or_default();
        if !options.is_empty() && !options.iter().any(|o| supplied(o)) {
            missing.push(format!("one of {}", options.join(" or ")));
        }
    }
    if missing.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "{engine} is in mode '{label}', which needs: {}. Set it with configure action=set (or pass it to synthesize) before generating.",
            missing.join("; ") )]
    }
}

/// Everything `configure action=get_parameters` answers, built in one place so the
/// context meter measures exactly the payload the caller receives.
pub(crate) async fn parameters_payload(
    pm: &PluginManager,
    engine: &str,
    detail: &str,
    device: Option<String>,
) -> serde_json::Value {
    let d = defaults_for(engine);
    let startup = startup_params(engine);
    let session = session_load();
    let conditions = audiobook_generator_lib::plugin_manager::condition_defaults(engine);
    let voice_design = voice_design_block(engine, device).await;
    let complaint_map = complaint_map_block(engine, &voice_design);
    let quality_notes = quality_notes_block();
    let voice_forge = voice_forge_block(engine);
    let full = detail == "full";
    let recommended = d.chunk_max_chars as usize;
    let maximum = d .chunk_max_chars_ceiling .map(|v| v as usize) .unwrap_or(recommended);
    serde_json::json!({
        "engine": d.engine_id,
        "detail": detail,
        "chunk_max_chars": recommended,
        "chunk_chars": {
            "recommended": recommended,
            "maximum": maximum,
            "note": "A longer block is refused by the engine; a much shorter one produces more seams."
        },
        "in_force": in_force_block(engine),
        "modes": modes_block(engine, &session),
        "variants": variants_block(pm, engine),
        "supported_languages": d.supported_languages,
        "voice_cloning": d.voice_cloning,
        "needs_reference_transcript": d.needs_reference_transcript,
        "generation_parameters": generation_parameters_block(&d.generation, full),
        "startup_parameters": startup,
        "conditions": conditions,
        "voice_design": if full { voice_design.clone() } else { compact_voice_design(&voice_design) },
        "complaint_map": compact_complaint_map(&complaint_map),
        "quality_notes": quality_notes,
        "voice_forge": compact_voice_forge(&voice_forge),
        "how_to_set": "ORDER: (1) configure action=list_engines and choose the variant on its declared size and quantisation; (2) set with the engine id; (3) read 'modes' and satisfy the ACTIVE mode's requirements first; (4) set only the parameters you need, params as an object of name -> value, voice-design doses in params.steer as a JSON object of cursor id -> number; (5) synthesize or generate. Read 'in_force' for what is in effect and where each value comes from. 'complaint_map' is the user's own file, empty until it is filled with that user's remarks. 'voice_forge' holds measured dose effects. detail=full adds the prose; `configure action=describe` prints the whole sheet of one engine.",
    })
}

/// The sheet of one engine as readable text. One call, no engine started.
pub(crate) fn describe_engine(
    pm: &PluginManager,
    engine: &str,
    d: &audiobook_generator_lib::plugin_manager::EngineDefaults,
    session: &Session,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("ENGINE  {engine}\n"));
    out.push_str(&format!("weights  {} MB\n", weights_of(pm, engine)));
    out.push_str(&format!(
        "voice cloning: {} | reference transcript needed: {}\n",
        yes_no(d.voice_cloning),
        yes_no(d.needs_reference_transcript) ));
    out.push_str(&format!(
        "block size: {} characters recommended, {} maximum\n",
        d.chunk_max_chars,
        d.chunk_max_chars_ceiling.unwrap_or(d.chunk_max_chars) ));
    out.push_str(&format!("languages: {}\n\n", d.supported_languages.join(", ")));

    out.push_str("VARIANTS\n");
    for variant in audiobook_generator_lib::plugin_manager::variant_choices(engine) {
        let id = variant["id"].as_str().unwrap_or_default();
        let installed = pm.catalogue().iter().any(|c| {
            c.installed && (c.id == id || id.starts_with(&format!("{} ", c.id)))
        });
        out.push_str(&format!(
            "  {:<34} {:>5} MB{}\n",
            id,
            variant["size_mb"].as_u64().unwrap_or(0),
            if installed { "" } else { "  [not installed]" } ));
    }

    let active = active_mode(
        engine,
        &session.params,
        session.voice.as_deref(),
        session.reference_audio.as_deref(), );
    let active_id = active.as_ref().and_then(|m| m["id"].as_str()).unwrap_or("");
    out.push_str("\nMODES\n");
    for mode in audiobook_generator_lib::plugin_manager::modes(engine) {
        let id = mode["id"].as_str().unwrap_or("");
        out.push_str(&format!(
            "  {} {:<24} {}\n",
            if id == active_id { ">" } else { " " },
            id,
            mode["label"].as_str().unwrap_or("") ));
        for requirement in mode["requires"].as_array().cloned().unwrap_or_default() {
            out.push_str(&format!(
                "        requires: {} - {}\n",
                requirement["parameter"].as_str().unwrap_or(""),
                requirement["note"].as_str().unwrap_or("") ));
        }
        for group in mode["either_of"].as_array().cloned().unwrap_or_default() {
            let options: Vec<&str> = group .as_array() .map(|a| a.iter().filter_map(|v| v.as_str()).collect()) .unwrap_or_default();
            out.push_str(&format!("        one of: {}\n", options.join(" or ")));
        }
        if let Some(rule) = mode["language_rule"].as_str() {
            out.push_str(&format!("        language: {rule}\n"));
        }
    }

    out.push_str("\nPARAMETERS\n");
    let mut names: Vec<&String> = d.generation.keys().collect();
    names.sort();
    for name in names {
        out.push_str(&format!("  {name:<22}{}\n", parameter_line(&d.generation[name])));
    }
    for (name, spec) in startup_params(engine).iter() {
        out.push_str(&format!("  {name:<22}{}  (before start)\n", parameter_line(spec)));
    }

    out.push_str("\nORDER\n  1. choose the variant above; 2. configure action=set engine=<variant>;\n");
    out.push_str("  3. satisfy the active mode's requirements; 4. set the parameters you need\n");
    out.push_str("     (voice-design doses go in params.steer); 5. synthesize or generate.\n");
    out
}

/// The measured dose table, straight from the registry: no advice, only numbers.
pub(crate) fn voice_forge_block(engine: &str) -> serde_json::Value {
    match audiobook_generator_lib::plugin_manager::voice_forge(engine) {
        Some(block) => block,
        None => serde_json::json!({
            "available": false,
            "reason": "the registry declares no measured dose table for this engine"
        }),
    }
}
