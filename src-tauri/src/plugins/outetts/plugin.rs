use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use tracing::{info, warn};

use crate::base_plugin::{BaseTTSPlugin, EngineHandle, SynthesizeRequest};
use crate::chunker;
use crate::merger;
use crate::recovery;

const OUTE_SERVER_PORT: u16 = 8765;
const DAC_SAMPLE_RATE: u32 = 24000;
const DAC_DECODE_CHUNK: usize = 2048;
const FADE_SAMPLES: usize = 360;

const C1_TOKEN_BASE: i64 = 151669;
const C1_TOKEN_MAX: i64 = 152693;
const C2_TOKEN_BASE: i64 = 152694;
const C2_TOKEN_MAX: i64 = 153718;

#[derive(Debug, Clone, Deserialize)]
struct SpeakerProfile {
    text: String,
    words: Vec<SpeakerWord>,
}

#[derive(Debug, Clone, Deserialize)]
struct SpeakerWord {
    word: String,
    duration: f64,
    c1: Vec<i64>,
    c2: Vec<i64>,
    features: SpeakerFeatures,
}

#[derive(Debug, Clone, Deserialize)]
struct SpeakerFeatures {
    energy: i64,
    spectral_centroid: i64,
    pitch: i64,
}

pub struct OuteTTSPlugin {
    pub variant_name: String,
    pub models_dir: PathBuf,
    server: Mutex<Option<ServerHandle>>,
}

struct ServerHandle {
    child: Child,
    stderr_tail: Arc<Mutex<Vec<String>>>,
}

impl OuteTTSPlugin {
    pub fn new(models_dir: PathBuf, variant_name: &str) -> Self {
        Self {
            variant_name: variant_name.to_string(),
            models_dir,
            server: Mutex::new(None),
        }
    }

    fn backbone_gguf(&self) -> Result<PathBuf> {
        let p = self.models_dir.join(&self.variant_name).join("backbone-Q4_K_M.gguf");
        if p.exists() {
            return Ok(p);
        }
        let p2 = self.models_dir.join(&self.variant_name).join("backbone-Q8_0.gguf");
        if p2.exists() {
            return Ok(p2);
        }
        anyhow::bail!("backbone GGUF not found in {}", self.models_dir.join(&self.variant_name).display());
    }

    fn dac_onnx_path(&self) -> Result<PathBuf> {
        let p = self.models_dir.join("dac").join("decoder.onnx");
        if p.exists() {
            return Ok(p);
        }
        anyhow::bail!("DAC decoder ONNX not found at {}", p.display());
    }

    fn default_speaker_path(&self) -> Result<PathBuf> {
        let p = self.models_dir.join("speakers").join("en-female-1-neutral.json");
        if p.exists() {
            return Ok(p);
        }
        anyhow::bail!("default speaker JSON not found at {}", p.display());
    }

    fn speaker_path_by_name(&self, name: &str) -> Result<PathBuf> {
        let p = self.models_dir.join("speakers").join(format!("{name}.json"));
        if p.exists() {
            return Ok(p);
        }
        anyhow::bail!("speaker JSON '{}' not found at {}", name, p.display());
    }

    fn load_default_speaker(&self) -> Option<SpeakerProfile> {
        match self.default_speaker_path() {
            Ok(p) => match Self::load_speaker(&p) {
                Ok(s) => Some(s),
                Err(e) => {
                    warn!("[outetts] failed to load default speaker: {e:#}");
                    None
                }
            },
            Err(_) => {
                warn!("[outetts] no speaker profile found — generating without speaker reference (lower quality)");
                None
            }
        }
    }

    fn find_llama_server() -> Result<PathBuf> {
        let exe_name = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
        if let Some(p) = crate::sidecars::sidecar_binary("llama.cpp", exe_name) {
            return Ok(p);
        }
        if let Ok(p) = which::which("llama-server") {
            return Ok(p);
        }
        anyhow::bail!(
            "llama-server not found. It ships inside the installer; reinstall the app or, for development, place it in resources/llama.cpp/." )
    }

    fn binary_dir() -> Result<PathBuf> {
        Ok(Self::find_llama_server()? .parent() .ok_or_else(|| anyhow::anyhow!("cannot get parent"))? .to_path_buf())
    }

