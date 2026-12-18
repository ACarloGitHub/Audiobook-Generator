use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use async_trait::async_trait;
use tracing::{info, warn};

use crate::base_plugin::{BaseTTSPlugin, EngineHandle, SynthesizeRequest};
use crate::chunker;
use crate::recovery;
use crate::plugin_manager::QwenPaths;

/// Boolean engine flags are carried as strings in `extra`; accept the usual
/// spellings so the CLI, the GUI and the MCP server agree.
fn extra_flag(extra: &std::collections::HashMap<String, String>, key: &str) -> bool {
    extra
        .get(key)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"))
        .unwrap_or(false)
}

/// Canonical `--lang` label accepted by qwen-tts. The runtime knows exactly
/// these labels (plus `auto`); anything else makes it exit, so unknown
/// labels fall back to autodetect.
fn qwen_language(label: Option<&str>) -> &'static str {
    match label.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("italian") => "Italian",
        Some("english") => "English",
        Some("french") => "French",
        Some("german") => "German",
        Some("spanish") => "Spanish",
        Some("portuguese") => "Portuguese",
        Some("russian") => "Russian",
        Some("japanese") => "Japanese",
        Some("korean") => "Korean",
        Some("chinese") => "Chinese",
        _ => "auto",
    }
}

pub struct QwenPlugin {
    pub paths: QwenPaths,
    pub variant_name: String,
    inner: Mutex<Option<()>>,
    current: Mutex<Option<String>>,
}

impl QwenPlugin {
    pub fn new(paths: QwenPaths, variant_name: &str) -> Self {
        Self {
            paths,
            variant_name: variant_name.to_string(),
            inner: Mutex::new(None),
            current: Mutex::new(None),
        }
    }

    fn resolve_talker_gguf(&self) -> Result<PathBuf> {
        let variant_dir = self.paths.models_dir.join(&self.variant_name);
        for name in ["talker-Q4_K_M.gguf", "talker-Q8_0.gguf", "talker-BF16.gguf"] {
            let p = variant_dir.join(name);
            if p.exists() {
                return Ok(p);
            }
        }
        anyhow::bail!(
            "no Qwen3-TTS talker GGUF found in {}. Download from the Models panel.",
            variant_dir.display()
        );
    }

    fn resolve_tokenizer_gguf(&self) -> Result<PathBuf> {
        for name in ["tokenizer-Q4_K_M.gguf", "tokenizer-Q8_0.gguf", "tokenizer-BF16.gguf"] {
            let p = self.paths.tokenizer_dir.join(name);
            if p.exists() {
                return Ok(p);
            }
        }
        anyhow::bail!(
            "no Qwen3-TTS tokenizer GGUF found in {}. Download from the Models panel.",
            self.paths.tokenizer_dir.display()
        );
    }

    fn find_qwen_tts_binary() -> Result<PathBuf> {
        let exe_name = if cfg!(windows) { "qwen-tts.exe" } else { "qwen-tts" };
        if let Some(p) = crate::sidecars::sidecar_binary("qwentts", exe_name) {
            return Ok(p);
        }
        anyhow::bail!(
            "qwen-tts binary not found. It ships inside the installer; reinstall the app or, for development, place it in resources/qwentts/."
        )
    }

    /// Get the directory containing the qwen-tts binary (for DLL resolution).
    fn binary_dir() -> Result<PathBuf> {
        Ok(Self::find_qwen_tts_binary()?
            .parent()
            .ok_or_else(|| anyhow::anyhow!("cannot get parent of qwen-tts binary"))?
            .to_path_buf())
    }

    /// Get the shared CUDA runtime DLL directory (single copy used by all engines).
    fn cuda_shared_dir() -> Option<PathBuf> {
        crate::sidecars::sidecar_dir("cuda-shared")
    }

