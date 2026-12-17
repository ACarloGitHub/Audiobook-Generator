//! abg-cli — command-line and MCP interface to Audiobook Generator.
//!
//! Two ways in (same tools underneath):
//!
//! 1. Direct commands:
//!      abg-cli status
//!      abg-cli synthesize --engine <id> [--text T | --text-file F]
//!          --out OUT.wav [--voice V] [--language L] [--ref REF.wav]
//!          [--max-chars N] [--param key=value]...
//!      abg-cli call <tool> '<json-args>'
//! 2. MCP server over stdio (newline-delimited JSON-RPC), for LM Studio
//!    and other MCP clients:
//!      abg-cli --mcp
//!
//! Tools: get_status, configure, cast, voice, synthesize, book, generate,
//! recover.
//! The heavy lifting (engines, chunking, merging, GPU guard, recovery)
//! is shared with the desktop app through the library crate.

use anyhow::{bail, Context, Result};
use audiobook_generator_lib::agent_guide::AGENT_GUIDE;
use audiobook_generator_lib::base_plugin::{BaseTTSPlugin, SynthesizeRequest};
use audiobook_generator_lib::direction;
use audiobook_generator_lib::voice_archive;
use audiobook_generator_lib::voice_audition;
use audiobook_generator_lib::plugin_manager::{
    defaults_for, startup_params, Audio8Paths, PluginManager, QwenPaths, VoxCpm2Paths, ZonosPaths,
};
use audiobook_generator_lib::{chunker, config, gpu_guard, input, merger, recovery, utils};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{error, info};

fn init_paths() {
    // Same base dir Tauri uses for the desktop app (dirs::data_dir ==
    // %APPDATA% on Windows), so the CLI sees the same models and the
    // same storage override.
    let app_data = dirs::data_dir() .map(|d| d.join("com.patata.audiobookgenerator")) .unwrap_or_else(|| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&app_data);
    config::paths::set_app_data_dir(app_data);
    config::paths::load_storage_override();
}

/// Spawn a process completely outside our process tree.
///
/// On Windows, uses WMI `Win32_Process.Create` which creates the
/// process under the WMI service (svchost.exe).  This is necessary
/// because some MCP clients (LM Studio) kill the entire process tree
/// when restarting the MCP server — any regular child, even with
/// `CREATE_BREAKAWAY_FROM_JOB`, is reachable via parent-child links
/// and gets killed.
///
/// On non-Windows, falls back to a simple detached `Command::spawn`.
#[cfg(windows)]
fn spawn_outside_tree(exe: &Path, args: &[&str]) -> Result<u32> {
    use std::process::{Command, Stdio};

    let mut cmdline = format!("\"{}\"", exe.display());
    for arg in args {
        cmdline.push_str(&format!(" \"{}\"", arg));
    }

    let workdir = std::env::current_dir() .unwrap_or_else(|_| PathBuf::from(".")) .display() .to_string();

    // CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP
    let flags_primary: u32 = 0x0900_0200;
    // Fallback without breakaway (some jobs don't allow it)
    let flags_fallback: u32 = 0x0800_0200;

    let ps_script = format!(
        "$s = ([wmiclass]'Win32_ProcessStartup').CreateInstance(); \
         $s.ShowWindow = 0; \
         $s.CreateFlags = {flags_primary}; \
         $r = ([wmiclass]'Win32_Process').Create('{cmd}', '{dir}', $s); \
         if ($r.ReturnValue -ne 0) {{ \
             [Console]::Error.WriteLine(\"WMI primary flags failed: $($r.ReturnValue). Retrying without breakaway.\"); \
             $s.CreateFlags = {flags_fallback}; \
             $r = ([wmiclass]'Win32_Process').Create('{cmd}', '{dir}', $s); \
         }}; \
         if ($r.ReturnValue -ne 0) {{ \
             Write-Error \"WMI Create failed (code $($r.ReturnValue))\"; \
             exit 1 \
         }}; \
         Write-Output $r.ProcessId",
        cmd = cmdline.replace('\'', "''"),
        dir = workdir.replace('\'', "''"),
        flags_primary = flags_primary,
        flags_fallback = flags_fallback, );

    let output = Command::new("powershell.exe") .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script]) .stdin(Stdio::null()) .stdout(Stdio::piped()) .stderr(Stdio::piped()) .output() .context("failed to run PowerShell for WMI spawn")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("WMI spawn failed: {stderr}");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let pid: u32 = stdout .trim() .parse() .with_context(|| format!("cannot parse PID from WMI response: {stdout}"))?;

    info!("[spawn_outside_tree] spawned PID {pid} via WMI (cmd: {cmdline})");
    Ok(pid)
}

#[cfg(not(windows))]

/// Initialise the tracing subscriber so that all `info!`, `warn!`,
/// `debug!` calls in the library crate are actually captured.
/// Writes to `<app_data>/abg-cli.log` (append mode).
/// Returns the WorkerGuard which must be kept alive for the process lifetime.
fn init_logging() -> tracing_appender::non_blocking::WorkerGuard {
    let log_path = config::paths::app_data_dir().join("abg-cli.log");
    let file = std::fs::OpenOptions::new() .create(true) .append(true) .open(&log_path) .unwrap_or_else(|e| {
            eprintln!(
                "[abg-cli] FATAL: cannot open log file {}: {e}",
                log_path.display() );
            std::process::exit(1);
        });
    let (non_blocking, guard) = tracing_appender::non_blocking(file);
    tracing_subscriber::fmt() .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env() .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")), ) .with_ansi(false) .with_writer(non_blocking) .init();
    let role = std::env::args().nth(1).unwrap_or_else(|| "cli".to_string());
    info!(
        "=== abg-cli starting | pid={} | role={} | log={} ===",
        std::process::id(),
        role,
        log_path.display() );
    guard
}

fn create_plugin(engine_id: &str) -> Option<Arc<dyn audiobook_generator_lib::base_plugin::BaseTTSPlugin>> {
    use audiobook_generator_lib::plugins;
    let qwen = plugins::qwen3tts::QwenPlugin::new(
        QwenPaths::from_app_data(&config::paths::storage_dir()),
        engine_id, );
    if qwen.is_installed() {
        return Some(Arc::new(qwen));
    }
    if engine_id.starts_with("VoxCPM2") {
        let vox = plugins::voxcpm2::VoxCpm2Plugin::new(
            VoxCpm2Paths::from_app_data(&config::paths::storage_dir()),
            engine_id, );
        if vox.is_installed() {
            return Some(Arc::new(vox));
        }
    }
    if engine_id.starts_with("OuteTTS") {
        let oute_dir = config::paths::models_dir().join("outetts");
        let oute = plugins::outetts::OuteTTSPlugin::new(oute_dir, engine_id);
        if oute.is_installed() {
            return Some(Arc::new(oute));
        }
    }
    if engine_id.starts_with("Audio8") {
        let audio8 = plugins::audio8::Audio8Plugin::new(
            Audio8Paths::from_app_data(&config::paths::storage_dir()),
            engine_id, );
        if audio8.is_installed() {
            return Some(Arc::new(audio8));
        }
    }
    if engine_id.starts_with("ZONOS3") {
        let zonos = plugins::zonos3::ZonosPlugin::new(
            ZonosPaths::from_app_data(&config::paths::storage_dir()),
            engine_id, );
        if zonos.is_installed() {
            return Some(Arc::new(zonos));
        }
    }
    None
}

fn status_json(pm: &PluginManager) -> serde_json::Value {
    let engines: Vec<serde_json::Value> = pm .catalogue() .iter() .map(|e| {
            serde_json::json!({
                "id": e.id,
                "display_name": e.display_name,
                "installed": e.installed,
                "license": e.license,
                "size_mb": e.size_mb,
            })
        }) .collect();
    let gpus = gpu_guard::gpu_devices().unwrap_or_default();
    serde_json::json!({
        "storage_dir": config::paths::storage_dir().to_string_lossy(),
        "models_dir": config::paths::models_dir().to_string_lossy(),
        "library_dir": config::paths::library_dir().map(|p| p.to_string_lossy().to_string()),
        "books_dir": config::paths::audiobooks_dir().to_string_lossy(),
        "voices_dir": config::paths::reference_voices_dir().to_string_lossy(),
        "gpu_devices": gpus,
        "engines": engines,
    })
}

// ---------------------------------------------------------------------
// Session (shared by CLI and MCP, persisted on disk)
// ---------------------------------------------------------------------

/// Persistent CLI/MCP session: engine and synthesis options chosen once
/// (via the `configure` tool) and reused by `synthesize` and `generate`,
/// so an external agent does not have to repeat them on every call.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Session {
    engine: Option<String>,
    voice: Option<String>,
    language: Option<String>,
    reference_audio: Option<String>,
    reference_transcript: Option<String>,
    #[serde(default)]
    params: HashMap<String, String>,
    book_path: Option<String>,
    book_title: Option<String>,
    output_dir: Option<String>,
}

fn session_path() -> PathBuf {
    config::paths::app_data_dir().join("cli_session.json")
}

fn session_load() -> Session {
    std::fs::read_to_string(session_path()) .ok() .and_then(|b| serde_json::from_str(&b).ok()) .unwrap_or_default()
}

fn session_save(s: &Session) -> Result<()> {
    std::fs::write(session_path(), serde_json::to_string_pretty(s)?)?;
    Ok(())
}

/// Inject the reference transcript into the engine's own key — the same map the
/// cast and the retry path use (`ref_text` for Qwen3-TTS and Audio8,
/// `prompt_text` for VoxCPM2, nothing for the engines that take no transcript).
/// Never overwrites a key the caller set explicitly.
fn inject_transcript(engine: &str, transcript: Option<&str>, extra: &mut HashMap<String, String>) {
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
fn merge_params(extra: &mut HashMap<String, String>, obj: &serde_json::Map<String, serde_json::Value>) {
    for (k, v) in obj {
        let val = v .as_str() .map(|s| s.to_string()) .unwrap_or_else(|| v.to_string());
        extra.insert(k.clone(), val);
    }
}

// ---------------------------------------------------------------------
// Background job state (long-running generate / recover)
// ---------------------------------------------------------------------

/// State of a background job, persisted to `<app_data>/jobs/<job_id>.json`
/// so an MCP client (LM Studio) can poll progress without blocking the
/// server's request loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct JobState {
    job_id: String,
    tool: String,
    status: String,
    started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    book_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gen_params: Option<GenParams>,
    /// What the folder actually contains when the job ends: chapters merged or
    /// not, failed blocks with their reason, and what the caller should do next.
    /// Filled by `finish_job`; absent while the job runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verdict: Option<audiobook_generator_lib::job_verdict::Verdict>,
}

/// Generation parameters stored in the job file so the detached
/// `internal-generate` process can read them.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GenParams {
    engine: String,
    epub: String,
    output_dir: String,
    max_words: usize,
    max_chars: usize,
    voice: Option<String>,
    language: Option<String>,
    reference: Option<String>,
    only: Option<Vec<String>>,
    extra: HashMap<String, String>,
    delete_chunks: bool,
}

fn jobs_dir() -> PathBuf {
    config::paths::app_data_dir().join("jobs")
}

fn generate_job_id(prefix: &str) -> String {
    let secs = std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .map(|d| d.as_secs()) .unwrap_or(0);
    format!("{prefix}_{secs}")
}

fn job_file_path(job_id: &str) -> PathBuf {
    jobs_dir().join(format!("{job_id}.json"))
}

fn save_job_state(state: &JobState) {
    let _ = std::fs::create_dir_all(jobs_dir());
    if let Ok(body) = serde_json::to_string(state) {
        let _ = std::fs::write(job_file_path(&state.job_id), body);
    }
}

fn load_job_state(job_id: &str) -> Option<JobState> {
    let body = std::fs::read_to_string(job_file_path(job_id)).ok()?;
    serde_json::from_str(&body).ok()
}

fn update_job_progress(job_id: &str, msg: &str) {
    if let Some(mut state) = load_job_state(job_id) {
        state.progress = Some(msg.to_string());
        save_job_state(&state);
    }
}

fn finish_job(job_id: &str, outcome: Result<String, String>) {
    if let Some(mut state) = load_job_state(job_id) {
        state.finished_at = Some(recovery::now_stamp());
        // The folder is the only truth about what was produced: read it, so the
        // caller is not left with "done" and no audio.
        if let Some(dir) = state.book_dir.clone() {
            let verdict = audiobook_generator_lib::job_verdict::build(std::path::Path::new(&dir));
            state.verdict = Some(verdict.clone());
            match outcome {
                Ok(mut msg) => {
                    msg.push('\n');
                    msg.push_str(&verdict.summary());
                    state.result = Some(msg);
                    state.status = if verdict.state == "incomplete" {
                        "incomplete".to_string()
                    } else {
                        "done".to_string()
                    };
                }
                Err(err) => {
                    state.status = "failed".to_string();
                    state.error = Some(err);
                }
            }
        } else {
            match outcome {
                Ok(msg) => {
                    state.status = "done".to_string();
                    state.result = Some(msg);
                }
                Err(err) => {
                    state.status = "failed".to_string();
                    state.error = Some(err);
                }
            }
        }
        save_job_state(&state);
    }
}

/// Check whether a process with the given PID is still running.
/// Uses `tasklist` on Windows and `kill -0` on Unix.
fn pid_is_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist") .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]) .stdin(std::process::Stdio::null()) .stdout(std::process::Stdio::piped()) .stderr(std::process::Stdio::null()) .output();
        match out {
            Ok(o) if o.status.success() => {
                let s = String::from_utf8_lossy(&o.stdout);
                // tasklist prints the process line if the PID exists,
                // or "INFO: No tasks are running..." if not.
                s.contains(&pid.to_string()) && !s.contains("No tasks")
            }
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        let out = std::process::Command::new("kill") .args(["-0", &pid.to_string()]) .stdin(std::process::Stdio::null()) .stdout(std::process::Stdio::null()) .stderr(std::process::Stdio::null()) .output();
        matches!(out, Ok(o) if o.status.success())
    }
}