    fn ensure_server_running(&self) -> Result<()> {
        self.ensure_server_running_with_ctx(8192)
    }

    fn ensure_server_running_with_ctx(&self, ctx_size: u32) -> Result<()> {
        let mut guard = self.server.lock().unwrap();
        if guard.is_some() {
            return Ok(());
        }

        let binary = Self::find_llama_server()?;
        // GPU-only rule: refuse to run when no GPU backend is visible
        // (never fall back to CPU silently).
        crate::gpu_guard::ensure_gpu()?;
        let model = self.backbone_gguf()?;

        info!("[outetts] starting llama-server: {} -m {} (ctx-size={})", binary.display(), model.display(), ctx_size);

        let mut path_dirs = vec![Self::binary_dir()?];
        // Shared CUDA runtime DLLs (single copy used by all engines,
        // present only in the Windows bundle).
        if let Some(cuda_dir) = crate::sidecars::sidecar_dir("cuda-shared") {
            path_dirs.push(cuda_dir);
        }

        let mut command = Command::new(&binary);
        crate::utils::hide_console_window(&mut command);
        // Loader path: PATH on Windows, LD_LIBRARY_PATH on Linux,
        // DYLD_LIBRARY_PATH on macOS.
        crate::sidecars::apply_loader_path(&mut command, &path_dirs);

        let mut child = command .arg("-m").arg(&model) .arg("--port").arg(OUTE_SERVER_PORT.to_string()) .arg("--host").arg("127.0.0.1") .arg("-ngl").arg("999") .arg("--ctx-size").arg(ctx_size.to_string()) .arg("--no-webui") .stdout(Stdio::null()) .stderr(Stdio::piped()) .spawn() .context("failed to spawn llama-server")?;
        crate::job_object::assign_child(&child);

        // Drain stderr in a background thread to prevent pipe buffer
        // deadlock (~64 KB on Windows). Keep the last 20 lines for
        // diagnostics when the server fails or is stopped.
        let stderr_tail = Arc::new(Mutex::new(Vec::<String>::new()));
        let tail_clone = Arc::clone(&stderr_tail);
        if let Some(stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                use std::io::BufRead;
                let reader = std::io::BufReader::new(stderr);
                for line in reader.lines().flatten() {
                    let mut buf = tail_clone.lock().unwrap();
                    if buf.len() >= 20 {
                        buf.remove(0);
                    }
                    buf.push(line);
                }
            });
        }

        *guard = Some(ServerHandle { child, stderr_tail });

        drop(guard);

        if !Self::wait_for_server(Duration::from_secs(60)) {
            self.stop_server();
            anyhow::bail!("llama-server did not become ready within 60s");
        }

        info!("[outetts] llama-server ready on port {}", OUTE_SERVER_PORT);
        Ok(())
    }

    fn stop_server(&self) {
        let mut guard = self.server.lock().unwrap();
        if let Some(mut handle) = guard.take() {
            // Log accumulated stderr for diagnostics before killing.
            if let Ok(tail) = handle.stderr_tail.lock() {
                if !tail.is_empty() {
                    info!("[outetts] llama-server stderr (last {} lines):\n{}", tail.len(), tail.join("\n"));
                }
            }
            let _ = handle.child.kill();
            let _ = handle.child.wait();
        }
    }

    fn wait_for_server(timeout: Duration) -> bool {
        let start = Instant::now();
        let url = format!("http://127.0.0.1:{}/health", OUTE_SERVER_PORT);
        let agent: ureq::Agent = ureq::Agent::config_builder() .timeout_global(Some(Duration::from_secs(5))) .build() .into();
        while start.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(500));
            if let Ok(resp) = agent.get(&url).call() {
                if resp.status().is_success() {
                    if let Ok(text) = resp.into_body().read_to_string() {
                        if text.contains("\"ok\"") {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn send_completion_streaming(prompt: &str, extra: &std::collections::HashMap<String, String>) -> Result<(Vec<i64>, Vec<i64>)> {
        let url = format!("http://127.0.0.1:{}/completion", OUTE_SERVER_PORT);

        let temperature: f64 = extra.get("temperature") .and_then(|v| v.parse().ok()) .unwrap_or(0.4);
        let top_k: i64 = extra.get("top_k") .and_then(|v| v.parse().ok()) .unwrap_or(40);
        let top_p: f64 = extra.get("top_p") .and_then(|v| v.parse().ok()) .unwrap_or(0.9);
        let min_p: f64 = extra.get("min_p") .and_then(|v| v.parse().ok()) .unwrap_or(0.05);
        let rep_pen: f64 = extra.get("repetition_penalty") .and_then(|v| v.parse().ok()) .unwrap_or(1.1);
        let max_tokens: i64 = extra.get("max_tokens") .and_then(|v| v.parse().ok()) .unwrap_or(8192);
        let seed: i64 = extra.get("seed") .and_then(|v| v.parse().ok()) .unwrap_or(-1);
        // OuteTTS 1.0 requires the repetition penalty on a 64-token recent
        // window; penalising the whole context breaks the model. The value is
        // exposed so it can be restored if a user changes it by mistake, but
        // the default and the warning stay.
        let repeat_last_n: i64 = extra.get("repeat_last_n") .and_then(|v| v.parse().ok()) .unwrap_or(64);

        let body = serde_json::json!({
            "prompt": prompt,
            "temperature": temperature,
            "top_k": top_k,
            "top_p": top_p,
            "min_p": min_p,
            "repeat_penalty": rep_pen,
            "repeat_last_n": repeat_last_n,
            "seed": seed,
            "n_predict": max_tokens,
            "stop": ["<|im_end|>"],
            "stream": true,
        });

        let agent: ureq::Agent = ureq::Agent::config_builder() .http_status_as_error(false) .timeout_global(Some(Duration::from_secs(300))) .build() .into();

        let body_str = serde_json::to_string(&body)?;
        let resp = agent .post(&url) .header("Content-Type", "application/json") .send(&body_str) .context("failed to send completion request")?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.into_body().read_to_string().unwrap_or_default();
            anyhow::bail!("llama-server returned {}: {}", status, text);
        }

        let reader = resp.into_body().into_reader();
        let buf_reader = std::io::BufReader::new(reader);

        let mut c1 = Vec::new();
        let mut c2 = Vec::new();
        let mut token_count = 0u64;

        use std::io::BufRead;
        for line in buf_reader.lines() {
            let line = line?;
            let line = line.strip_prefix("data: ").unwrap_or(&line);
            if line.is_empty() || line == "[DONE]" {
                continue;
            }
            let json: serde_json::Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => continue,
            };

            if json.get("stop").and_then(|v| v.as_bool()).unwrap_or(false) {
                break;
            }

            if let Some(tokens) = json.get("tokens").and_then(|v| v.as_array()) {
                for tok in tokens {
                    let tid = tok.as_i64().unwrap_or(-1);
                    if tid >= C1_TOKEN_BASE && tid <= C1_TOKEN_MAX {
                        c1.push(tid - C1_TOKEN_BASE);
                    } else if tid >= C2_TOKEN_BASE && tid <= C2_TOKEN_MAX {
                        c2.push(tid - C2_TOKEN_BASE);
                    }
                    token_count += 1;
                }
            }
        }

        info!("[outetts] streamed {} tokens, extracted {} c1 + {} c2 codec tokens",
              token_count, c1.len(), c2.len());

        Ok((c1, c2))
    }

    fn dac_decode(c1: &[i64], c2: &[i64], onnx_path: &Path) -> Result<Vec<f32>> {
        use ort::session::Session;
        use ort::value::Tensor;

        let min_len = c1.len().min(c2.len());
        if min_len == 0 {
            anyhow::bail!("no codec tokens to decode");
        }

        let environment = ort_environment()?;
        let mut session = Session::builder(environment)? .commit_from_file(onnx_path) .with_context(|| format!("failed to load DAC ONNX: {}", onnx_path.display()))?;

        info!("[outetts] DAC ONNX loaded, decoding {} frames in chunks of {}", min_len, DAC_DECODE_CHUNK);

        let mut all_audio: Vec<f32> = Vec::new();

        for start in (0..min_len).step_by(DAC_DECODE_CHUNK) {
            let end = (start + DAC_DECODE_CHUNK).min(min_len);
            let chunk_len = end - start;

            let mut flat = Vec::with_capacity(2 * chunk_len);
            flat.extend_from_slice(&c1[start..end]);
            flat.extend_from_slice(&c2[start..end]);

            let input_tensor = Tensor::from_array(([1, 2, chunk_len], flat))?;
            let outputs = session.run(ort::inputs![input_tensor])?;

            let first = outputs .iter() .next() .ok_or_else(|| anyhow::anyhow!("DAC produced no output"))?;
            let extracted = first.1.try_extract_tensor::<f32>()?;
            let mut chunk_audio: Vec<f32> = extracted.1.iter().copied().collect();
            apply_fade_in_place(&mut chunk_audio, start == 0, start + DAC_DECODE_CHUNK >= min_len);
            all_audio.extend(chunk_audio);
        }

        info!("[outetts] DAC decode complete: {} samples ({:.1}s at {}Hz)",
              all_audio.len(),
              all_audio.len() as f32 / DAC_SAMPLE_RATE as f32,
              DAC_SAMPLE_RATE);

        Ok(all_audio)
    }

    fn write_wav(samples: &[f32], path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: DAC_SAMPLE_RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(path, spec)?;
        for &s in samples {
            writer.write_sample(s)?;
        }
        writer.finalize()?;
        Ok(())
    }

    fn normalize_text(text: &str) -> String {
        let mut s = text.to_string();

        s = s.replace('\u{2026}', "...");
        s = s.replace('\u{201C}', "\"") .replace('\u{201D}', "\"") .replace('\u{201E}', "\"") .replace('\u{201F}', "\"") .replace('\u{00AB}', "\"") .replace('\u{00BB}', "\"");
        s = s.replace('\u{2018}', "'") .replace('\u{2019}', "'") .replace('\u{201A}', "'") .replace('\u{201B}', "'") .replace('\u{2039}', "'") .replace('\u{203A}', "'") .replace('\u{0060}', "'") .replace('\u{00B4}', "'");
        s = s.replace('\u{2013}', "-") .replace('\u{2014}', "-") .replace('\u{2010}', "-") .replace('\u{2011}', "-") .replace('\u{2212}', "-");

        while s.contains("--") {
            s = s.replace("--", "-");
        }

        s = s.replace('\u{00A0}', " ");
        s = s.replace('\u{00AD}', "");
        s = s.replace('\u{200B}', "");
        s = s.replace('\u{200C}', "");
        s = s.replace('\u{200D}', "");
        s = s.replace('\u{FEFF}', "");

        while s.contains("  ") {
            s = s.replace("  ", " ");
        }
        s = s.replace(" .", ".");
        s = s.replace(" ,", ",");
        s = s.replace(" ?", "?");
        s = s.replace(" !", "!");
        s = s.replace(" :", ":");
        s = s.replace(" ;", ";");
        s = s.replace('"', "");
        s.trim().to_string()
    }

    fn build_prompt(text: &str, speaker: Option<&SpeakerProfile>) -> String {
        let normalized = Self::normalize_text(text);

        let full_text = match speaker {
            Some(s) => Self::merge_speaker_text(&normalized, &s.text),
            None => normalized,
        };

        let mut prompt = format!(
            "<|im_start|>\n<|text_start|>{}<|text_end|>\n<|audio_start|>\n",
            full_text );

        if let Some(s) = speaker {
            for word in &s.words {
                prompt.push_str(&Self::format_speaker_word(word));
                prompt.push('\n');
            }
            prompt.push_str("<|word_start|>");
        }

        prompt
    }

    fn merge_speaker_text(input_text: &str, speaker_text: &str) -> String {
        let speaker_trimmed = speaker_text.trim();
        let last = speaker_trimmed.chars().last().unwrap_or('.');
        if last == '.' || last == '!' || last == '?' {
            format!("{} {}", speaker_trimmed, input_text.trim())
        } else {
            format!("{}. {}", speaker_trimmed, input_text.trim())
        }
    }

    fn format_speaker_word(word: &SpeakerWord) -> String {
        let mut s = format!(
            "<|word_start|>{}<|features|><|t_{:.2}|><|energy_{}|><|spectral_centroid_{}|><|pitch_{}|><|code|>",
            word.word,
            word.duration,
            word.features.energy,
            word.features.spectral_centroid,
            word.features.pitch );

        let min_len = word.c1.len().min(word.c2.len());
        for i in 0..min_len {
            s.push_str(&format!("<|c1_{}|><|c2_{}|>", word.c1[i], word.c2[i]));
        }

        s.push_str("<|word_end|>");
        s
    }

    fn load_speaker(path: &Path) -> Result<SpeakerProfile> {
        let data = std::fs::read_to_string(path) .with_context(|| format!("failed to read speaker profile: {}", path.display()))?;
        let profile: SpeakerProfile = serde_json::from_str(&data) .with_context(|| format!("failed to parse speaker profile: {}", path.display()))?;
        Ok(profile)
    }

    pub fn synthesize_chunk_internal(
        &self,
        text: &str,
        output_path: &Path,
        extra: &std::collections::HashMap<String, String>, ) -> Result<()> {
        let ctx_size: u32 = extra.get("ctx_size") .and_then(|v| v.parse().ok()) .unwrap_or(8192);
        self.ensure_server_running_with_ctx(ctx_size)?;

        let speaker = if let Some(custom_path) = extra.get("speaker_json") {
            let p = Path::new(custom_path);
            match Self::load_speaker(p) {
                Ok(s) => Some(s),
                Err(e) => {
                    warn!("[outetts] failed to load custom speaker {}: {e:#}", p.display());
                    None
                }
            }
        } else if let Some(name) = extra.get("speaker") {
            match self.speaker_path_by_name(name) {
                Ok(p) => match Self::load_speaker(&p) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        warn!("[outetts] failed to load speaker '{}': {e:#}", name);
                        None
                    }
                },
                Err(e) => {
                    warn!("[outetts] speaker '{}' not found, falling back to default: {e:#}", name);
                    self.load_default_speaker()
                }
            }
        } else {
            self.load_default_speaker()
        };

        let prompt = Self::build_prompt(text, speaker.as_ref());
        info!(
            "[outetts] prompt length: {} chars, speaker: {}, words: {}",
            prompt.len(),
            if speaker.is_some() { "yes" } else { "no" },
            speaker.map(|s| s.words.len()).unwrap_or(0) );

        let (c1, c2) = match Self::send_completion_streaming(&prompt, extra) {
            Ok(tokens) => tokens,
            Err(e) => {
                warn!(
                    "[outetts] completion failed, restarting server and retrying: {e:#}" );
                self.stop_server();
                self.ensure_server_running_with_ctx(ctx_size) .context("server restart failed after completion error")?;
                Self::send_completion_streaming(&prompt, extra) .context("completion failed even after server restart")?
            }
        };

        if c1.is_empty() || c2.is_empty() {
            anyhow::bail!("no codec tokens extracted from LLM response");
        }

        let onnx_path = self.dac_onnx_path()?;
        let audio = Self::dac_decode(&c1, &c2, &onnx_path)?;

        Self::write_wav(&audio, output_path)?;
        info!("[outetts] WAV written: {}", output_path.display());

        Ok(())
    }
}