    fn parse_variant_mode(&self) -> &'static str {
        if self.variant_name.contains("CustomVoice") {
            "customvoice"
        } else if self.variant_name.contains("VoiceDesign") {
            "voicedesign"
        } else {
            "base"
        }
    }

    fn build_command(
        &self,
        talker: &Path,
        tokenizer: &Path,
        request: &SynthesizeRequest,
        output_path: &Path,
    ) -> Result<std::process::Command> {
        let binary = Self::find_qwen_tts_binary()?;
        // GPU-only rule: refuse to run when no GPU backend is visible
        // (never fall back to CPU silently).
        crate::gpu_guard::ensure_gpu()?;
        let mut cmd = std::process::Command::new(&binary);
        crate::utils::hide_console_window(&mut cmd);

        // Ensure the qwen-tts binary dir and the shared CUDA runtime dir
        // are visible to the loader (PATH on Windows, LD_LIBRARY_PATH on
        // Linux, DYLD_LIBRARY_PATH on macOS).
        let mut path_dirs = vec![Self::binary_dir()?];
        if let Some(cuda_dir) = Self::cuda_shared_dir() {
            path_dirs.push(cuda_dir);
        }
        crate::sidecars::apply_loader_path(&mut cmd, &path_dirs);

        cmd.arg("--model").arg(talker);
        cmd.arg("--codec").arg(tokenizer);
        cmd.arg("-o").arg(output_path);

        // Language. qwen-tts matches the label against the GGUF language
        // table and exits with "unknown language" on a label it does not
        // know; an unknown label therefore degrades to autodetect instead of
        // failing the chunk.
        cmd.arg("--lang").arg(qwen_language(request.language.as_deref()));

        // Mode-specific args
        let mode = self.parse_variant_mode();
        match mode {
            "customvoice" => {
                if let Some(speaker) = &request.voice {
                    cmd.arg("--speaker").arg(speaker);
                }
                if let Some(instruct) = request.extra.get("instruct") {
                    if !instruct.is_empty() {
                        cmd.arg("--instruct").arg(instruct);
                    }
                }
            }
            "voicedesign" => {
                if let Some(instruct) = request.extra.get("instruct") {
                    cmd.arg("--instruct").arg(instruct);
                }
            }
            "base" => {
                if let Some(ref_wav) = request.reference_audio.as_ref() {
                    cmd.arg("--ref-wav").arg(ref_wav);
                    if let Some(ref_text) = request.extra.get("ref_text") {
                        // Write ref_text to a temp file because --ref-text expects a path
                        let temp = std::env::temp_dir().join(format!("qwen_ref_text_{}.txt", std::process::id()));
                        std::fs::write(&temp, ref_text)?;
                        cmd.arg("--ref-text").arg(&temp);
                    }
                }
            }
            _ => {}
        }

        // Sampling parameters (from extra)
        if let Some(v) = request.extra.get("temp") {
            cmd.arg("--temp").arg(v);
        }
        if let Some(v) = request.extra.get("top_k") {
            cmd.arg("--top-k").arg(v);
        }
        if let Some(v) = request.extra.get("top_p") {
            cmd.arg("--top-p").arg(v);
        }
        if let Some(v) = request.extra.get("rep_pen") {
            cmd.arg("--rep-pen").arg(v);
        }
        if let Some(v) = request.extra.get("seed") {
            if v != "-1" {
                cmd.arg("--seed").arg(v);
            }
        }
        if let Some(v) = request.extra.get("max_new") {
            cmd.arg("--max-new").arg(v);
        }
        // Sub-talker (Code Predictor) sampling: separate stack, official
        // defaults 0.9 / 50 / 1.0.
        if let Some(v) = request.extra.get("sub_temp") {
            cmd.arg("--sub-temp").arg(v);
        }
        if let Some(v) = request.extra.get("sub_top_k") {
            cmd.arg("--sub-top-k").arg(v);
        }
        if let Some(v) = request.extra.get("sub_top_p") {
            cmd.arg("--sub-top-p").arg(v);
        }
        // Codec decode window: a chunk longer than this is decoded in
        // several passes (each seam leaves a small residual), and the window
        // is also a VRAM knob.
        if let Some(v) = request.extra.get("codec_chunk_dur") {
            cmd.arg("--codec-chunk-dur").arg(v);
        }
        if let Some(v) = request.extra.get("codec_left_dur") {
            cmd.arg("--codec-left-dur").arg(v);
        }
        if extra_flag(&request.extra, "greedy") {
            cmd.arg("--greedy");
        }
        if extra_flag(&request.extra, "no_fa") {
            cmd.arg("--no-fa");
        }
        if extra_flag(&request.extra, "clamp_fp16") {
            cmd.arg("--clamp-fp16");
        }

        // Text goes to stdin
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        Ok(cmd)
    }
}

/// One Qwen3-TTS book run: reference preflight, variant mode and per-piece
/// request; the shared loop carries chapters, recovery, rate guard and merge.
struct QwenBook<'a> {
    plugin: &'a QwenPlugin,
    mode: &'static str,
    warned_speakers: Vec<String>,
}

impl<'a> crate::book_loop::BookEngine for QwenBook<'a> {
    fn engine_id(&self) -> &str {
        &self.plugin.variant_name
    }

