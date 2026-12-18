//! session tools of abg-cli.
use super::*;

pub(crate) fn session_path() -> PathBuf {
    config::paths::app_data_dir().join("cli_session.json")
}

pub(crate) fn session_load() -> Session {
    std::fs::read_to_string(session_path()) .ok() .and_then(|b| serde_json::from_str(&b).ok()) .unwrap_or_default()
}

pub(crate) fn session_save(s: &Session) -> Result<()> {
    std::fs::write(session_path(), serde_json::to_string_pretty(s)?)?;
    Ok(())
}

/// Inject the reference transcript into the engine's own key — the same map the
/// cast and the retry path use (`ref_text` for Qwen3-TTS and Audio8,
/// `prompt_text` for VoxCPM2, nothing for the engines that take no transcript).
/// Never overwrites a key the caller set explicitly.
pub(crate) fn inject_transcript(engine: &str, transcript: Option<&str>, extra: &mut HashMap<String, String>) {
    let Some(t) = transcript.filter(|t| !t.trim().is_empty()) else {
        return;
    };
    // Audio8 refuses to start without it, so missing this key here meant the
    // transcript was silently dropped on every path of this binary.
    let Some(key) = audiobook_generator_lib::direction::transcript_key(engine) else {
        return;
    };
    if !extra.contains_key(key) {
        extra.insert(key.to_string(), t.to_string());
    }
}

/// Merge a JSON object of parameters into a string map (values may be
/// strings, numbers or booleans in the JSON).
pub(crate) fn merge_params(extra: &mut HashMap<String, String>, obj: &serde_json::Map<String, serde_json::Value>) {
    for (k, v) in obj {
        let val = v .as_str() .map(|s| s.to_string()) .unwrap_or_else(|| v.to_string());
        extra.insert(k.clone(), val);
    }
}