/// ONNX Runtime environment, built once per process.
///
/// ort 2.0.0-rc.15 requires an explicit environment for every session, and
/// the runtime allows exactly one per process, so it is created here behind a
/// lock and reused. No execution provider is forced: ONNX Runtime keeps its
/// own selection policy, as it did before the update.
fn ort_environment() -> Result<&'static ort::environment::Environment> {
    static ENV: std::sync::OnceLock<ort::environment::Environment> = std::sync::OnceLock::new();
    static INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if let Some(environment) = ENV.get() {
        return Ok(environment);
    }
    let _guard = INIT.lock().map_err(|_| anyhow::anyhow!("ORT init lock poisoned"))?;
    if let Some(environment) = ENV.get() {
        return Ok(environment);
    }
    let environment = ort::init() .build() .map_err(|e| anyhow::anyhow!("cannot initialise ONNX Runtime: {e}"))?;
    let _ = ENV.set(environment);
    ENV.get() .ok_or_else(|| anyhow::anyhow!("ONNX Runtime environment unavailable"))
}

fn apply_fade_in_place(samples: &mut Vec<f32>, is_first: bool, is_last: bool) {
    let fade_len = FADE_SAMPLES.min(samples.len() / 2);
    if !is_first {
        for i in 0..fade_len {
            let gain = i as f32 / fade_len as f32;
            samples[i] *= gain;
        }
    }
    if !is_last {
        let start = samples.len() - fade_len;
        for i in 0..fade_len {
            let gain = (fade_len - i) as f32 / fade_len as f32;
            samples[start + i] *= gain;
        }
    }
}