    fn prepare(
        &mut self,
        spec: &crate::book_loop::BookSpec<'_>,
        extra: &mut std::collections::HashMap<String, String>,
        progress: &mut crate::book_loop::Progress,
    ) -> Result<()> {
        // Reference preflight: Qwen clones with the x-vector of the clip and, when
        // a transcript is given, switches to ICL (reference text + codes). A
        // mismatched transcript or a clip with long pauses degrades every chunk.
        if let Some(path) = spec.reference_audio {
            if let Some(info) = crate::audio_check::reference_info(Path::new(path)) {
                let mut messages: Vec<String> = Vec::new();
                // The window is model data: read it, never restate it here.
                if let Some((min, max)) =
                    crate::plugin_manager::reference_clip_seconds(&self.plugin.variant_name)
                {
                    if info.duration_seconds < min || info.duration_seconds > max {
                        messages.push(format!(
                            "reference is {:.1}s: Qwen voice cloning is designed for {min:.0}-{max:.0}s clips",
                            info.duration_seconds
                        ));
                    }
                }
                if info.longest_silence_seconds > 1.5 {
                    messages.push(format!(
                        "reference contains a {:.1}s pause: the model imitates the sample's delivery",
                        info.longest_silence_seconds
                    ));
                }
                if let Some(text) = extra.get("ref_text") {
                    let words = text.split_whitespace().count();
                    if words > 0 {
                        let rate = words as f64 / info.duration_seconds.max(0.1);
                        if !(0.5..=6.0).contains(&rate) {
                            messages.push(format!(
                                "reference transcript looks mismatched: {words} words in {:.1}s ({rate:.1} words/s); the transcript is used verbatim in ICL mode, so it must be exact",
                                info.duration_seconds
                            ));
                        }
                    }
                }
                for message in messages {
                    warn!("[qwen3tts] {message}");
                    crate::book_loop::say(progress, &format!("WARN: {message}"));
                }
            }
        }
        Ok(())
    }

    fn recovery_meta(
        &self,
        spec: &crate::book_loop::BookSpec<'_>,
        extra: &std::collections::HashMap<String, String>,
    ) -> recovery::RecoveryMeta {
        recovery::RecoveryMeta {
            engine_id: Some(self.plugin.variant_name.clone()),
            reference_audio: spec.reference_audio.map(|s| s.to_string()),
            voice: spec.voice.map(|s| s.to_string()),
            language: spec.language.map(|s| s.to_string()),
            extra: extra.clone(),
            generated_at: Some(recovery::now_stamp()),
            chunker_version: recovery::CURRENT_CHUNKER_VERSION,
        }
    }

    fn plan_chapter(
        &mut self,
        chapter: &crate::input::Chapter,
        cast: Option<&crate::direction::Plan>,
        _extra: &std::collections::HashMap<String, String>,
        max_words: usize,
        max_chars: usize,
        language: Option<&str>,
        _progress: &mut crate::book_loop::Progress,
    ) -> Result<Vec<crate::book_loop::WorkPiece>> {
        let mut work = Vec::new();
        match cast {
            Some(p) => {
                for segment in crate::book_loop::cast_segments(&chapter.text, p, &chapter.title) {
                    let speaker_default = p .speaker(&segment.speaker) .and_then(|s| s.direction.clone());
                    let chosen = segment.direction.clone().or(speaker_default);
                    let instruct = chosen .as_ref() .and_then(|d| d.instruct.clone()) .filter(|text| !text.trim().is_empty());
                    let direction = if instruct.is_some() && p.speaker(&segment.speaker).is_some() {
                        chosen.clone()
                    } else {
                        None
                    };
                    for piece in chunker::chunk_text(&segment.text, max_words, max_chars, language) {
                        work.push(crate::book_loop::WorkPiece {
                            text: piece,
                            speaker: Some(segment.speaker.clone()),
                            payload: instruct.clone(),
                            direction: direction.clone(),
                        });
                    }
                }
            }
            None => {
                for text in crate::book_loop::plain_chunks(&chapter.text, max_words, max_chars, language) {
                    work.push(crate::book_loop::WorkPiece {
                        text,
                        speaker: None,
                        payload: None,
                        direction: None,
                    });
                }
            }
        }
        Ok(work)
    }

