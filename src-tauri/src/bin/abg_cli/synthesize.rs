//! synthesize tools of abg-cli.
use super::*;

pub(crate) async fn run_synthesize(args: SynthArgs) -> Result<PathBuf> {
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

pub(crate) async fn tool_synthesize(args: &serde_json::Value) -> Result<String> {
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
