//! ZONOS3-Mini engine (Zyphra), driven through the official native server.
//!
//! The runtime is Zyphra's own C++/ggml `zonos3-server`, compiled from
//! unmodified upstream sources and shipped inside the installer
//! (`resources/zonos3/`). No Python is involved at runtime.
//!
//! Why the HTTP server instead of the command line tool: `zonos3-cli` accepts
//! no sampling options (only `--max`, `--seed`, `--greedy`), so the
//! Configuration panel could not expose the model's own parameters.
//! `zonos3-server` accepts every official parameter per request (see
//! `servers/api/openapi.yaml`) and keeps the model loaded across the chunks of
//! a whole book.
//!
//! Facts verified on 2026-12-02 (see `engine_registry.json` → `engines.zonos3`):
//!   * `speaker_mode` must be `embedding`: the checkpoint default (`reference`)
//!     needs zac-encoder.gguf + ssl-teacher.gguf (5.5 GB) that we do not ship.
//!   * The official voices ship their `.embedding.npy`, so a preset voice only
//!     needs the server's own speaker id (`GET /v2/speakers`).
//!   * A user reference clip is uploaded as base64 audio and encoded by
//!     `spk-encoder.gguf`, which needs ffmpeg for mp3/ogg: we point
//!     `ZONOS3_FFMPEG` at the bundled ffmpeg.
//!   * The server applies the official soft limiter at -1 dBFS and writes
//!     44.1 kHz mono WAV.
//!   * No `gpu_guard`: measured 2.7x realtime on a Ryzen 7 5800X, so this
//!     engine may run on the CPU (Carlo's decision, 2026-12-02).

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::base_plugin::{BaseTTSPlugin, EngineHandle, SynthesizeRequest};
use crate::{chunker, merger, recovery};

const ENGINE_REGISTRY_JSON: &str = include_str!("../../../engine_registry.json");

/// Session id the server uses to scope uploaded speakers.
const APP_SESSION_ID: &str = "audiobook-generator";
/// How long we wait for the server to answer `/v2/capabilities`.
const READY_TIMEOUT: Duration = Duration::from_secs(240);
/// A chunk may take minutes on a slow CPU: be generous per request.
const GENERATION_TIMEOUT: Duration = Duration::from_secs(900);

fn registry() -> Value {
    serde_json::from_str::<Value>(ENGINE_REGISTRY_JSON).unwrap_or(Value::Null)
}

