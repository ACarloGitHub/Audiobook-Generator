use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::base_plugin::{EngineHandle, SynthesizeRequest, BaseTTSPlugin};
use crate::book_registry;
use crate::merger;
use crate::plugin_manager::{self, EngineDefaults, EngineInfo, PluginManager};
use crate::recovery::{self, RecoveryState};

#[derive(Debug, Serialize, Clone)]
pub struct EngineStatus {
    pub active_engine: Option<String>,
    pub active_model: Option<String>,
    pub vram_bytes: Option<u64>,
    pub loaded_at: Option<String>,
    pub engines: Vec<EngineInfo>,
    pub hardware: HardwareSummary,
}

#[derive(Debug, Serialize, Clone)]
pub struct HardwareSummary {
    pub os: String,
    pub arch: String,
    pub gpus: Vec<GpuInfo>,
}

#[derive(Debug, Serialize, Clone)]
pub struct GpuInfo {
    pub vendor: String,
    pub model: String,
    pub vram_bytes: u64,
    pub backend: String,
}

static STOP_FLAG: AtomicBool = AtomicBool::new(false);

/// Engine currently loaded by the app, so the UI strip can show it instead of
/// "No engine loaded" (the command used to hardcode None).
static ACTIVE_ENGINE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_active_engine(engine_id: Option<String>) {
    if let Ok(mut slot) = ACTIVE_ENGINE.lock() {
        *slot = engine_id;
    }
}

fn active_engine() -> Option<String> {
    ACTIVE_ENGINE.lock().ok().and_then(|slot| slot.clone())
}

pub fn is_stop_requested() -> bool {
    STOP_FLAG.load(Ordering::SeqCst)
}

#[tauri::command]
pub fn engine_status(pm: State<'_, Arc<PluginManager>>) -> EngineStatus {
    let engines = pm.catalogue();
    EngineStatus {
        active_engine: active_engine(),
        active_model: active_engine(),
        vram_bytes: None,
        loaded_at: None,
        engines,
        hardware: detect_hardware_real(),
    }
}

#[tauri::command]
pub fn engine_defaults(engine_id: String) -> EngineDefaults {
    plugin_manager::defaults_for(&engine_id)
}

#[tauri::command]
pub fn load_engine(
    engine_id: String,
    model_id: String,
    pm: State<'_, Arc<PluginManager>>,
) -> Result<EngineHandle, String> {
    let plugin = pm
        .get_plugin(&engine_id)
        .ok_or_else(|| format!("unknown engine '{engine_id}'"))?;

    let loaded = tauri::async_runtime::block_on(plugin.load_model(&model_id))
        .map_err(|e| format!("load failed: {e:#}"))?;
    set_active_engine(Some(engine_id));
    Ok(loaded)
}

#[tauri::command]
pub async fn unload_engine(
    engine_id: String,
    model_id: String,
    pm: State<'_, Arc<PluginManager>>,
) -> Result<(), String> {
    let handle = EngineHandle {
        engine_id,
        model_id,
    };
    if let Some(plugin) = pm.get_plugin(&handle.engine_id) {
        plugin
            .unload(&handle)
            .await
            .map_err(|e| format!("unload failed: {e:#}"))?;
    }
    set_active_engine(None);
    Ok(())
}

#[tauri::command]
pub fn stop_generation() {
    STOP_FLAG.store(true, Ordering::SeqCst);
}

#[derive(Debug, Serialize, Clone)]
pub struct BookInfo {
    pub title: String,
    /// English language label resolved from the document metadata, when known.
    pub language: Option<String>,
    pub chapters: Vec<ChapterSummary>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ChapterSummary {
    pub title: String,
    pub char_count: usize,
}

#[tauri::command]
pub fn load_epub(path: PathBuf) -> Result<BookInfo, String> {
    // Despite the historical name, this loads any supported document
    // (EPUB, TXT, Markdown, DOCX, JSON) via the input dispatcher.
    let book = crate::input::parse_document(&path)
        .map_err(|e| format!("failed to load document: {e:#}"))?;
    Ok(BookInfo {
        title: book.title,
        language: book.language,
        chapters: book
            .chapters
            .iter()
            .map(|c| ChapterSummary {
                title: c.title.clone(),
                char_count: c.text.len(),
            })
            .collect(),
    })
}

#[tauri::command]
pub fn inspect_reference_audio(path: PathBuf) -> Option<crate::audio_check::ReferenceInfo> {
    crate::audio_check::reference_info(&path)
}

#[tauri::command]
pub fn check_recovery(book_dir: PathBuf) -> Result<Option<RecoveryState>, String> {
    recovery::RecoveryState::load(&book_dir)
        .map(Some)
        .or_else(|e| Err(format!("recovery load failed: {e:#}")))
}

#[derive(Debug, Serialize, Clone)]
pub struct BookErrorSummary {
    pub book_title: String,
    pub book_dir: PathBuf,
    pub chapters_with_errors: Vec<ChapterErrorSummary>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ChapterErrorSummary {
    pub title: String,
    pub failed_chunks: usize,
    pub total_chunks: usize,
    /// True when the chapter has chunk WAVs on disk but no up-to-date MP3
    /// yet (the book's merge is pending). Kept separate from `failed_chunks`
    /// so the frontend can show and enable the merge button for a chapter
    /// whose failed chunks were all retried successfully.
    pub needs_merge: bool,
}

/// True when a chapter still needs its chunk WAVs merged into an MP3:
/// the MP3 is missing, or at least one chunk WAV is newer than the MP3
/// (e.g. after a retry that re-synthesized chunks without regenerating the
/// MP3). Uses the same WAV collection rules as the real merge.
fn chapter_needs_merge(book_dir: &Path, chapter: &str) -> bool {
    let chapter_dir = book_dir.join(crate::utils::sanitize_filename(chapter));
    let wavs = merger::collect_chapter_wavs(&chapter_dir);
    if wavs.is_empty() {
        return false;
    }
    let mp3_path = book_dir.join(format!(
        "{}.mp3",
        crate::utils::sanitize_filename(chapter)
    ));
    let mp3_time = match std::fs::metadata(&mp3_path) {
        Ok(m) => m.modified().unwrap_or(std::time::UNIX_EPOCH),
        Err(_) => return true,
    };
    for w in &wavs {
        if let Ok(m) = std::fs::metadata(w) {
            if let Ok(t) = m.modified() {
                if t > mp3_time {
                    return true;
                }
            }
        }
    }
    false
}

/// Analyze a single book directory: read `failed_chunks.json` and return the
/// chapters that still need attention (failed chunks, or chunk WAVs whose MP3
/// is missing/stale). `None` when the directory is not a book with pending
/// work.
fn analyze_book_dir(path: &Path) -> Option<BookErrorSummary> {
    if !path.is_dir() {
        return None;
    }
    let recovery_path = path.join("failed_chunks.json");
    if !recovery_path.exists() {
        return None;
    }
    let state = recovery::RecoveryState::load(path).ok()?;
    if state.failed.is_empty() && state.done.is_empty() {
        return None;
    }

    // Union of chapter names from `failed` and `done` (a chapter with
    // only successfully-synthesized chunks still needs its merge).
    let mut chapter_names: Vec<String> = Vec::new();
    for k in state.failed.keys() {
        if !chapter_names.contains(k) {
            chapter_names.push(k.clone());
        }
    }
    for k in state.done.keys() {
        if !chapter_names.contains(k) {
            chapter_names.push(k.clone());
        }
    }
    chapter_names.sort();

    let mut chapters_with_errors: Vec<ChapterErrorSummary> = Vec::new();
    for title in &chapter_names {
        let failed_count = state.failed.get(title).map(|v| v.len()).unwrap_or(0);
        let done_count = state.done.get(title).map(|v| v.len()).unwrap_or(0);
        let needs_merge = done_count > 0 && chapter_needs_merge(path, title);
        if failed_count == 0 && !needs_merge {
            continue;
        }
        chapters_with_errors.push(ChapterErrorSummary {
            title: title.clone(),
            failed_chunks: failed_count,
            total_chunks: done_count + failed_count,
            needs_merge,
        });
    }
    chapters_with_errors.sort_by(|a, b| a.title.cmp(&b.title));
    if chapters_with_errors.is_empty() {
        return None;
    }
    Some(BookErrorSummary {
        book_title: path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        book_dir: path.to_path_buf(),
        chapters_with_errors,
    })
}

/// Scan a directory tree for books with pending recovery work. A book is
/// included when it has a `failed_chunks.json` and either:
/// - at least one chapter with failed chunks, or
/// - at least one chapter whose chunk WAVs are on disk but whose MP3 is
///   missing or stale (the merge button must stay reachable even when all
///   failed chunks have been retried).
/// `root_dir` may be the parent folder of several books (the default scan
/// layout) or a single book folder itself (when the user picks a book
/// directory via Browse). Books found here are also added to the persistent
/// registry, so they stay discoverable on the next app launch.
#[tauri::command]
pub fn scan_recovery_books(root_dir: PathBuf) -> Vec<BookErrorSummary> {
    // Candidates: the root itself (single-book layout when the user picks a
    // book folder via Browse) and its subdirectories (default parent layout).
    let mut candidates: Vec<PathBuf> = Vec::new();
    if root_dir.join("failed_chunks.json").exists() {
        candidates.push(root_dir.clone());
    }
    if let Ok(entries) = std::fs::read_dir(&root_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                candidates.push(p);
            }
        }
    }

    let mut out: Vec<BookErrorSummary> = Vec::new();
    for path in candidates {
        if path.join("failed_chunks.json").exists() {
            // Sync the registry for this book: keep it while it has pending
            // work, drop it once finished (so the registry never lists
            // successfully merged books).
            update_registry_for_book(&path, None);
        }
        if let Some(book) = analyze_book_dir(&path) {
            out.push(book);
        }
    }
    out
}

/// Keep the persistent registry in sync with the disk. A book stays in the
/// registry only while it has pending recovery work (failed chunks or a
/// pending merge); once error-free and merged it is removed, so the registry
/// never lists finished books. `engine_id` may be `None` to preserve the
/// engine already recorded for that book.
fn update_registry_for_book(book_dir: &Path, engine_id: Option<&str>) {
    if analyze_book_dir(book_dir).is_some() {
        let engine = engine_id
            .map(|s| s.to_string())
            .or_else(|| {
                book_registry::load()
                    .into_iter()
                    .find(|r| r.book_dir == book_dir)
                    .and_then(|r| r.engine_id)
            });
        book_registry::register(book_dir, engine.as_deref());
    } else {
        book_registry::remove(book_dir);
    }
}

/// Scan the default output folder plus every book directory recorded in the
/// persistent registry (books generated in user-chosen paths outside the
/// default folder). This is what the Recovery panel uses on load/refresh so
/// user-chosen locations stay discoverable without browsing again.
#[tauri::command]
pub fn scan_recovery_all() -> Vec<BookErrorSummary> {
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut out: Vec<BookErrorSummary> = Vec::new();

    let mut push = |book: BookErrorSummary| {
        if seen.insert(book.book_dir.clone()) {
            out.push(book);
        }
    };

    // 1. Default output folder (scan its subdirectories as books).
    let default = crate::config::paths::output_base_dir();
    for book in scan_recovery_books(default.clone()) {
        push(book);
    }

    // 2. Every directory recorded in the persistent registry.
    for record in book_registry::load() {
        if let Some(book) = analyze_book_dir(&record.book_dir) {
            push(book);
        }
    }

    out
}