/// Scan all job files for a running job with a live PID.
/// Returns Ok(()) if no concurrent job is running, or Err with a
/// clear message if a live worker is already active.
///
/// Stale jobs (status "running" but PID dead) are marked as "dead"
/// so the caller can proceed to start a new job.
fn ensure_no_concurrent_job() -> Result<()> {
    let _ = std::fs::create_dir_all(jobs_dir());
    let entries = match std::fs::read_dir(jobs_dir()) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(state) = serde_json::from_str::<JobState>(&body) else {
            continue;
        };
        if state.status != "running" {
            continue;
        }
        if let Some(pid) = state.pid {
            if pid_is_alive(pid) {
                bail!(
                    "A generation job is already running (job_id: {}, pid: {}). \
                     Wait for it to finish or stop it with generate action=stop \
                     before starting a new one. Two workers on the same GPU \
                     would crash.",
                    state.job_id,
                    pid );
            }
            // PID is dead — mark the job as dead so the agent knows.
            let mut st = state;
            st.status = "dead".to_string();
            st.finished_at = Some(recovery::now_stamp());
            st.error = Some(format!(
                "Worker process (pid {pid}) died unexpectedly; the OS reports \
                 it is no longer running." ));
            save_job_state(&st);
            info!(
                "[ensure_no_concurrent_job] marked stale job {} as dead (pid {} gone)",
                st.job_id, pid );
        }
    }
    Ok(())
}

/// If a job is "running", verify the worker PID is still alive.
/// If the PID is dead, update the status to "dead" so the caller
/// is not left polling a job that will never finish.
fn refresh_job_liveness(state: &mut JobState) {
    if state.status != "running" {
        return;
    }
    if let Some(pid) = state.pid {
        if !pid_is_alive(pid) {
            state.status = "dead".to_string();
            state.finished_at = Some(recovery::now_stamp());
            state.error = Some(format!(
                "Worker process (pid {pid}) died unexpectedly; the OS reports \
                 it is no longer running." ));
            save_job_state(state);
            info!(
                "[refresh_job_liveness] job {} marked dead (pid {} gone)",
                state.job_id, pid );
        }
    }
}

// ---------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------