fn engine_entry() -> Value {
    registry()
        .get("engines")
        .and_then(|e| e.get("zonos3"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn exe_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    }
}

/// Official language labels, in the order the upstream registry lists them.
/// Nothing is hardcoded here: the list comes from `engine_registry.json`, which
/// mirrors `model/src/zonos3/registries/languages.json`.
pub fn official_languages() -> Vec<String> {
    engine_entry()
        .get("language_codes")
        .and_then(|l| l.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.get("label").and_then(|l| l.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Map a UI label ("Italian") to the official request code ("it").
///
/// `None` means "do not send a language": the book language is unknown (the UI
/// offers "Auto") or the label is not one Zyphra declares. The runtime rejects
/// unknown codes with a 400, so we never forward a label we cannot map.
pub fn language_code(label: Option<&str>) -> Option<String> {
    let label = label?.trim();
    if label.is_empty() || label.eq_ignore_ascii_case("auto") {
        return None;
    }
    let codes = engine_entry().get("language_codes")?.as_array()?.clone();
    codes.iter().find_map(|v| {
        let l = v.get("label")?.as_str()?;
        if l.eq_ignore_ascii_case(label) {
            v.get("code").and_then(|c| c.as_str()).map(str::to_string)
        } else {
            None
        }
    })
}

/// The official voices declared by the registry: (id, display name, language,
/// clip file name).
pub fn voices() -> Vec<(String, String, String, String)> {
    engine_entry()
        .get("voices_bundle")
        .and_then(|b| b.get("voices"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    Some((
                        v.get("id")?.as_str()?.to_string(),
                        v.get("display_name")?.as_str()?.to_string(),
                        v.get("language")?.as_str()?.to_string(),
                        v.get("clip_file")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Files the engine needs on disk (backbone + decoder + speaker encoder).
fn registry_filenames() -> (String, String, String) {
    let entry = engine_entry();
    let backbone = entry
        .pointer("/variants/0/files/0/filename_template")
        .and_then(|v| v.as_str())
        .unwrap_or("backbone-ptq.gguf")
        .to_string();
    let shared: Vec<String> = entry
        .get("shared_files")
        .and_then(|s| s.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|f| f.get("filename").and_then(|n| n.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let decoder = shared
        .iter()
        .find(|f| f.starts_with("zac-"))
        .cloned()
        .unwrap_or_else(|| "zac-keep2.gguf".to_string());
    let spk = shared
        .iter()
        .find(|f| f.starts_with("spk-"))
        .cloned()
        .unwrap_or_else(|| "spk-encoder.gguf".to_string());
    (backbone, decoder, spk)
}

#[derive(Debug, Clone)]
pub struct ZonosPaths {
    pub models_dir: PathBuf,
    pub voices_dir: PathBuf,
}

impl ZonosPaths {
    pub fn from_app_data(app_data: &Path) -> Self {
        let models_dir = app_data.join("models").join("zonos3");
        let voices_dir = models_dir.join("voices");
        Self {
            models_dir,
            voices_dir,
        }
    }
}

/// One running instance of the official server.
pub struct ServerHandle {
    pub base_url: String,
    token: String,
    child: Mutex<Child>,
    /// The backend the server announced on startup (`CUDA0 | NVIDIA ...`, `CPU | ...`).
    device: Mutex<String>,
    /// Voice-design controls declared by the loaded bundle (`GET /v2/controls`),
    /// fetched once per server so validation costs nothing per chunk.
    controls: Mutex<Option<Value>>,
}

impl ServerHandle {
    /// What the engine really runs on, as printed by the server itself.
    pub fn device(&self) -> String {
        self.device.lock().map(|d| d.clone()).unwrap_or_default()
    }

    fn agent(&self, timeout: Duration) -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
            .build()
            .into()
    }

    fn get(&self, path: &str, timeout: Duration) -> Result<Value> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .agent(timeout)
            .get(&url)
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("X-TTS-Session-ID", APP_SESSION_ID)
            .call()
            .with_context(|| format!("GET {path} failed"))?;
        let status = resp.status();
        let text = resp.into_body().read_to_string().unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!("GET {path} returned {status}: {text}");
        }
        serde_json::from_str(&text).with_context(|| format!("GET {path}: invalid JSON"))
    }

    fn post_json(&self, path: &str, body: &Value, timeout: Duration) -> Result<Vec<u8>> {
        let url = format!("{}{}", self.base_url, path);
        let payload = serde_json::to_string(body)?;
        let resp = self
            .agent(timeout)
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("X-TTS-Session-ID", APP_SESSION_ID)
            .send(payload.as_str())
            .with_context(|| format!("POST {path} failed"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.into_body().read_to_string().unwrap_or_default();
            anyhow::bail!("POST {path} returned {status}: {text}");
        }
        let mut buf = resp.into_body().read_to_vec().context("failed to read the response body")?;
        Ok(std::mem::take(&mut buf))
    }

    /// The voice-design controls the loaded bundle declares, fetched once and
    /// cached. The engine is already running here, so this is a plain HTTP GET.
    fn controls(&self) -> Result<Value> {
        if let Ok(guard) = self.controls.lock() {
            if let Some(cached) = guard.as_ref() {
                return Ok(cached.clone());
            }
        }
        let raw = self
            .get("/v2/controls", Duration::from_secs(30))
            .context("the engine did not return its voice-design controls")?;
        let ui = raw.get("ui").cloned().unwrap_or(raw);
        if let Ok(mut guard) = self.controls.lock() {
            *guard = Some(ui.clone());
        }
        Ok(ui)
    }

    pub fn stop(&self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct ZonosPlugin {
    pub paths: ZonosPaths,
    pub variant_name: String,
    server: Mutex<Option<Arc<ServerHandle>>>,
    /// Voice key -> server speaker id (presets by clip file, clips by path).
    speakers: Mutex<HashMap<String, String>>,
    current: Mutex<Option<String>>,
}

impl ZonosPlugin {
    pub fn new(paths: ZonosPaths, variant_name: &str) -> Self {
        Self {
            paths,
            variant_name: variant_name.to_string(),
            server: Mutex::new(None),
            speakers: Mutex::new(HashMap::new()),
            current: Mutex::new(None),
        }
    }

    fn find_binary(stem: &str) -> Result<PathBuf> {
        let name = exe_name(stem);
        crate::sidecars::sidecar_binary("zonos3", &name).ok_or_else(|| {
            anyhow::anyhow!(
                "{stem} not found. It ships inside the installer; reinstall the app or, for development, \
                 place it in resources/zonos3/."
            )
        })
    }

    pub fn resolve_backbone(&self) -> Result<PathBuf> {
        let (backbone, _, _) = registry_filenames();
        let path = self.paths.models_dir.join(&backbone);
        if path.exists() {
            Ok(path)
        } else {
            anyhow::bail!(
                "{} not found in {}. Download ZONOS3-Mini from the Models panel.",
                backbone,
                self.paths.models_dir.display()
            )
        }
    }

    fn resolve_decoder(&self) -> Result<PathBuf> {
        let (_, decoder, _) = registry_filenames();
        let path = self.paths.models_dir.join(&decoder);
        if path.exists() {
            Ok(path)
        } else {
            anyhow::bail!(
                "{} not found in {}. Download ZONOS3-Mini from the Models panel.",
                decoder,
                self.paths.models_dir.display()
            )
        }
    }

    fn resolve_speaker_encoder(&self) -> Option<PathBuf> {
        let (_, _, spk) = registry_filenames();
        let path = self.paths.models_dir.join(&spk);
        path.exists().then_some(path)
    }

    fn resolve_steer(&self) -> Option<PathBuf> {
        let path = self.paths.models_dir.join("steer.gguf");
        path.exists().then_some(path)
    }

    /// Start the official server on a free port. `device` is `auto`, `gpu` or
    /// `cpu`; `auto` passes `--gpu`, which uses a discrete GPU, then an
    /// integrated one, then falls back to the CPU by itself.
    fn start_server(&self, device: &str) -> Result<Arc<ServerHandle>> {
        let backbone = self.resolve_backbone()?;
        let decoder = self.resolve_decoder()?;
        let server_bin = Self::find_binary("zonos3-server")?;
        let bin_dir = server_bin
            .parent()
            .ok_or_else(|| anyhow::anyhow!("cannot get the parent of zonos3-server"))?
            .to_path_buf();

        let port = free_port()?;
        let token = format!("abg{}", std::process::id());
        let log_path = self.paths.models_dir.join("zonos3-server.log");

        let mut cmd = Command::new(&server_bin);
        crate::utils::hide_console_window(&mut cmd);
        cmd.arg(&backbone);
        cmd.arg("--zac").arg(&decoder);
        match device {
            "cpu" => {
                cmd.arg("--cpu");
            }
            _ => {
                cmd.arg("--gpu");
            }
        }
        cmd.arg("--host").arg("127.0.0.1");
        cmd.arg("--port").arg(port.to_string());
        if self.paths.voices_dir.exists() {
            cmd.arg("--tts-default-voices-dir").arg(&self.paths.voices_dir);
        }
        if let Some(spk) = self.resolve_speaker_encoder() {
            cmd.arg("--spk-encoder").arg(spk);
        }
        if let Some(steer) = self.resolve_steer() {
            cmd.arg("--steer").arg(steer);
        }

        // The server decodes reference clips with ffmpeg: use ours.
        let mut path_dirs = vec![bin_dir];
        if let Some(cuda_dir) = crate::sidecars::sidecar_dir("cuda-shared") {
            path_dirs.push(cuda_dir);
        }
        if let Some(ffmpeg_dir) = crate::sidecars::sidecar_dir("ffmpeg") {
            let ffmpeg = ffmpeg_dir.join(exe_name("ffmpeg"));
            if ffmpeg.exists() {
                cmd.env("ZONOS3_FFMPEG", ffmpeg);
            }
        }
        crate::sidecars::apply_loader_path(&mut cmd, &path_dirs);
        cmd.env("ZONOS3_ACCESS_TOKEN", &token);
        cmd.stdin(Stdio::null());
        let log = std::fs::File::create(&log_path)
            .with_context(|| format!("cannot create {}", log_path.display()))?;
        let log_err = log.try_clone()?;
        cmd.stdout(Stdio::from(log));
        cmd.stderr(Stdio::from(log_err));

        info!("starting zonos3-server on 127.0.0.1:{port} (device: {device})");
        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {}", server_bin.display()))?;
        crate::job_object::assign_child(&child);

        let handle = ServerHandle {
            base_url: format!("http://127.0.0.1:{port}"),
            token,
            child: Mutex::new(child),
            device: Mutex::new(String::new()),
            controls: Mutex::new(None),
        };

        // Wait for /v2/capabilities; a 0.66 GB backbone needs a moment.
        let start = Instant::now();
        loop {
            if start.elapsed() > READY_TIMEOUT {
                let tail = read_log_tail(&log_path, 40);
                handle.stop();
                anyhow::bail!("zonos3-server did not become ready in time:\n{tail}");
            }
            let exited = handle
                .child
                .lock()
                .map(|mut c| matches!(c.try_wait(), Ok(Some(_))))
                .unwrap_or(false);
            if exited {
                let tail = read_log_tail(&log_path, 40);
                anyhow::bail!("zonos3-server exited during startup:\n{tail}");
            }
            match handle.get("/v2/capabilities", Duration::from_secs(5)) {
                Ok(_) => break,
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
        let device_line = read_backend_line(&log_path).unwrap_or_else(|| device.to_string());
        info!("zonos3-server ready: {device_line}");
        if let Ok(mut d) = handle.device.lock() {
            *d = device_line;
        }
        Ok(Arc::new(handle))
    }

    fn ensure_server(&self, device: &str) -> Result<Arc<ServerHandle>> {
        let mut guard = self
            .server
            .lock()
            .map_err(|_| anyhow::anyhow!("zonos3 server lock poisoned"))?;
        if let Some(handle) = guard.as_ref() {
            return Ok(Arc::clone(handle));
        }
        let handle = self.start_server(device)?;
        *guard = Some(Arc::clone(&handle));
        Ok(handle)
    }

    pub fn stop_server(&self) {
        if let Ok(mut guard) = self.server.lock() {
            if let Some(handle) = guard.take() {
                handle.stop();
            }
        }
        if let Ok(mut speakers) = self.speakers.lock() {
            speakers.clear();
        }
    }

    /// Server speaker id for the request: an official preset voice (identified
    /// by its clip file on disk) or a user reference clip encoded on the fly.
    fn speaker_id(&self, handle: &ServerHandle, request: &SynthesizeRequest) -> Result<Option<String>> {
        let key = if let Some(reference) = request.reference_audio.as_ref().filter(|p| !p.is_empty()) {
            format!("clip:{reference}")
        } else if let Some(voice) = request.voice.as_ref().filter(|v| !v.is_empty()) {
            format!("preset:{voice}")
        } else {
            return Ok(None);
        };

        if let Some(cached) = self
            .speakers
            .lock()
            .ok()
            .and_then(|m| m.get(&key).cloned())
        {
            return Ok(Some(cached));
        }

        let id = if let Some(reference) = request.reference_audio.as_ref().filter(|p| !p.is_empty()) {
            let bytes = std::fs::read(reference)
                .with_context(|| format!("cannot read the reference audio {reference}"))?;
            let encoded = base64_encode(&bytes);
            let body = json!({
                "speaker_audio_base64": encoded,
                "label": Path::new(reference)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("reference"),
            });
            let raw = handle.post_json("/v2/speakers", &body, Duration::from_secs(300))?;
            speaker_id_from_json(&raw)?
        } else {
            let voice = request.voice.clone().unwrap_or_default();
            self.preset_speaker_id(handle, &voice)?
        };

        if let Ok(mut map) = self.speakers.lock() {
            map.insert(key, id.clone());
        }
        Ok(Some(id))
    }

    /// Ask the server for its own id of an official voice, matched on the clip
    /// file name the downloader placed in the voices folder.
    fn preset_speaker_id(&self, handle: &ServerHandle, voice: &str) -> Result<String> {
        let declared = voices();
        let entry = declared.iter().find(|(id, ..)| id == voice);
        let clip_file = entry.map(|(_, _, _, clip)| clip.clone());
        let display = entry.map(|(_, name, ..)| name.clone()).unwrap_or_else(|| voice.to_string());

        let list = handle.get("/v2/speakers", Duration::from_secs(60))?;
        let items: Vec<Value> = match &list {
            Value::Array(arr) => arr.clone(),
            other => other
                .get("speakers")
                .and_then(|s| s.as_array())
                .cloned()
                .unwrap_or_default(),
        };
        for item in &items {
            let original = item.get("original_name").and_then(|v| v.as_str()).unwrap_or("");
            let label = item.get("label").and_then(|v| v.as_str()).unwrap_or("");
            let file_match = clip_file
                .as_deref()
                .map(|clip| original == clip || original.ends_with(clip))
                .unwrap_or(false);
            if file_match || label == display {
                if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                    return Ok(id.to_string());
                }
            }
        }
        anyhow::bail!(
            "the voice '{display}' is not available to the engine. Download the official voices from the \
             Models panel, or pick another voice."
        )
    }

    /// Read the voice-design controls the engine declares. Starts the engine
    /// once (a few seconds) and releases it again when it was not already up.
    pub fn voice_controls(&self, device: &str) -> Result<Value> {
        let was_running = self
            .server
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        let handle = self.ensure_server(device)?;
        let result = handle.controls();
        if !was_running {
            self.stop_server();
        }
        result
    }

    /// Whether the optional voice-design bundle is on disk.
    pub fn steer_installed(&self) -> bool {
        self.resolve_steer().is_some()
    }

    /// Turn the voice-design payload into the `controls` object the server
    /// takes, rejecting what it cannot honour: a cursor it does not declare, a
    /// dose outside the range the bundle declares, or any dose without the
    /// bundle. The caller is often an agent that cannot listen to the result,
    /// so every rejection names what is accepted.
    ///
    /// The translation is the upstream one (`studio/src/state/engine.ts`):
    /// the panel shows short cursor ids (`gender`, `pitch`, `sad`), the server
    /// wants the raw direction names (`identity.gender`, `mood.*`). A positive
    /// dose goes through `map["+"]`, a negative one through `map["-"]` scaled
    /// by its magnitude. `span_only` cursors only exist inside a line, so they
    /// are dropped from a global dose.
    fn resolve_steer_doses(
        &self,
        handle: &ServerHandle,
        extra: &HashMap<String, String>,
    ) -> Result<Option<Value>> {
        let Some(raw) = extra.get("steer").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if !self.steer_installed() {
            anyhow::bail!(
                "voice design is not available: the ZONOS3-Mini voice-design bundle (steer.gguf) \
                 is not installed; download \"ZONOS3-Mini voice design\" in the Models panel first"
            );
        }
        let payload: Value = serde_json::from_str(raw).with_context(|| {
            format!(
                "steer must be a JSON object of cursor id -> number, e.g. {{\"gender\": 2}}; got: {raw}"
            )
        })?;
        let Some(obj) = payload.as_object() else {
            anyhow::bail!(
                "steer must be a JSON object of cursor id -> number, e.g. {{\"gender\": 2}}; got: {raw}"
            );
        };
        if obj.is_empty() {
            return Ok(None);
        }
        let ui = handle.controls()?;
        let doses = doses_from_ui(&ui, obj)?;
        if doses.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            return Ok(None);
        }
        Ok(Some(doses))
    }

    fn build_body(&self, request: &SynthesizeRequest, speaker_id: Option<&str>) -> Value {
        let mut body = json!({
            "text": request.text,
            "stream": false,
            "format": "wav",
            "speaker_mode": "embedding",
        });
        if let Some(code) = language_code(request.language.as_deref()) {
            body["language"] = Value::String(code);
        }
        if let Some(id) = speaker_id {
            body["speaker_embedding_id"] = Value::String(id.to_string());
        }

        // Every sampling/limit value comes from the registry entry, which
        // mirrors Zyphra's own generation.json / openapi.yaml. Nothing is
        // defaulted here: an absent key means "the runtime's own default".
        let params = engine_entry()
            .get("parameters")
            .and_then(|p| p.as_object())
            .cloned()
            .unwrap_or_default();
        for (name, spec) in params {
            // The three condition scalars travel inside `condition_values`, not
            // as top-level request fields, so the engine's schema stays valid.
            if matches!(name.as_str(), "loudness" | "fmax" | "speaking_rate") {
                continue;
            }
            let Some(raw) = request.extra.get(&name) else { continue };
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let kind = spec.get("type").and_then(|t| t.as_str()).unwrap_or("string");
            let field = spec
                .get("api_field")
                .and_then(|f| f.as_str())
                .unwrap_or(name.as_str());
            match kind {
                "int" => {
                    // -1 means "random" for the seed: the server wants null.
                    if field == "seed" && raw == "-1" {
                        body[field] = Value::Null;
                    } else if let Ok(v) = raw.parse::<i64>() {
                        body[field] = json!(v);
                    } else {
                        warn!("zonos3: ignoring '{name}' = '{raw}' (not an integer)");
                    }
                }
                "float" => {
                    if let Ok(v) = raw.parse::<f64>() {
                        body[field] = json!(v);
                    } else {
                        warn!("zonos3: ignoring '{name}' = '{raw}' (not a number)");
                    }
                }
                "bool" => {
                    let v = matches!(raw.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on");
                    body[field] = json!(v);
                }
                _ => {
                    body[field] = Value::String(raw.to_string());
                }
            }
        }
        // Prosody conditions: always sent, never left to the model's own
        // decision per block. `condition_values` lets the engine map the values
        // to its own buckets, so a checkpoint with different edges still works.
        if let Some(conditions) = condition_values(&request.extra) {
            body["condition_values"] = conditions;
        }
        // Voice-design doses chosen in the Configuration panel, if any.
        if let Some(raw) = request.extra.get("steer") {
            match serde_json::from_str::<Value>(raw) {
                Ok(value) if value.is_object() && value.as_object().map(|o| !o.is_empty()).unwrap_or(false) => {
                    body["controls"] = value;
                }
                Ok(_) => {}
                Err(e) => warn!("zonos3: ignoring malformed steer payload: {e}"),
            }
        }
        body
    }

    fn generate_chunk(&self, handle: &ServerHandle, request: &SynthesizeRequest) -> Result<()> {
        let output_path = Path::new(&request.output_path);
        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let speaker = self.speaker_id(handle, request)?;
        let body = self.build_body(request, speaker.as_deref());
        let bytes = handle.post_json("/v2/generate", &body, GENERATION_TIMEOUT)?;
        if bytes.len() < 44 || &bytes[0..4] != b"RIFF" {
            anyhow::bail!(
                "zonos3-server returned {} bytes that are not a WAV file",
                bytes.len()
            );
        }
        std::fs::write(output_path, &bytes)
            .with_context(|| format!("cannot write {}", output_path.display()))?;
        if crate::audio_check::wav_duration_seconds(output_path).unwrap_or(0.0) <= 0.0 {
            anyhow::bail!("zonos3-server wrote an empty WAV file");
        }
        Ok(())
    }
}

/// Translate the voice-design cursors shown by the panel/CLI into the raw
/// `controls` object `/v2/generate` takes, following the upstream studio:
/// positive dose -> `map["+"]`, negative dose -> `map["-"]` scaled by its
/// magnitude, mapped directions accumulate. Ids, ranges and safe ranges all
/// come from the bundle via `GET /v2/controls`; nothing is hardcoded here.
fn doses_from_ui(
    ui: &Value,
    payload: &serde_json::Map<String, Value>,
) -> Result<Value> {
    let mut entries: Vec<&Value> = Vec::new();
    for key in ["controls", "accents"] {
        if let Some(list) = ui.get(key).and_then(|l| l.as_array()) {
            entries.extend(list.iter());
        }
    }
    let declared: Vec<&str> = entries
        .iter()
        .filter_map(|e| e.get("id").and_then(|i| i.as_str()))
        .collect();

    let mut doses = serde_json::Map::new();
    for (id, value) in payload {
        let Some(entry) = entries
            .iter()
            .find(|e| e.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
        else {
            anyhow::bail!(
                "voice-design cursor '{id}' does not exist; the engine declares: {}",
                declared.join(", ")
            );
        };
        let Some(dose) = value.as_f64() else {
            anyhow::bail!("voice-design cursor '{id}' must be a number, got {value}");
        };
        let range = entry.get("range").and_then(|r| r.as_array());
        let bounds = range.and_then(|r| {
            Some((
                r.first()?.as_f64()?,
                r.get(1)?.as_f64()?,
            ))
        });
        if let Some((lo, hi)) = bounds {
            if dose < lo || dose > hi {
                let safe = entry
                    .get("safe")
                    .and_then(|s| s.as_array())
                    .map(|s| {
                        format!(
                            " (tested-safe {}..{})",
                            s.first().map(|v| v.to_string()).unwrap_or_default(),
                            s.get(1).map(|v| v.to_string()).unwrap_or_default()
                        )
                    })
                    .unwrap_or_default();
                anyhow::bail!(
                    "voice-design cursor '{id}' = {dose} is out of range: the engine declares \
                     {lo}..{hi}{safe}. Values outside that range are rejected because their \
                     effect cannot be predicted without listening"
                );
            }
        }
        if entry.get("span_only").and_then(|s| s.as_bool()).unwrap_or(false) {
            warn!("zonos3: cursor '{id}' only applies inside a line (span control); ignored");
            continue;
        }
        let map = entry.get("map").and_then(|m| m.as_object());
        let branch: Option<&Value> = match map {
            Some(m) if m.contains_key("+") || m.contains_key("-") => {
                if dose > 0.0 {
                    m.get("+")
                } else if dose < 0.0 {
                    m.get("-")
                } else {
                    None
                }
            }
            // Accents declare the mapping directly, with no sign split.
            _ => entry.get("map"),
        };
        let scale = dose.abs();
        match branch.and_then(|b| b.as_object()) {
            Some(directions) => {
                for (name, weight) in directions {
                    let weight = weight.as_f64().unwrap_or(0.0);
                    let current = doses
                        .get(name)
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0);
                    let total = ((current + weight * scale) * 1e4).round() / 1e4;
                    doses.insert(name.clone(), json!(total));
                }
            }
            None if dose != 0.0 => {
                anyhow::bail!(
                    "voice-design cursor '{id}' declares no mapping to a direction the engine knows"
                );
            }
            None => {}
        }
    }
    doses.retain(|_, v| v.as_f64().map(|n| n != 0.0).unwrap_or(false));
    Ok(Value::Object(doses))
}

/// Turn a mark's direction into the `steer` payload the plugin expects: the
/// short cursor ids the engine declares, which are translated to the raw
/// direction names right before the request.
fn direction_payload(direction: &crate::direction::Direction) -> Option<String> {
    let mut payload = serde_json::Map::new();
    if let Some(controls) = direction.controls.as_ref() {
        for (name, value) in controls {
            payload.insert(name.clone(), value.clone());
        }
    }
    if let Some(accents) = direction.accents.as_ref() {
        for (name, value) in accents {
            payload.insert(name.clone(), value.clone());
        }
    }
    if payload.is_empty() {
        return None;
    }
    Some(serde_json::Value::Object(payload).to_string())
}

/// Drop blocks that would carry no words. The chunker can leave a closing quote
/// alone at the end of a sentence; a one-character block reaches the engine and
/// comes back as seconds of noise, which then trips the rate guard. The
/// punctuation joins its neighbour instead, so nothing is lost.
fn squash_silent_chunks(chunks: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut carry = String::new();
    for chunk in chunks {
        if chunk.chars().any(|c| c.is_alphanumeric()) {
            if carry.is_empty() {
                out.push(chunk);
            } else {
                out.push(format!("{carry}{chunk}"));
                carry.clear();
            }
        } else {
            match out.last_mut() {
                Some(previous) => previous.push_str(&chunk),
                None => carry.push_str(&chunk),
            }
        }
    }
    if !carry.is_empty() {
        match out.last_mut() {
            Some(previous) => previous.push_str(&carry),
            None => out.push(carry),
        }
    }
    out
}

/// The engine's own numbers, read from the registry: frame rate, the frame
/// ceiling of `max_tokens`, the silence prefill and the pinned speaking rate.
struct FrameBudget {
    frame_hz: f64,
    ceiling: u32,
    prefill: u32,
    bytes_per_second: f64,
}

impl FrameBudget {
    fn from_registry() -> Self {
        let entry = engine_entry();
        let frame_hz = entry
            .get("frame_rate_hz")
            .and_then(|v| v.as_f64())
            .unwrap_or(15.0);
        let ceiling = entry
            .get("parameters")
            .and_then(|p| p.get("max_tokens"))
            .and_then(|p| p.get("max"))
            .and_then(|v| v.as_u64())
            .unwrap_or(2000) as u32;
        let prefill = entry
            .get("parameters")
            .and_then(|p| p.get("silence_prefill_frames"))
            .and_then(|p| p.get("default"))
            .and_then(|v| v.as_u64())
            .unwrap_or(3) as u32;
        let rate = entry
            .get("condition_tokens")
            .and_then(|c| c.get("defaults"))
            .and_then(|d| d.get("speaking_rate"))
            .and_then(|v| v.as_f64())
            .unwrap_or(15.6);
        Self {
            frame_hz,
            ceiling,
            prefill,
            bytes_per_second: rate,
        }
    }

    /// Longest block the engine can speak in one request, in characters.
    fn max_chars(&self) -> usize {
        crate::audio_check::max_chars_for_frames(
            self.ceiling,
            self.bytes_per_second,
            self.frame_hz,
            self.prefill,
            FRAME_MARGIN_PCT,
        )
    }

    /// Frames this text needs, never more than the engine's ceiling.
    fn frames_for(&self, text: &str) -> u32 {
        let seconds = crate::audio_check::expected_seconds(text, self.bytes_per_second);
        crate::audio_check::frames_for(seconds, self.frame_hz, self.prefill, FRAME_MARGIN_PCT)
            .min(self.ceiling)
    }
}

/// Headroom on top of the computed frames: covers the pause the engine draws at
/// the end of a sentence and the difference between the pinned rate and the
/// voice's real pace.
const FRAME_MARGIN_PCT: f64 = 12.0;

/// How far below its own expectation a block may fall before it is treated as
/// truncated. Tuned from measurements: the RateGuard's job-wide tolerance (+30%)
/// let a 70% block through, so the per-block check is tighter.
const TRUNCATION_TOLERANCE: f64 = 0.12;

/// Text as sent to the engine: consecutive paragraphs are joined while they fit
/// the budget, because every block boundary is a fresh prosody decision and the
/// engine accepts far longer requests (ceiling 2000 frames, ~133 s). Opt out with
/// `merge_paragraphs = false` in the parameters.
fn chapter_for_speech(
    text: &str,
    max_chars: usize,
    extra: &HashMap<String, String>,
    language: Option<&str>,
) -> String {
    // Default OFF: merging produced requests the engine closed early (prova D,
    // 2026-12-08), so it is an explicit experiment, never the default. The value
    // comes from the panel, the CLI or the session, exactly like any parameter.
    let merge = extra
        .get("merge_paragraphs")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"))
        .unwrap_or(false);
    if merge {
        chunker::merge_paragraphs(text, max_chars, language)
    } else {
        text.to_string()
    }
}

/// The three prosody conditions every Zonos prompt carries (loudness in LUFS,
/// bandwidth in Hz, speaking rate in UTF-8 bytes/s). Sending none of them means
/// "unknown" for all three, and the checkpoint then re-decides prosody on every
/// block — audible as the voice changing between blocks. The defaults come from
/// the registry and were measured on Italian narration (2026-12-08).
fn condition_values(extra: &HashMap<String, String>) -> Option<Value> {
    let entry = engine_entry();
    let params = entry.get("parameters")?.as_object()?;
    let mut map = serde_json::Map::new();
    for name in ["loudness", "fmax", "speaking_rate"] {
        // An explicit value from the panel, the CLI or the session wins; the
        // registry default is only the fallback, so every one of the three is a
        // real setting and none is hardcoded.
        let from_extra = extra.get(name).and_then(|v| v.trim().parse::<f64>().ok());
        let from_registry = params
            .get(name)
            .and_then(|p| p.get("default"))
            .and_then(|v| v.as_f64());
        if let Some(value) = from_extra.or(from_registry) {
            map.insert(name.to_string(), json!(value));
        }
    }
    if map.is_empty() {
        None
    } else {
        Some(Value::Object(map))
    }
}

/// Short cursor ids -> the raw control names the server takes, using the list
/// the loaded bundle declares. One call per segment, cached per server.
fn raw_controls(handle: &ServerHandle, payload: &str) -> Result<String> {
    let parsed: Value = serde_json::from_str(payload)
        .with_context(|| format!("direction is not a JSON object: {payload}"))?;
    let Some(object) = parsed.as_object() else {
        anyhow::bail!("direction is not a JSON object: {payload}");
    };
    if object.is_empty() {
        anyhow::bail!("direction is empty");
    }
    let ui = handle.controls()?;
    let doses = doses_from_ui(&ui, object)?;
    Ok(doses.to_string())
}

fn free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("no free TCP port for zonos3-server")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

fn read_log_tail(path: &Path, lines: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// The server prints `zonos3: backend = CUDA0 | NVIDIA GeForce RTX 3090`.
/// That line is the authoritative answer to "which device is it really using".
fn read_backend_line(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find(|l| l.contains("backend = "))
        .and_then(|l| l.split("backend = ").nth(1))
        .map(|s| s.trim().to_string())
}

fn speaker_id_from_json(raw: &[u8]) -> Result<String> {
    let value: Value = serde_json::from_slice(raw).context("invalid speaker JSON")?;
    value
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("the speaker answer carried no id: {value}"))
}

/// Minimal base64 (RFC 4648) encoder: avoids pulling a new dependency for the
/// reference-clip upload.
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Whole-book synthesis: chapters -> chunks -> server requests -> merged
/// chapters. Mirrors the other engines (recovery state, rate guard, merge).
#[allow(clippy::too_many_arguments)]
pub fn synthesize_book(
    plugin: &ZonosPlugin,
    epub_path: &Path,
    output_dir: &Path,
    max_words: usize,
    max_chars: usize,
    ffmpeg: Option<&Path>,
    voice: Option<&str>,
    language: Option<&str>,
    reference_audio: Option<&str>,
    only: Option<&[String]>,
    extra: &HashMap<String, String>,
    mut progress: Option<Box<dyn FnMut(&str) + Send>>,
) -> Result<usize> {
    if let Some(cb) = progress.as_deref_mut() {
        cb("Reading EPUB...");
    }
    if ffmpeg.is_none() {
        if let Some(cb) = progress.as_deref_mut() {
            cb("ffmpeg not found — chapters will be saved as WAV with the fallback merger.");
        }
    }
    let chapters = crate::input::extract_chapters_from(epub_path)?;
    let chapters: Vec<_> = match only {
        Some(titles) if !titles.is_empty() => chapters
            .into_iter()
            .filter(|c| titles.iter().any(|t| t == &c.title))
            .collect(),
        _ => chapters,
    };
    if chapters.is_empty() {
        anyhow::bail!("no chapters left after applying the chapter selection");
    }
    let total_chapters = chapters.len();

    // Reference preflight: ZONOS3 copies the delivery of the sample.
    if let Some(path) = reference_audio {
        if let Some(info) = crate::audio_check::reference_info(Path::new(path)) {
            let mut messages: Vec<String> = Vec::new();
            if info.duration_seconds < 5.0 || info.duration_seconds > 60.0 {
                messages.push(format!(
                    "reference is {:.1}s: ZONOS3-Mini cloning is designed for 5-60s clips",
                    info.duration_seconds
                ));
            }
            if info.longest_silence_seconds > 1.5 {
                messages.push(format!(
                    "reference contains a {:.1}s pause: the model imitates the sample's delivery",
                    info.longest_silence_seconds
                ));
            }
            for message in messages {
                warn!("[zonos3] {message}");
                if let Some(cb) = progress.as_deref_mut() {
                    cb(&format!("WARN: {message}"));
                }
            }
        }
    }

    // The block size is not a taste: it follows the engine's frame ceiling and
    // the pinned speaking rate. A block larger than that would ask for more
    // frames than the engine has, and it would be closed early.
    let budget = FrameBudget::from_registry();
    let frames_char_budget = budget.max_chars();
    let max_chars = if frames_char_budget > 0 {
        max_chars.min(frames_char_budget)
    } else {
        max_chars
    };

    // The book's own audio profile: loudness target, conditions, seed. Written on
    // the first run and reused on every later one, so a job stopped after three
    // chapters sounds the same when it is resumed.
    let frame_budget_for_profile = FrameBudget::from_registry();
    let fresh = crate::audio_profile::AudioProfile {
        version: crate::audio_profile::CURRENT_VERSION,
        engine_id: Some(plugin.variant_name.clone()),
        loudness_target_dbfs: condition_values(extra)
            .and_then(|c| c.get("loudness").and_then(|v| v.as_f64()))
            .unwrap_or(-21.6),
        speaking_rate: Some(frame_budget_for_profile.bytes_per_second),
        frame_rate_hz: Some(frame_budget_for_profile.frame_hz),
        max_tokens_ceiling: Some(frame_budget_for_profile.ceiling),
        conditions: condition_values(extra),
        seed: extra.get("seed").cloned(),
        created_at: Some(recovery::now_stamp()),
    };
    let profile = match crate::audio_profile::load_or_create(output_dir, fresh) {
        Ok((profile, created)) => {
            if let Some(cb) = progress.as_deref_mut() {
                cb(&format!(
                    "Audio profile {}: loudness target {:.1} dBFS",
                    if created { "written" } else { "reused" },
                    profile.loudness_target_dbfs
                ));
            }
            Some(profile)
        }
        Err(e) => {
            warn!("cannot read or write the audio profile: {e:#}");
            None
        }
    };

    // One seed per book, exactly as Audio8, OuteTTS and VoxCPM2 do: without it
    // every block draws its own seed and the same book cannot be reproduced.
    // It goes into the effective parameters BEFORE the recovery metadata is
    // written, so a retry reuses the seed that produced the block.
    let mut extra_owned = extra.clone();
    if extra_owned.get("seed").map(|s| s.trim().is_empty() || s.trim() == "-1").unwrap_or(true) {
        if let Some(stored) = profile.as_ref().and_then(|p| p.seed.clone()) {
            extra_owned.insert("seed".to_string(), stored);
        }
    }
    let seed_missing = extra_owned
        .get("seed")
        .map(|s| s.trim().is_empty() || s.trim() == "-1")
        .unwrap_or(true);
    if seed_missing {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(42);
        let seed = (nanos ^ (nanos >> 32)) % 9_999_999 + 1;
        extra_owned.insert("seed".to_string(), seed.to_string());
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!("Auto seed for this book: {seed}"));
        }
    }
    let extra = &extra_owned;

    std::fs::create_dir_all(output_dir)?;
    let recovery_path = output_dir.join("failed_chunks.json");
    let mut recovery_state = recovery::RecoveryState::load(output_dir).unwrap_or_default();
    let chunking_changed = recovery_state.reset_if_chunking_changed();
    recovery_state.set_meta(recovery::RecoveryMeta {
        engine_id: Some(plugin.variant_name.clone()),
        reference_audio: reference_audio.map(|s| s.to_string()),
        voice: voice.map(|s| s.to_string()),
        language: language.map(|s| s.to_string()),
        extra: extra.clone(),
        generated_at: Some(recovery::now_stamp()),
        chunker_version: recovery::CURRENT_CHUNKER_VERSION,
    });
    let _ = recovery_state.save(output_dir);
    if chunking_changed {
        if let Some(cb) = progress.as_deref_mut() {
            cb("Text extraction/chunking changed: previous chunk records were discarded, the book will be re-synthesized.");
        }
    }

    // Start the engine once for the whole book: the model stays loaded.
    let device = extra.get("device").map(String::as_str).unwrap_or("auto");
    if let Some(cb) = progress.as_deref_mut() {
        cb("Starting the ZONOS3 engine...");
    }
    let handle = plugin.ensure_server(device)?;
    let mut resolved_extra = extra.clone();
    if let Some(doses) = plugin.resolve_steer_doses(&handle, extra)? {
        resolved_extra.insert("steer".into(), doses.to_string());
    }
    let extra = &resolved_extra;
    if let Some(cb) = progress.as_deref_mut() {
        cb(&format!("Engine ready ({})", handle.device()));
    }

    // Marks, if this book has any: the cast is read once, and every chapter is
    // cut at its marks. Without a cast this is None and everything below behaves
    // exactly as before, with the single voice from the CLI/UI.
    let plan = crate::direction::load_plan(
        output_dir,
        &crate::config::paths::reference_voices_dir(),
    )
    .ok()
    .flatten();
    if let Some(p) = plan.as_ref() {
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!(
                "Cast found: {} characters, default speaker '{}'",
                p.speakers.len(),
                p.default_speaker
            ));
        }
    }

    let mut done_count = 0usize;
    let mut failed_count = 0usize;
    let mut rate_guard = crate::audio_check::RateGuard::new();

    for (i, chapter) in chapters.iter().enumerate() {
        if crate::commands::is_stop_requested() {
            if let Some(cb) = progress.as_deref_mut() {
                cb("STOP requested — saving recovery state and exiting.");
            }
            break;
        }
        let chapter_dir = output_dir.join(crate::utils::sanitize_filename(&chapter.title));
        std::fs::create_dir_all(&chapter_dir)?;

        // One voice per segment: a chapter is cut at its marks, then each
        // segment is chunked with the usual budget. Without a cast the whole
        // chapter is a single segment that uses the voice from the caller.
        // A piece carries: text, speaker, the resolved raw controls for the
        // engine, and the direction as written (for the piece list). The cursor
        // ids are translated here, once per segment, because the engine's own
        // control names are what the server takes.
        let work: Vec<(
            String,
            Option<String>,
            Option<String>,
            Option<crate::direction::Direction>,
        )> = match plan.as_ref() {
                Some(p) => {
                    let chapter_text = chapter_for_speech(&chapter.text, max_chars, extra, language);
                    let cut = crate::direction::segments(
                        &chapter_text,
                        p.marks_for(&chapter.title),
                        &p.default_speaker,
                    );
                    let cut = if cut.is_empty() {
                        vec![crate::direction::Segment {
                            text: chapter_text.clone(),
                            speaker: p.default_speaker.clone(),
                            direction: None,
                        }]
                    } else {
                        cut
                    };
                    let mut items = Vec::new();
                    for segment in cut {
                        let speaker_default = p
                            .speaker(&segment.speaker)
                            .and_then(|s| s.direction.clone());
                        let chosen = segment.direction.clone().or(speaker_default);
                        let raw = match chosen.as_ref().and_then(direction_payload) {
                            Some(payload) => Some(raw_controls(&handle, &payload)?),
                            None => None,
                        };
                        for piece in squash_silent_chunks(chunker::chunk_text(
                            &segment.text,
                            max_words,
                            max_chars,
                            language,
                        )) {
                            items.push((
                                piece,
                                Some(segment.speaker.clone()),
                                raw.clone(),
                                chosen.clone(),
                            ));
                        }
                    }
                    items
                }
                None => chunker::chunk_text(
                    &chapter_for_speech(&chapter.text, max_chars, extra, language),
                    max_words,
                    max_chars,
                    language,
                )
                    .into_iter()
                    .map(|text| (text, None, None, None))
                    .collect(),
            };
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!(
                "Chapter {}/{}: {} ({} chunks)",
                i + 1,
                total_chapters,
                chapter.title,
                work.len()
            ));
        }

        let mut pieces = crate::direction::PieceList {
            version: crate::direction::CURRENT_VERSION,
            chapter: chapter.title.clone(),
            pieces: Vec::new(),
        };
        let mut wavs = Vec::with_capacity(work.len());
        for (j, (chunk_text, speaker_id, raw_steer, direction_of_segment)) in work.iter().enumerate() {
            if crate::commands::is_stop_requested() {
                if let Some(cb) = progress.as_deref_mut() {
                    cb("STOP requested — saving recovery state and exiting.");
                }
                break;
            }
            let wav_path = chapter_dir.join(format!("chunk_{:04}.wav", j + 1));
            if recovery_state.is_done(&chapter.title, j) && wav_path.exists() {
                if let Some(secs) = crate::audio_check::wav_duration_seconds(&wav_path) {
                    let _ = rate_guard.observe(chunk_text.chars().count(), secs);
                }
                wavs.push(wav_path);
                continue;
            }

            // Voice for this segment: the character's own, resolved against the
            // archive, falling back to the caller's single voice. A clip and a
            // preset never travel together: the plugin prefers a clip, so the
            // other one must be cleared.
            let mut req_voice = voice.map(|s| s.to_string());
            let mut req_reference = reference_audio.map(|s| s.to_string());
            let mut chunk_extra = extra.clone();
            let mut direction_of_piece: Option<crate::direction::Direction> = None;
            if let (Some(p), Some(id)) = (plan.as_ref(), speaker_id.as_ref()) {
                if let Some(speaker) = p.speaker(id) {
                    req_voice = speaker.voice.clone();
                    req_reference = speaker.reference_audio.clone();
                    match raw_steer {
                        Some(raw) => {
                            chunk_extra.insert("steer".into(), raw.clone());
                            direction_of_piece = direction_of_segment.clone();
                        }
                        // A cast run must not inherit a book-wide direction the
                        // caller set for a single-voice run.
                        None => {
                            chunk_extra.remove("steer");
                        }
                    }
                }
            }
            // Ask for the frames this block actually needs, so a stale small
            // value in the session can no longer cut it in half.
            let needed = budget.frames_for(chunk_text);
            let configured = chunk_extra
                .get("max_tokens")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(0);
            chunk_extra.insert(
                "max_tokens".into(),
                needed.max(configured).min(budget.ceiling).to_string(),
            );
            let request = SynthesizeRequest {
                text: chunk_text.clone(),
                output_path: wav_path.to_string_lossy().to_string(),
                reference_audio: req_reference,
                language: language.map(|s| s.to_string()),
                voice: req_voice,
                extra: chunk_extra,
            };

            match plugin.generate_chunk(&handle, &request) {
                Ok(()) => {
                    // A block shorter than its own text deserves was truncated by
                    // the engine: never merge it, send it to recovery instead.
                    let truncated = crate::audio_check::wav_duration_seconds(&wav_path)
                        .and_then(|secs| {
                            crate::audio_check::truncation_reason(
                                chunk_text,
                                secs,
                                budget.bytes_per_second,
                                TRUNCATION_TOLERANCE,
                            )
                        });
                    if let Some(reason) = truncated {
                        failed_count += 1;
                        warn!("chunk {}/{}: {reason}", j + 1, work.len());
                        if let Some(cb) = progress.as_deref_mut() {
                            cb(&format!(
                                "WARN: chunk {}/{} {reason}. Retry it in Error Recovery.",
                                j + 1,
                                work.len()
                            ));
                        }
                        recovery_state.mark_failed(&chapter.title, j, chunk_text, &reason);
                        continue;
                    }
                    let suspicion = crate::audio_check::wav_duration_seconds(&wav_path).and_then(|secs| {
                        rate_guard.observe(chunk_text.chars().count(), secs)
                    });
                    if let Some(reason) = suspicion {
                        failed_count += 1;
                        warn!("chunk {}/{} looks incomplete: {reason}", j + 1, work.len());
                        if let Some(cb) = progress.as_deref_mut() {
                            cb(&format!(
                                "WARN: chunk {}/{} looks incomplete ({reason}). Retry it in Error Recovery.",
                                j + 1,
                                work.len()
                            ));
                        }
                        recovery_state.mark_failed(&chapter.title, j, chunk_text, &reason);
                    } else {
                        recovery_state.mark_done(&chapter.title, j);
                        pieces.pieces.push(crate::direction::Piece {
                            index: j,
                            speaker: speaker_id.clone().unwrap_or_default(),
                            direction: direction_of_piece.clone(),
                            chars: chunk_text.chars().count(),
                            file: wav_path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string()),
                        });
                        wavs.push(wav_path);
                        done_count += 1;
                    }
                }
                Err(e) => {
                    failed_count += 1;
                    warn!("chunk {}/{} failed: {e:#}", j + 1, work.len());
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!(
                            "WARN: chunk {}/{} failed: {}",
                            j + 1,
                            work.len(),
                            e.to_string().lines().next().unwrap_or(&e.to_string())
                        ));
                    }
                    recovery_state.mark_failed(&chapter.title, j, chunk_text, &format!("{e:#}"));
                }
            }
        }

        // The piece list is written chapter by chapter: it is what lets a retry
        // reproduce the same voice for this block.
        if plan.is_some() {
            if let Err(e) = crate::direction::save_pieces(output_dir, &pieces) {
                warn!("cannot write the piece list for '{}': {e:#}", chapter.title);
            }
        }

        let chapter_failed = recovery_state
            .failed
            .get(&chapter.title)
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        if chapter_failed {
            let n = recovery_state
                .failed
                .get(&chapter.title)
                .map(|v| v.len())
                .unwrap_or(0);
            if let Some(cb) = progress.as_deref_mut() {
                cb(&format!(
                    "Merge skipped for '{}': {n} chunk(s) failed. Retry them in Error Recovery, then use Merge All Chunks.",
                    chapter.title
                ));
            }
        } else if !wavs.is_empty() {
            // Level drift between blocks is audible as "the mix changed"
            // (measured 2026-12-08: peaks stable, mean volume varying by ~4 dB).
            // Gains are matched only between blocks that share speaker and
            // direction, so an intentionally softer or louder passage keeps its
            // character.
            if wavs.len() > 1 {
                let target = profile
                    .as_ref()
                    .map(|p| p.loudness_target_dbfs)
                    .unwrap_or(-21.6);
                match crate::loudness::normalise_to_target(&wavs, target) {
                    Ok(Some(report)) => {
                        if let Some(cb) = progress.as_deref_mut() {
                            cb(&report.to_string());
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warn!("loudness matching skipped for '{}': {e:#}", chapter.title);
                    }
                }
            }
            let base = crate::utils::sanitize_filename(&chapter.title);
            match merger::merge_chapter(&wavs, output_dir, &base, ffmpeg) {
                Ok(path) => {
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!(
                            "Merged {} chunk(s) into {}",
                            wavs.len(),
                            path.display()
                        ));
                    }
                }
                Err(e) => {
                    warn!("merge failed for {}: {e:#}", chapter.title);
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!("ERROR: merge failed for {}: {}", chapter.title, e));
                    }
                }
            }
        }

        let _ = std::fs::write(
            &recovery_path,
            serde_json::to_string_pretty(&recovery_state).unwrap_or_else(|_| "{}".to_string()),
        );
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!("Chapter {}/{} done", i + 1, total_chapters));
        }
    }

    plugin.stop_server();

    if let Some(cb) = progress.as_deref_mut() {
        cb(&format!(
            "Done: {done_count} chunks synthesized, {failed_count} failed across {total_chapters} chapters"
        ));
    }
    Ok(done_count)
}