#[derive(Debug, Serialize, Clone)]
pub struct FailedChunkInfo {
    pub chapter: String,
    pub chunk_index: usize,
    pub text: String,
    pub error: String,
}

#[tauri::command]
pub fn get_failed_chunks(book_dir: PathBuf, chapter: String) -> Vec<FailedChunkInfo> {
    let Ok(state) = recovery::RecoveryState::load(&book_dir) else {
        return Vec::new();
    };
    state
        .failed
        .get(&chapter)
        .map(|v| {
            v.iter()
                .map(|f| FailedChunkInfo {
                    chapter: chapter.clone(),
                    chunk_index: f.chunk_index,
                    text: f.text.clone(),
                    error: f.error.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parameters needed to re-synthesize a failed chunk, resolved from the
/// recovery metadata (preferred) with the currently selected engine as
/// fallback for recovery files written before metadata existed.
struct RetryParams {
    engine_id: String,
    reference_audio: Option<String>,
    voice: Option<String>,
    language: Option<String>,
    extra: std::collections::HashMap<String, String>,
}

fn resolve_retry_params(
    state: &RecoveryState,
    fallback_engine_id: Option<String>,
    fallback_reference_audio: Option<String>,
) -> Result<RetryParams, String> {
    let engine_id = state
        .meta
        .engine_id
        .clone()
        .or(fallback_engine_id)
        .ok_or_else(|| {
            "no engine recorded in the recovery file and no engine currently selected".to_string()
        })?;

    // Extra parameters: prefer what the generation recorded; otherwise fall
    // back to the registry defaults for this engine (never hardcoded here).
    let mut extra: std::collections::HashMap<String, String> = state.meta.extra.clone();
    if extra.is_empty() {
        let defaults = plugin_manager::defaults_for(&engine_id);
        for (key, value) in defaults.generation.iter() {
            if let Some(def) = value.get("default") {
                let s = match def {
                    serde_json::Value::String(s) => Some(s.clone()),
                    serde_json::Value::Number(n) => Some(n.to_string()),
                    serde_json::Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                };
                if let Some(s) = s {
                    if !s.is_empty() {
                        extra.insert(key.clone(), s);
                    }
                }
            }
        }
    }

    let reference_audio = state
        .meta
        .reference_audio
        .clone()
        .or(fallback_reference_audio)
        .filter(|s| !s.is_empty());

    Ok(RetryParams {
        engine_id,
        reference_audio,
        voice: state.meta.voice.clone(),
        language: state.meta.language.clone(),
        extra,
    })
}

/// One failed block's retry plan: the engine that spoke it (with a cast, the
/// speaker's own) and the request that brings it back with the same voice,
/// direction and parameters.
struct BlockRetry {
    engine: String,
    request: SynthesizeRequest,
}

fn retry_request_for_block(
    book_dir: &Path,
    chapter: &str,
    chunk_index: usize,
    text: String,
    output_path: &Path,
    params: &RetryParams,
) -> BlockRetry {
    let archive_dir = crate::config::paths::reference_voices_dir();
    let mut engine = params.engine_id.clone();
    let mut voice = params.voice.clone();
    let mut reference = params.reference_audio.clone();
    let mut extra = params.extra.clone();
    let mut language = params.language.clone();
    // With a cast, a block is redone with the voice (and engine) it was first
    // spoken with, not with the single voice of the recovery metadata.
    if let Some(piece) = crate::direction::piece_voice(book_dir, &archive_dir, chapter, chunk_index) {
        let block_engine = piece.engine.clone().unwrap_or_else(|| params.engine_id.clone());
        if block_engine != params.engine_id {
            // A block spoken by a character's own engine takes that character's
            // parameters, never the book engine's.
            extra = piece.params.clone().unwrap_or_default();
        }
        if piece.language.is_some() {
            language = piece.language.clone();
        }
        voice = piece.voice.clone();
        reference = piece.reference_audio.clone();
        piece.apply_to(&mut extra, &block_engine, params.reference_audio.as_deref());
        engine = block_engine;
    }
    BlockRetry {
        engine,
        request: SynthesizeRequest {
            text,
            output_path: output_path.to_string_lossy().to_string(),
            reference_audio: reference,
            language,
            voice,
            extra,
        },
    }
}

/// Tools the Assistant chat exposes: the same definitions the MCP server hands
/// an external agent. Generation stays in the user's hands in this first piece.
const ASSISTANT_TOOLS: [&str; 5] = ["get_status", "configure", "book", "cast", "voice"];

fn cli_exe_path() -> Result<PathBuf, String> {
    get_cli_exe_path()
        .map(PathBuf::from)
        .ok_or_else(|| "the abg-cli executable was not found next to the app".to_string())
}

fn run_cli_blocking(args: &[String]) -> Result<String, String> {
    let exe = cli_exe_path()?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::utils::hide_console_window(&mut cmd);
    let child = cmd
        .spawn()
        .map_err(|e| format!("cannot start abg-cli: {e}"))?;
    crate::job_object::assign_child(&child);
    let output = child
        .wait_with_output()
        .map_err(|e| format!("abg-cli failed: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        // abg-cli prints its startup log lines to stderr (PluginManager
        // registrations and the like): the real error is the line that does
        // not start with a bracketed log prefix, usually the last one.
        let lines: Vec<&str> = err
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !is_cli_log_line(l))
            .collect();
        let tail = lines
            .iter()
            .rev()
            .take(4)
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(if tail.trim().is_empty() {
            format!("abg-cli exited with {}", output.status)
        } else {
            tail
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// True for the log lines abg-cli writes to stderr before doing its work.
fn is_cli_log_line(line: &str) -> bool {
    let markers = [
        "[PluginManager]",
        "[commands]",
        "[setup]",
        "[abg-cli]",
        "INFO ",
        "WARN ",
        "ERROR ",
        "DEBUG ",
        "TRACE ",
    ];
    markers.iter().any(|m| line.starts_with(m))
}

/// The agent guide: the one text the MCP server also hands an agent.
#[tauri::command]
pub fn agent_guide() -> String {
    crate::agent_guide::AGENT_GUIDE.to_string()
}

/// Tool definitions for the Assistant chat, read from abg-cli (one definition).
#[tauri::command]
pub async fn assistant_tools() -> Result<serde_json::Value, String> {
    let out = tokio::task::spawn_blocking(|| run_cli_blocking(&["tools".to_string()]))
        .await
        .map_err(|e| format!("tool task failed: {e}"))??;
    let all: serde_json::Value = serde_json::from_str(&out)
        .map_err(|e| format!("abg-cli tools returned invalid JSON: {e}"))?;
    let filtered: Vec<serde_json::Value> = all
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|t| {
            t.get("name")
                .and_then(|n| n.as_str())
                .map(|n| ASSISTANT_TOOLS.contains(&n))
                .unwrap_or(false)
        })
        .collect();
    Ok(serde_json::Value::Array(filtered))
}

/// Run one abg-cli tool for the Assistant chat (`abg-cli call <tool> <json>`).
#[tauri::command]
pub async fn assistant_call_tool(
    tool: String,
    args: serde_json::Value,
) -> Result<String, String> {
    if !ASSISTANT_TOOLS.contains(&tool.as_str()) {
        return Err(format!(
            "tool '{tool}' is not available in the Assistant panel"
        ));
    }
    tokio::task::spawn_blocking(move || {
        run_cli_blocking(&["call".to_string(), tool, args.to_string()])
    })
    .await
    .map_err(|e| format!("tool task failed: {e}"))?
}

fn assistant_chat_file(book_key: &str) -> PathBuf {
    let safe: String = book_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = if safe.is_empty() {
        "general".to_string()
    } else {
        safe
    };
    crate::config::paths::app_data_dir()
        .join("assistant_chat")
        .join(format!("{safe}.json"))
}

/// Load the saved conversation for a book ("null" when there is none).
#[tauri::command]
pub fn assistant_chat_load(book_key: String) -> Result<String, String> {
    let path = assistant_chat_file(&book_key);
    if !path.exists() {
        return Ok("null".into());
    }
    std::fs::read_to_string(&path).map_err(|e| format!("cannot read the conversation: {e}"))
}

/// Save the conversation of a book as JSON in the app data folder.
#[tauri::command]
pub fn assistant_chat_save(book_key: String, content: String) -> Result<(), String> {
    let path = assistant_chat_file(&book_key);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, content).map_err(|e| format!("cannot save the conversation: {e}"))
}

/// Free the memory of the agent's model when it runs on this computer.
/// Ollama: POST /api/generate with keep_alive 0. LM Studio: REST
/// POST /api/v1/models/unload with the instance id. A remote model has
/// nothing to free here.
#[tauri::command]
pub async fn assistant_release_model(
    provider: String,
    base_url: Option<String>,
    model: Option<String>,
) -> Result<serde_json::Value, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let model_clean = model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    match provider.as_str() {
        "ollama" => {
            let base = base_url
                .map(|b| b.trim().to_string())
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| "http://localhost:11434".into());
            let model = model_clean.ok_or_else(|| {
                "no model chosen: its name is needed to unload it".to_string()
            })?;
            let url = format!("{}/api/generate", base.trim_end_matches('/'));
            let response = client
                .post(&url)
                .json(&serde_json::json!({ "model": model, "keep_alive": 0 }))
                .send()
                .await
                .map_err(|e| format!("the server did not answer at {url}: {e}"))?;
            if !response.status().is_success() {
                return Err(format!(
                    "the server answered {} and did not unload the model",
                    response.status()
                ));
            }
            Ok(serde_json::json!({ "ok": true, "message": format!("Ollama was asked to unload '{model}'.") }))
        }
        "lmstudio" => {
            let base = base_url
                .map(|b| b.trim().to_string())
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| "http://localhost:1234/v1".into());
            let root = base.trim_end_matches('/').trim_end_matches("/v1");
            let model = model_clean.ok_or_else(|| {
                "no model chosen: its instance id is needed to unload it".to_string()
            })?;
            let url = format!("{root}/api/v1/models/unload");
            let response = client
                .post(&url)
                .json(&serde_json::json!({ "instance_id": model }))
                .send()
                .await
                .map_err(|e| format!("the server did not answer at {url}: {e}"))?;
            if !response.status().is_success() {
                return Err(format!(
                    "the server answered {} and did not unload the model",
                    response.status()
                ));
            }
            Ok(serde_json::json!({ "ok": true, "message": format!("LM Studio was asked to unload '{model}'.") }))
        }
        other => Err(format!(
            "provider '{other}' runs remotely (or exposes no unload call): nothing was freed on this computer. The memory bar shows what the model occupies; close it from the program that runs it."
        )),
    }
}

/// The cast of one book folder, with its sheet fields, the reading reminder
/// and the marks coverage per chapter: what the character panel shows.
#[tauri::command]
pub fn cast_for_book(book_dir: String) -> Result<serde_json::Value, String> {
    let dir = resolve_output_path(Path::new(&book_dir));
    let cast = match crate::direction::load_cast(&dir) {
        Ok(cast) => cast,
        Err(_) => {
            return Ok(serde_json::json!({
                "exists": false,
                "book_dir": dir.to_string_lossy().to_string(),
                "default_speaker": null,
                "cast": [],
                "reading": null,
                "coverage": [],
            }));
        }
    };
    let marks = crate::direction::all_marks(&dir).unwrap_or_default();
    let mut titles: Vec<String> = cast.meta.chapters.iter().map(|c| c.title.clone()).collect();
    for m in &marks {
        if !titles.contains(&m.chapter) {
            titles.push(m.chapter.clone());
        }
    }
    let rows = crate::direction::coverage(&titles, &marks);
    Ok(serde_json::json!({
        "exists": true,
        "book_dir": dir.to_string_lossy().to_string(),
        "cast_file": crate::direction::cast_path(&dir).to_string_lossy().to_string(),
        "default_speaker": cast.default_speaker,
        "cast": cast.cast,
        "reading": cast.meta.reading,
        "coverage": rows
            .iter()
            .map(|r| serde_json::json!({ "chapter": r.chapter, "marks": r.marks }))
            .collect::<Vec<_>>(),
    }))
}

/// Validation context for a cast edited from the UI: every known engine and
/// its voices, the voice archive transcripts, no book text (marks untouched).
fn cast_validation_context(pm: &PluginManager) -> crate::direction::ValidationContext {
    let known_engines = pm.list_available_models();
    let mut voices_by_engine = std::collections::HashMap::new();
    for id in &known_engines {
        let voices: Vec<String> = plugin_manager::defaults_for(id)
            .voices
            .into_iter()
            .map(|v| v.id)
            .collect();
        if !voices.is_empty() {
            voices_by_engine.insert(id.clone(), voices);
        }
    }
    let mut archive_transcripts = std::collections::HashMap::new();
    if let Ok(archive) = crate::voice_archive::load(&crate::config::paths::reference_voices_dir()) {
        for entry in &archive.voices {
            if let Some(text) = entry.transcript.as_deref().map(str::trim) {
                if !text.is_empty() {
                    archive_transcripts.insert(entry.id.clone(), text.to_string());
                }
            }
        }
    }
    crate::direction::ValidationContext {
        engine_id: active_engine(),
        voices_by_engine,
        known_engines,
        chapters: None,
        chunker_version: recovery::CURRENT_CHUNKER_VERSION,
        archive_transcripts,
    }
}

/// Save one character's settings chosen by the user in Configuration: engine,
/// voice, language, reference, parameters and direction. The record is checked
/// against the character's engine first, then written with `voice_set_by=user`
/// so the agent knows not to re-discuss the choice.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn cast_save_character(
    book_dir: String,
    id: String,
    engine: Option<String>,
    voice: Option<String>,
    language: Option<String>,
    reference_audio: Option<String>,
    params: Option<std::collections::HashMap<String, String>>,
    direction: Option<serde_json::Value>,
    pm: State<'_, Arc<PluginManager>>,
) -> Result<serde_json::Value, String> {
    let dir = resolve_output_path(Path::new(&book_dir));
    let mut cast = crate::direction::load_cast(&dir)
        .map_err(|e| format!("no cast for this book: {e:#}"))?;
    let Some(index) = cast.cast.iter().position(|m| m.id == id) else {
        return Err(format!("character '{id}' is not in the cast"));
    };
    let parsed_direction: Option<crate::direction::Direction> = match direction {
        Some(value) if !value.is_null() => {
            let parsed: crate::direction::Direction = serde_json::from_value(value)
                .map_err(|e| format!("bad direction: {e}"))?;
            let empty = parsed.controls.as_ref().map(|m| m.is_empty()).unwrap_or(true)
                && parsed.accents.as_ref().map(|m| m.is_empty()).unwrap_or(true)
                && parsed
                    .instruct
                    .as_deref()
                    .map(|s| s.trim().is_empty())
                    .unwrap_or(true);
            if empty {
                None
            } else {
                Some(parsed)
            }
        }
        _ => None,
    };
    let clean = |v: Option<String>| {
        v.map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    {
        let member = &mut cast.cast[index];
        member.engine = clean(engine);
        member.voice = clean(voice);
        member.language = clean(language);
        member.reference_audio = clean(reference_audio);
        member.params = params.filter(|p| !p.is_empty());
        member.direction = parsed_direction;
        // The user chose explicit settings: an archive reference from the
        // agent must not resolve over them.
        member.voice_ref = None;
        member.voice_set_by = Some("user".into());
    }
    let ctx = cast_validation_context(&pm);
    let document = crate::direction::document_from(&cast, &[]);
    let report = crate::direction::validate(&document, &ctx);
    let errors: Vec<String> = report
        .errors
        .into_iter()
        .filter(|e| !e.contains("there are no marks"))
        .collect();
    if !errors.is_empty() {
        return Ok(serde_json::json!({
            "ok": false,
            "errors": errors,
            "warnings": report.warnings,
        }));
    }
    crate::direction::save_cast(&dir, &cast)
        .map_err(|e| format!("cannot save the cast: {e:#}"))?;
    let member = &cast.cast[index];
    let name = member.name.clone().unwrap_or_else(|| id.clone());
    let engine_label = member.engine.clone().unwrap_or_default();
    let voice_label = member.voice.clone().unwrap_or_else(|| "reference".into());
    Ok(serde_json::json!({
        "ok": true,
        "errors": [],
        "warnings": report.warnings,
        "notice": format!(
            "The user chose the settings for '{name}': engine '{engine_label}', voice '{voice_label}'. Do not change them unless the user asks."
        ),
        "cast": cast.cast,
    }))
}

/// Retry synthesis of failed chunks, optionally with edited text.
///
/// The engine and parameters come from the recovery metadata written during
/// generation; `engine_id` / `reference_audio` are only fallbacks for
/// recovery files created before metadata existed.
#[tauri::command]
pub async fn retry_failed_chunks(
    book_dir: PathBuf,
    chapter: String,
    chunk_indices: Vec<usize>,
    texts_override: Option<std::collections::HashMap<String, String>>,
    engine_id: Option<String>,
    reference_audio: Option<String>,
    pm: State<'_, Arc<PluginManager>>,
    app: AppHandle,
) -> Result<String, String> {
    let book_dir = resolve_output_path(&book_dir);
    let mut state = recovery::RecoveryState::load(&book_dir)
        .map_err(|e| format!("recovery load failed: {e:#}"))?;
    let params = resolve_retry_params(&state, engine_id, reference_audio)?;

    // Snapshot the failed texts we need before mutating the state.
    let failed_for_chapter: std::collections::HashMap<usize, String> = state
        .failed
        .get(&chapter)
        .map(|v| v.iter().map(|f| (f.chunk_index, f.text.clone())).collect())
        .unwrap_or_default();

    STOP_FLAG.store(false, Ordering::SeqCst);

    let chapter_dir = book_dir.join(crate::utils::sanitize_filename(&chapter));
    std::fs::create_dir_all(&chapter_dir).map_err(|e| format!("create chapter dir: {e}"))?;

    // Blocks of one chapter may belong to different engines: each engine is
    // loaded once, on demand.
    let mut live: std::collections::HashMap<String, (Arc<dyn BaseTTSPlugin>, EngineHandle)> =
        std::collections::HashMap::new();

    let mut ok = 0usize;
    let mut still_failed = 0usize;
    let mut stopped = false;
    for idx in &chunk_indices {
        if is_stop_requested() {
            stopped = true;
            let _ = app.emit("generation-progress", "STOP requested â€” aborting retry.".to_string());
            break;
        }
        let text = texts_override
            .as_ref()
            .and_then(|m| m.get(&idx.to_string()).cloned())
            .or_else(|| failed_for_chapter.get(idx).cloned());
        let Some(text) = text else {
            let _ = app.emit(
                "generation-progress",
                format!("WARN: chunk {} has no known text, skipped.", idx + 1),
            );
            continue;
        };
        let wav_path = chapter_dir.join(format!("chunk_{:04}.wav", idx + 1));
        let block = retry_request_for_block(&book_dir, &chapter, *idx, text.clone(), &wav_path, &params);
        if !live.contains_key(&block.engine) {
            let plugin = get_or_create_plugin(&block.engine, &pm)
                .ok_or_else(|| format!("engine '{}' is not installed or model files missing", block.engine))?;
            let handle = plugin
                .load_model(&block.engine)
                .await
                .map_err(|e| format!("load failed: {e:#}"))?;
            live.insert(block.engine.clone(), (plugin, handle));
        }
        let (plugin, handle) = &live[&block.engine];
        let _ = app.emit(
            "generation-progress",
            format!("Retrying chunk {}...", idx + 1),
        );
        match plugin.synthesize(handle, &block.request).await {
            Ok(()) => {
                state.remove_failed(&chapter, *idx);
                if !state.is_done(&chapter, *idx) {
                    state.mark_done(&chapter, *idx);
                }
                ok += 1;
                let _ = app.emit(
                    "generation-progress",
                    format!("Chunk {} synthesized.", idx + 1),
                );
            }
            Err(e) => {
                still_failed += 1;
                state.update_failed(&chapter, *idx, &text, &format!("{e:#}"));
                let _ = app.emit(
                    "generation-progress",
                    format!(
                        "WARN: chunk {} failed again: {}",
                        idx + 1,
                        e.to_string().lines().next().unwrap_or(&e.to_string())
                    ),
                );
            }
        }
        state
            .save(&book_dir)
            .map_err(|e| format!("recovery save failed: {e:#}"))?;
    }

    for (_, (plugin, handle)) in &live {
        let _ = plugin.unload(handle).await;
    }

    let summary = format!(
        "{} retried OK, {} still failed{}",
        ok,
        still_failed,
        if stopped { ", stopped by user" } else { "" }
    );
    let _ = app.emit("generation-progress", format!("Retry done: {summary}"));
    // Keep the registry in sync: drop the book once it has no pending work.
    update_registry_for_book(&book_dir, Some(&params.engine_id));
    Ok(summary)
}

/// Split a failed chunk into N parts and synthesize each part as
/// `chunk_{idx:04}_part{kk:02}.wav`. Part files already on disk are reused
/// (resume semantics, same as synthesize_book). When every part succeeds the
/// failed record is removed and the chunk is marked done; the merge then
/// picks up the parts in place of the base chunk.
#[tauri::command]
pub async fn split_and_retry_chunk(
    book_dir: PathBuf,
    chapter: String,
    chunk_index: usize,
    n_parts: usize,
    engine_id: Option<String>,
    reference_audio: Option<String>,
    pm: State<'_, Arc<PluginManager>>,
    app: AppHandle,
) -> Result<String, String> {
    let book_dir = resolve_output_path(&book_dir);
    let mut state = recovery::RecoveryState::load(&book_dir)
        .map_err(|e| format!("recovery load failed: {e:#}"))?;
    let params = resolve_retry_params(&state, engine_id, reference_audio)?;

    let text = state
        .failed
        .get(&chapter)
        .and_then(|v| v.iter().find(|f| f.chunk_index == chunk_index))
        .map(|f| f.text.clone())
        .ok_or_else(|| format!("chunk {} is not recorded as failed", chunk_index + 1))?;

    let n = n_parts.clamp(2, 10);
    let parts = crate::chunker::split_text_balanced(&text, n, params.language.as_deref());
    if parts.len() < 2 {
        return Err("text is too short to split into parts".to_string());
    }

    STOP_FLAG.store(false, Ordering::SeqCst);

    let chapter_dir = book_dir.join(crate::utils::sanitize_filename(&chapter));
    std::fs::create_dir_all(&chapter_dir).map_err(|e| format!("create chapter dir: {e}"))?;

    // The chunk belongs to one character: its own engine and voice, as it
    // was first spoken.
    let template = retry_request_for_block(
        &book_dir,
        &chapter,
        chunk_index,
        text.clone(),
        &chapter_dir.join(format!("chunk_{:04}.wav", chunk_index + 1)),
        &params,
    );
    let plugin = get_or_create_plugin(&template.engine, &pm)
        .ok_or_else(|| format!("engine '{}' is not installed or model files missing", template.engine))?;
    let handle = plugin
        .load_model(&template.engine)
        .await
        .map_err(|e| format!("load failed: {e:#}"))?;

    let mut failures: Vec<String> = Vec::new();
    let mut stopped = false;
    for (k, part_text) in parts.iter().enumerate() {
        if is_stop_requested() {
            stopped = true;
            let _ = app.emit("generation-progress", "STOP requested â€” aborting split retry.".to_string());
            break;
        }
        let part_path = chapter_dir.join(format!("chunk_{:04}_part{:02}.wav", chunk_index + 1, k + 1));
        if part_path.exists() {
            let _ = app.emit(
                "generation-progress",
                format!("Part {}/{} already on disk, reusing.", k + 1, parts.len()),
            );
            continue;
        }
        let mut request = template.request.clone();
        request.text = part_text.clone();
        request.output_path = part_path.to_string_lossy().to_string();
        let _ = app.emit(
            "generation-progress",
            format!("Synthesizing part {}/{} of chunk {}...", k + 1, parts.len(), chunk_index + 1),
        );
        if let Err(e) = plugin.synthesize(&handle, &request).await {
            let msg = format!("part {}/{}: {e:#}", k + 1, parts.len());
            let _ = app.emit(
                "generation-progress",
                format!(
                    "WARN: part {}/{} failed: {}",
                    k + 1,
                    parts.len(),
                    e.to_string().lines().next().unwrap_or(&e.to_string())
                ),
            );
            failures.push(msg);
        }
    }

    let _ = plugin.unload(&handle).await;

    let summary = if failures.is_empty() && !stopped {
        state.remove_failed(&chapter, chunk_index);
        if !state.is_done(&chapter, chunk_index) {
            state.mark_done(&chapter, chunk_index);
        }
        format!("chunk {} split into {} parts, all synthesized", chunk_index + 1, parts.len())
    } else {
        let err = if stopped {
            "stopped by user; successful parts kept on disk".to_string()
        } else {
            format!(
                "{} of {} parts failed: {}",
                failures.len(),
                parts.len(),
                failures.join(" | ")
            )
        };
        state.update_failed(&chapter, chunk_index, &text, &err);
        format!(
            "chunk {} split incomplete ({err}); run again to reuse the parts already on disk",
            chunk_index + 1
        )
    };
    state
        .save(&book_dir)
        .map_err(|e| format!("recovery save failed: {e:#}"))?;
    let _ = app.emit("generation-progress", format!("Split retry done: {summary}"));
    // Keep the registry in sync: drop the book once it has no pending work.
    update_registry_for_book(&book_dir, Some(&params.engine_id));
    Ok(summary)
}

/// Merge every chunk WAV of a chapter (including `_partNN` variants) into
/// the chapter MP3. On success the chapter is dropped from the recovery
/// state; when nothing is left to recover, `failed_chunks.json` is deleted.
/// The WAV files are kept on disk.
#[tauri::command]
pub fn merge_chapter_chunks(book_dir: PathBuf, chapter: String) -> Result<String, String> {
    let book_dir = resolve_output_path(&book_dir);
    let chapter_dir = book_dir.join(crate::utils::sanitize_filename(&chapter));
    let wavs = merger::collect_chapter_wavs(&chapter_dir);
    if wavs.is_empty() {
        return Err(format!(
            "no chunk WAVs found in {}",
            chapter_dir.display()
        ));
    }
    let ffmpeg = merger::find_ffmpeg().map_err(|e| format!("find ffmpeg: {e}"))?;
    let mp3_path = book_dir.join(format!(
        "{}.mp3",
        crate::utils::sanitize_filename(&chapter)
    ));
    merger::merge_wavs_to_mp3(&wavs, &mp3_path, &ffmpeg)
        .map_err(|e| format!("merge failed: {e:#}"))?;

    let mut state = recovery::RecoveryState::load(&book_dir)
        .map_err(|e| format!("recovery load failed: {e:#}"))?;
    state.clear_chapter(&chapter);
    if state.failed.is_empty() && state.done.is_empty() {
        RecoveryState::remove_file_if_empty(&book_dir, &state)
            .map_err(|e| format!("remove recovery file: {e:#}"))?;
    } else {
        state
            .save(&book_dir)
            .map_err(|e| format!("recovery save failed: {e:#}"))?;
    }
    // Keep the registry in sync: once the last chapter is merged the book
    // has no pending work and must disappear from the registry.
    update_registry_for_book(&book_dir, None);

    Ok(format!(
        "Merged {} chunk(s) into {}",
        wavs.len(),
        mp3_path.to_string_lossy()
    ))
}

/// Get a plugin from the registry, or create one on-the-fly if the model
/// files are on disk but the plugin wasn't registered at startup
/// (e.g. after a model download without app restart).
fn get_or_create_plugin(
    engine_id: &str,
    pm: &PluginManager,
) -> Option<Arc<dyn BaseTTSPlugin>> {
    if let Some(p) = pm.get_plugin(engine_id) {
        return Some(p);
    }
    let qwen_paths = plugin_manager::QwenPaths::from_app_data(&crate::config::paths::storage_dir());
    let qwen_plugin = crate::plugins::qwen3tts::QwenPlugin::new(qwen_paths, engine_id);
    if qwen_plugin.is_installed() {
        eprintln!("[commands] creating qwen plugin on-the-fly for {}", engine_id);
        return Some(Arc::new(qwen_plugin));
    }
    if engine_id.starts_with("Audio8") {
        let paths =
            plugin_manager::Audio8Paths::from_app_data(&crate::config::paths::storage_dir());
        let audio8_plugin = crate::plugins::audio8::Audio8Plugin::new(paths, engine_id);
        if audio8_plugin.is_installed() {
            eprintln!("[commands] creating audio8 plugin on-the-fly for {}", engine_id);
            return Some(Arc::new(audio8_plugin));
        }
    }
    if engine_id.starts_with("VoxCPM2") {
        let vox_paths = plugin_manager::VoxCpm2Paths::from_app_data(&crate::config::paths::storage_dir());
        let vox_plugin = crate::plugins::voxcpm2::VoxCpm2Plugin::new(vox_paths, engine_id);
        if vox_plugin.is_installed() {
            eprintln!("[commands] creating voxcpm2 plugin on-the-fly for {}", engine_id);
            return Some(Arc::new(vox_plugin));
        }
    }
    if engine_id.starts_with("ZONOS3") {
        let paths = plugin_manager::ZonosPaths::from_app_data(&crate::config::paths::storage_dir());
        let zonos_plugin = crate::plugins::zonos3::ZonosPlugin::new(paths, engine_id);
        if zonos_plugin.is_installed() {
            eprintln!("[commands] creating zonos3 plugin on-the-fly for {}", engine_id);
            return Some(Arc::new(zonos_plugin));
        }
    }
    if engine_id.starts_with("OuteTTS") {
        let oute_dir = crate::config::paths::models_dir().join("outetts");
        let oute_plugin = crate::plugins::outetts::OuteTTSPlugin::new(oute_dir, engine_id);
        if oute_plugin.is_installed() {
            eprintln!("[commands] creating outetts plugin on-the-fly for {}", engine_id);
            return Some(Arc::new(oute_plugin));
        }
    }
    None
}

#[tauri::command]
pub async fn synthesize_demo(
    engine_id: String,
    text: String,
    voice: Option<String>,
    language: Option<String>,
    speed: Option<f32>,
    output_wav: PathBuf,
    extra: Option<std::collections::HashMap<String, String>>,
    reference_audio: Option<String>,
    max_chars: Option<usize>,
    max_words: Option<usize>,
    pm: State<'_, Arc<PluginManager>>,
) -> Result<String, String> {
    let output_wav = resolve_output_path(&output_wav);
    let plugin = get_or_create_plugin(&engine_id, &pm)
        .ok_or_else(|| format!("engine '{}' is not installed or model files missing", engine_id))?;
    let handle = plugin
        .load_model(&engine_id)
        .await
        .map_err(|e| format!("load failed: {e:#}"))?;

    let defaults = plugin_manager::defaults_for(&engine_id);
    let effective_max_chars = max_chars.unwrap_or(defaults.chunk_max_chars as usize);
    let effective_max_words = max_words.unwrap_or(1000);
    let chunks = crate::chunker::chunk_text(
        &text,
        effective_max_words,
        effective_max_chars,
        language.as_deref(),
    );
    if chunks.is_empty() {
        return Err("empty text after chunking".to_string());
    }

    let temp_dir = output_wav
        .parent()
        .map(|p| p.join("_demo_chunks"))
        .unwrap_or_else(|| PathBuf::from("_demo_chunks"));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("create temp dir: {e}"))?;

    let mut chunk_wavs: Vec<PathBuf> = Vec::new();
    for (i, chunk_text) in chunks.iter().enumerate() {
        let chunk_path = temp_dir.join(format!("demo_chunk_{:04}.wav", i + 1));
        let mut req_extra = extra.clone().unwrap_or_default();
        if let Some(s) = speed {
            req_extra.insert("speed".to_string(), s.to_string());
        }
        let request = SynthesizeRequest {
            text: chunk_text.clone(),
            output_path: chunk_path.to_string_lossy().to_string(),
            reference_audio: reference_audio.clone(),
            language: language.clone(),
            voice: voice.clone(),
            extra: req_extra,
        };
        plugin
            .synthesize(&handle, &request)
            .await
            .map_err(|e| format!("demo synthesis failed on chunk {}: {e:#}", i + 1))?;
        chunk_wavs.push(chunk_path);
    }

    let _ = plugin.unload(&handle).await;

    if chunk_wavs.len() == 1 {
        std::fs::rename(&chunk_wavs[0], &output_wav)
            .map_err(|e| format!("rename demo wav: {e}"))?;
    } else {
        let ffmpeg = merger::find_ffmpeg().map_err(|e| format!("find ffmpeg: {e}"))?;
        merger::merge_wavs_to_wav(&chunk_wavs, &output_wav, &ffmpeg)
            .map_err(|e| format!("merge demo chunks: {e}"))?;
    }

    let _ = std::fs::remove_dir_all(&temp_dir);
    let abs = output_wav.canonicalize().unwrap_or(output_wav);
    Ok(abs.to_string_lossy().to_string())
}

/// Delete the per-chapter chunk WAV directories after a successful book
/// generation, mirroring the backup logic: delete only when there are NO
/// failed chunks; otherwise preserve everything and log which book and
/// which chapters failed (the data the Error Recovery tab uses).
fn cleanup_intermediate_chunks(out: &Path, delete_requested: bool, app: &AppHandle) {
    if !delete_requested {
        return;
    }
    let book = out
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| out.display().to_string());
    let has_failures = crate::recovery::RecoveryState::load(out)
        .map(|s| !s.failed.is_empty())
        .unwrap_or(false);
    if has_failures {
        let failed_chapters = crate::recovery::RecoveryState::load(out)
            .map(|s| {
                let mut v: Vec<String> = s.failed.keys().cloned().collect();
                v.sort();
                v.join(", ")
            })
            .unwrap_or_else(|_| "unknown".to_string());
        let _ = app.emit(
            "generation-progress",
            format!(
                "Cleanup skipped: failed chunks present in '{book}' (chapters: {failed_chapters}). Intermediate chunks preserved for Error Recovery."
            ),
        );
        return;
    }
    if let Ok(entries) = std::fs::read_dir(out) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(&p);
            }
        }
    }
    let _ = app.emit(
        "generation-progress",
        format!("Intermediate chunks deleted for '{book}' (no failed chunks)."),
    );
}