async fn tool_configure(pm: &PluginManager, args: &serde_json::Value) -> Result<String> {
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

struct SynthArgs {
    engine: String,
    text: Option<String>,
    text_file: Option<PathBuf>,
    out: PathBuf,
    voice: Option<String>,
    language: Option<String>,
    reference: Option<String>,
    max_chars: Option<usize>,
    extra: HashMap<String, String>,
}

async fn run_synthesize(args: SynthArgs) -> Result<PathBuf> {
    let text = match (args.text, args.text_file) {
        (Some(t), _) => t,
        (None, Some(f)) => std::fs::read_to_string(&f) .with_context(|| format!("reading text file {}", f.display()))?,
        (None, None) => bail!("either --text or --text-file is required"),
    };
    if text.trim().is_empty() {
        bail!("empty input text");
    }

    // The mode in force decides what has to be there. Refuse here, before the GPU
    // is asked for anything, and name every missing piece at once.
    let missing = missing_mode_requirements(
        &args.engine,
        &args.extra,
        args.voice.as_deref(),
        args.reference.as_deref(), );
    if !missing.is_empty() {
        bail!("{}", missing.join("\n"));
    }

    // GPU-only rule: same guard as the desktop app.
    gpu_guard::ensure_gpu()?;

    let plugin = create_plugin(&args.engine) .ok_or_else(|| anyhow::anyhow!("engine '{}' is not installed or model files missing", args.engine))?;
    let handle = plugin.load_model(&args.engine).await?;

    let defaults = defaults_for(&args.engine);
    let max_chars = args.max_chars.unwrap_or(defaults.chunk_max_chars as usize);
    let chunks = chunker::chunk_text(&text, 1000, max_chars, args.language.as_deref());
    if chunks.is_empty() {
        bail!("empty text after chunking");
    }

    let temp_dir = args .out .parent() .map(|p| p.join("_cli_chunks")) .unwrap_or_else(|| PathBuf::from("_cli_chunks"));
    std::fs::create_dir_all(&temp_dir)?;

    let mut wavs: Vec<PathBuf> = Vec::new();
    for (i, chunk) in chunks.iter().enumerate() {
        let chunk_path = temp_dir.join(format!("chunk_{:04}.wav", i + 1));
        let request = SynthesizeRequest {
            text: chunk.clone(),
            output_path: chunk_path.to_string_lossy().to_string(),
            reference_audio: args.reference.clone(),
            language: args.language.clone(),
            voice: args.voice.clone(),
            extra: args.extra.clone(),
        };
        plugin .synthesize(&handle, &request) .await .with_context(|| format!("synthesis failed on chunk {}", i + 1))?;
        wavs.push(chunk_path);
    }
    let _ = plugin.unload(&handle).await;

    if wavs.len() == 1 {
        std::fs::rename(&wavs[0], &args.out)?;
    } else {
        let ffmpeg = merger::find_ffmpeg()?;
        merger::merge_wavs_to_wav(&wavs, &args.out, &ffmpeg)?;
    }
    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(args.out.canonicalize().unwrap_or(args.out))
}

async fn tool_synthesize(args: &serde_json::Value) -> Result<String> {
    let s = session_load();
    let engine = args .get("engine") .and_then(|v| v.as_str()) .map(String::from) .or(s.engine.clone()) .context("missing 'engine' (none configured in the session)")?;
    let out = args .get("output_path") .and_then(|v| v.as_str()) .context("missing 'output_path'")?;
    let mut extra = s.params.clone();
    if let Some(obj) = args.get("extra").and_then(|v| v.as_object()) {
        validate_parameter_payload(&engine, obj)?;
        merge_params(&mut extra, obj);
    }
    inject_transcript(&engine, s.reference_transcript.as_deref(), &mut extra);
    let pick = |key: &str, fallback: &Option<String>| {
        args.get(key) .and_then(|v| v.as_str()) .map(String::from) .or_else(|| fallback.clone())
    };
    let path = run_synthesize(
        SynthArgs {
            engine,
            text: args.get("text").and_then(|v| v.as_str()).map(String::from),
            text_file: args .get("text_file") .and_then(|v| v.as_str()) .map(PathBuf::from),
            out: PathBuf::from(out),
            voice: pick("voice", &s.voice),
            language: pick("language", &s.language),
            reference: pick("reference_audio", &s.reference_audio),
            max_chars: args .get("max_chars") .and_then(|v| v.as_u64()) .map(|n| n as usize),
            extra,
        }, ) .await?;
    Ok(format!("WAV written to {}", path.display()))
}

/// The reusable voice archive: a voice chosen once, described, reused across
/// books. Lives in the app data folder (`Reference_Voices/`), next to the clips
/// it owns. Purely additive: nothing in the generation path depends on it yet.
async fn tool_voice(args: &serde_json::Value) -> Result<String> {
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

/// Shortest and longest passage an audition round accepts. Below the shorter one
/// the duration is too irregular to compare candidates; above the longer one the
/// round costs minutes and video memory for no extra information.
const AUDITION_MIN_CHARS: usize = 100;
const AUDITION_MAX_CHARS: usize = 600;
/// Below two candidates there is nothing to compare, above four it becomes a
/// chore for the person who has to listen (decision recorded in the wiki page
/// `concepts/voice-casting-and-stability`).
const AUDITION_MIN_CANDIDATES: usize = 2;
const AUDITION_MAX_CANDIDATES: usize = 4;

/// One candidate of an audition round: a voice the engine already has, or a
/// voice from the archive (a preset id stored there, or a reference clip).
#[derive(Debug, Clone, PartialEq)]
struct Candidate {
    /// What the agent called it: the preset id, the archive id, or the file name.
    label: String,
    voice: Option<String>,
    reference_audio: Option<String>,
    transcript: Option<String>,
}

/// File name of one sample: numbered, so the order the agent proposed survives,
/// and carrying the label, so a folder full of samples is readable by hand.
fn sample_file_name(index: usize, label: &str) -> String {
    format!("{:02}-{}.wav", index + 1, utils::sanitize_filename(label))
}

/// Read the candidates of an audition round: 2-4 of them, each either a preset
/// voice id as a bare string, or an object with `voice`, `voice_ref` (archive id)
/// or `reference_audio`. Every name is checked against what actually exists, and
/// a rejection names the accepted ids: an agent that cannot listen must not be
/// left guessing why a voice was refused.
fn audition_candidates(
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

fn check_preset_voice(voice: &str, installed: &[String]) -> Result<()> {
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
fn record_audition_candidates(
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

async fn run_audition(args: &serde_json::Value) -> Result<String> {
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

/// Everything the marks validator needs, taken from the current session: the
/// engine, the voices it actually has installed, and the extracted chapters.
/// Extraction failing (no book loaded) is not fatal: quotations are skipped
/// with a warning instead of blocking the whole check.
fn validation_context(s: &Session, pm: &PluginManager) -> direction::ValidationContext {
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
fn archive_transcripts() -> HashMap<String, String> {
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
fn resolve_voice_refs(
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

fn cast_coverage_json(rows: &[direction::CoverageRow]) -> serde_json::Value {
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
fn tool_cast(pm: &PluginManager, args: &serde_json::Value) -> Result<String> {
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

fn tool_book(args: &serde_json::Value) -> Result<String> {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("chapters");
    match action {
        "load" => {
            let path = args .get("path") .and_then(|v| v.as_str()) .context("missing 'path'")?;
            let p = PathBuf::from(path);
            let chapters = input::extract_chapters_from(&p)?;
            // Title: explicit argument, otherwise the file name (same
            // fallback the desktop app uses when metadata is missing).
            let title = args .get("title") .and_then(|v| v.as_str()) .map(String::from) .or_else(|| p.file_stem().map(|s| s.to_string_lossy().into_owned())) .unwrap_or_else(|| "Untitled".to_string());
            let mut s = session_load();
            s.book_path = Some(path.to_string());
            s.book_title = Some(title.clone());
            session_save(&s)?;
            Ok(format_book_listing(&title, &chapters))
        }
        "chapters" => {
            let s = session_load();
            let path = s .book_path .as_deref() .context("no book loaded; use book action=load first")?;
            let chapters = input::extract_chapters_from(Path::new(path))?;
            Ok(format_book_listing(
                s.book_title.as_deref().unwrap_or("book"),
                &chapters, ))
        }
        // Read the text the app is about to synthesize. Same extraction as
        // `generate`, so an agent works on exactly the words that will be read.
        "text" => {
            let s = session_load();
            let path = s .book_path .as_deref() .context("no book loaded; use book action=load first")?;
            let chapters = input::extract_chapters_from(Path::new(path))?;
            if chapters.is_empty() {
                bail!("the book produced no chapters: nothing to read");
            }
            // The splitting rules belong to the language being read: the
            // document's own when the file declares one, otherwise the session's.
            let document = input::parse_document(Path::new(path)).ok();
            let preview_language = document .as_ref() .and_then(|b| b.language.clone()) .or_else(|| s.language.clone());
            let preview_language = preview_language.as_deref();
            let title = s.book_title.clone().unwrap_or_else(|| "book".to_string());
            let chunk_budget = s .engine .as_deref() .map(|e| defaults_for(e).chunk_max_chars as usize) .filter(|n| *n > 0);
            let limit = args .get("limit") .and_then(|v| v.as_u64()) .unwrap_or(TEXT_DEFAULT_LIMIT as u64) as usize;
            let limit = limit.clamp(1, TEXT_MAX_LIMIT);
            let offset = args .get("offset") .and_then(|v| v.as_u64()) .unwrap_or(0) as usize;

            let Some(wanted) = args.get("chapter").and_then(|v| v.as_str()) else {
                // No chapter named: the catalogue, never the whole book.
                let listing: Vec<serde_json::Value> = chapters .iter() .map(|c| {
                        serde_json::json!({
                            "chapter": c.title,
                            "total_chars": c.text.chars().count(),
                            "title_only": chapter_is_title_only(&c.text),
                            "chunks": chunk_budget.map(|b| chunker::chunk_text(&c.text, 1000, b, preview_language).len()),
                        })
                    }) .collect();
                return Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "book": title,
                    "chapters": listing,
                    "hint": "pass chapter=<name> to read one; pages are bounded by limit, follow next_offset. title_only chapters are headings/front matter: skip them and start from the chapter with real text where the story begins",
                }))?);
            };

            let chapter = chapters .iter() .find(|c| &c.title == wanted) .with_context(|| {
                    let names: Vec<&str> = chapters.iter().map(|c| c.title.as_str()).collect();
                    format!(
                        "chapter '{wanted}' does not exist in this book; chapters: {}",
                        names.join(", ") )
                })?;
            let total_chars = chapter.text.chars().count();
            let (window, start, next) = text_window(&chapter.text, offset, limit);
            let mut out = serde_json::json!({
                "book": title,
                "chapter": chapter.title,
                "total_chars": total_chars,
                "offset": start,
                "limit": limit,
                "next_offset": next,
                "chunks": chunk_budget.map(|b| chunker::chunk_text(&chapter.text, 1000, b, preview_language).len()),
                "text": window,
            });
            if next.is_none() && start >= total_chars {
                out["note"] = serde_json::json!(
                    "this offset is past the end of the chapter: the text is complete above" );
            }
            Ok(serde_json::to_string_pretty(&out)?)
        }
        // Count the exact occurrences of a quotation. Marks are anchored to
        // quotes, so an agent must be able to check one before using it.
        "find" => {
            let quote = args .get("quote") .and_then(|v| v.as_str()) .map(str::trim) .filter(|q| !q.is_empty()) .context("missing 'quote': the exact text to look for")?;
            let s = session_load();
            let path = s .book_path .as_deref() .context("no book loaded; use book action=load first")?;
            let chapters = input::extract_chapters_from(Path::new(path))?;
            let only = args.get("chapter").and_then(|v| v.as_str());
            let mut found = Vec::new();
            let mut total = 0usize;
            for chapter in &chapters {
                if only.map(|w| w != chapter.title).unwrap_or(false) {
                    continue;
                }
                let occurrences = count_occurrences(&chapter.text, quote);
                if occurrences > 0 {
                    total += occurrences;
                    found.push(serde_json::json!({
                        "chapter": chapter.title,
                        "occurrences": occurrences,
                    }));
                }
            }
            let mut out = serde_json::json!({
                "book": s.book_title.clone().unwrap_or_else(|| "book".to_string()),
                "quote": quote,
                "total_occurrences": total,
                "chapters": found,
            });
            if total == 0 {
                out["note"] = serde_json::json!(
                    "this exact phrase is not in the extracted text: the match is literal, not fuzzy" );
            }
            Ok(serde_json::to_string_pretty(&out)?)
        }
        // The agent's own register for this book: short notes of decisions,
        // reasons and next steps. Not for users; lives in app data; the app
        // marks it stale when the cast or the voice archive changes.
        "register" => {
            let s = session_load();
            let dir = args .get("dir") .and_then(|v| v.as_str()) .map(PathBuf::from) .or_else(|| s.output_dir.as_ref().map(PathBuf::from)) .context("missing 'dir': the book folder")?;
            let key = audiobook_generator_lib::assistant_store::book_key(&dir.to_string_lossy());
            if let Some(content) = args.get("content").and_then(|v| v.as_str()) {
                audiobook_generator_lib::assistant_store::register_save(&dir, &key, content)?;
                return Ok(serde_json::to_string_pretty(&serde_json::json!({ "ok": true, "stale": false }))?);
            }
            let (text, stale) = audiobook_generator_lib::assistant_store::register_load(&dir, &key);
            // Live facts, so refreshing a stale register never relies on memory.
            let characters: Vec<serde_json::Value> = direction::load_cast(&dir)
                .map(|cast| {
                    cast.cast
                        .iter()
                        .map(|m| {
                            serde_json::json!({
                                "id": m.id,
                                "name": m.name,
                                "engine": m.engine,
                                "voice": m.voice,
                                "role": m.role,
                                "description": m.description,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let archive_voices: Vec<serde_json::Value> = voice_archive::load(&config::paths::reference_voices_dir())
                .map(|archive| {
                    archive
                        .voices
                        .iter()
                        .map(|v| {
                            serde_json::json!({
                                "id": v.id,
                                "name": v.name,
                                "engine": v.engine_id,
                                "description": v.description,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "register": text,
                "stale": stale,
                "characters": characters,
                "archive_voices": archive_voices,
            }))?)
        }
        other => bail!("unknown book action '{other}'"),
    }
}

/// Default and maximum size of a text slice. A chapter can be far larger than
/// an agent's context, so reading always happens in explicit pages.
const TEXT_DEFAULT_LIMIT: usize = 4000;
const TEXT_MAX_LIMIT: usize = 20000;

/// One page of `text` starting at `offset`, measured in **characters** (the
/// same unit as `total_chars` and as the chunk budget, so an agent never has to
/// think in bytes). Returns the slice, the offset actually used and where the
/// next page starts (`None` at the end).
fn text_window(text: &str, offset: usize, limit: usize) -> (String, usize, Option<usize>) {
    let total = text.chars().count();
    let start = offset.min(total);
    let slice: String = text.chars().skip(start).take(limit).collect();
    let end = start + slice.chars().count();
    let next = if end < total { Some(end) } else { None };
    (slice, start, next)
}

/// Exact, non-overlapping occurrences of `needle`. An empty needle matches
/// nothing (never an infinite or meaningless count).
fn count_occurrences(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.match_indices(needle).count()
}

/// True when the chapter holds only a heading or a title page (front matter):
/// no sentence worth reading. Used to spare the agent pointless reads.
fn chapter_is_title_only(text: &str) -> bool {
    text.chars().filter(|c| c.is_alphabetic()).count() <= 80
}

fn format_book_listing(title: &str, chapters: &[input::Chapter]) -> String {
    let names: Vec<String> = chapters
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let chars = c.text.chars().count();
            let flag = if chapter_is_title_only(&c.text) {
                " — TITLE ONLY: skip"
            } else {
                ""
            };
            format!("{}. {} ({chars} chars{flag})", i + 1, c.title)
        })
        .collect();
    format!(
        "'{title}' ({} chapters):\n{}\nHint: read only chapters with real text. TITLE ONLY pieces are title pages, headings or front matter: skip them; start from the first chapter with real prose where the story begins, and ask the user when unsure.",
        chapters.len(),
        names.join("\n")
    )
}

/// Same rule as the desktop app: intermediate chunk folders are deleted
/// only when there are no failed chunks; otherwise everything is kept
/// and the failed chapters are reported (they feed the recover tool).
fn cleanup_cli(out: &Path) -> String {
    let book = out .file_name() .map(|n| n.to_string_lossy().into_owned()) .unwrap_or_else(|| out.display().to_string());
    let has_failures = recovery::RecoveryState::load(out) .map(|s| !s.failed.is_empty()) .unwrap_or(false);
    if has_failures {
        let failed = recovery::RecoveryState::load(out) .map(|s| {
                let mut v: Vec<String> = s.failed.keys().cloned().collect();
                v.sort();
                v.join(", ")
            }) .unwrap_or_else(|_| "unknown".to_string());
        return format!(
            "\nCleanup skipped: failed chunks present in '{book}' (chapters: {failed}). Intermediate chunks preserved for recovery." );
    }
    if let Ok(entries) = std::fs::read_dir(out) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(&p);
            }
        }
    }
    format!("\nIntermediate chunks deleted for '{book}' (no failed chunks).")
}

async fn tool_generate(args: &serde_json::Value) -> Result<String> {
    let action = args .get("action") .and_then(|v| v.as_str()) .unwrap_or("start");
    match action {
        "status" => {
            let job_id = args .get("job_id") .and_then(|v| v.as_str()) .context("missing 'job_id'")?;
            let mut state = load_job_state(job_id) .with_context(|| format!("job '{job_id}' not found"))?;
            // P6: if the job is "running" but the worker PID is dead,
            // mark it as "dead" so the caller stops polling.
            refresh_job_liveness(&mut state);
            Ok(serde_json::to_string_pretty(&state)?)
        }
        "stop" => {
            let job_id = args .get("job_id") .and_then(|v| v.as_str()) .context("missing 'job_id'")?;
            let state = load_job_state(job_id) .with_context(|| format!("job '{job_id}' not found"))?;
            if state.status != "running" {
                return Ok(format!("Job '{job_id}' is not running (status: {})", state.status));
            }
            if let Some(pid) = state.pid {
                #[cfg(windows)]
                {
                    let kill = std::process::Command::new("taskkill") .args(["/PID", &pid.to_string(), "/T", "/F"]) .output();
                    match kill {
                        Ok(o) if o.status.success() => {
                            if let Some(mut s) = load_job_state(job_id) {
                                s.status = "stopped".to_string();
                                s.finished_at = Some(recovery::now_stamp());
                                s.progress = Some("Stopped by user".to_string());
                                save_job_state(&s);
                            }
                            Ok(format!("Job '{job_id}' (pid {pid}) killed."))
                        }
                        Ok(o) => Ok(format!(
                            "Kill command failed: {}",
                            String::from_utf8_lossy(&o.stderr) )),
                        Err(e) => Ok(format!("Failed to run taskkill: {e}")),
                    }
                }
                #[cfg(not(windows))]
                {
                    let kill = std::process::Command::new("kill") .args(["-TERM", &pid.to_string()]) .output();
                    match kill {
                        Ok(o) if o.status.success() => {
                            if let Some(mut s) = load_job_state(job_id) {
                                s.status = "stopped".to_string();
                                s.finished_at = Some(recovery::now_stamp());
                                s.progress = Some("Stopped by user".to_string());
                                save_job_state(&s);
                            }
                            Ok(format!("Job '{job_id}' (pid {pid}) killed."))
                        }
                        _ => Ok(format!("Failed to kill pid {pid}")),
                    }
                }
            } else {
                Ok(format!("Job '{job_id}' has no PID; cannot stop."))
            }
        }
        "start" => {
            let s = session_load();
            let engine = args .get("engine") .and_then(|v| v.as_str()) .map(String::from) .or(s.engine.clone()) .context("missing engine; configure one first (configure action=set)")?;
            let book_path = args .get("book_path") .and_then(|v| v.as_str()) .map(String::from) .or(s.book_path.clone()) .context("no book loaded; use the book tool first")?;
            let title =
                s.book_title.clone().unwrap_or_else(|| "audiobook".to_string());
            let output_dir = args .get("output_dir") .and_then(|v| v.as_str()) .map(PathBuf::from) .or_else(|| s.output_dir.as_ref().map(PathBuf::from)) .unwrap_or_else(|| {
                    PathBuf::from(config::paths::output_base_dir()) .join(utils::sanitize_filename(&title))
                });
            let only: Option<Vec<String>> = args .get("chapters") .and_then(|v| v.as_array()) .map(|a| {
                    a.iter() .filter_map(|t| t.as_str().map(String::from)) .collect()
                });
            let delete_chunks = args .get("delete_intermediate_chunks") .and_then(|v| v.as_bool()) .unwrap_or(false);
            let defaults = defaults_for(&engine);
            let recommended_chars = defaults.chunk_max_chars as usize;
            let maximum_chars = defaults .chunk_max_chars_ceiling .map(|v| v as usize) .unwrap_or(recommended_chars);
            let mut max_chars = args .get("max_chars") .and_then(|v| v.as_u64()) .map(|n| n as usize) .unwrap_or(recommended_chars);
            // The block size is not a free taste: it changes how steady the voice
            // is. Say it here, where the caller can still change its mind.
            let mut budget_notes: Vec<String> = Vec::new();
            if max_chars > maximum_chars {
                budget_notes.push(format!(
                    "WARNING: max_chars {max_chars} is above this engine's maximum of {maximum_chars}; using {maximum_chars}" ));
                max_chars = maximum_chars;
            } else if (max_chars as f64) < recommended_chars as f64 * 0.8 {
                budget_notes.push(format!(
                    "WARNING: max_chars {max_chars} is far below the recommended {recommended_chars} characters for '{engine}': smaller blocks mean more seams and a less steady voice" ));
            }
            let max_words = args .get("max_words") .and_then(|v| v.as_u64()) .map(|n| n as usize) .unwrap_or(1000);
            let mut extra = s.params.clone();
            if let Some(obj) = args.get("extra").and_then(|v| v.as_object()) {
                validate_parameter_payload(&engine, obj)?;
                merge_params(&mut extra, obj);
            }
            inject_transcript(&engine, s.reference_transcript.as_deref(), &mut extra);
            let voice = args .get("voice") .and_then(|v| v.as_str()) .map(String::from) .or(s.voice.clone());
            let language = args .get("language") .and_then(|v| v.as_str()) .map(String::from) .or(s.language.clone());
            // Computed before `language` is moved into the job parameters.
            let job_language_note = language_note(&engine, language.as_deref());
            let reference = args .get("reference_audio") .and_then(|v| v.as_str()) .map(String::from) .or(s.reference_audio.clone());

            // The clip is the material the clone is built from, so a clip outside
            // the window the engine documents is worth saying before the run, not
            // in the middle of it.
            if let Some(clip) = reference.as_deref() {
                if let Some((min, max)) =
                    audiobook_generator_lib::plugin_manager::reference_clip_seconds(&engine)
                {
                    if let Some(info) = audiobook_generator_lib::audio_check::reference_info(
                        std::path::Path::new(clip), ) {
                        if info.duration_seconds < min || info.duration_seconds > max {
                            budget_notes.push(format!(
                                "WARNING: the reference clip is {:.1}s, but '{engine}' is designed for {min:.0}-{max:.0}s clips: the clone imitates the clip's pauses and delivery, and the voice drifts between blocks",
                                info.duration_seconds ));
                        }
                    }
                }
            }

            // P7: refuse to start if another generate/recover job is
            // already running with a live PID — two workers on the same
            // GPU would crash.
            ensure_no_concurrent_job()?;

            // The mode in force decides what has to be there: refuse a book whose
            // mode cannot be honoured rather than failing on the first block.
            let missing = missing_mode_requirements(
                &engine,
                &extra,
                voice.as_deref(),
                reference.as_deref(), );
            if !missing.is_empty() {
                bail!("{}", missing.join("\n"));
            }

            // Validate before spawning the background task.
            gpu_guard::ensure_gpu()?;
            create_plugin(&engine) .ok_or_else(|| anyhow::anyhow!("engine '{engine}' is not installed or model files missing"))?;
            std::fs::create_dir_all(&output_dir)?;

            let job_id = generate_job_id("gen");
            let gen_params = GenParams {
                engine: engine.clone(),
                epub: book_path.clone(),
                output_dir: output_dir.to_string_lossy().to_string(),
                max_words,
                max_chars,
                voice,
                language,
                reference,
                only,
                extra,
                delete_chunks,
            };
            let job = JobState {
                job_id: job_id.clone(),
                tool: "generate".to_string(),
                status: "running".to_string(),
                started_at: recovery::now_stamp(),
                finished_at: None,
                progress: Some("Starting…".to_string()),
                result: None,
                error: None,
                book_dir: Some(output_dir.to_string_lossy().to_string()),
                engine: Some(engine.clone()),
                pid: None,
                gen_params: Some(gen_params),
                verdict: None,
            };
            save_job_state(&job);

            // Spawn a DETACHED child process that is COMPLETELY OUTSIDE
            // our process tree.  Some MCP clients (notably LM Studio)
            // kill the entire process tree when they restart the MCP
            // server.  CREATE_BREAKAWAY_FROM_JOB only helps with Job
            // Objects; if the client uses tree-kill (taskkill /T), the
            // child is still reachable via parent-child links and dies.
            //
            // WMI Win32_Process.Create spawns the process under the WMI
            // service (svchost.exe), not under us.  No tree-kill from
            // the MCP client can reach it.
            let exe = std::env::current_exe() .context("cannot find current executable")?;
            let pid = spawn_outside_tree(&exe, &["internal-generate", "--job-id", &job_id])?;

            // Record the PID so `stop` can kill it later.
            if let Some(mut state) = load_job_state(&job_id) {
                state.pid = Some(pid);
                save_job_state(&state);
            }

            let output_dir_resp = output_dir.clone();
            let mut message = format!(
                "Generation started (job_id: {job_id}, pid: {pid}). Output: {}. Poll with: generate action=status, job_id=\"{job_id}\". Stop with: generate action=stop, job_id=\"{job_id}\".",
                output_dir_resp.display() );
            if let Some(note) = job_language_note {
                message.push_str(&format!("\n{note}"));
            }
            for note in &budget_notes {
                message.push_str(&format!("\n{note}"));
            }
            Ok(message)
        }
        other => bail!("unknown generate action '{other}'"),
    }
}

/// Run chunk retry in the background, updating job state as it goes.
async fn run_retry(book_dir: PathBuf, chapter_filter: Option<String>, job_id: String) {
    let result: Result<String> = async {
        let mut state = recovery::RecoveryState::load(&book_dir) .with_context(|| format!("loading recovery state from {}", book_dir.display()))?;
        if state.failed.is_empty() {
            bail!("nothing to recover in {}", book_dir.display());
        }
        let s = session_load();
        let engine = state .meta .engine_id .clone() .or(s.engine.clone()) .context("no engine recorded in the recovery file and none configured")?;
        let mut extra = if state.meta.extra.is_empty() {
            s.params.clone()
        } else {
            state.meta.extra.clone()
        };
        inject_transcript(&engine, s.reference_transcript.as_deref(), &mut extra);
        let reference = state .meta .reference_audio .clone() .or(s.reference_audio.clone()) .filter(|x| !x.is_empty());
        let voice = state.meta.voice.clone().or(s.voice.clone());
        let language = state.meta.language.clone().or(s.language.clone());

        // Blocks of one chapter may belong to different engines: each engine
        // is loaded once, on demand.
        let mut live: HashMap<
            String,
            (
                Arc<dyn BaseTTSPlugin>,
                audiobook_generator_lib::base_plugin::EngineHandle,
            ),
        > = HashMap::new();

        let chapters: Vec<String> = match &chapter_filter {
            Some(c) => vec![c.clone()],
            None => {
                let mut v: Vec<String> = state.failed.keys().cloned().collect();
                v.sort();
                v
            }
        };
        let mut ok = 0usize;
        let mut failed_again = 0usize;
        for chapter in chapters {
            let Some(fails) = state.failed.get(&chapter).cloned() else {
                continue;
            };
            let chapter_dir = book_dir.join(utils::sanitize_filename(&chapter));
            std::fs::create_dir_all(&chapter_dir)?;
            let total = fails.len();
            for (i, f) in fails.into_iter().enumerate() {
                let wav = chapter_dir.join(format!("chunk_{:04}.wav", f.chunk_index + 1));
                // With a cast, the block must be redone with the voice and the
                // engine it was first spoken with.
                let mut block_engine = engine.clone();
                let mut retry_voice = voice.clone();
                let mut retry_reference = reference.clone();
                let mut retry_extra = extra.clone();
                let mut retry_language = language.clone();
                if let Some(piece) = direction::piece_voice(
                    &book_dir,
                    &audiobook_generator_lib::config::paths::reference_voices_dir(),
                    &chapter,
                    f.chunk_index, ) {
                    let piece_engine = piece.engine.clone().unwrap_or_else(|| engine.clone());
                    if piece_engine != engine {
                        retry_extra = piece.params.clone().unwrap_or_default();
                    }
                    if piece.language.is_some() {
                        retry_language = piece.language.clone();
                    }
                    retry_voice = piece.voice.clone();
                    retry_reference = piece.reference_audio.clone();
                    piece.apply_to(&mut retry_extra, &piece_engine, reference.as_deref());
                    block_engine = piece_engine;
                }
                if !live.contains_key(&block_engine) {
                    gpu_guard::ensure_gpu()?;
                    let plugin = create_plugin(&block_engine).ok_or_else(|| {
                        anyhow::anyhow!("engine '{block_engine}' is not installed or model files missing")
                    })?;
                    let handle = plugin.load_model(&block_engine).await?;
                    live.insert(block_engine.clone(), (plugin, handle));
                }
                let (plugin, handle) = &live[&block_engine];
                let request = SynthesizeRequest {
                    text: f.text.clone(),
                    output_path: wav.to_string_lossy().to_string(),
                    reference_audio: retry_reference,
                    language: retry_language,
                    voice: retry_voice,
                    extra: retry_extra,
                };
                match plugin.synthesize(handle, &request).await {
                    Ok(()) => {
                        state.remove_failed(&chapter, f.chunk_index);
                        if !state.is_done(&chapter, f.chunk_index) {
                            state.mark_done(&chapter, f.chunk_index);
                        }
                        ok += 1;
                    }
                    Err(e) => {
                        state.update_failed(&chapter, f.chunk_index, &f.text, &format!("{e:#}"));
                        failed_again += 1;
                    }
                }
                state.save(&book_dir)?;
                update_job_progress(
                    &job_id,
                    &format!("Chapter '{chapter}': retrying chunk {} of {total}", i + 1), );
            }
        }
        for (_, (plugin, handle)) in &live {
            let _ = plugin.unload(handle).await;
        }
        // The verdict is appended once, by `finish_job`, from the same folder.
        Ok(format!(
            "retry done: {ok} chunk(s) recovered, {failed_again} still failing." ))
    } .await;
    finish_job(&job_id, result.map_err(|e| format!("{e:#}")));
}

async fn tool_recover(args: &serde_json::Value) -> Result<String> {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
    match action {
        "list" => {
            let root = args .get("root_dir") .and_then(|v| v.as_str()) .context("missing 'root_dir'")?;
            let mut report = String::new();
            let mut found = 0usize;
            for entry in std::fs::read_dir(root) .with_context(|| format!("reading {root}"))? .flatten()
            {
                let path = entry.path();
                if !path.is_dir() || !path.join("failed_chunks.json").exists() {
                    continue;
                }
                let Ok(state) = recovery::RecoveryState::load(&path) else {
                    continue;
                };
                if state.failed.is_empty() {
                    continue;
                }
                found += 1;
                report.push_str(&format!("book_dir: {}\n", path.display()));
                let mut chapters: Vec<&String> = state.failed.keys().collect();
                chapters.sort();
                for ch in chapters {
                    let fails = &state.failed[ch];
                    let idx: Vec<usize> = fails.iter().map(|f| f.chunk_index + 1).collect();
                    report.push_str(&format!(
                        "  chapter '{ch}': {} failed chunk(s), indices {idx:?}\n",
                        fails.len() ));
                }
            }
            if found == 0 {
                Ok("no interrupted generations found".to_string())
            } else {
                Ok(report)
            }
        }
        "retry" => {
            let book_dir = PathBuf::from(
                args.get("book_dir") .and_then(|v| v.as_str()) .context("missing 'book_dir'")?, );
            let chapter_filter = args .get("chapter") .and_then(|v| v.as_str()) .map(String::from);

            // P7: refuse to start if another generate/recover job is
            // already running with a live PID.
            ensure_no_concurrent_job()?;

            // Validate before spawning.
            let state = recovery::RecoveryState::load(&book_dir)?;
            if state.failed.is_empty() {
                bail!("nothing to recover in {}", book_dir.display());
            }

            let job_id = generate_job_id("rec");
            let job = JobState {
                job_id: job_id.clone(),
                tool: "recover".to_string(),
                status: "running".to_string(),
                started_at: recovery::now_stamp(),
                finished_at: None,
                progress: Some("Loading model…".to_string()),
                result: None,
                error: None,
                book_dir: Some(book_dir.to_string_lossy().to_string()),
                engine: state.meta.engine_id.clone(),
                pid: None,
                gen_params: None,
                verdict: None,
            };
            save_job_state(&job);

            tokio::spawn(run_retry(book_dir, chapter_filter, job_id.clone()));

            Ok(format!(
                "Retry started (job_id: {job_id}). Poll with: recover action=status, job_id=\"{job_id}\"." ))
        }
        "merge" => {
            let book_dir = PathBuf::from(
                args.get("book_dir") .and_then(|v| v.as_str()) .context("missing 'book_dir'")?, );
            let chapter = args .get("chapter") .and_then(|v| v.as_str()) .context("missing 'chapter'")?;
            let chapter_dir = book_dir.join(utils::sanitize_filename(chapter));
            let wavs = merger::collect_chapter_wavs(&chapter_dir);
            if wavs.is_empty() {
                bail!("no chunk WAVs found in {}", chapter_dir.display());
            }
            let ffmpeg = merger::find_ffmpeg()?;
            let mp3 = book_dir.join(format!("{}.mp3", utils::sanitize_filename(chapter)));
            merger::merge_wavs_to_mp3(&wavs, &mp3, &ffmpeg)?;
            let mut state = recovery::RecoveryState::load(&book_dir)?;
            state.clear_chapter(chapter);
            if state.failed.is_empty() && state.done.is_empty() {
                recovery::RecoveryState::remove_file_if_empty(&book_dir, &state)?;
            } else {
                state.save(&book_dir)?;
            }
            Ok(format!(
                "merged {} chunk(s) into {}\n{}",
                wavs.len(),
                mp3.display(),
                audiobook_generator_lib::job_verdict::build(&book_dir).summary() ))
        }
        "status" => {
            let job_id = args .get("job_id") .and_then(|v| v.as_str()) .context("missing 'job_id'")?;
            let mut state = load_job_state(job_id) .with_context(|| format!("job '{job_id}' not found"))?;
            // P6: if the job is "running" but the worker PID is dead,
            // mark it as "dead" so the caller stops polling.
            refresh_job_liveness(&mut state);
            Ok(serde_json::to_string_pretty(&state)?)
        }
        other => bail!("unknown recover action '{other}'"),
    }
}

async fn dispatch_tool(pm: &PluginManager, name: &str, args: &serde_json::Value) -> Result<String> {
    match name {
        "get_status" => Ok(serde_json::to_string_pretty(&status_json(pm))?),
        "configure" => tool_configure(pm, args).await,
        "synthesize" => tool_synthesize(args).await,
        "book" => tool_book(args),
        "cast" => tool_cast(pm, args),
        "voice" => tool_voice(args).await,
        "generate" => tool_generate(args).await,
        "recover" => tool_recover(args).await,
        other => bail!("unknown tool '{other}'"),
    }
}

// ---------------------------------------------------------------------
// Direct CLI parsing
// ---------------------------------------------------------------------

fn print_usage() {
    eprintln!(
        "abg-cli — Audiobook Generator command line\n\
         \n\
         Usage:\n\
         \x20 abg-cli status\n\
         \x20 abg-cli synthesize --engine <id> [--text T | --text-file F] --out OUT.wav\n\
         \x20     [--voice V] [--language L] [--ref REF.wav] [--max-chars N] [--param k=v]...\n\
         \x20 abg-cli call <tool> '<json-args>'
\
         \x20 abg-cli tools (the tool definitions as JSON)\n\
         \x20 abg-cli --mcp\n\
         \n\
         Tools: get_status, configure, cast, voice, synthesize, book, generate,
         recover.\n\
         Engine ids: run `abg-cli status` to list them." );
}

fn parse_kv(pairs: &[String]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for p in pairs {
        if let Some((k, v)) = p.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}

// ---------------------------------------------------------------------
// Parameter validation
// ---------------------------------------------------------------------

/// Keys the engine plugins read on their own, outside the registry parameter
/// list (reference transcripts, style instructions, the voice-design doses).
fn engine_specific_keys(engine: &str) -> &'static [&'static str] {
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
fn in_force_block(engine: &str) -> serde_json::Value {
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

fn accepted_parameters(engine: &str) -> Vec<String> {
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

fn validate_parameter_payload(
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

fn engine_takes_language(engine: &str) -> bool {
    engine.starts_with("Qwen3-TTS") || engine.starts_with("Audio8") || engine.starts_with("ZONOS3")
}

/// The warning we owe the caller when an engine that can be told the language
/// is run without one: guessing is what produced an unintelligible reference
/// before, and silence about it is worse than the guess.
fn language_note(engine: &str, language: Option<&str>) -> Option<String> {
    if !engine_takes_language(engine) {
        return None;
    }
    if language.map(|l| !l.trim().is_empty()).unwrap_or(false) {
        return None;
    }
    Some(format!(
        "WARNING: engine '{engine}' accepts an explicit synthesis language and none is set; set language (e.g. \"Italian\") so the engine does not have to guess" ))
}

/// Check a parameter payload before it reaches the engine.
///
/// An unknown name used to be dropped silently by the plugins, which is the
/// worst possible answer for an agent that cannot listen to the result: it
/// would believe it changed something. Ranges are enforced only where the
/// registry declares both ends; the voice-design doses are range-checked by the
/// engine plugin, which is the only place that knows the loaded bundle.
/// Names that mean the same thing for every engine, so they survive a switch.
const CROSS_ENGINE_PARAMS: [&str; 1] = ["device"];

/// Drop the values that belong to the engine just left, and report them.
///
/// Parameters are not the session's, they are the engine's: Qwen's top-p is not
/// Zonos's, and a value carried across a switch changed the sound of a run with
/// nobody asking for it. Only the names that mean the same thing everywhere are
/// kept.
fn clear_engine_params(params: &mut std::collections::HashMap<String, String>) -> Vec<String> {
    let mut dropped: Vec<String> = params .keys() .filter(|key| !CROSS_ENGINE_PARAMS.contains(&key.as_str())) .cloned() .collect();
    params.retain(|key, _| CROSS_ENGINE_PARAMS.contains(&key.as_str()));
    dropped.sort();
    dropped
}

/// Which of the engine's declared modes is in force right now. A mode is selected
/// by the engine variant itself, by an explicit parameter, or implicitly by what the
/// caller supplied.
fn active_mode(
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

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn weights_of(pm: &PluginManager, engine: &str) -> u32 {
    pm.catalogue() .iter() .find(|c| c.id == engine) .map(|c| c.size_mb) .unwrap_or(0)
}

/// One parameter on one line: type, default, range, then the first sentence of its
/// description.
fn parameter_line(spec: &serde_json::Value) -> String {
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
fn modes_block(engine: &str, session: &Session) -> serde_json::Value {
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
fn variants_block(pm: &PluginManager, engine: &str) -> serde_json::Value {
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
fn generation_parameters_block(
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
fn compact_voice_design(block: &serde_json::Value) -> serde_json::Value {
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
fn compact_complaint_map(map: &serde_json::Value) -> serde_json::Value {
    map.clone()
}

/// The forge block as the registry holds it: measured rows and base voices. It is
/// short enough that the compact and the full view are the same thing.
fn compact_voice_forge(block: &serde_json::Value) -> serde_json::Value {
    block.clone()
}

/// `configure action=ctx`: what each tool response costs, in characters and in
/// estimated tokens. A tool that eats a tenth of an agent's window must be
/// visible, not discovered halfway through a book.
async fn ctx_report(pm: &PluginManager, engines: &[String], device: Option<String>) -> String {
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

fn complaint_map_block(_engine: &str, _voice_design: &serde_json::Value) -> serde_json::Value {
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
fn quality_notes_block_at(path: &std::path::Path) -> serde_json::Value {
    let notes = audiobook_generator_lib::plugin_manager::load_quality_notes_at(path);
    let entries = notes .get("entries") .and_then(|e| e.as_array()) .cloned() .unwrap_or_default();
    serde_json::json!({
        "file": path.to_string_lossy().to_string(),
        "entries": entries,
        "note": "The user's own verdicts on voices, engines and languages; written only with voice action=note."
    })
}

fn quality_notes_block() -> serde_json::Value {
    quality_notes_block_at(&audiobook_generator_lib::plugin_manager::quality_notes_path())
}

/// Validate and build one row of the personal quality register from the tool
/// arguments. The engine must be one this app ships; the verdict is the user's.
fn quality_note_row(args: &serde_json::Value) -> Result<serde_json::Value> {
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

/// The fixed guide handed to an agent when it connects (`initialize.instructions`)
/// and returned again by `configure action=guide`. It carries the question flow and
/// the work order; the engine data lives in the registry, not here.


async fn voice_design_block(engine: &str, device: Option<String>) -> serde_json::Value {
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

// ---------------------------------------------------------------------
// MCP server (newline-delimited JSON-RPC over stdio)
// ---------------------------------------------------------------------


/// The default the registry declares for one parameter of an engine, if any.
fn default_of(engine: &str, parameter: &str) -> Option<String> {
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
fn missing_mode_requirements(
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
async fn parameters_payload(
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
fn describe_engine(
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
fn voice_forge_block(engine: &str) -> serde_json::Value {
    match audiobook_generator_lib::plugin_manager::voice_forge(engine) {
        Some(block) => block,
        None => serde_json::json!({
            "available": false,
            "reason": "the registry declares no measured dose table for this engine"
        }),
    }
}

fn init_logging() -> tracing_appender::non_blocking::WorkerGuard {
    let log_path = config::paths::app_data_dir().join("abg-cli.log");
    let file = std::fs::OpenOptions::new() .create(true) .append(true) .open(&log_path) .unwrap_or_else(|e| {
            eprintln!(
                "[abg-cli] FATAL: cannot open log file {}: {e}",
                log_path.display() );
            std::process::exit(1);
        });
    let (non_blocking, guard) = tracing_appender::non_blocking(file);
    tracing_subscriber::fmt() .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env() .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")), ) .with_ansi(false) .with_writer(non_blocking) .init();
    let role = std::env::args().nth(1).unwrap_or_else(|| "cli".to_string());
    info!(
        "=== abg-cli starting | pid={} | role={} | log={} ===",
        std::process::id(),
        role,
        log_path.display() );
    guard
}

fn mcp_tools() -> serde_json::Value {
    serde_json::json!([
        {
            "name": "get_status",
            "description": "Get status: folders, GPU devices, installed TTS engines and models.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "configure",
            "description": "Configure the synthesis session (persists). Actions: list_engines, list_voices, get_parameters, set, describe, ctx, guide, library, set_library (dir = library folder). WORK IN THIS ORDER: (1) list_engines and choose the VARIANT — get_parameters 'variants' lists installed ones, weight; never take the first; (2) set with the engine id; (3) read 'modes': the voice modes, what each requires, which are optional, and the language of a description (VoxCPM2 and Qwen3-TTS Voice Design go in ENGLISH). The active mode is marked; satisfy its requirements first, because a mode missing something is refused before the engine starts, naming it; (4) set only the generation parameters you need, as an object of name -> value, and send voice-design doses in params.steer as a JSON object of cursor id -> number. A 'voice_design' block lists the engine's cursors (id, label, group, range, safe range): read it before shaping a voice. 'complaint_map': the user's file of complaints and changes; read it when the user complains. 'quality_notes': the user's verdicts on voices, engines, languages; read it before proposing; written with voice action=note. get_parameters is COMPACT; detail=full adds the prose (measured effect of every dose, forge table). action=describe prints one engine's sheet as text, no engine started; action=ctx prints the cost of every response; action=guide reprints the guide. Unknown parameter names and out-of-range values are rejected with the accepted range.",
                "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list_engines", "list_voices", "get_parameters", "set", "describe", "ctx", "guide", "library", "set_library"] },
                    "dir": { "type": "string", "description": "set_library: the library folder chosen by the user (books and voices live there)" },
                    "detail": { "type": "string", "enum": ["compact", "full"], "description": "get_parameters: compact (default) is what you act on, full adds the measured prose" },
                    "engine": { "type": "string", "description": "Engine id (see list_engines)" },
                    "voice": { "type": "string", "description": "Preset voice id (see list_voices)" },
                    "language": { "type": "string" },
                    "device": { "type": "string", "description": "get_parameters only: gpu or cpu, used when the engine must be started to read its voice-design controls" },
                    "reference_audio": { "type": "string", "description": "Path to a reference WAV for voice cloning" },
                    "reference_transcript": { "type": "string", "description": "Transcript TEXT of the reference audio (NOT a file path — write the actual words spoken in the reference audio). Required by some engines for good quality voice cloning." },
                    "output_dir": { "type": "string", "description": "Default output folder for generate" },
                    "params": { "type": "object", "description": "Engine parameters as key/value, e.g. {\"temperature\": \"0.7\"}; voice-design doses go in \"steer\" as a JSON object of cursor id -> number" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "cast",
            "description": "Who speaks, and how. Optional (else one voice). All five engines execute it, each in its own terms ('configure action=describe' lists modes). Direction: ZONOS3-Mini 'controls'/'accents', Qwen3-TTS and VoxCPM2 'instruct' (VoxCPM2 English), Audio8/OuteTTS none. set writes the cast once (merges by id; a character may name its own engine; lists empty_sheets); sheet fills a character's sheet (name, role, description, notes, color) or the reading reminder; candidates removes one voice proposal (remove) or clears them (clear); add writes one chapter's marks; show summarises; validate checks ids, archive refs, chapters, quotations, direction. WORKFLOW: book action=text, set, sheet, add.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["set", "sheet", "candidates", "add", "show", "validate"] },
                    "dir": { "type": "string", "description": "Book folder holding cast/ (defaults to the session output_dir)" },
                    "cast": { "type": "array", "description": "set: the characters; each has id, name, optional engine (a TTS engine variant id; without it the book engine applies), and voice_ref (archive id) or voice or reference_audio, plus an optional default direction" },
                    "default_speaker": { "type": "string", "description": "set: the character used where no mark says otherwise" },
                    "path": { "type": "string", "description": "set: a legacy single document to migrate into cast/ + marks/" },
                    "id": { "type": "string", "description": "sheet: the character id; with role, description, notes, color at the top level" },
                    "reading": { "type": "object", "description": "sheet: where the reading got to: {chapter, note}" },
                    "chapter": { "type": "string", "description": "add, show: the exact chapter title" },
                    "marks": { "type": "array", "description": "add: the marks of this chapter; each has quote, occurrence (1 = first), speaker and an optional direction" },
                    "remove": { "type": "string", "description": "candidates: id of the voice candidate to remove" },
                    "clear": { "type": "boolean", "description": "candidates: true removes all the candidates of that character" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "voice",
            "description": "The voice archive, the audition round, the quality register and building a reference voice. A cloned voice needs the TEXT of its recording: with it the clone imitates the delivery, without it only the timbre. BUILDING A REFERENCE VOICE IS YOUR JOB: have a voice that needs no reference read 20-40 words you wrote, take that audio as the clip and the exact text as its transcript, register both with add — the pair works for every cloning engine. Offer this BEFORE asking the user for a recording; one they supply still wins. Actions: add (name, engine, voice or reference_audio, description, tags — the description is where the user's judgement goes), list, show, remove, audition, note. NOTE writes one row to the user's quality register (quality_notes.json, app data): engine, voice or voice_ref, language, optional params, the user's words, optional rating 1-5. Audition: language required, existing voices only (no Voice Design). AUDITION: the same passage (100-600 chars) spoken by 2-4 candidates in one engine start, with duration, rate, level, median pitch and the file to play. The measures narrow the choice, the ear decides; neither audition nor note writes anything on its own. With 'character' the candidates are recorded under that character.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["add", "list", "show", "remove", "audition", "note"] },
                    "id": { "type": "string", "description": "show, remove: the archive id" },
                    "name": { "type": "string", "description": "add: display name" },
                    "description": { "type": "string", "description": "add: what the voice suits, in words (the casting verdict goes here)" },
                    "engine": { "type": "string", "description": "add, audition: engine id (audition falls back to the configured session)" },
                    "language": { "type": "string", "description": "add, audition: language of the voice or of the passage (audition: required — always declare it)" },
                    "voice": { "type": "string", "description": "add: preset voice id of that engine; note: the preset voice the verdict is about" },
                    "voice_ref": { "type": "string", "description": "note: archive id the verdict is about (instead of 'voice')" },
                    "verdict": { "type": "string", "description": "note: what the user said about it, in their own words" },
                    "rating": { "type": "integer", "description": "note: optional score from 1 to 5" },
                    "reference_audio": { "type": "string", "description": "add: path to the reference WAV to copy into the archive" },
                    "transcript": { "type": "string", "description": "add: transcript TEXT of the reference audio" },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "add: short labels for list/filter" },
                    "replace": { "type": "boolean", "description": "add: overwrite an existing entry with the same id" },
                    "text": { "type": "string", "description": "audition: the passage every candidate reads (100-600 characters)" },
                    "text_file": { "type": "string", "description": "audition: a UTF-8 file holding the passage" },
                    "character": { "type": "string", "description": "audition: cast character id under which the candidates are recorded (shown in the Characters panel)" },
                    "candidates": { "type": "array", "description": "audition: 2-4 candidates; each is a preset voice id, or an object with voice, voice_ref (archive id) or reference_audio" },
                    "dir": { "type": "string", "description": "audition: book folder that receives cast/auditions/ (defaults to the session output folder)" },
                    "params": { "type": "object", "description": "audition, note: engine parameters involved, validated like configure set" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "synthesize",
            "description": "Synthesize speech to a WAV file. Uses the configured session as fallback for engine, voice, language, reference and parameters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "engine": { "type": "string", "description": "Engine id (optional if configured)" },
                    "text": { "type": "string", "description": "Text to synthesize" },
                    "text_file": { "type": "string", "description": "Path to a UTF-8 text file (alternative to text)" },
                    "output_path": { "type": "string", "description": "Destination WAV file path" },
                    "voice": { "type": "string" },
                    "language": { "type": "string" },
                    "reference_audio": { "type": "string", "description": "Path to a reference WAV for voice cloning" },
                    "max_chars": { "type": "integer" },
                    "extra": { "type": "object", "description": "Engine parameters, e.g. {\"temperature\": \"0.7\"}" }
                },
                "required": ["output_path"]
            }
        },
        {
            "name": "book",
            "description": "Load a document (epub, txt, md, docx, json) and read it. Actions: load, chapters, text, find. 'text' returns the chapter that will be synthesized, in pages of 'limit' chars: follow 'next_offset', and check 'chunks' for the split. 'find' counts a quotation's exact occurrences (literal match) before anchoring to it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["load", "chapters", "text", "find", "register"] },
                    "content": { "type": "string", "description": "register: new text of the agent's book register (replaces it); omit to read register + stale flag + live facts" },
                    "path": { "type": "string", "description": "Document path (load)" },
                    "title": { "type": "string", "description": "Book title (load; defaults to the file name)" },
                    "chapter": { "type": "string", "description": "Chapter title (text, find). Omit in 'text' to get the chapter catalogue with lengths" },
                    "offset": { "type": "integer", "description": "text: character offset to start from (default 0)" },
                    "limit": { "type": "integer", "description": "text: characters per page (default 4000, max 20000)" },
                    "quote": { "type": "string", "description": "find: the exact text to look for" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "generate",
            "description": "Generate the audiobook with the configured session (needs a loaded book and an engine). 'start' launches it in the background and returns a job_id; poll 'status'. THE FINAL STATE TELLS THE TRUTH: 'done' only when every chapter produced its audio, 'incomplete' when some did not, 'failed' when the job broke, 'dead' when the worker disappeared. A finished job carries a 'verdict' (one row per chapter, every failed block with its reason, advice). Failed blocks are NORMAL: nothing is retried behind your back. Read the verdict, tell the user which chapters are missing and why, ask before retrying, then recover action=retry and recover action=merge.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "status", "stop"], "description": "start launches generation as a detached background process and returns immediately with a job_id and pid; stop kills a running job by pid; status reads the job state file for progress, completion, or errors." },
                    "job_id": { "type": "string", "description": "Job identifier returned by start (required for status)" },
                    "output_dir": { "type": "string", "description": "Output folder (defaults to the configured one, or the app output folder)" },
                    "chapters": { "type": "array", "items": { "type": "string" }, "description": "Chapter titles to convert (omit for the whole book)" },
                    "max_chars": { "type": "integer", "description": "Chunk size in characters (defaults to the engine limit)" },
                    "delete_intermediate_chunks": { "type": "boolean", "description": "Delete chunk WAV folders after success (kept when failures exist)" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "recover",
            "description": "Repair interrupted generations. list (root_dir): books with failed chunks; retry (book_dir, chapter?): resynthesize failed chunks, returns job_id; status (job_id); merge (book_dir, chapter): rebuild the MP3.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "retry", "merge", "status"] },
                    "job_id": { "type": "string", "description": "Job identifier returned by retry (required for status)" },
                    "root_dir": { "type": "string", "description": "Folder to scan for interrupted books (list)" },
                    "book_dir": { "type": "string", "description": "Output folder of the book (retry, merge)" },
                    "chapter": { "type": "string", "description": "Chapter title (optional for retry, required for merge)" }
                },
                "required": ["action"]
            }
        }
    ])
}

/// What `initialize` answers: the guide travels with it so an agent sees the work
/// order and the question flow before it calls anything.
fn mcp_initialize_result() -> serde_json::Value {
    serde_json::json!({
        "protocolVersion": "",
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "audiobook-generator", "version": env!("CARGO_PKG_VERSION") },
        "instructions": AGENT_GUIDE,
    })
}

async fn mcp_handle(
    pm: &PluginManager,
    req: &serde_json::Value,
) -> Option<serde_json::Value> {
    let method = req.get("method").and_then(|m| m.as_str())?;
    let id = req.get("id").cloned();
    let result: Result<serde_json::Value> = match method {
        "initialize" => Ok(mcp_initialize_result()),
        "ping" => Ok(serde_json::json!({})),
        "tools/list" => Ok(serde_json::json!({ "tools": mcp_tools() })),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_default();
            let name = params .get("name") .and_then(|n| n.as_str()) .unwrap_or("") .to_string();
            let args = params.get("arguments").cloned().unwrap_or_default();
            match dispatch_tool(pm, &name, &args).await {
                Ok(t) => Ok(serde_json::json!({
                    "content": [{ "type": "text", "text": t }],
                    "isError": false
                })),
                Err(e) => Ok(serde_json::json!({
                    "content": [{ "type": "text", "text": format!("{e:#}") }],
                    "isError": true
                })),
            }
        }
        // Notifications and unknown methods: no result.
        _ => return None,
    };

    // Requests without an id are notifications: never reply.
    let id = id?;
    let response = match result {
        Ok(r) => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err(e) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32603, "message": format!("{e:#}") }
        }),
    };
    Some(response)
}

async fn run_mcp(pm: &PluginManager) -> Result<()> {
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let req: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[abg-cli mcp] invalid JSON: {e}");
                continue;
            }
        };
        if let Some(resp) = mcp_handle(pm, &req).await {
            let mut out = stdout.lock();
            writeln!(out, "{}", resp)?;
            out.flush()?;
        }
    }
    Ok(())
}

/// Run generation as a detached process. Reads all parameters from the
/// job state file, runs the synthesis, and writes progress/result back.
/// This function exists so that the MCP server can respond immediately
/// while generation continues in a separate OS process that survives
/// even if the MCP server (abg-cli --mcp) exits.
async fn run_internal_generate(job_id: String) -> Result<String> {
    let state = load_job_state(&job_id) .with_context(|| format!("job '{job_id}' not found"))?;
    let params = state.gen_params .ok_or_else(|| anyhow::anyhow!("job '{job_id}' has no gen_params"))?;

    let ffmpeg = merger::find_ffmpeg().ok();

    let job_id_cb = job_id.clone();
    let cb: Box<dyn FnMut(&str) + Send> =
        Box::new(move |msg: &str| update_job_progress(&job_id_cb, msg));

    let out_msg = PathBuf::from(&params.output_dir);

    let budget = defaults_for(&params.engine);
    update_job_progress(
        &job_id,
        &format!(
            "Block budget: {} characters per block (engine '{engine}': recommended {rec}, maximum {max})",
            params.max_chars,
            engine = params.engine,
            rec = budget.chunk_max_chars,
            max = budget .chunk_max_chars_ceiling .unwrap_or(budget.chunk_max_chars) ), );

    let n: usize = if direction::cast_uses_other_engine(
        &PathBuf::from(&params.output_dir),
        &params.engine,
    ) {
        // A cast that names engines other than the book engine: every block
        // goes to the engine of its speaker, in reading order.
        let engine_c = params.engine.clone();
        let epub = PathBuf::from(&params.epub);
        let out = PathBuf::from(&params.output_dir);
        tokio::task::spawn_blocking(move || {
            let make = |id: &str| audiobook_generator_lib::plugin_manager::plugin_for_engine(id);
            audiobook_generator_lib::book_run::synthesize_book(
                audiobook_generator_lib::book_run::MixedRun {
                    epub_path: &epub,
                    output_dir: &out,
                    max_words: params.max_words,
                    max_chars: params.max_chars,
                    ffmpeg: ffmpeg.as_deref(),
                    book_engine: &engine_c,
                    voice: params.voice.as_deref(),
                    language: params.language.as_deref(),
                    reference_audio: params.reference.as_deref(),
                    extra: &params.extra,
                    only: params.only.as_deref(),
                    progress: Some(cb),
                    make_plugin: &make,
                },
            )
        })
        .await
        .context("synthesis task panicked")??
    } else if params.engine.starts_with("Qwen3-TTS") {
        let paths = QwenPaths::from_app_data(&config::paths::storage_dir());
        let engine_c = params.engine.clone();
        let epub = PathBuf::from(&params.epub);
        let out = PathBuf::from(&params.output_dir);
        tokio::task::spawn_blocking(move || {
            let q = audiobook_generator_lib::plugins::qwen3tts::QwenPlugin::new(paths, &engine_c);
            audiobook_generator_lib::plugins::qwen3tts::synthesize_book(
                &q, &epub, &out, params.max_words, params.max_chars, ffmpeg.as_deref(),
                params.voice.as_deref(), params.language.as_deref(),
                params.reference.as_deref(), params.only.as_deref(),
                &params.extra, Some(cb), )
        }) .await .context("synthesis task panicked")??
    } else if params.engine.starts_with("VoxCPM2") {
        let paths = VoxCpm2Paths::from_app_data(&config::paths::storage_dir());
        let engine_c = params.engine.clone();
        let epub = PathBuf::from(&params.epub);
        let out = PathBuf::from(&params.output_dir);
        tokio::task::spawn_blocking(move || {
            let p = audiobook_generator_lib::plugins::voxcpm2::VoxCpm2Plugin::new(paths, &engine_c);
            audiobook_generator_lib::plugins::voxcpm2::synthesize_book(
                &p, &epub, &out, params.max_words, params.max_chars, ffmpeg.as_deref(),
                params.reference.as_deref(), params.language.as_deref(),
                params.only.as_deref(),
                &params.extra, Some(cb), )
        }) .await .context("synthesis task panicked")??
    } else if params.engine.starts_with("OuteTTS") {
        let models_dir = config::paths::models_dir().join("outetts");
        let engine_c = params.engine.clone();
        let epub = PathBuf::from(&params.epub);
        let out = PathBuf::from(&params.output_dir);
        tokio::task::spawn_blocking(move || {
            let p = audiobook_generator_lib::plugins::outetts::OuteTTSPlugin::new(models_dir, &engine_c);
            audiobook_generator_lib::plugins::outetts::synthesize_book(
                &p, &epub, &out, params.max_words, params.max_chars, ffmpeg.as_deref(),
                params.language.as_deref(),
                params.only.as_deref(), &params.extra, Some(cb), )
        }) .await .context("synthesis task panicked")??
    } else if params.engine.starts_with("Audio8") {
        let paths = Audio8Paths::from_app_data(&config::paths::storage_dir());
        let engine_c = params.engine.clone();
        let epub = PathBuf::from(&params.epub);
        let out = PathBuf::from(&params.output_dir);
        tokio::task::spawn_blocking(move || {
            let p = audiobook_generator_lib::plugins::audio8::Audio8Plugin::new(paths, &engine_c);
            audiobook_generator_lib::plugins::audio8::synthesize_book(
                &p, &epub, &out, params.max_words, params.max_chars, ffmpeg.as_deref(),
                params.reference.as_deref(), params.language.as_deref(),
                params.only.as_deref(), &params.extra, Some(cb), )
        }) .await .context("synthesis task panicked")??
    } else if params.engine.starts_with("ZONOS3") {
        let paths = ZonosPaths::from_app_data(&config::paths::storage_dir());
        let engine_c = params.engine.clone();
        let epub = PathBuf::from(&params.epub);
        let out = PathBuf::from(&params.output_dir);
        tokio::task::spawn_blocking(move || {
            let p = audiobook_generator_lib::plugins::zonos3::ZonosPlugin::new(paths, &engine_c);
            audiobook_generator_lib::plugins::zonos3::synthesize_book(
                &p, &epub, &out, params.max_words, params.max_chars, ffmpeg.as_deref(),
                params.voice.as_deref(), params.language.as_deref(),
                params.reference.as_deref(), params.only.as_deref(),
                &params.extra, Some(cb), )
        }) .await .context("synthesis task panicked")??
    } else {
        bail!("engine '{}' does not support book generation", params.engine);
    };

    // The verdict is appended once, by `finish_job`, from the same folder: doing
    // it here too printed it twice.
    let mut msg = format!("Done: {n} chunks synthesized into {}", out_msg.display());
    if params.delete_chunks {
        msg.push_str(&cleanup_cli(&out_msg));
    }
    Ok(msg)
}

#[tokio::main]
async fn main() -> Result<()> {
    init_paths();
    let _log_guard = init_logging();
    audiobook_generator_lib::job_object::init();
    let pm = PluginManager::new(config::paths::app_data_dir());

    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        print_usage();
        std::process::exit(2);
    };

    match cmd.as_str() {
        "--mcp" => run_mcp(&pm).await,
        "internal-generate" => {
            let job_id = args.get(1).context("missing --job-id")?;
            let job_id = if job_id == "--job-id" {
                args.get(2).context("missing job_id value")?.clone()
            } else {
                bail!("expected --job-id, got '{}'", job_id)
            };
            info!("[internal-generate] starting job {job_id}");
            let result = run_internal_generate(job_id.clone()).await;
            match &result {
                Ok(msg) => info!("[internal-generate] done: {msg}"),
                Err(e) => error!("[internal-generate] failed: {e:#}"),
            }
            finish_job(&job_id, result.map_err(|e| format!("{e:#}")));
            Ok(())
        }
        "tools" => {
            println!("{}", serde_json::to_string_pretty(&mcp_tools())?);
            Ok(())
        }
        "status" => {
            println!("{}", serde_json::to_string_pretty(&status_json(&pm))?);
            Ok(())
        }
        "call" => {
            let tool = args.get(1).context("missing tool name")?;
            let json: serde_json::Value = match args.get(2) {
                Some(s) => serde_json::from_str(s).context("arguments must be a JSON object")?,
                None => serde_json::json!({}),
            };
            let out = dispatch_tool(&pm, tool, &json).await?;
            println!("{out}");
            Ok(())
        }
        "synthesize" => {
            let mut s = SynthArgs {
                engine: String::new(),
                text: None,
                text_file: None,
                out: PathBuf::new(),
                voice: None,
                language: None,
                reference: None,
                max_chars: None,
                extra: HashMap::new(),
            };
            let mut kv_pairs: Vec<String> = Vec::new();
            let mut i = 1;
            while i < args.len() {
                let flag = args[i].as_str();
                let take = |i: &mut usize| -> Result<String> {
                    *i += 1;
                    args.get(*i) .cloned() .ok_or_else(|| anyhow::anyhow!("missing value for {}", flag))
                };
                match flag {
                    "--engine" => s.engine = take(&mut i)?,
                    "--text" => s.text = Some(take(&mut i)?),
                    "--text-file" => s.text_file = Some(PathBuf::from(take(&mut i)?)),
                    "--out" => s.out = PathBuf::from(take(&mut i)?),
                    "--voice" => s.voice = Some(take(&mut i)?),
                    "--language" => s.language = Some(take(&mut i)?),
                    "--ref" => s.reference = Some(take(&mut i)?),
                    "--max-chars" => {
                        s.max_chars = Some(take(&mut i)?.parse().context("--max-chars must be a number")?)
                    }
                    "--param" => kv_pairs.push(take(&mut i)?),
                    other => bail!("unknown flag '{}'", other),
                }
                i += 1;
            }
            s.extra = parse_kv(&kv_pairs);
            if s.engine.is_empty() {
                bail!("--engine is required");
            }
            if !s.extra.is_empty() {
                let as_json: serde_json::Map<String, serde_json::Value> = s .extra .iter() .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone()))) .collect();
                validate_parameter_payload(&s.engine, &as_json)?;
            }
            if s.out.as_os_str().is_empty() {
                bail!("--out is required");
            }
            let note = language_note(&s.engine, s.language.as_deref());
            let path = run_synthesize(s).await?;
            match note {
                Some(note) => println!(
                    "{}",
                    serde_json::json!({ "output": path.to_string_lossy(), "warnings": [note] }) ),
                None => println!("{}", serde_json::json!({ "output": path.to_string_lossy() })),
            }
            Ok(())
        }
        _ => {
            print_usage();
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn as_map(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        value.as_object().expect("object").clone()
    }

    #[test]
    fn a_sheet_is_written_without_rewriting_the_cast() {
        let dir = std::env::temp_dir().join(format!("abg_cast_sheet_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cast = direction::CastFile {
            version: direction::CURRENT_VERSION,
            meta: direction::Meta::default(),
            default_speaker: Some("marta".into()),
            cast: vec![direction::CastMember {
                id: "marta".into(),
                name: Some("Marta".into()),
                engine: Some("ZONOS3-Mini".into()),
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
            }],
        };
        direction::save_cast(&dir, &cast).unwrap();
        let pm = PluginManager::new(dir.clone());
        let out = tool_cast(
            &pm,
            &json!({
                "action": "sheet",
                "dir": dir.to_string_lossy(),
                "id": "marta",
                "role": "Protagonista",
                "description": "giovane, voce chiara",
                "notes": "parla piano",
                "color": "#c0504d",
                "reading": { "chapter": "Canto III", "note": "letto fino a 3" }
            }),
        )
        .unwrap();
        let reply: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(reply["ok"], json!(true), "{reply}");
        let back = direction::load_cast(&dir).unwrap();
        assert_eq!(back.cast[0].role.as_deref(), Some("Protagonista"));
        assert_eq!(back.cast[0].color.as_deref(), Some("#c0504d"));
        assert_eq!(back.cast[0].notes.as_deref(), Some("parla piano"));
        // A sheet write must not touch the voice of the character.
        assert_eq!(back.cast[0].voice.as_deref(), Some("Ginevra_it_F_1"));
        assert_eq!(
            back.meta
                .reading
                .as_ref()
                .and_then(|r| r.chapter.as_deref()),
            Some("Canto III")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_draft_cast_without_voices_is_saved_and_validate_reports_them() {
        let dir = std::env::temp_dir().join(format!("abg_cast_draft_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pm = PluginManager::new(dir.clone());
        let out = tool_cast(
            &pm,
            &json!({
                "action": "set",
                "dir": dir.to_string_lossy(),
                "default_speaker": "narrator",
                "cast": [
                    { "id": "narrator", "name": "Narratore" },
                    { "id": "bilbo", "name": "Bilbo", "role": "Protagonista" }
                ]
            }),
        )
        .unwrap();
        let reply: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(reply["ok"], json!(true), "{reply}");
        assert_eq!(reply["saved"], json!(true), "{reply}");
        let back = direction::load_cast(&dir).expect("the draft cast must be on disk");
        assert_eq!(back.cast.len(), 2);

        // validate still names every character that cannot speak yet.
        let checked = tool_cast(
            &pm,
            &json!({ "action": "validate", "dir": dir.to_string_lossy() }),
        )
        .unwrap();
        let verdict: serde_json::Value = serde_json::from_str(&checked).unwrap();
        assert_eq!(verdict["ok"], json!(false), "{verdict}");
        let errors = verdict["errors"].to_string();
        assert!(errors.contains("neither a voice nor a reference_audio"), "{errors}");

        // A real error still blocks the write and says so.
        let failed = tool_cast(
            &pm,
            &json!({
                "action": "set",
                "dir": dir.to_string_lossy(),
                "cast": [
                    { "id": "narrator", "name": "A" },
                    { "id": "narrator", "name": "B" }
                ]
            }),
        )
        .unwrap();
        let bad: serde_json::Value = serde_json::from_str(&failed).unwrap();
        assert_eq!(bad["ok"], json!(false), "{bad}");
        assert_eq!(bad["saved"], json!(false), "{bad}");
        assert!(bad["note"].as_str().unwrap_or("").contains("NOTHING was written"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn audition_candidates_are_recorded_under_the_character() {
        let dir = std::env::temp_dir().join(format!("abg_cand_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cast = direction::CastFile {
            version: direction::CURRENT_VERSION,
            meta: direction::Meta::default(),
            default_speaker: Some("narratore".into()),
            cast: vec![direction::CastMember {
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
                voice_ref: None,
                voice: None,
                reference_audio: None,
                direction: None,
            }],
        };
        direction::save_cast(&dir, &cast).unwrap();
        let rows = vec![json!({
            "candidate": "Aiden",
            "voice": "Aiden",
            "file": "/tmp/a.wav",
            "seconds": 26.8,
            "chars_per_second": 13.5
        })];
        let (recorded, notes) =
            record_audition_candidates(&dir, "narratore", "Qwen3-TTS-12Hz-1.7B-CustomVoice", &rows);
        assert_eq!(recorded.as_deref(), Some("narratore"), "{notes:?}");
        let back = direction::load_cast(&dir).unwrap();
        let cands = back.cast[0].candidates.as_ref().expect("candidates saved in the cast");
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].voice.as_deref(), Some("Aiden"));
        assert_eq!(cands[0].file.as_deref(), Some("/tmp/a.wav"));

        let (recorded, notes) = record_audition_candidates(&dir, "nessuno", "X", &rows);
        assert!(recorded.is_none());
        assert!(notes[0].contains("nessuno"), "{notes:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_chapter_listing_marks_lengths_and_title_only_pieces() {
        let chapters = vec![
            input::Chapter {
                title: "Frontespizio".into(),
                text: "Il Signore degli Anelli".into(),
            },
            input::Chapter {
                title: "Capitolo 1".into(),
                text: "Una festa a lungo attesa. ".repeat(30),
            },
        ];
        assert!(chapter_is_title_only(&chapters[0].text));
        assert!(!chapter_is_title_only(&chapters[1].text));
        let listing = format_book_listing("Libro", &chapters);
        assert!(listing.contains("Frontespizio") && listing.contains("TITLE ONLY"), "{listing}");
        assert!(listing.contains("Capitolo 1") && listing.contains("chars"), "{listing}");
        assert!(listing.contains("Hint:"), "{listing}");
    }

    #[test]
    fn changing_engine_drops_the_previous_engines_parameters() {
        // The session that was on disk when this defect was found: Zonos values
        // plus an instruction, while the engine had just been switched to Qwen.
        let mut params: std::collections::HashMap<String, String> = [
            ("top_p", "0.95"),
            ("temperature", "0.75"),
            ("fmax", "20000"),
            ("steer", "{}"),
            ("device", "gpu"),
        ] .iter() .map(|(k, v)| (k.to_string(), v.to_string())) .collect();
        let dropped = clear_engine_params(&mut params);
        // The device means the same thing for every engine and survives; the rest
        // belongs to the engine that was left.
        assert_eq!(params.len(), 1, "{params:?}");
        assert_eq!(params.get("device").map(String::as_str), Some("gpu"));
        assert_eq!(dropped.len(), 4, "{dropped:?}");
        assert!(dropped.contains(&"top_p".to_string()));
        assert!(dropped.contains(&"fmax".to_string()));
    }

    #[test]
    fn a_parameter_of_another_engine_is_not_accepted_by_qwen() {
        let accepted = accepted_parameters("Qwen3-TTS-12Hz-0.6B-Base");
        assert!(accepted.iter().any(|a| a == "top_p"), "{accepted:?}");
        assert!(
            !accepted.iter().any(|a| a == "fmax" || a == "steer" || a == "topk"),
            "Zonos-only names must not be accepted by Qwen: {accepted:?}" );
    }

    #[test]
    fn the_recommended_block_size_and_the_ceiling_are_both_reported() {
        let qwen = defaults_for("Qwen3-TTS-12Hz-0.6B-Base");
        assert_eq!(qwen.chunk_max_chars, 800, "the recommended size");
        assert_eq!(qwen.chunk_max_chars_ceiling, Some(1000), "the engine ceiling");
    }

    #[test]
    fn accepts_a_parameter_the_registry_declares() {
        let params = as_map(json!({ "temperature": 0.75, "topk": "80" }));
        assert!(validate_parameter_payload("ZONOS3-Mini", &params).is_ok());
    }

    #[test]
    fn rejects_a_misspelled_parameter_and_names_the_accepted_ones() {
        let params = as_map(json!({ "temp": 0.9 }));
        let err = validate_parameter_payload("ZONOS3-Mini", &params) .expect_err("a misspelled parameter must not be accepted");
        let msg = format!("{err}");
        assert!(msg.contains("unknown parameter 'temp'"), "{msg}");
        assert!(msg.contains("temperature"), "the accepted names must be listed: {msg}");
    }

    #[test]
    fn rejects_a_value_outside_the_declared_range_and_names_the_range() {
        let params = as_map(json!({ "max_tokens": 5000 }));
        let err = validate_parameter_payload("ZONOS3-Mini", &params) .expect_err("an out-of-range value must be rejected");
        let msg = format!("{err}");
        assert!(msg.contains("max_tokens"), "{msg}");
        assert!(msg.contains("1..2000"), "the accepted range must be named: {msg}");
    }

    #[test]
    fn accepts_the_edges_of_a_declared_range() {
        assert!(validate_parameter_payload("ZONOS3-Mini", &as_map(json!({ "max_tokens": 1 }))).is_ok());
        assert!(
            validate_parameter_payload("ZONOS3-Mini", &as_map(json!({ "max_tokens": 2000 }))) .is_ok() );
    }

    #[test]
    fn parameters_without_a_declared_range_are_left_to_the_engine() {
        // Zyphra declares no min/max for the sampler knobs: we accept the value
        // instead of inventing a range.
        assert!(
            validate_parameter_payload("ZONOS3-Mini", &as_map(json!({ "temperature": 4.2 }))).is_ok() );
    }

    #[test]
    fn startup_parameters_are_accepted_by_name() {
        assert!(validate_parameter_payload("ZONOS3-Mini", &as_map(json!({ "device": "cpu" }))).is_ok());
    }

    #[test]
    fn text_window_pages_through_a_chapter_in_characters() {
        let text = "Il vento spinse la porta.";
        let (first, start, next) = text_window(text, 0, 10);
        assert_eq!(first, "Il vento s");
        assert_eq!(start, 0);
        assert_eq!(next, Some(10));

        let (second, start, next) = text_window(text, 10, 10);
        assert_eq!(second, "pinse la p");
        assert_eq!(start, 10);
        assert_eq!(next, Some(20));

        // Last page: no next offset.
        let (last, _, next) = text_window(text, 20, 10);
        assert_eq!(last, "orta.");
        assert_eq!(next, None);
    }

    #[test]
    fn text_window_counts_characters_not_bytes() {
        // Accented Italian: "è" is two bytes, one character. A byte-based
        // window would split it and page at the wrong offsets.
        let text = "perché è così";
        let (slice, _, next) = text_window(text, 0, 8);
        assert_eq!(slice, "perché è");
        assert_eq!(next, Some(8));
        let (rest, start, next) = text_window(text, 8, 8);
        assert_eq!(rest, " così");
        assert_eq!(start, 8);
        assert_eq!(next, None);
    }

    #[test]
    fn text_window_past_the_end_returns_nothing_and_says_so() {
        let (slice, start, next) = text_window("corto", 99, 10);
        assert!(slice.is_empty());
        assert_eq!(start, 5);
        assert_eq!(next, None);
    }

    #[test]
    fn occurrences_are_counted_exactly() {
        let text = "Il vento. Poi il vento ancora, e il vento.";
        assert_eq!(count_occurrences(text, "il vento"), 2);
        assert_eq!(count_occurrences(text, "vento"), 3);
        assert_eq!(count_occurrences(text, "la pioggia"), 0);
        // An empty needle matches nothing: never a meaningless count.
        assert_eq!(count_occurrences(text, ""), 0);
        // Matches are literal, not case-folded: a mark must point at real text.
        assert_eq!(count_occurrences(text, "Il vento"), 1);
    }

    #[test]
    fn a_language_the_engine_accepts_is_never_left_implicit() {
        // Engines that take a language: Qwen, Audio8, Zonos. Without one, the
        // caller is told; with one, silence.
        for engine in [
            "Qwen3-TTS-12Hz-0.6B-CustomVoice",
            "Audio8-TTS-Realistic Q8_0",
            "ZONOS3-Mini",
        ] {
            let note = language_note(engine, None).expect("a missing language must be reported");
            assert!(note.contains(engine), "{note}");
            assert!(language_note(engine, Some("Italian")).is_none());
            assert!(
                language_note(engine, Some("   ")).is_some(),
                "an empty language is the same as none" );
        }
        // Engines that auto-detect must never be nagged about a language.
        assert!(language_note("OuteTTS-1.0-0.6B", None).is_none());
        assert!(language_note("VoxCPM2 F16", None).is_none());
    }

    #[test]
    fn the_documented_random_seed_sentinel_is_accepted() {
        // Zonos declares seed min 0, max 4294967295 and default -1 ("draw one").
        // Rejecting -1 would make the documented default unusable.
        assert!(validate_parameter_payload("ZONOS3-Mini", &as_map(json!({ "seed": -1 }))).is_ok());
        assert!(validate_parameter_payload("ZONOS3-Mini", &as_map(json!({ "seed": 42 }))).is_ok());
        // A genuinely out-of-range value is still refused.
        assert!(validate_parameter_payload("ZONOS3-Mini", &as_map(json!({ "seed": -5 }))).is_err());
    }

    #[test]
    fn steer_must_be_a_json_object_of_numbers() {
        let err = validate_parameter_payload("ZONOS3-Mini", &as_map(json!({ "steer": "not json" }))) .expect_err("malformed steer must be rejected");
        assert!(format!("{err}").contains("steer must be a JSON object"), "{err}");

        let err = validate_parameter_payload(
            "ZONOS3-Mini",
            &as_map(json!({ "steer": { "identity.gender": "loud" } })), ) .expect_err("a non-numeric dose must be rejected");
        assert!(format!("{err}").contains("must be a number"), "{err}");

        assert!(validate_parameter_payload(
            "ZONOS3-Mini",
            &as_map(json!({ "steer": { "identity.gender": 2 } })) ) .is_ok());
    }

    #[test]
    fn the_voice_tool_is_visible_to_agents() {
        // It answers on `abg-cli call voice`, but an MCP client can only use what
        // `tools/list` shows: without this entry the archive and the audition
        // round are unreachable from LM Studio and the like.
        let tools = mcp_tools();
        let voice = tools .as_array() .expect("tool list") .iter() .find(|t| t.get("name").and_then(|n| n.as_str()) == Some("voice")) .expect("the voice tool must be listed");
        let actions: Vec<&str> = voice["inputSchema"]["properties"]["action"]["enum"] .as_array() .expect("action enum") .iter() .filter_map(|a| a.as_str()) .collect();
        for action in ["add", "list", "show", "remove", "audition", "note"] {
            assert!(actions.contains(&action), "missing action {action}: {actions:?}");
        }
        let description = voice["description"].as_str().unwrap_or_default();
        assert!(
            description.contains("ear decides")
                && description.contains("neither audition nor note writes anything on its own"),
            "the description must carry the casting rule: {description}" );
        // Building a reference voice is a competence, not a footnote: an agent
        // that loses it starts asking the user for a recording the app can make
        // itself.
        for phrase in [
            "BUILDING A REFERENCE VOICE IS YOUR JOB",
            "needs no reference",
            "the exact text as its transcript",
            "every cloning engine",
            "BEFORE asking the user for a recording",
        ] {
            assert!(
                description.contains(phrase),
                "the voice description lost '{phrase}': {description}" );
        }
        let cast = tools .as_array() .expect("tool list") .iter() .find(|t| t.get("name").and_then(|n| n.as_str()) == Some("cast")) .expect("the cast tool must be listed");
        let cast_description = cast["description"].as_str().unwrap_or_default();
        for phrase in [
            "All five engines execute it",
            "configure action=describe",
            "ZONOS3-Mini 'controls'/'accents'",
        ] {
            assert!(
                cast_description.contains(phrase),
                "the cast description lost '{phrase}': {cast_description}" );
        }
    }

    /// The engines shipped on this machine, one per variant, so the tests walk the
    /// same surface an agent sees.
    fn probe_value(spec: &serde_json::Value) -> serde_json::Value {
        if let Some(default) = spec.get("default") {
            if !default.is_null() {
                return default.clone();
            }
        }
        if let (Some(min), Some(max)) = (
            spec.get("min").and_then(|v| v.as_f64()),
            spec.get("max").and_then(|v| v.as_f64()), ) {
            return json!((min + max) / 2.0);
        }
        match spec["type"].as_str() {
            Some("bool") => json!(true),
            Some("int") => json!(1),
            Some("float") => json!(0.5),
            _ => json!("probe"),
        }
    }

    const INSTALLED: [&str; 11] = [
        "Qwen3-TTS-12Hz-0.6B-Base",
        "Qwen3-TTS-12Hz-1.7B-Base",
        "Qwen3-TTS-12Hz-0.6B-CustomVoice",
        "Qwen3-TTS-12Hz-1.7B-CustomVoice",
        "Qwen3-TTS-12Hz-1.7B-VoiceDesign",
        "OuteTTS-1.0-0.6B",
        "VoxCPM2 Q8_0",
        "VoxCPM2 F16",
        "Audio8-TTS-Realistic Q8_0",
        "Audio8-TTS-Realistic BF16",
        "ZONOS3-Mini",
    ];

    #[test]
    fn every_registry_parameter_is_accepted_by_the_commands() {
        // The registry is the truth: a parameter declared there and refused here is
        // a parameter no agent can ever set.
        for engine in INSTALLED {
            let generation = defaults_for(engine).generation;
            for name in generation.keys() {
                let probe = probe_value(&generation[name]);
                let params = as_map(json!({ name.clone(): probe }));
                assert!(
                    validate_parameter_payload(engine, &params).is_ok(),
                    "{engine}: '{name}' is declared in the registry and refused by the commands" );
            }
            let startup = startup_params(engine);
            for name in startup.keys() {
                let probe = probe_value(&startup[name]);
                let params = as_map(json!({ name.clone(): probe }));
                assert!(
                    validate_parameter_payload(engine, &params).is_ok(),
                    "{engine}: startup parameter '{name}' is refused" );
            }
        }
    }

    #[test]
    fn every_engine_declares_its_modes_and_they_are_reachable() {
        for engine in INSTALLED {
            let modes = audiobook_generator_lib::plugin_manager::modes(engine);
            assert!(!modes.is_empty(), "{engine} declares no mode at all");
            for mode in &modes {
                let selected = &mode["selected_by"];
                if let Some(parameter) = selected.get("parameter").and_then(|v| v.as_str()) {
                    assert!(
                        accepted_parameters(engine).iter().any(|a| a == parameter),
                        "{engine}: mode '{}' is selected by '{parameter}', which the commands refuse",
                        mode["id"] );
                }
            }
            // Whatever the selection rule, every mode must become active when the
            // caller supplies what selects it: a mode nobody can reach is a mode
            // that does not exist.
            for mode in &modes {
                let selected = &mode["selected_by"];
                // A mode selected by the variant itself is reachable only on that
                // variant: the check is that exactly one such mode names this engine.
                if let Some(needle) = selected.get("engine_id_contains").and_then(|v| v.as_str()) {
                    assert_eq!(
                        engine.contains(needle),
                        mode["id"] == active_mode(engine, &HashMap::new(), None, None) .as_ref() .and_then(|m| m["id"].as_str().map(str::to_string)) .unwrap_or_default(),
                        "{engine}: mode '{}' and the active mode disagree",
                        mode["id"] );
                    continue;
                }
                let mut params: HashMap<String, String> = HashMap::new();
                let mut reference: Option<String> = None;
                let mut voice: Option<String> = None;
                if let (Some(param), Some(value)) = (
                    selected.get("parameter").and_then(|v| v.as_str()),
                    selected.get("value").and_then(|v| v.as_str()), ) {
                    params.insert(param.to_string(), value.to_string());
                }
                if let Some(implicit) = selected.get("implicit") {
                    for name in implicit .get("all_of") .and_then(|v| v.as_array()) .cloned() .unwrap_or_default()
                    {
                        match name.as_str().unwrap_or_default() {
                            "ref_audio" => reference = Some("C:/clip.wav".to_string()),
                            "voice" => voice = Some("preset".to_string()),
                            other => {
                                params.insert(other.to_string(), "given".to_string());
                            }
                        }
                    }
                }
                let active = active_mode(engine, &params, voice.as_deref(), reference.as_deref());
                assert_eq!(
                    active.as_ref().and_then(|m| m["id"].as_str()),
                    mode["id"].as_str(),
                    "{engine}: mode '{}' cannot be reached by supplying what selects it",
                    mode["id"] );
            }
        }
        // VoxCPM2's three modes are the case that was invisible before.
        let vox = audiobook_generator_lib::plugin_manager::modes("VoxCPM2 F16");
        let ids: Vec<&str> = vox.iter().filter_map(|m| m["id"].as_str()).collect();
        assert_eq!(ids, vec!["voice_design", "ultimate_cloning", "controllable_cloning"]);
        let design = vox.iter().find(|m| m["id"] == "voice_design").unwrap();
        assert!(
            design["language_rule"].as_str().unwrap_or("").contains("English"),
            "Voice Design must say the description is written in English" );
    }

    #[test]
    fn a_mode_missing_its_requirement_is_refused_with_the_missing_piece_named() {
        let empty = HashMap::new();

        // VoxCPM2 Voice Design without a description.
        let mut params = HashMap::new();
        params.insert("voice_mode".to_string(), "design".to_string());
        let missing = missing_mode_requirements("VoxCPM2 F16", &params, None, None);
        assert!(
            missing.iter().any(|m| m.contains("voice_description")),
            "{missing:?}" );

        // Audio8 without the transcript of its clip.
        let missing = missing_mode_requirements(
            "Audio8-TTS-Realistic BF16",
            &empty,
            None,
            Some("C:/clip.wav"), );
        assert!(missing.iter().any(|m| m.contains("ref_text")), "{missing:?}");

        // Qwen Base without a clip.
        let missing = missing_mode_requirements("Qwen3-TTS-12Hz-0.6B-Base", &empty, None, None);
        assert!(missing.iter().any(|m| m.contains("ref_audio")), "{missing:?}");

        // Qwen Base with the clip but no transcript, unless timbre-only is asked for.
        let missing = missing_mode_requirements(
            "Qwen3-TTS-12Hz-0.6B-Base",
            &empty,
            None,
            Some("C:/clip.wav"), );
        assert!(missing.iter().any(|m| m.contains("ref_text")), "{missing:?}");
        let mut timbre_only = HashMap::new();
        timbre_only.insert("x_vector_only_mode".to_string(), "true".to_string());
        let missing = missing_mode_requirements(
            "Qwen3-TTS-12Hz-0.6B-Base",
            &timbre_only,
            None,
            Some("C:/clip.wav"), );
        assert!(missing.is_empty(), "timbre-only cloning must be allowed: {missing:?}");

        // OuteTTS without any profile.
        let missing = missing_mode_requirements("OuteTTS-1.0-0.6B", &empty, None, None);
        assert!(
            missing.iter().any(|m| m.contains("speaker")),
            "a speaker profile must be named: {missing:?}" );

        // Zonos without a voice or a clip.
        let missing = missing_mode_requirements("ZONOS3-Mini", &empty, None, None);
        assert!(
            missing.iter().any(|m| m.contains("one of voice or reference_audio")),
            "{missing:?}" );
        let missing =
            missing_mode_requirements("ZONOS3-Mini", &empty, Some("Ginevra_it_F_1"), None);
        assert!(missing.is_empty(), "a preset voice satisfies Zonos: {missing:?}");
    }

    #[test]
    fn the_tool_list_fits_in_its_context_budget() {
        // tools/list is paid on every conversation an agent opens: it has a ceiling,
        // and going over it is a bug, not a taste.
        // Measured 12,979 characters on  after trimming the two worst
        // descriptions. The ceiling is a ratchet: it may fall, never rise.
        const CEILING: usize = 13_000;
        let tools = serde_json::to_string(&mcp_tools()).expect("serialise tools");
        let chars = tools.chars().count();
        assert!(
            chars <= CEILING,
            "tools/list is {chars} characters, over its ceiling of {CEILING}: trim the descriptions" );
    }

    #[test]
    fn the_compact_parameters_payload_is_much_smaller_than_the_full_one() {
        // The whole point of the split: state by default, documentation on request.
        let generation = defaults_for("ZONOS3-Mini").generation;
        let compact = serde_json::to_string(&generation_parameters_block(&generation, false)) .expect("compact");
        let full = serde_json::to_string(&generation_parameters_block(&generation, true)) .expect("full");
        assert!(
            compact.chars().count() * 2 < full.chars().count(),
            "compact {} vs full {}: the prose is not actually being dropped",
            compact.chars().count(),
            full.chars().count() );
    }

    #[test]
    fn every_engine_accepts_the_keys_its_runtime_needs() {
        // A key the registry declares as required must survive this validation,
        // otherwise the engine cannot be driven from the CLI at all: Audio8
        // refuses to start without ref_text, VoxCPM2 needs prompt_text for
        // ultimate cloning and voice_description for Voice Design.
        for (engine, key) in [
            ("Audio8-TTS-Realistic Q8_0", "ref_text"),
            ("VoxCPM2 Q8_0", "prompt_text"),
            ("VoxCPM2 Q8_0", "voice_description"),
            ("Qwen3-TTS-12Hz-0.6B-Base", "ref_text"),
            ("OuteTTS-1.0-0.6B", "speaker"),
        ] {
            let params = as_map(json!({ key: "a value" }));
            assert!(
                validate_parameter_payload(engine, &params).is_ok(),
                "{engine} must accept '{key}'" );
        }
    }

        fn archive_with_one_voice() -> voice_archive::Archive {
        let mut archive = voice_archive::Archive::default();
        archive.voices.push(voice_archive::VoiceEntry {
            id: "nonno-solenne".to_string(),
            name: "Nonno solenne".to_string(),
            description: Some("anziano, lento".to_string()),
            engine_id: Some("ZONOS3-Mini".to_string()),
            language: Some("Italian".to_string()),
            voice: Some("Lorenzo_it_M_1".to_string()),
            reference_audio: None,
            transcript: None,
            tags: Vec::new(),
            created_at: None,
            used_in: Vec::new(),
        });
        archive
    }

    #[test]
    fn the_complaint_map_is_the_users_own_file_and_starts_empty() {
        let map = audiobook_generator_lib::plugin_manager::load_complaint_map();
        assert_eq!(map["version"], serde_json::json!(1));
        assert!(
            map["entries"].is_array(),
            "the file is a list the local agent fills: {map:?}" );
        let path = audiobook_generator_lib::plugin_manager::complaint_map_path();
        assert!(path.exists(), "the file is created on first use: {}", path.display());
        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk["version"], serde_json::json!(1));
    }

    #[test]
    fn the_guide_is_handed_to_an_agent_on_connect() {
        let init = mcp_initialize_result();
        let guide = init["instructions"].as_str().expect("initialize carries the guide");
        assert_eq!(guide, AGENT_GUIDE);
        assert!(
            guide.chars().count() <= 2_800,
            "the guide is {} characters: keep it short", guide.chars().count() );
        for phrase in [
            "ASK THE USER FIRST",
            "CHOOSE THE ENGINE BY THE SHEET",
            "voice action=audition",
            "voice action=note",
            "cast action=set",
            "generate action=start",
        ] {
            assert!(guide.contains(phrase), "the guide must carry '{phrase}'");
        }
    }

    #[test]
    fn a_quality_note_is_written_only_when_it_is_complete() {
        let dir = std::env::temp_dir()
            .join(format!("abg_quality_notes_test_{}", std::process::id()));
        let path = dir.join("quality_notes.json");
        let _ = std::fs::remove_dir_all(&dir);

        // Starts empty, created at first use, outside the repository.
        let empty = quality_notes_block_at(&path);
        assert_eq!(empty["entries"], serde_json::json!([]), "starts empty: {empty:?}");
        assert!(path.exists(), "the register file is created at first use");

        let row = quality_note_row(&serde_json::json!({
            "engine": "ZONOS3-Mini",
            "voice": "Ginevra_it_F_1",
            "language": "it",
            "params": { "steer": { "pace": -1 } },
            "verdict": "calda ma un po' lenta",
            "rating": 4
        }))
        .expect("a complete row is accepted");
        audiobook_generator_lib::plugin_manager::append_quality_note_at(&path, row)
            .expect("append");
        let block = quality_notes_block_at(&path);
        assert_eq!(block["entries"].as_array().unwrap().len(), 1);
        assert_eq!(block["entries"][0]["verdict"], serde_json::json!("calda ma un po' lenta"));

        // An archive id is enough on its own, and the rating stays optional.
        let row = quality_note_row(&serde_json::json!({
            "engine": "VoxCPM2 Q8_0",
            "voice_ref": "nonno-solenne",
            "verdict": "tono giusto, pause perse"
        }))
        .expect("archive id alone is enough");
        assert_eq!(row["voice_ref"], serde_json::json!("nonno-solenne"));

        // Refusals say what is wrong.
        let err = quality_note_row(&serde_json::json!({
            "engine": "Kokoro", "voice": "x", "verdict": "ok"
        }))
        .unwrap_err();
        assert!(format!("{err}").contains("unknown engine"), "{err}");
        for bad in [0, 6] {
            let err = quality_note_row(&serde_json::json!({
                "engine": "ZONOS3-Mini", "voice": "x", "verdict": "ok", "rating": bad
            }))
            .unwrap_err();
            assert!(format!("{err}").contains("1 to 5"), "{err}");
        }
        let err = quality_note_row(&serde_json::json!({
            "engine": "ZONOS3-Mini", "verdict": "ok"
        }))
        .unwrap_err();
        assert!(format!("{err}").contains("voice"), "{err}");
        let err = quality_note_row(&serde_json::json!({
            "engine": "ZONOS3-Mini", "voice": "x"
        }))
        .unwrap_err();
        assert!(format!("{err}").contains("verdict"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_measured_dose_table_is_reachable_by_an_agent() {
        let zonos = voice_forge_block("ZONOS3-Mini");
        let rows = zonos["measured_effects"].as_array().expect("measured rows");
        assert!(rows.len() >= 5, "the dose table must survive at least a few rows: {rows:?}");
        for row in rows {
            assert!(row.get("steer").is_some(), "every row names its doses: {row:?}");
            assert!(row.get("f0_hz").is_some(), "every row carries its measurement: {row:?}");
        }
        let bases = zonos["base_voices"].as_array().expect("base voices");
        assert!(!bases.is_empty());
        assert!(
            zonos.get("recipes").is_none() && zonos.get("rules_for_agents").is_none(),
            "the registry holds measured data, not advice: {zonos:?}" );

        let other = voice_forge_block("VoxCPM2 Q8_0");
        assert_eq!(other["available"], serde_json::json!(false));
    }

    #[test]
    fn an_audition_needs_two_to_four_candidates() {
        let installed = vec!["Ginevra_it_F_1".to_string(), "Lorenzo_it_M_1".to_string()];
        let archive = archive_with_one_voice();
        let dir = PathBuf::from(".");

        let one = json!(["Ginevra_it_F_1"]);
        let err = audition_candidates(&one, &installed, &archive, &dir) .expect_err("one candidate is not a comparison");
        assert!(format!("{err}").contains("2 to 4"), "{err}");

        let five = json!([
            "Ginevra_it_F_1",
            "Lorenzo_it_M_1",
            "Ginevra_it_F_1",
            "Lorenzo_it_M_1",
            "Ginevra_it_F_1"
        ]);
        let err = audition_candidates(&five, &installed, &archive, &dir) .expect_err("five candidates are a chore, not a comparison");
        assert!(format!("{err}").contains("2 to 4"), "{err}");

        let ok = json!(["Ginevra_it_F_1", { "voice_ref": "nonno-solenne" }]);
        let parsed = audition_candidates(&ok, &installed, &archive, &dir).expect("two valid candidates");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].label, "Ginevra_it_F_1");
        // The archive id is resolved to the preset voice it stands for.
        assert_eq!(parsed[1].label, "nonno-solenne");
        assert_eq!(parsed[1].voice.as_deref(), Some("Lorenzo_it_M_1"));
    }

    #[test]
    fn an_unknown_voice_is_refused_and_the_accepted_ones_are_named() {
        let installed = vec!["Ginevra_it_F_1".to_string()];
        let archive = archive_with_one_voice();
        let err = audition_candidates(
            &json!(["Ginevra_it_F_1", "Lorenzo_it_M_1"]),
            &installed,
            &archive,
            &PathBuf::from("."), ) .expect_err("a voice the engine does not have must be refused");
        let msg = format!("{err}");
        assert!(msg.contains("Lorenzo_it_M_1"), "{msg}");
        assert!(msg.contains("Ginevra_it_F_1"), "the available voices must be named: {msg}");
    }

    #[test]
    fn an_audition_sample_is_numbered_and_named_after_its_candidate() {
        assert_eq!(sample_file_name(0, "Ginevra_it_F_1"), "01-Ginevra_it_F_1.wav");
        assert_eq!(sample_file_name(3, "nonno solenne"), "04-nonno_solenne.wav");
    }
}