    fn build_request(
        &mut self,
        piece: &crate::book_loop::WorkPiece,
        wav_path: &Path,
        ctx: &crate::book_loop::PieceCtx<'_>,
        progress: &mut crate::book_loop::Progress,
    ) -> Result<SynthesizeRequest> {
        // Voice and instruction for this piece: the character's own, falling
        // back to the single voice from the caller. A preset and a clip never
        // travel together. During a cast run the book-wide instruction is
        // removed first, so one character never inherits another's, and only
        // a character's own instruction is put back.
        let mut req_voice = ctx.spec.voice.map(|s| s.to_string());
        let mut req_reference = ctx.spec.reference_audio.map(|s| s.to_string());
        let mut chunk_extra = ctx.extra.clone();
        if let (Some(p), Some(id)) = (ctx.cast, piece.speaker.as_ref()) {
            if let Some(speaker) = p.speaker(id) {
                match self.mode {
                    "base" => {
                        req_voice = None;
                        if speaker.reference_audio.is_none() && speaker.voice.is_some() {
                            // This variant speaks a clip only: a preset voice in
                            // the cast cannot be honoured.
                            if !self.warned_speakers.iter().any(|s| s == id) {
                                self.warned_speakers.push(id.clone());
                                crate::book_loop::say(
                                    progress,
                                    &format!(
                                        "WARN: '{id}' has no clip and this variant takes no preset voices: the session reference is used"
                                    ),
                                );
                            }
                        }
                        if let Some(clip) = speaker.reference_audio.clone() {
                            let same_clip = ctx.spec.reference_audio
                                .map(|session| crate::direction::same_recording(std::path::Path::new(session), std::path::Path::new(&clip)))
                                .unwrap_or(false);
                            req_reference = Some(clip);
                            // The transcript belongs to the clip: without one
                            // the clone runs in x-vector mode, and the
                            // session's transcript must never be attached to
                            // a recording it does not describe. When the
                            // character speaks the very clip the session
                            // carries, that transcript is exactly right and
                            // stays.
                            match speaker.transcript.as_ref() {
                                Some(text) => {
                                    chunk_extra.insert("ref_text".into(), text.clone());
                                }
                                None if same_clip => {}
                                None => {
                                    chunk_extra.remove("ref_text");
                                    // Without the text of the clip the clone
                                    // imitates the timbre only: say it once per
                                    // character, never per block.
                                    if !self.warned_speakers.iter().any(|s| s == id) {
                                        self.warned_speakers.push(id.clone());
                                        crate::book_loop::say(
                                            progress,
                                            &format!(
                                                "WARN: '{id}' has a clip with no transcript: the clone imitates the timbre only and is less faithful. Ask the user for the text of the recording"
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    "customvoice" => {
                        // A clip on this variant cannot be honoured, and silence
                        // would look like the character speaks with its own
                        // voice.
                        if speaker.voice.is_none() && speaker.reference_audio.is_some() {
                            if !self.warned_speakers.iter().any(|s| s == id) {
                                self.warned_speakers.push(id.clone());
                                crate::book_loop::say(
                                    progress,
                                    &format!(
                                        "WARN: '{id}' points at a clip and this variant does not clone: the clip is ignored"
                                    ),
                                );
                            }
                        }
                        req_voice = speaker.voice.clone().or(req_voice);
                        req_reference = None;
                    }
                    _ => {
                        // Voice Design builds the voice from the description.
                        req_voice = None;
                        req_reference = None;
                    }
                }
                chunk_extra.remove("instruct");
                if let Some(instruction) = piece.payload.as_ref() {
                    chunk_extra.insert("instruct".into(), instruction.clone());
                } else if self.mode == "voicedesign" {
                    let book_wide = ctx.extra.get("instruct").cloned().unwrap_or_default();
                    if !book_wide.trim().is_empty() {
                        chunk_extra.insert("instruct".into(), book_wide);
                        if !self.warned_speakers.iter().any(|s| s == id) {
                            self.warned_speakers.push(id.clone());
                            crate::book_loop::say(
                                progress,
                                &format!(
                                    "WARN: '{id}' has no description of its own: the book-wide instruction is used"
                                ),
                            );
                        }
                    }
                }
            }
        }
        Ok(SynthesizeRequest {
            text: piece.text.clone(),
            output_path: wav_path.to_string_lossy().to_string(),
            reference_audio: req_reference,
            language: ctx.spec.language.map(|s| s.to_string()),
            voice: req_voice,
            extra: chunk_extra,
        })
    }

    fn synthesize(&mut self, request: &SynthesizeRequest) -> Result<()> {
        synthesize_chunk(self.plugin, request)
    }
}

pub fn synthesize_book(
    plugin: &QwenPlugin,
    epub_path: &Path,
    output_dir: &Path,
    max_words: usize,
    max_chars: usize,
    ffmpeg: Option<&Path>,
    voice: Option<&str>,
    language: Option<&str>,
    reference_audio: Option<&str>,
    only: Option<&[String]>,
    extra: &std::collections::HashMap<String, String>,
    progress: Option<Box<dyn FnMut(&str) + Send>>,
) -> Result<usize> {
    let spec = crate::book_loop::BookSpec {
        epub_path,
        output_dir,
        max_words,
        max_chars,
        ffmpeg,
        voice,
        language,
        reference_audio,
        only,
    };
    let mut run = QwenBook {
        plugin,
        mode: plugin.parse_variant_mode(),
        warned_speakers: Vec::new(),
    };
    crate::book_loop::run_book(&mut run, &spec, extra, progress)
}

fn synthesize_chunk(plugin: &QwenPlugin, request: &SynthesizeRequest) -> Result<()> {
    let output_path = Path::new(&request.output_path);
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let talker = plugin.resolve_talker_gguf()?;
    let tokenizer = plugin.resolve_tokenizer_gguf()?;

    let mut cmd = plugin.build_command(&talker, &tokenizer, request, output_path)?;

    info!(
        "qwen-tts command: {:?} (variant: {})",
        cmd,
        plugin.variant_name
    );

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn qwen-tts: {}", QwenPlugin::find_qwen_tts_binary().map(|p| p.display().to_string()).unwrap_or_default()))?;
    crate::job_object::assign_child(&child);
    // Write text to stdin
    if let Some(stdin) = child.stdin.take() {
        use std::io::Write;
        let mut stdin = stdin;
        stdin.write_all(request.text.as_bytes())
            .with_context(|| "failed to write text to qwen-tts stdin")?;
    }

    let output = child.wait_with_output()
        .with_context(|| "failed to wait for qwen-tts")?;

    if !output.status.success() {
        anyhow::bail!(
            "qwen-tts exited with status {}: {}",
            output.status,
            crate::utils::process_error_detail(&output.stdout, &output.stderr)
        );
    }

    if !output_path.exists() {
        anyhow::bail!("qwen-tts exited successfully but output file {} was not created", output_path.display());
    }

    Ok(())
}

#[async_trait]
impl BaseTTSPlugin for QwenPlugin {
    fn name(&self) -> &str {
        &self.variant_name
    }

    fn plugin_type(&self) -> &str {
        "external_process"
    }

    fn is_installed(&self) -> bool {
        let talker_ok = self.resolve_talker_gguf().is_ok();
        let tokenizer_ok = self.resolve_tokenizer_gguf().is_ok();
        talker_ok && tokenizer_ok
    }

    async fn load_model(&self, model_id: &str) -> Result<EngineHandle> {
        let talker = self.resolve_talker_gguf()?;
        let tokenizer = self.resolve_tokenizer_gguf()?;
        info!("loading Qwen3-TTS: {}", self.variant_name);
        info!("talker: {}", talker.display());
        info!("tokenizer: {}", tokenizer.display());

        // Verify the qwen-tts binary exists
        Self::find_qwen_tts_binary()
            .with_context(|| "qwen-tts binary not found")?;

        *self.inner.lock().unwrap() = Some(());
        *self.current.lock().unwrap() = Some(model_id.to_string());

        Ok(EngineHandle {
            engine_id: self.variant_name.clone(),
            model_id: model_id.to_string(),
        })
    }

    async fn synthesize(&self, _handle: &EngineHandle, request: &SynthesizeRequest) -> Result<()> {
        let output_path = Path::new(&request.output_path).to_path_buf();
        let text = request.text.clone();

        let talker = self.resolve_talker_gguf()?;
        let tokenizer = self.resolve_tokenizer_gguf()?;
        let mut cmd = self.build_command(&talker, &tokenizer, request, &output_path)?;

        info!("qwen-tts command: {:?}", cmd);

        let mut child = cmd.spawn()
            .with_context(|| "failed to spawn qwen-tts")?;
        crate::job_object::assign_child(&child);
        if let Some(stdin) = child.stdin.take() {
            use std::io::Write;
            let mut stdin = stdin;
            stdin.write_all(text.as_bytes())?;
        }

        let output = child.wait_with_output()
            .with_context(|| "failed to wait for qwen-tts")?;

        if !output.status.success() {
            anyhow::bail!(
                "qwen-tts exited with status {}: {}",
                output.status,
                crate::utils::process_error_detail(&output.stdout, &output.stderr)
            );
        }

        if !output_path.exists() {
            anyhow::bail!("qwen-tts exited successfully but output file was not created");
        }

        Ok(())
    }

    async fn unload(&self, _handle: &EngineHandle) -> Result<()> {
        *self.inner.lock().unwrap() = None;
        *self.current.lock().unwrap() = None;
        info!("Qwen3-TTS engine unloaded");
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(all(test, feature = "local-tests"))]
#[path = "../../../../AudiobookGenerator-Tests/rust/plugins/qwen3tts/plugin_tests.rs"]
mod tests;