#[tauri::command]
pub async fn start_generation(
    engine_id: String,
    voice: Option<String>,
    language: Option<String>,
    speed: Option<f32>,
    epub_path: PathBuf,
    output_dir: PathBuf,
    max_words: usize,
    max_chars: Option<usize>,
    extra: Option<std::collections::HashMap<String, String>>,
    reference_audio: Option<String>,
    only_chapters: Option<Vec<String>>,
    delete_intermediate_chunks: Option<bool>,
    pm: State<'_, Arc<PluginManager>>,
    app: AppHandle,
) -> Result<usize, String> {
    let output_dir = resolve_output_path(&output_dir);
    // `speed` is part of the command contract (the frontend always sends
    // it) but no engine consumes it yet.
    let _ = speed;
    let _ = app.emit("generation-progress", format!("Loading engine {}...", engine_id));

    let plugin = get_or_create_plugin(&engine_id, &pm)
        .ok_or_else(|| format!("engine '{}' is not installed or model files missing", engine_id))?;

    let _handle = plugin
        .load_model(&engine_id)
        .await
        .map_err(|e| format!("load failed: {e:#}"))?;

    let _ = app.emit("generation-progress", format!("Model loaded: {}", engine_id));
    set_active_engine(Some(engine_id.clone()));

    // ffmpeg is optional: without it chapters are merged into WAV in pure Rust
    // instead of MP3 (see merger::merge_chapter).
    let ffmpeg = merger::find_ffmpeg().ok();
    let epub = epub_path.clone();
    let out = output_dir.clone();
    let app_for_task = app.clone();
    let extra_map = extra.unwrap_or_default();

    // A7: record this generation in the jobs history before starting.
    let source_path = epub_path.to_string_lossy().to_string();
    let (book_title, chapter_titles) = match crate::input::parse_document(&epub_path) {
        Ok(b) => (
            b.title.clone(),
            b.chapters.iter().map(|c| c.title.clone()).collect::<Vec<_>>(),
        ),
        Err(_) => (String::new(), Vec::new()),
    };
    let aurawrite_id = crate::aurawrite::aurawrite_book_id_for_path(&source_path);
    let ref_transcript = extra_map.get("ref_text").cloned();
    crate::history::note_generation_started(crate::history::GenerationSettings {
        book_dir: &output_dir,
        source_document: Some(&source_path),
        title: &book_title,
        engine_id: Some(&engine_id),
        voice: voice.as_deref(),
        language: language.as_deref(),
        reference_audio: reference_audio.as_deref(),
        reference_transcript: ref_transcript.as_deref(),
        params: extra_map.clone(),
        chapter_titles,
        aurawrite_book_id: aurawrite_id,
    });

    STOP_FLAG.store(false, Ordering::SeqCst);

    let max_chars_resolved = max_chars.unwrap_or(800);

    // A cast that names engines other than the book engine: every block goes to
    // the engine of its speaker, in reading order.
    if crate::direction::cast_uses_other_engine(&output_dir, &engine_id) {
        let epub_task = epub.clone();
        let out_task = out.clone();
        let ffmpeg_task = ffmpeg.clone();
        let book_engine_task = engine_id.clone();
        let voice_task = voice.clone();
        let lang_task = language.clone();
        let ref_audio_task = reference_audio.clone();
        let extra_task = extra_map.clone();
        let only_task = only_chapters.clone();

        let result = tokio::task::spawn_blocking(move || {
            let cb: Box<dyn FnMut(&str) + Send> = Box::new(move |msg: &str| {
                let _ = app_for_task.emit("generation-progress", msg.to_string());
            });
            let make = |id: &str| crate::plugin_manager::plugin_for_engine(id);
            crate::book_run::synthesize_book(crate::book_run::MixedRun {
                epub_path: &epub_task,
                output_dir: &out_task,
                max_words,
                max_chars: max_chars_resolved,
                ffmpeg: ffmpeg_task.as_deref(),
                book_engine: &book_engine_task,
                voice: voice_task.as_deref(),
                language: lang_task.as_deref(),
                reference_audio: ref_audio_task.as_deref(),
                extra: &extra_task,
                only: only_task.as_deref(),
                progress: Some(cb),
                make_plugin: &make,
            })
        })
        .await
        .map_err(|e| format!("synthesis task panicked: {e}"))?;

        let _ = app.emit("generation-complete", ());
        if result.is_ok() {
            cleanup_intermediate_chunks(&output_dir, delete_intermediate_chunks.unwrap_or(false), &app);
        }
        update_registry_for_book(&output_dir, Some(&engine_id));
        crate::history::sync_converted_from_disk(&output_dir);
        return result.map_err(|e| format!("book synthesis failed: {e:#}"));
    }

    // Qwen3-TTS path
    let qwen_any = plugin.as_any();
    if let Some(qwen_plugin) = qwen_any.downcast_ref::<crate::plugins::qwen3tts::QwenPlugin>() {
        let variant_name = qwen_plugin.variant_name.clone();
        let qwen_paths = qwen_plugin.paths.clone();
        let voice_task = voice.clone();
        let lang_task = language.clone();
        let ref_audio_task = reference_audio.clone();
        let extra_task = extra_map.clone();
        let only_task = only_chapters.clone();

        let result = tokio::task::spawn_blocking(move || {
            let q = crate::plugins::qwen3tts::QwenPlugin::new(qwen_paths, &variant_name);
            let cb: Box<dyn FnMut(&str) + Send> = Box::new(move |msg: &str| {
                let _ = app_for_task.emit("generation-progress", msg.to_string());
            });
            crate::plugins::qwen3tts::synthesize_book(
                &q, &epub, &out, max_words, max_chars_resolved, ffmpeg.as_deref(),
                voice_task.as_deref(),
                lang_task.as_deref(),
                ref_audio_task.as_deref(),
                only_task.as_deref(),
                &extra_task,
                Some(cb),
            )
        })
        .await
        .map_err(|e| format!("synthesis task panicked: {e}"))?;

        let _ = app.emit("generation-complete", ());
        if result.is_ok() {
            cleanup_intermediate_chunks(&output_dir, delete_intermediate_chunks.unwrap_or(false), &app);
        }
        // Keep the registry in sync: the book stays registered only while it
        // has pending recovery work (failed chunks or a pending merge).
        update_registry_for_book(&output_dir, Some(&engine_id));
        crate::history::sync_converted_from_disk(&output_dir);
        return result.map_err(|e| format!("book synthesis failed: {e:#}"));
    }

    // Audio8 path
    let audio8_any = plugin.as_any();
    if let Some(audio8_plugin) = audio8_any.downcast_ref::<crate::plugins::audio8::Audio8Plugin>() {
        let variant_name = audio8_plugin.variant_name.clone();
        let audio8_paths = audio8_plugin.paths.clone();
        let ref_audio_task = reference_audio.clone();
        let lang_task = language.clone();
        let extra_task = extra_map.clone();
        let only_task = only_chapters.clone();

        let result = tokio::task::spawn_blocking(move || {
            let p = crate::plugins::audio8::Audio8Plugin::new(audio8_paths, &variant_name);
            let cb: Box<dyn FnMut(&str) + Send> = Box::new(move |msg: &str| {
                let _ = app_for_task.emit("generation-progress", msg.to_string());
            });
            crate::plugins::audio8::synthesize_book(
                &p, &epub, &out, max_words, max_chars_resolved, ffmpeg.as_deref(),
                ref_audio_task.as_deref(),
                lang_task.as_deref(),
                only_task.as_deref(),
                &extra_task,
                Some(cb),
            )
        })
        .await
        .map_err(|e| format!("synthesis task panicked: {e}"))?;

        let _ = app.emit("generation-complete", ());
        if result.is_ok() {
            cleanup_intermediate_chunks(&output_dir, delete_intermediate_chunks.unwrap_or(false), &app);
        }
        update_registry_for_book(&output_dir, Some(&engine_id));
        crate::history::sync_converted_from_disk(&output_dir);
        return result.map_err(|e| format!("book synthesis failed: {e:#}"));
    }

    // VoxCPM2 path
    let vox_any = plugin.as_any();
    if let Some(vox_plugin) = vox_any.downcast_ref::<crate::plugins::voxcpm2::VoxCpm2Plugin>() {
        let variant_name = vox_plugin.variant_name.clone();
        let vox_paths = vox_plugin.paths.clone();
        let ref_audio_task = reference_audio.clone();
        let lang_task = language.clone();
        let extra_task = extra_map.clone();
        let only_task = only_chapters.clone();

        let result = tokio::task::spawn_blocking(move || {
            let p = crate::plugins::voxcpm2::VoxCpm2Plugin::new(vox_paths, &variant_name);
            let cb: Box<dyn FnMut(&str) + Send> = Box::new(move |msg: &str| {
                let _ = app_for_task.emit("generation-progress", msg.to_string());
            });
            crate::plugins::voxcpm2::synthesize_book(
                &p, &epub, &out, max_words, max_chars_resolved, ffmpeg.as_deref(),
                ref_audio_task.as_deref(),
                lang_task.as_deref(),
                only_task.as_deref(),
                &extra_task,
                Some(cb),
            )
        })
        .await
        .map_err(|e| format!("synthesis task panicked: {e}"))?;

        let _ = app.emit("generation-complete", ());
        if result.is_ok() {
            cleanup_intermediate_chunks(&output_dir, delete_intermediate_chunks.unwrap_or(false), &app);
        }
        // Keep the registry in sync: the book stays registered only while it
        // has pending recovery work (failed chunks or a pending merge).
        update_registry_for_book(&output_dir, Some(&engine_id));
        crate::history::sync_converted_from_disk(&output_dir);
        return result.map_err(|e| format!("book synthesis failed: {e:#}"));
    }

    // OuteTTS path
    let oute_any = plugin.as_any();
    if let Some(oute_plugin) = oute_any.downcast_ref::<crate::plugins::outetts::OuteTTSPlugin>() {
        let models_dir = oute_plugin.models_dir.clone();
        let variant_name = oute_plugin.variant_name.clone();
        let extra_task = extra_map.clone();
        let only_task = only_chapters.clone();
        // Not sent to the engine (OuteTTS detects the language itself): used only
        // to pick the splitting rules for this book.
        let lang_task = language.clone();

        let result = tokio::task::spawn_blocking(move || {
            let p = crate::plugins::outetts::OuteTTSPlugin::new(models_dir, &variant_name);
            let cb: Box<dyn FnMut(&str) + Send> = Box::new(move |msg: &str| {
                let _ = app_for_task.emit("generation-progress", msg.to_string());
            });
            crate::plugins::outetts::synthesize_book(
                &p, &epub, &out, max_words, max_chars_resolved, ffmpeg.as_deref(),
                lang_task.as_deref(),
                only_task.as_deref(),
                &extra_task,
                Some(cb),
            )
        })
        .await
        .map_err(|e| format!("synthesis task panicked: {e}"))?;

        let _ = app.emit("generation-complete", ());
        if result.is_ok() {
            cleanup_intermediate_chunks(&output_dir, delete_intermediate_chunks.unwrap_or(false), &app);
        }
        // Keep the registry in sync: the book stays registered only while it
        // has pending recovery work (failed chunks or a pending merge).
        update_registry_for_book(&output_dir, Some(&engine_id));
        crate::history::sync_converted_from_disk(&output_dir);
        return result.map_err(|e| format!("book synthesis failed: {e:#}"));
    }

    // ZONOS3-Mini path (official native server, kept loaded for the book)
    let zonos_any = plugin.as_any();
    if let Some(zonos_plugin) = zonos_any.downcast_ref::<crate::plugins::zonos3::ZonosPlugin>() {
        let variant_name = zonos_plugin.variant_name.clone();
        let zonos_paths = zonos_plugin.paths.clone();
        let voice_task = voice.clone();
        let lang_task = language.clone();
        let ref_audio_task = reference_audio.clone();
        let extra_task = extra_map.clone();
        let only_task = only_chapters.clone();

        let result = tokio::task::spawn_blocking(move || {
            let p = crate::plugins::zonos3::ZonosPlugin::new(zonos_paths, &variant_name);
            let cb: Box<dyn FnMut(&str) + Send> = Box::new(move |msg: &str| {
                let _ = app_for_task.emit("generation-progress", msg.to_string());
            });
            crate::plugins::zonos3::synthesize_book(
                &p, &epub, &out, max_words, max_chars_resolved, ffmpeg.as_deref(),
                voice_task.as_deref(),
                lang_task.as_deref(),
                ref_audio_task.as_deref(),
                only_task.as_deref(),
                &extra_task,
                Some(cb),
            )
        })
        .await
        .map_err(|e| format!("synthesis task panicked: {e}"))?;

        let _ = app.emit("generation-complete", ());
        if result.is_ok() {
            cleanup_intermediate_chunks(&output_dir, delete_intermediate_chunks.unwrap_or(false), &app);
        }
        update_registry_for_book(&output_dir, Some(&engine_id));
        crate::history::sync_converted_from_disk(&output_dir);
        return result.map_err(|e| format!("book synthesis failed: {e:#}"));
    }

    Err(format!("engine '{}' synthesis not yet implemented", engine_id))
}

