//! recover tools of abg-cli.
use super::*;

/// Run chunk retry in the background, updating job state as it goes.
pub(crate) async fn run_retry(book_dir: PathBuf, chapter_filter: Option<String>, job_id: String) {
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

pub(crate) async fn tool_recover(args: &serde_json::Value) -> Result<String> {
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