#[async_trait]
impl BaseTTSPlugin for ZonosPlugin {
    fn name(&self) -> &str {
        &self.variant_name
    }

    fn plugin_type(&self) -> &str {
        "external_process"
    }

    fn is_installed(&self) -> bool {
        self.resolve_backbone().is_ok()
            && self.resolve_decoder().is_ok()
            && Self::find_binary("zonos3-server").is_ok()
    }

    async fn load_model(&self, model_id: &str) -> Result<EngineHandle> {
        info!("loading ZONOS3-Mini: {}", self.variant_name);
        if !self.is_installed() {
            anyhow::bail!(
                "ZONOS3-Mini is not ready: the model files or the engine binary are missing"
            );
        }
        *self.current.lock().unwrap() = Some(model_id.to_string());
        Ok(EngineHandle {
            engine_id: self.variant_name.clone(),
            model_id: model_id.to_string(),
        })
    }

    async fn synthesize(&self, _handle: &EngineHandle, request: &SynthesizeRequest) -> Result<()> {
        let device = request
            .extra
            .get("device")
            .map(String::as_str)
            .unwrap_or("auto");
        let server = self.ensure_server(device)?;
        let mut request = request.clone();
        if let Some(doses) = self.resolve_steer_doses(&server, &request.extra)? {
            request.extra.insert("steer".into(), doses.to_string());
        }
        self.generate_chunk(&server, &request)
    }