fn resolve_output_path(path: &std::path::Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        crate::config::paths::audiobooks_dir().join(path)
    }
}

/// Whether the optional ZONOS3-Mini voice-design bundle is on disk.
#[tauri::command]
pub fn zonos_steer_installed() -> bool {
    let paths = plugin_manager::ZonosPaths::from_app_data(&crate::config::paths::storage_dir());
    crate::plugins::zonos3::ZonosPlugin::new(paths, "ZONOS3-Mini").steer_installed()
}

/// The voice-design controls the engine declares (`ui` block of
/// GET /v2/controls). Starts the engine once and releases it again.
#[tauri::command]
pub async fn zonos_voice_controls(
    engine_id: String,
    device: Option<String>,
) -> Result<serde_json::Value, String> {
    let paths = plugin_manager::ZonosPaths::from_app_data(&crate::config::paths::storage_dir());
    let plugin = crate::plugins::zonos3::ZonosPlugin::new(paths, &engine_id);
    let device = device.unwrap_or_else(|| "auto".to_string());
    tokio::task::spawn_blocking(move || plugin.voice_controls(&device))
        .await
        .map_err(|e| format!("controls task panicked: {e}"))?
        .map_err(|e| format!("cannot read the voice-design controls: {e:#}"))
}

#[tauri::command]
pub fn get_default_output_dir(kind: String) -> String {
    match kind.as_str() {
        "demo" => crate::config::paths::audiobooks_dir().join("Demo"),
        _ => crate::config::paths::audiobooks_dir(),
    }
    .to_string_lossy()
    .to_string()
}