pub fn synthesize_book(
    plugin: &OuteTTSPlugin,
    epub_path: &Path,
    output_dir: &Path,
    max_words: usize,
    max_chars: usize,
    ffmpeg: Option<&Path>,
    // Language label, used only to pick the splitting rules: this engine takes
    // no language argument of its own.
    language: Option<&str>,
    only: Option<&[String]>,
    extra: &std::collections::HashMap<String, String>,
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
    // Keep only the chapters selected in the Generate panel (None/empty = all).
    let chapters: Vec<_> = match only {
        Some(titles) if !titles.is_empty() => chapters .into_iter() .filter(|c| titles.iter().any(|t| t == &c.title)) .collect(),
        _ => chapters,
    };
    if chapters.is_empty() {
        anyhow::bail!("no chapters left after applying the chapter selection");
    }
    let total_chapters = chapters.len();
    // The book's level, written once and reused by every engine, so a job resumed
    // later does not move.
    let loudness_target =
        crate::audio_profile::loudness_target_for(output_dir, &plugin.variant_name);
    // Marks, if this book has any: the cast is read once, and every chapter is
    // cut at its marks. Without a cast this is None and everything below behaves
    // exactly as before, with the single voice from the caller.
    let cast = crate::direction::load_plan(output_dir, &crate::config::paths::reference_voices_dir()) .ok() .flatten();
    if let Some(p) = cast.as_ref() {
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!(
                "Cast found: {} characters, default speaker '{}'",
                p.speakers.len(),
                p.default_speaker ));
        }
    }
    // The profiles actually on disk: this runtime has no cloning, so a name it
    // does not know cannot become a voice, and a cast that asks for one must be
    // told rather than silently given the default.
    let installed_profiles: Vec<String> = crate::plugin_manager::outetts_installed_voices() .into_iter() .map(|v| v.id) .collect();
    // One seed per book: OuteTTS changes prosody between generations, and a
    // random seed per chunk makes the narration drift from chunk to chunk.
    let mut extra_owned = extra.clone();
    let seed_missing = extra_owned .get("seed") .map(|s| s.trim().is_empty() || s.trim() == "-1") .unwrap_or(true);
    if seed_missing {
        let nanos = std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .map(|d| d.as_nanos() as u64) .unwrap_or(42);
        let seed = (nanos ^ (nanos >> 32)) % 9_999_999 + 1;
        extra_owned.insert("seed".to_string(), seed.to_string());
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!("Auto seed for this book: {seed}"));
        }
    }
    let extra = &extra_owned;
    std::fs::create_dir_all(output_dir)?;
    let recovery_path = output_dir.join("failed_chunks.json");

    if let Some(cb) = progress.as_deref_mut() {
        cb(&format!("Extracted {total_chapters} chapters"));
    }

    plugin.ensure_server_running()?;

    let mut recovery_state = recovery::RecoveryState::load(output_dir).unwrap_or_default();

    let chunking_changed = recovery_state.reset_if_chunking_changed();
    recovery_state.set_meta(recovery::RecoveryMeta {
        engine_id: Some(plugin.variant_name.clone()),
        reference_audio: None,
        voice: None,
        language: None,
        extra: extra.clone(),
        generated_at: Some(recovery::now_stamp()),
        chunker_version: recovery::CURRENT_CHUNKER_VERSION,
    });
    // Persist immediately so the retry commands can resolve the engine even
    // if the very first chapter fails or is stopped.
    let _ = recovery_state.save(output_dir);
    if chunking_changed {
        if let Some(cb) = progress.as_deref_mut() {
            cb("Text extraction/chunking changed: previous chunk records were discarded, the book will be re-synthesized.");
        }
    }
    let mut done_count = 0usize;
    let mut failed_count = 0usize;
    let mut rate_guard = crate::audio_check::RateGuard::new();
    // One warning per character, not per block.
    let mut warned_speakers: Vec<String> = Vec::new();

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
        // segment is chunked with the usual budget. A piece carries the text and
        // the character whose profile will speak it.
        let work: Vec<(String, Option<String>, Option<String>, Option<crate::direction::Direction>)> =
            match cast.as_ref() {
                Some(p) => {
                    let cut = crate::direction::segments(
                        &chapter.text,
                        p.marks_for(&chapter.title),
                        &p.default_speaker, );
                    let cut = if cut.is_empty() {
                        vec![crate::direction::Segment {
                            text: chapter.text.clone(),
                            speaker: p.default_speaker.clone(),
                            direction: None,
                        }]
                    } else {
                        cut
                    };
                    let mut items = Vec::new();
                    for segment in cut {
                        let profile = p.speaker(&segment.speaker).and_then(|s| s.voice.clone());
                        for piece in chunker::chunk_text(&segment.text, max_words, max_chars, language) {
                            items.push((piece, Some(segment.speaker.clone()), profile.clone(), None));
                        }
                    }
                    items
                }
                None => chunker::chunk_text(&chapter.text, max_words, max_chars, language) .into_iter() .map(|text| (text, None, None, None)) .collect(),
            };
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!(
                "Chapter {}/{}: {} ({} chunks)",
                i + 1, total_chapters, chapter.title, work.len() ));
        }

        let mut pieces = crate::direction::PieceList {
            version: crate::direction::CURRENT_VERSION,
            chapter: chapter.title.clone(),
            pieces: Vec::new(),
        };
        let mut wavs = Vec::with_capacity(work.len());
        for (j, (chunk_text, speaker_id, profile, _direction)) in work.iter().enumerate() {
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

            // Voice for this piece: the character's speaker profile. A profile
            // path set for the whole session is cleared, otherwise it would win
            // over every character in the cast.
            let mut chunk_extra = extra.clone();
            if let (Some(_), Some(id), Some(name)) = (cast.as_ref(), speaker_id.as_ref(), profile.as_ref()) {
                chunk_extra.insert("speaker".into(), name.clone());
                chunk_extra.remove("speaker_json");
                if !installed_profiles.iter().any(|p| p == name)
                    && !warned_speakers.iter().any(|s| s == id)
                {
                    warned_speakers.push(id.clone());
                    let list = if installed_profiles.is_empty() {
                        "none is installed".to_string()
                    } else {
                        installed_profiles.join(", ")
                    };
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!(
                            "WARN: '{id}' asks for the profile '{name}', which is not on disk ({list}): the default profile is used" ));
                    }
                }
            }
            match plugin.synthesize_chunk_internal(chunk_text, &wav_path, &chunk_extra) {
                Ok(()) => {
                    let suspicion = crate::audio_check::wav_duration_seconds(&wav_path) .and_then(|secs| {
                            rate_guard.observe(chunk_text.chars().count(), secs)
                        });
                    if let Some(reason) = suspicion {
                        failed_count += 1;
                        warn!("chunk {}/{} looks incomplete: {reason}", j + 1, work.len());
                        if let Some(cb) = progress.as_deref_mut() {
                            cb(&format!(
                                "WARN: chunk {}/{} looks incomplete ({reason}). Retry it in Error Recovery.",
                                j + 1,
                                work.len() ));
                        }
                        recovery_state.mark_failed(&chapter.title, j, chunk_text, &reason);
                    } else {
                        recovery_state.mark_done(&chapter.title, j);
                        pieces.pieces.push(crate::direction::Piece {
                            index: j,
                            speaker: speaker_id.clone().unwrap_or_default(),
                            direction: None,
                            chars: chunk_text.chars().count(),
                            file: wav_path .file_name() .map(|n| n.to_string_lossy().to_string()),
                        });
                        wavs.push(wav_path);
                        done_count += 1;
                    }
                }
                Err(e) => {
                    failed_count += 1;
                    warn!("chunk {}/{} failed: {e:#}", j + 1, work.len());
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!("WARN: chunk {}/{} failed: {}", j + 1, work.len(),
                            e.to_string().lines().next().unwrap_or(&e.to_string())));
                    }
                    recovery_state.mark_failed(&chapter.title, j, chunk_text, &format!("{e:#}"));
                }
            }
        }

        // The piece list is what lets a retry reproduce the same voice for this
        // block.
        if cast.is_some() {
            if let Err(e) = crate::direction::save_pieces(output_dir, &pieces) {
                warn!("cannot write the piece list for '{}': {e:#}", chapter.title);
            }
        }

        let chapter_failed = recovery_state .failed .get(&chapter.title) .map(|v| !v.is_empty()) .unwrap_or(false);
        if chapter_failed {
            let n = recovery_state .failed .get(&chapter.title) .map(|v| v.len()) .unwrap_or(0);
            if let Some(cb) = progress.as_deref_mut() {
                cb(&format!(
                    "Merge skipped for '{}': {n} chunk(s) failed. Retry them in Error Recovery, then use Merge All Chunks.",
                    chapter.title ));
            }
        } else if !wavs.is_empty() {
            // Level drift between blocks is audible as "the mix changed". A
            // linear gain per block towards the book's target, peaks kept under
            // the ceiling, nothing else touched.
            crate::loudness::match_chapter_blocks(
                &wavs,
                loudness_target,
                &mut progress, );
            let base = crate::utils::sanitize_filename(&chapter.title);
            match merger::merge_chapter(&wavs, output_dir, &base, ffmpeg) {
                Ok(path) => {
                    if let Some(cb) = progress.as_deref_mut() {
                        cb(&format!(
                            "Merged {} chunk(s) into {}",
                            wavs.len(),
                            path.display() ));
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
            serde_json::to_string_pretty(&recovery_state).unwrap_or_else(|_| "{}".to_string()), );
        if let Some(cb) = progress.as_deref_mut() {
            cb(&format!("Chapter {}/{} done", i + 1, total_chapters));
        }
    }

    plugin.stop_server();

    if let Some(cb) = progress.as_deref_mut() {
        cb(&format!(
            "Done: {done_count} chunks synthesized, {failed_count} failed across {total_chapters} chapters" ));
    }
    Ok(done_count)
}

#[async_trait]
impl BaseTTSPlugin for OuteTTSPlugin {
    fn name(&self) -> &str {
        &self.variant_name
    }

    fn plugin_type(&self) -> &str {
        "llama_server"
    }

    fn is_installed(&self) -> bool {
        self.backbone_gguf().is_ok() && self.dac_onnx_path().is_ok()
    }

    async fn load_model(&self, model_id: &str) -> Result<EngineHandle> {
        let backbone = self.backbone_gguf()?;
        let dac = self.dac_onnx_path()?;
        info!("[outetts] loading: backbone={}, dac={}", backbone.display(), dac.display());
        Self::find_llama_server().context("llama-server not found")?;
        self.ensure_server_running()?;
        Ok(EngineHandle {
            engine_id: self.variant_name.clone(),
            model_id: model_id.to_string(),
        })
    }

    async fn synthesize(&self, _handle: &EngineHandle, request: &SynthesizeRequest) -> Result<()> {
        let output_path = Path::new(&request.output_path);
        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // This engine has no cloning and reads a speaker profile by name, which
        // travels in `extra["speaker"]`. A voice chosen in the UI or by the
        // audition round arrives as `request.voice`, so it must be turned into
        // the key the runtime knows — otherwise the profile is ignored and the
        // default one speaks.
        let mut extra = request.extra.clone();
        if let Some(voice) = request.voice.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            if !extra.contains_key("speaker") && !extra.contains_key("speaker_json") {
                extra.insert("speaker".into(), voice.to_string());
            }
        }
        self.synthesize_chunk_internal(&request.text, output_path, &extra)
    }

    async fn unload(&self, _handle: &EngineHandle) -> Result<()> {
        self.stop_server();
        info!("[outetts] unloaded");
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Drop for OuteTTSPlugin {
    fn drop(&mut self) {
        self.stop_server();
    }
}
