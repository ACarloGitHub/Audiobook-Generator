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

// ---------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------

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

/// Default and maximum size of a text slice. A chapter can be far larger than
/// an agent's context, so reading always happens in explicit pages.
const TEXT_DEFAULT_LIMIT: usize = 4000;
const TEXT_MAX_LIMIT: usize = 20000;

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

/// Check a parameter payload before it reaches the engine.
///
/// An unknown name used to be dropped silently by the plugins, which is the
/// worst possible answer for an agent that cannot listen to the result: it
/// would believe it changed something. Ranges are enforced only where the
/// registry declares both ends; the voice-design doses are range-checked by the
/// engine plugin, which is the only place that knows the loaded bundle.
/// Names that mean the same thing for every engine, so they survive a switch.
const CROSS_ENGINE_PARAMS: [&str; 1] = ["device"];

/// The fixed guide handed to an agent when it connects (`initialize.instructions`)
/// and returned again by `configure action=guide`. It carries the question flow and
/// the work order; the engine data lives in the registry, not here.

// ---------------------------------------------------------------------
// MCP server (newline-delimited JSON-RPC over stdio)
// ---------------------------------------------------------------------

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

#[path = "abg_cli/session.rs"]
mod session;
pub(crate) use session::*;
#[path = "abg_cli/jobs.rs"]
mod jobs;
pub(crate) use jobs::*;
#[path = "abg_cli/synthesize.rs"]
mod synthesize;
pub(crate) use synthesize::*;
#[path = "abg_cli/voice.rs"]
mod voice;
pub(crate) use voice::*;
#[path = "abg_cli/cast.rs"]
mod cast;
pub(crate) use cast::*;
#[path = "abg_cli/book.rs"]
mod book;
pub(crate) use book::*;
#[path = "abg_cli/generate.rs"]
mod generate;
pub(crate) use generate::*;
#[path = "abg_cli/recover.rs"]
mod recover;
pub(crate) use recover::*;
#[path = "abg_cli/mcp.rs"]
mod mcp;
pub(crate) use mcp::*;
#[path = "abg_cli/configure.rs"]
mod configure;
pub(crate) use configure::*;

#[cfg(all(test, feature = "local-tests"))]
#[path = "../../../AudiobookGenerator-Tests/rust/bin/abg-cli_tests.rs"]
mod tests;