/// Absolute path of the bundled `abg-cli` executable, so the AI Agents
/// panel can pre-fill the MCP configuration with the real location
/// instead of a placeholder. None when the CLI is not found (e.g. the
/// app runs unpacked).
#[tauri::command]
pub fn get_cli_exe_path() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let name = if cfg!(windows) { "abg-cli.exe" } else { "abg-cli" };
    // Installed layout: <install>/resources/cli/abg-cli[.exe]
    let bundled = dir.join("resources").join("cli").join(name);
    if bundled.exists() {
        return Some(bundled.to_string_lossy().to_string());
    }
    // Dev layout: target/debug|release/abg-cli[.exe] next to the app binary
    let sibling = dir.join(name);
    if sibling.exists() {
        return Some(sibling.to_string_lossy().to_string());
    }
    None
}

fn map_language_to_test_suffix(lang: Option<&str>) -> String {
    let l = match lang {
        Some(l) => l.trim(),
        None => return "en".to_string(),
    };
    if l.is_empty() {
        return "en".to_string();
    }
    let mapping: &[(&str, &str)] = &[
        ("zh-cn", "cn"), ("zh-CN", "cn"), ("chinese", "cn"),
        ("english", "en"), ("german", "de"), ("italian", "it"),
        ("portuguese", "pt"), ("spanish", "es"), ("japanese", "ja"),
        ("korean", "ko"), ("french", "fr"), ("russian", "ru"),
        ("auto", "en"),
        ("it", "it"), ("en", "en"), ("es", "es"), ("fr", "fr"),
        ("de", "de"), ("pt", "pt"), ("pl", "pl"), ("ru", "ru"),
        ("ja", "ja"), ("hu", "hu"), ("ko", "ko"), ("hi", "hi"),
        ("ar", "ar"), ("nl", "nl"), ("cs", "cs"), ("tr", "tr"),
    ];
    let lower = l.to_lowercase();
    for &(key, val) in mapping {
        if lower == key.to_lowercase() {
            return val.to_string();
        }
    }
    if l.contains('-') {
        let parts: Vec<&str> = l.splitn(2, '-').collect();
        for &p in &parts {
            for &(key, val) in mapping {
                if p.eq_ignore_ascii_case(key) {
                    return val.to_string();
                }
            }
        }
    }
    if lower.len() >= 2 {
        let prefix = &lower[..2];
        let prefix_map: &[(&str, &str)] = &[
            ("zh", "cn"), ("cn", "cn"), ("en", "en"), ("it", "it"),
            ("es", "es"), ("fr", "fr"), ("de", "de"), ("pt", "pt"),
            ("pl", "pl"), ("ru", "ru"), ("ja", "ja"), ("ko", "ko"),
        ];
        for &(key, val) in prefix_map {
            if prefix == key {
                return val.to_string();
            }
        }
    }
    "en".to_string()
}

