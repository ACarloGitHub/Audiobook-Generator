//! generate tools of abg-cli.
use super::*;

/// Same rule as the desktop app: intermediate chunk folders are deleted
/// only when there are no failed chunks; otherwise everything is kept
/// and the failed chapters are reported (they feed the recover tool).
pub(crate) fn cleanup_cli(out: &Path) -> String {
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

pub(crate) async fn tool_generate(args: &serde_json::Value) -> Result<String> {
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

/// Run generation as a detached process. Reads all parameters from the
/// job state file, runs the synthesis, and writes progress/result back.
/// This function exists so that the MCP server can respond immediately
/// while generation continues in a separate OS process that survives
/// even if the MCP server (abg-cli --mcp) exits.
pub(crate) async fn run_internal_generate(job_id: String) -> Result<String> {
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

    let engine_c = params.engine.clone();
    let epub = PathBuf::from(&params.epub);
    let out = PathBuf::from(&params.output_dir);
    let voice = params.voice.clone();
    let language = params.language.clone();
    let reference = params.reference.clone();
    let only = params.only.clone();
    let extra = params.extra.clone();
    let max_words = params.max_words;
    let max_chars = params.max_chars;
    let n: usize = tokio::task::spawn_blocking(move || {
        let request = audiobook_generator_lib::book_synthesis::BookSynthesis {
            engine: &engine_c,
            epub_path: &epub,
            output_dir: &out,
            max_words,
            max_chars,
            ffmpeg: ffmpeg.as_deref(),
            voice: voice.as_deref(),
            language: language.as_deref(),
            reference_audio: reference.as_deref(),
            extra: &extra,
            only: only.as_deref(),
        };
        audiobook_generator_lib::book_synthesis::synthesize_book(&request, Some(cb))
    })
    .await
    .context("synthesis task panicked")??;

    // The verdict is appended once, by `finish_job`, from the same folder: doing
    // it here too printed it twice.
    let mut msg = format!("Done: {n} chunks synthesized into {}", out_msg.display());
    if params.delete_chunks {
        msg.push_str(&cleanup_cli(&out_msg));
    }
    Ok(msg)
}