    async fn unload(&self, _handle: &EngineHandle) -> Result<()> {
        self.stop_server();
        *self.current.lock().unwrap() = None;
        info!("ZONOS3-Mini engine unloaded");
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(text: &str, voice: Option<&str>, language: Option<&str>) -> SynthesizeRequest {
        SynthesizeRequest {
            text: text.to_string(),
            output_path: "chunk.wav".to_string(),
            reference_audio: None,
            language: language.map(str::to_string),
            voice: voice.map(str::to_string),
            extra: HashMap::new(),
        }
    }

    #[test]
    fn language_labels_map_to_the_official_codes_only() {
        assert_eq!(language_code(Some("Italian")).as_deref(), Some("it"));
        assert_eq!(language_code(Some("italian")).as_deref(), Some("it"));
        assert_eq!(language_code(Some("US English")).as_deref(), Some("en_us"));
        // "Auto" means "do not send a language": the runtime rejects unknown codes.
        assert_eq!(language_code(Some("Auto")), None);
        assert_eq!(language_code(None), None);
        // A label Zyphra does not declare must never reach the runtime.
        assert_eq!(language_code(Some("Klingon")), None);
    }

    #[test]
    fn official_languages_come_from_the_registry() {
        let langs = official_languages();
        assert_eq!(langs.len(), 44, "expected the 44 official codes");
        assert!(langs.iter().any(|l| l == "Italian"));
        assert!(!langs.iter().any(|l| l == "Auto"));
    }

    #[test]
    fn voices_include_the_two_italian_presets() {
        let all = voices();
        assert_eq!(all.len(), 27);
        let italian: Vec<&str> = all
            .iter()
            .filter(|(_, _, lang, _)| lang == "Italian")
            .map(|(_, name, _, _)| name.as_str())
            .collect();
        assert_eq!(italian, vec!["Ginevra it F 1", "Lorenzo it M 1"]);
    }

    #[test]
    fn body_carries_only_official_defaults_the_ui_did_not_override() {
        let plugin = ZonosPlugin::new(ZonosPaths::from_app_data(Path::new(".")), "ZONOS3-Mini");
        let body = plugin.build_body(&request("Ciao", Some("Ginevra_it_F_1"), Some("Italian")), Some("spk_1"));
        // Official request shape.
        assert_eq!(body["stream"], json!(false));
        assert_eq!(body["format"], json!("wav"));
        assert_eq!(body["speaker_mode"], json!("embedding"));
        assert_eq!(body["language"], json!("it"));
        assert_eq!(body["speaker_embedding_id"], json!("spk_1"));
        // No sampling value is invented client-side: the runtime defaults apply.
        assert!(body.get("temperature").is_none());
        assert!(body.get("topk").is_none());
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn body_forwards_ui_overrides_with_the_official_field_names() {
        let plugin = ZonosPlugin::new(ZonosPaths::from_app_data(Path::new(".")), "ZONOS3-Mini");
        let mut req = request("Ciao", None, Some("Italian"));
        req.extra.insert("temperature".into(), "1.1".into());
        req.extra.insert("topk".into(), "40".into());
        req.extra.insert("repetition_penalty".into(), "2.0".into());
        req.extra.insert("max_tokens".into(), "600".into());
        req.extra.insert("text_normalization".into(), "false".into());
        let body = plugin.build_body(&req, None);
        assert_eq!(body["temperature"], json!(1.1));
        assert_eq!(body["topk"], json!(40));
        assert_eq!(body["repetition_penalty"], json!(2.0));
        assert_eq!(body["max_tokens"], json!(600));
        assert_eq!(body["text_normalization"], json!(false));
    }

    #[test]
    fn seed_minus_one_means_random_and_travels_as_null() {
        let plugin = ZonosPlugin::new(ZonosPaths::from_app_data(Path::new(".")), "ZONOS3-Mini");
        let mut req = request("Ciao", None, None);
        req.extra.insert("seed".into(), "-1".into());
        let body = plugin.build_body(&req, None);
        assert!(body["seed"].is_null());
        // Without the override the key is absent, so the server draws a seed.
        let body = plugin.build_body(&request("Ciao", None, None), None);
        assert!(body.get("seed").is_none());
    }

    #[test]
    fn steer_doses_travel_as_the_controls_object() {
        let plugin = ZonosPlugin::new(ZonosPaths::from_app_data(Path::new(".")), "ZONOS3-Mini");
        let mut req = request("Ciao", None, None);
        req.extra
            .insert("steer".into(), "{\"identity.gender\":2,\"delivery.tempo\":-1}".into());
        let body = plugin.build_body(&req, None);
        assert_eq!(body["controls"]["identity.gender"], json!(2));
        assert_eq!(body["controls"]["delivery.tempo"], json!(-1));

        // An empty or malformed payload must not reach the runtime.
        let mut empty = request("Ciao", None, None);
        empty.extra.insert("steer".into(), "{}".into());
        assert!(plugin.build_body(&empty, None).get("controls").is_none());
        let mut broken = request("Ciao", None, None);
        broken.extra.insert("steer".into(), "not json".into());
        assert!(plugin.build_body(&broken, None).get("controls").is_none());
    }

    #[test]
    fn a_block_without_words_never_reaches_the_engine() {
        let chunks = vec![
            "Il diario dice.".to_string(),
            "\"".to_string(),
            "Fine.".to_string(),
        ];
        let squashed = squash_silent_chunks(chunks);
        assert_eq!(squashed.len(), 2, "{squashed:?}");
        assert_eq!(squashed[0], "Il diario dice.\"");
        assert!(squashed.iter().all(|c| c.chars().any(|c| c.is_alphanumeric())));

        // A leading punctuation block joins the segment that follows.
        let squashed = squash_silent_chunks(vec!["«".to_string(), "Ciao.".to_string()]);
        assert_eq!(squashed, vec!["«Ciao.".to_string()]);
    }

    #[test]
    fn base64_matches_the_reference_implementation() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    // --- voice-design translation -------------------------------------
    // The fixture mirrors the shape of GET /v2/controls (short cursor ids the
    // panel shows, raw direction names the server takes).
    fn ui_fixture() -> Value {
        json!({
            "groups": [{ "id": "who", "label": "Who" }],
            "controls": [
                {
                    "id": "gender", "label": "Gender", "group": "who", "type": "bipolar",
                    "range": [-3, 3], "safe": [-2, 2],
                    "map": { "+": { "identity.gender": 1.0 }, "-": { "identity.gender": -1.0 } }
                },
                {
                    "id": "deep", "label": "Deep", "group": "texture", "type": "unipolar",
                    "range": [0, 6], "safe": [0, 3],
                    "map": { "+": { "texture.deep": 1.0 } }
                },
                {
                    "id": "emphasis", "label": "Emphasis", "group": "delivery", "type": "unipolar",
                    "range": [0, 6], "span_only": true,
                    "map": { "+": { "delivery.emphasis": 1.0 } }
                }
            ],
            "accents": [
                { "id": "irish", "label": "Irish", "range": [0, 2], "safe": [0, 1.5],
                  "map": { "accents_en.irish": 1.0 } }
            ]
        })
    }

    fn payload(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().expect("object").clone()
    }

    #[test]
    fn cursor_ids_become_the_direction_names_the_server_takes() {
        let ui = ui_fixture();

        // Positive dose goes through map["+"] at full magnitude.
        let doses = doses_from_ui(&ui, &payload(json!({ "gender": 2 }))).expect("valid dose");
        assert_eq!(doses["identity.gender"], json!(2.0), "{doses}");

        // Negative dose goes through map["-"] with its magnitude.
        let doses = doses_from_ui(&ui, &payload(json!({ "gender": -1 }))).expect("valid dose");
        assert_eq!(doses["identity.gender"], json!(-1.0), "{doses}");

        // Unipolar control.
        let doses = doses_from_ui(&ui, &payload(json!({ "deep": 3 }))).expect("valid dose");
        assert_eq!(doses["texture.deep"], json!(3.0), "{doses}");

        // Accents map directly, without a sign split.
        let doses = doses_from_ui(&ui, &payload(json!({ "irish": 1.5 }))).expect("valid dose");
        assert_eq!(doses["accents_en.irish"], json!(1.5), "{doses}");

        // A zero dose sends nothing.
        let doses = doses_from_ui(&ui, &payload(json!({ "gender": 0 }))).expect("zero dose");
        assert!(doses.as_object().map(|o| o.is_empty()).unwrap_or(false), "{doses}");
    }

    #[test]
    fn unknown_cursor_is_rejected_and_the_declared_ids_are_named() {
        let err = doses_from_ui(&ui_fixture(), &payload(json!({ "identity.gender": 1 })))
            .expect_err("raw direction names must be refused: the panel works with cursor ids");
        let msg = format!("{err}");
        assert!(msg.contains("does not exist"), "{msg}");
        assert!(msg.contains("gender"), "the declared cursors must be listed: {msg}");
    }

    #[test]
    fn out_of_range_cursor_names_the_range_and_the_safe_range() {
        let err = doses_from_ui(&ui_fixture(), &payload(json!({ "gender": 9 })))
            .expect_err("9 is outside -3..3");
        let msg = format!("{err}");
        assert!(msg.contains("-3..3"), "{msg}");
        assert!(msg.contains("tested-safe -2..2"), "{msg}");
    }

    #[test]
    fn span_only_cursor_is_not_sent_as_a_global_dose() {
        let doses = doses_from_ui(&ui_fixture(), &payload(json!({ "emphasis": 2 })))
            .expect("a span control is dropped, not rejected");
        assert!(doses.as_object().map(|o| o.is_empty()).unwrap_or(false), "{doses}");
    }

    #[test]
    fn non_numeric_dose_is_rejected() {
        let err = doses_from_ui(&ui_fixture(), &payload(json!({ "gender": "loud" })))
            .expect_err("a string dose must be refused");
        assert!(format!("{err}").contains("must be a number"), "{err}");
    }
}