fn find_test_files_dir() -> Option<PathBuf> {
    let candidates = [
        // Installed app: Tauri bundles test_files under resources/
        std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("resources").join("test_files"))),
        std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("test_files"))),
        std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("..").join("test_files"))),
        // Dev mode: test_files at project root
        std::env::current_dir().ok().map(|d| d.join("test_files")),
        std::env::current_dir().ok().map(|d| d.join("..").join("test_files")),
    ];
    for c in &candidates {
        if let Some(ref p) = c {
            if p.is_dir() {
                return Some(p.clone());
            }
        }
    }
    None
}

#[tauri::command]
pub fn get_test_epub(language: Option<String>) -> Result<PathBuf, String> {
    let suffix = map_language_to_test_suffix(language.as_deref());
    let dir = find_test_files_dir()
        .ok_or_else(|| "test_files directory not found".to_string())?;

    let primary = dir.join(format!("test_ebook_{}.epub", suffix));
    if primary.exists() {
        return Ok(primary);
    }

    let fallback = dir.join("test_ebook_en.epub");
    if fallback.exists() {
        return Ok(fallback);
    }

    Err(format!(
        "No test EPUB found in {} for lang suffix '{}' or fallback 'en'",
        dir.display(), suffix
    ))
}

#[tauri::command]
pub fn list_mp3s_in_dir(dir: String) -> Result<Vec<String>, String> {
    let abs = std::path::Path::new(&dir)
        .canonicalize()
        .map_err(|e| format!("cannot resolve '{}': {}", dir, e))?;
    if !abs.is_dir() {
        return Err(format!("'{}' is not a directory", abs.display()));
    }
    let mut mp3s: Vec<String> = std::fs::read_dir(&abs)
        .map_err(|e| format!("cannot read '{}': {}", abs.display(), e))?
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("mp3"))
                .unwrap_or(false)
        })
        .map(|e| e.path().to_string_lossy().to_string())
        .collect();
    mp3s.sort();
    Ok(mp3s)
}

fn detect_hardware_real() -> HardwareSummary {
    let hw = crate::wizard::detect_hardware_blocking();
    HardwareSummary {
        os: hw.os,
        arch: hw.arch,
        gpus: hw
            .gpus
            .into_iter()
            .map(|g| GpuInfo {
                vendor: g.vendor,
                model: g.model,
                vram_bytes: g.vram_bytes,
                backend: g.backend,
            })
            .collect(),
    }
}

#[tauri::command]
pub fn list_models(app: AppHandle) -> Vec<crate::model_manager::ModelListEntry> {
    crate::model_manager::list_models(&app)
}

#[tauri::command]
pub fn is_model_installed(name: String, app: AppHandle) -> bool {
    crate::model_manager::is_model_installed(&name, &app)
}

#[tauri::command]
pub async fn download_model(
    name: String,
    app: AppHandle,
) -> Result<crate::model_manager::ModelDownloadResult, String> {
    let result = crate::model_manager::download_model(&name, &app).await?;
    // Note: the plugin manager holds an Arc<PluginManager> in app state
    // and cannot be refreshed from inside an async command (would need
    // a Mutex). The next engine_status call after download will rescan
    // the disk and re-register the Kokoro plugin automatically.
    Ok(result)
}

#[tauri::command]
pub fn remove_model(
    name: String,
    app: AppHandle,
) -> Result<(), String> {
    crate::model_manager::remove_model(&name, &app)
}

#[tauri::command]
pub fn get_models_path() -> String {
    crate::config::paths::models_dir()
        .to_string_lossy()
        .to_string()
}

/// Live GPU devices with total/free memory, for the VRAM bar in the UI.
/// Probed via `llama-server --list-devices` (same ggml backends for all
/// engines, every GPU vendor). Empty vec when probing fails.
#[tauri::command(async)]
pub fn get_gpu_memory() -> Vec<crate::gpu_guard::GpuDevice> {
    crate::gpu_guard::gpu_devices().unwrap_or_default()
}

/// Current storage folder for heavy payloads (models, engines) and the
/// default one, so the frontend can show both.
#[tauri::command]
pub fn get_storage_dir() -> serde_json::Value {
    let current = crate::config::paths::storage_dir();
    let default = crate::config::paths::app_data_dir();
    serde_json::json!({
        "current": current.to_string_lossy(),
        "default": default.to_string_lossy(),
        "is_custom": current != default,
    })
}

/// Recursively copy a directory tree, then delete the source.
/// Used when the user asks to move existing files to the new storage
/// folder (rename does not work across drives on Windows).
fn move_dir_contents(src: &std::path::Path, dst: &std::path::Path) -> Result<u64, String> {
    let mut moved: u64 = 0;
    if !src.exists() {
        return Ok(0);
    }
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            std::fs::create_dir_all(&to).map_err(|e| e.to_string())?;
            moved += move_dir_contents(&from, &to)?;
        } else {
            if to.exists() {
                // Never overwrite a file that already exists at destination:
                // skip it and keep the source copy for manual resolution.
                eprintln!("[storage] skipping {} (already exists at destination)", from.display());
                continue;
            }
            std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
            std::fs::copy(&from, &to).map_err(|e| format!("copy {}: {e}", from.display()))?;
            std::fs::remove_file(&from).map_err(|e| e.to_string())?;
            moved += 1;
        }
    }
    // Remove the source dir if it is now empty (skipped files keep it).
    let _ = std::fs::remove_dir(src);
    Ok(moved)
}

/// Change the storage folder for heavy payloads (models, engines).
///
/// `path`: new folder, or `None` to reset to the default app data dir.
/// `move_existing`: when true, `models/` and `resources/` are moved from
/// the old location to the new one (files already present at destination
/// are never overwritten).
#[tauri::command]
pub fn set_storage_dir(path: Option<String>, move_existing: bool) -> Result<String, String> {
    let old_storage = crate::config::paths::storage_dir();
    let new_storage = match path.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => std::path::PathBuf::from(p),
        _ => crate::config::paths::app_data_dir(),
    };

    if new_storage == old_storage {
        return Ok(new_storage.to_string_lossy().to_string());
    }

    // Validate: create the folder and check it is writable.
    std::fs::create_dir_all(&new_storage)
        .map_err(|e| format!("cannot create {}: {e}", new_storage.display()))?;
    let probe = new_storage.join(".abg_write_test");
    std::fs::write(&probe, b"ok")
        .map_err(|e| format!("folder {} is not writable: {e}", new_storage.display()))?;
    let _ = std::fs::remove_file(&probe);

    if move_existing {
        for sub in ["models", "resources"] {
            let from = old_storage.join(sub);
            let to = new_storage.join(sub);
            let n = move_dir_contents(&from, &to)?;
            if n > 0 {
                eprintln!("[storage] moved {} file(s) from {} to {}", n, from.display(), to.display());
            }
        }
    }

    // Resetting to the default clears the override entirely.
    let default = crate::config::paths::app_data_dir();
    let override_value = if new_storage == default { None } else { Some(new_storage.clone()) };
    crate::config::paths::save_storage_override(override_value)
        .map_err(|e| format!("cannot save settings: {e}"))?;

    Ok(new_storage.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_book_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("commands_test_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn set_mtime(path: &Path, seconds_ago: u64) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(now - seconds_ago);
        if let Ok(f) = std::fs::File::options().write(true).open(path) {
            let _ = f.set_times(std::fs::FileTimes::new().set_modified(t));
        }
    }

    #[test]
    fn needs_merge_true_when_mp3_missing() {
        let book = temp_book_dir("merge_missing");
        let chapter_dir = book.join("Chapter_1");
        std::fs::create_dir_all(&chapter_dir).unwrap();
        std::fs::write(chapter_dir.join("chunk_0001.wav"), b"RIFF").unwrap();
        assert!(chapter_needs_merge(&book, "Chapter 1"));
        let _ = std::fs::remove_dir_all(&book);
    }

    #[test]
    fn needs_merge_false_when_mp3_newer_than_wavs() {
        let book = temp_book_dir("merge_up_to_date");
        let chapter_dir = book.join("Chapter_1");
        std::fs::create_dir_all(&chapter_dir).unwrap();
        let wav = chapter_dir.join("chunk_0001.wav");
        std::fs::write(&wav, b"RIFF").unwrap();
        set_mtime(&wav, 60);
        std::fs::write(book.join("Chapter_1.mp3"), b"ID3").unwrap();
        assert!(!chapter_needs_merge(&book, "Chapter 1"));
        let _ = std::fs::remove_dir_all(&book);
    }

    #[test]
    fn needs_merge_true_when_wav_newer_than_mp3() {
        let book = temp_book_dir("merge_stale");
        let chapter_dir = book.join("Chapter_1");
        std::fs::create_dir_all(&chapter_dir).unwrap();
        std::fs::write(book.join("Chapter_1.mp3"), b"ID3").unwrap();
        let wav = chapter_dir.join("chunk_0001.wav");
        std::fs::write(&wav, b"RIFF").unwrap();
        set_mtime(&wav, 10);
        set_mtime(&book.join("Chapter_1.mp3"), 120);
        assert!(chapter_needs_merge(&book, "Chapter 1"));
        let _ = std::fs::remove_dir_all(&book);
    }

    #[test]
    fn scan_includes_book_with_only_merge_pending() {
        let book = temp_book_dir("scan_merge_only");
        std::fs::create_dir_all(book.join("Chapter_1")).unwrap();
        std::fs::write(book.join("Chapter_1/chunk_0001.wav"), b"RIFF").unwrap();
        let mut state = recovery::RecoveryState::default();
        state.mark_done("Chapter 1", 0);
        state.save(&book).unwrap();

        let books = scan_recovery_books(book.clone());
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].chapters_with_errors.len(), 1);
        assert!(books[0].chapters_with_errors[0].needs_merge);
        assert_eq!(books[0].chapters_with_errors[0].failed_chunks, 0);
        let _ = std::fs::remove_dir_all(&book);
    }

    #[test]
    fn update_registry_keeps_book_with_failures_and_drops_finished_book() {
        // Point the registry at a temp file so the test never touches the
        // real app data dir.
        let reg = std::env::temp_dir().join(format!("update_registry_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&reg);
        std::env::set_var("ABG_TEST_REGISTRY", &reg);

        // Book with a failed chunk -> must stay registered.
        let failing = temp_book_dir("registry_failing");
        let mut state = recovery::RecoveryState::default();
        state.mark_failed("Chapter 1", 0, "some text", "boom");
        state.save(&failing).unwrap();
        update_registry_for_book(&failing, Some("VoxCPM2 F16"));
        let loaded = book_registry::load();
        // Paths are canonicalized on registration (Windows adds the \\?\ 
        // prefix), so compare by file name.
        let failing_name = failing.file_name().unwrap().to_string_lossy().into_owned();
        let rec = loaded
            .iter()
            .find(|r| r.book_dir.file_name().map(|n| n.to_string_lossy().into_owned()) == Some(failing_name.clone()))
            .expect("book with failures must be registered");
        assert_eq!(rec.engine_id.as_deref(), Some("VoxCPM2 F16"));

        // Book with all chunks done and MP3 fresh -> pending work gone, the
        // book must disappear from the registry.
        let finished = temp_book_dir("registry_finished");
        let chapter_dir = finished.join("Chapter_1");
        std::fs::create_dir_all(&chapter_dir).unwrap();
        let wav = chapter_dir.join("chunk_0001.wav");
        std::fs::write(&wav, b"RIFF").unwrap();
        set_mtime(&wav, 120);
        std::fs::write(finished.join("Chapter_1.mp3"), b"ID3").unwrap();
        let mut state = recovery::RecoveryState::default();
        state.mark_done("Chapter 1", 0);
        state.save(&finished).unwrap();
        update_registry_for_book(&finished, Some("VoxCPM2 F16"));
        let loaded = book_registry::load();
        let finished_name = finished.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            !loaded
                .iter()
                .any(|r| r.book_dir.file_name().map(|n| n.to_string_lossy().into_owned()) == Some(finished_name.clone()))
        );

        let _ = std::env::remove_var("ABG_TEST_REGISTRY");
        let _ = std::fs::remove_file(&reg);
        let _ = std::fs::remove_dir_all(&failing);
        let _ = std::fs::remove_dir_all(&finished);
    }
}
#[cfg(test)]
mod cli_error_tests {
    use super::is_cli_log_line;

    #[test]
    fn cli_log_lines_are_not_mistaken_for_the_error() {
        for log in [
            "[PluginManager] registering Audio8-TTS-Realistic Q8_0 (model files present)",
            "[commands] creating qwen plugin on-the-fly for X",
            "INFO starting abg-cli",
        ] {
            assert!(is_cli_log_line(log), "{log} is a log line");
        }
        assert!(!is_cli_log_line("Error: missing 'path'"));
        assert!(!is_cli_log_line("cannot read the book: file not found"));
    }
}

/// The library folder (books + voices toolbox), and the folders derived from it.
#[tauri::command]
pub fn get_library_dir() -> serde_json::Value {
    let lib = crate::config::paths::library_dir();
    serde_json::json!({
        "current": lib.as_ref().map(|p| p.to_string_lossy().to_string()),
        "books": crate::config::paths::audiobooks_dir().to_string_lossy().to_string(),
        "voices": crate::config::paths::reference_voices_dir().to_string_lossy().to_string(),
    })
}

/// Set (or clear, with an empty path) the library folder chosen by the user.
#[tauri::command]
pub fn set_library_dir(path: Option<String>) -> Result<serde_json::Value, String> {
    let dir = path
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    crate::config::paths::save_library_override(dir).map_err(|e| format!("cannot set the library folder: {e}"))?;
    Ok(get_library_dir())
}

/// Open a folder in the system file manager (the user's own disk, reachable).
#[tauri::command]
pub fn open_library_folder(path: Option<String>) -> Result<(), String> {
    let target = path
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| {
            crate::config::paths::library_dir()
                .unwrap_or_else(|| crate::config::paths::audiobooks_dir())
        });
    if !target.exists() {
        std::fs::create_dir_all(&target).map_err(|e| format!("cannot create {}: {e}", target.display()))?;
    }
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("explorer");
        c.arg(&target);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(&target);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&target);
        c
    };
    crate::utils::hide_console_window(&mut cmd);
    cmd.spawn().map_err(|e| format!("cannot open the folder: {e}"))?;
    Ok(())
}

/// Sessions of a book for the Assistant chat, newest first.
#[tauri::command]
pub fn assistant_sessions_list(book_key: String) -> Vec<serde_json::Value> {
    crate::assistant_store::list_sessions(&crate::assistant_store::book_key(&book_key))
}

/// Load one saved session (\"null\" when missing).
#[tauri::command]
pub fn assistant_session_load(book_key: String, session_id: String) -> Result<String, String> {
    let safe_id = sanitize_session_id(&session_id)?;
    let path = crate::assistant_store::session_path(&crate::assistant_store::book_key(&book_key), &safe_id);
    if !path.exists() {
        return Ok("null".into());
    }
    std::fs::read_to_string(&path).map_err(|e| format!("cannot read the session: {e}"))
}

/// Save one session as JSON (the frontend owns its shape).
#[tauri::command]
pub fn assistant_session_save(book_key: String, session_id: String, content: String) -> Result<(), String> {
    let safe_id = sanitize_session_id(&session_id)?;
    let key = crate::assistant_store::book_key(&book_key);
    let path = crate::assistant_store::session_path(&key, &safe_id);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, content).map_err(|e| format!("cannot save the session: {e}"))
}

/// Delete a session and its debug trace.
#[tauri::command]
pub fn assistant_session_delete(book_key: String, session_id: String) -> Result<(), String> {
    let safe_id = sanitize_session_id(&session_id)?;
    let key = crate::assistant_store::book_key(&book_key);
    let json = crate::assistant_store::session_path(&key, &safe_id);
    let log = crate::assistant_store::debug_path(&key, &safe_id);
    let _ = std::fs::remove_file(json);
    let _ = std::fs::remove_file(log);
    Ok(())
}

fn sanitize_session_id(id: &str) -> Result<String, String> {
    let clean: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if clean.is_empty() {
        return Err("invalid session id".into());
    }
    Ok(clean)
}

/// Append one line to the debug trace of a session (JSONL, app data folder).
#[tauri::command]
pub fn assistant_debug_append(book_key: String, session_id: String, line: String) -> Result<(), String> {
    let safe_id = sanitize_session_id(&session_id)?;
    let key = crate::assistant_store::book_key(&book_key);
    let path = crate::assistant_store::debug_path(&key, &safe_id);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("cannot open the debug trace: {e}"))?;
    writeln!(file, "{line}").map_err(|e| format!("cannot write the debug trace: {e}"))
}

/// The agent's register for a book, with the stale flag.
#[tauri::command]
pub fn assistant_register_load(book_key: String, book_dir: Option<String>) -> serde_json::Value {
    let key = crate::assistant_store::book_key(&book_key);
    let (text, stale) = match book_dir.filter(|d| !d.trim().is_empty()) {
        Some(dir) => crate::assistant_store::register_load(Path::new(&dir), &key),
        None => (String::new(), false),
    };
    serde_json::json!({ "text": text, "stale": stale })
}

/// Write the agent's register for a book and record the facts it was written against.
#[tauri::command]
pub fn assistant_register_save(
    book_key: String,
    book_dir: Option<String>,
    text: String,
) -> Result<(), String> {
    let key = crate::assistant_store::book_key(&book_key);
    let dir = book_dir
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "no book loaded".to_string())?;
    crate::assistant_store::register_save(&dir, &key, &text).map_err(|e| format!("{e:#}"))
}

/// Assign a voice proposal to its character: the user's choice. Writes the
/// voice, engine and reference on the character with voice_set_by=user and
/// leaves a notice for the Assistant chat; the chosen candidate is consumed.
#[tauri::command]
pub fn cast_use_candidate(
    book_dir: String,
    character_id: String,
    candidate_id: String,
    pm: State<'_, Arc<PluginManager>>,
) -> Result<serde_json::Value, String> {
    let dir = resolve_output_path(Path::new(&book_dir));
    let mut cast = crate::direction::load_cast(&dir).map_err(|e| format!("no cast for this book: {e:#}"))?;
    let Some(index) = cast.cast.iter().position(|m| m.id == character_id) else {
        return Err(format!("character '{character_id}' is not in the cast"));
    };
    let candidate = cast.cast[index]
        .candidates
        .as_ref()
        .and_then(|list| list.iter().find(|c| c.id == candidate_id).cloned())
        .ok_or_else(|| format!("proposal '{candidate_id}' is not under '{character_id}'"))?;
    {
        let member = &mut cast.cast[index];
        let old_engine = member.engine.clone();
        if let Some(engine) = candidate.engine.clone() {
            if old_engine.as_deref() != Some(engine.as_str()) {
                member.params = None;
            }
            member.engine = Some(engine);
        }
        member.voice = candidate.voice.clone();
        member.voice_ref = candidate.voice_ref.clone();
        member.reference_audio = candidate.reference_audio.clone();
        member.voice_set_by = Some("user".into());
        if let Some(list) = member.candidates.as_mut() {
            list.retain(|c| c.id != candidate_id);
            if list.is_empty() {
                member.candidates = None;
            }
        }
    }
    let ctx = cast_validation_context(&pm);
    let document = crate::direction::document_from(&cast, &[]);
    let report = crate::direction::validate(&document, &ctx);
    let errors: Vec<String> = report
        .errors
        .into_iter()
        .filter(|e| !e.contains("there are no marks"))
        .collect();
    if !errors.is_empty() {
        return Ok(serde_json::json!({ "ok": false, "errors": errors, "warnings": report.warnings }));
    }
    crate::direction::save_cast(&dir, &cast).map_err(|e| format!("cannot save the cast: {e:#}"))?;
    let member = &cast.cast[index];
    let name = member.name.clone().unwrap_or_else(|| character_id.clone());
    let engine_label = member.engine.clone().unwrap_or_default();
    let voice_label = member.voice.clone().unwrap_or_else(|| "reference".into());
    Ok(serde_json::json!({
        "ok": true,
        "errors": [],
        "warnings": report.warnings,
        "notice": format!(
            "The user chose the voice for '{name}': engine '{engine_label}', voice '{voice_label}'. Do not change it unless the user asks."
        ),
        "cast": cast.cast,
    }))
}

/// Remove one voice proposal from a character.
#[tauri::command]
pub fn cast_remove_candidate(
    book_dir: String,
    character_id: String,
    candidate_id: String,
) -> Result<serde_json::Value, String> {
    let dir = resolve_output_path(Path::new(&book_dir));
    let mut cast = crate::direction::load_cast(&dir).map_err(|e| format!("no cast for this book: {e:#}"))?;
    let Some(index) = cast.cast.iter().position(|m| m.id == character_id) else {
        return Err(format!("character '{character_id}' is not in the cast"));
    };
    let member = &mut cast.cast[index];
    if let Some(list) = member.candidates.as_mut() {
        list.retain(|c| c.id != candidate_id);
        if list.is_empty() {
            member.candidates = None;
        }
    }
    crate::direction::save_cast(&dir, &cast).map_err(|e| format!("cannot save the cast: {e:#}"))?;
    Ok(serde_json::json!({ "ok": true, "cast": cast.cast }))
}

/// Move a voice proposal from one character to another (drag and drop).
#[tauri::command]
pub fn cast_move_candidate(
    book_dir: String,
    from_character: String,
    candidate_id: String,
    to_character: String,
) -> Result<serde_json::Value, String> {
    if from_character == to_character {
        return Ok(serde_json::json!({ "ok": true }));
    }
    let dir = resolve_output_path(Path::new(&book_dir));
    let mut cast = crate::direction::load_cast(&dir).map_err(|e| format!("no cast for this book: {e:#}"))?;
    let Some(from_idx) = cast.cast.iter().position(|m| m.id == from_character) else {
        return Err(format!("character '{from_character}' is not in the cast"));
    };
    let Some(to_idx) = cast.cast.iter().position(|m| m.id == to_character) else {
        return Err(format!("character '{to_character}' is not in the cast"));
    };
    let moved = {
        let from = &mut cast.cast[from_idx];
        let mut moved = None;
        if let Some(list) = from.candidates.as_mut() {
            if let Some(pos) = list.iter().position(|c| c.id == candidate_id) {
                moved = Some(list.remove(pos));
            }
            if list.is_empty() {
                from.candidates = None;
            }
        }
        moved.ok_or_else(|| format!("proposal '{candidate_id}' is not under '{from_character}'"))?
    };
    let to = &mut cast.cast[to_idx];
    to.candidates.get_or_insert_with(Vec::new).push(moved);
    crate::direction::save_cast(&dir, &cast).map_err(|e| format!("cannot save the cast: {e:#}"))?;
    Ok(serde_json::json!({ "ok": true, "cast": cast.cast }))
}

/// Keep a voice proposal in the reusable archive (toolbox) for other characters.
#[tauri::command]
pub fn cast_keep_candidate(
    book_dir: String,
    character_id: String,
    candidate_id: String,
    name: Option<String>,
) -> Result<serde_json::Value, String> {
    let dir = resolve_output_path(Path::new(&book_dir));
    let cast = crate::direction::load_cast(&dir).map_err(|e| format!("no cast for this book: {e:#}"))?;
    let candidate = cast
        .cast
        .iter()
        .find(|m| m.id == character_id)
        .and_then(|m| m.candidates.as_ref())
        .and_then(|list| list.iter().find(|c| c.id == candidate_id).cloned())
        .ok_or_else(|| format!("proposal '{candidate_id}' is not under '{character_id}'"))?;
    let display = name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .or_else(|| candidate.note.clone())
        .unwrap_or_else(|| format!("{character_id}-{candidate_id}"));
    let archive_dir = crate::config::paths::reference_voices_dir();
    let installed: Vec<String> = candidate
        .engine
        .as_deref()
        .map(|e| plugin_manager::defaults_for(e).voices.into_iter().map(|v| v.id).collect())
        .unwrap_or_default();
    let needs_transcript = candidate
        .engine
        .as_deref()
        .map(|e| plugin_manager::defaults_for(e).needs_reference_transcript);
    let clip = candidate
        .reference_audio
        .as_deref()
        .map(Path::new);
    let new = crate::voice_archive::NewVoice {
        name: &display,
        description: candidate.note.as_deref(),
        engine_id: candidate.engine.as_deref(),
        language: None,
        voice: candidate.voice.as_deref(),
        reference_audio: clip,
        transcript: None,
        tags: &[],
        replace: true,
    };
    let (entry, report, _file) = crate::voice_archive::add(&archive_dir, new, &installed, needs_transcript)
        .map_err(|e| format!("cannot save the voice to the archive: {e:#}"))?;
    Ok(serde_json::json!({
        "ok": report.ok(),
        "id": entry.id,
        "errors": report.errors,
        "warnings": report.warnings,
    }))
}

/// The reusable voice archive (toolbox), for the Characters panel.
#[tauri::command]
pub fn voice_archive_list() -> serde_json::Value {
    let dir = crate::config::paths::reference_voices_dir();
    let archive = crate::voice_archive::load(&dir).unwrap_or_default();
    let voices: Vec<serde_json::Value> = archive
        .voices
        .iter()
        .map(|v| {
            serde_json::json!({
                "id": v.id,
                "name": v.name,
                "description": v.description,
                "engine_id": v.engine_id,
                "language": v.language,
                "voice": v.voice,
                "reference_audio": v.reference_audio,
            })
        })
        .collect();
    serde_json::json!({ "folder": dir.to_string_lossy().to_string(), "voices": voices })
}

/// Remove a voice from the reusable archive.
#[tauri::command]
pub fn voice_archive_remove(id: String) -> Result<serde_json::Value, String> {
    let dir = crate::config::paths::reference_voices_dir();
    let removed = crate::voice_archive::remove(&dir, &id).map_err(|e| format!("{e:#}"))?;
    Ok(serde_json::json!({ "ok": removed.is_some(), "removed": id }))
}
