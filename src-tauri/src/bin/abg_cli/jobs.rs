//! jobs tools of abg-cli.
use super::*;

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
pub(crate) fn spawn_outside_tree(exe: &Path, args: &[&str]) -> Result<u32> {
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
pub(crate) fn spawn_outside_tree(exe: &Path, args: &[&str]) -> Result<u32> {
    use std::process::{Command, Stdio};
    let child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to spawn detached process")?;
    let pid = child.id();
    drop(child);
    Ok(pid)
}

pub(crate) fn jobs_dir() -> PathBuf {
    config::paths::app_data_dir().join("jobs")
}

pub(crate) fn generate_job_id(prefix: &str) -> String {
    let secs = std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .map(|d| d.as_secs()) .unwrap_or(0);
    format!("{prefix}_{secs}")
}

pub(crate) fn job_file_path(job_id: &str) -> PathBuf {
    jobs_dir().join(format!("{job_id}.json"))
}

pub(crate) fn save_job_state(state: &JobState) {
    let _ = std::fs::create_dir_all(jobs_dir());
    if let Ok(body) = serde_json::to_string(state) {
        let _ = std::fs::write(job_file_path(&state.job_id), body);
    }
}

pub(crate) fn load_job_state(job_id: &str) -> Option<JobState> {
    let body = std::fs::read_to_string(job_file_path(job_id)).ok()?;
    serde_json::from_str(&body).ok()
}

pub(crate) fn update_job_progress(job_id: &str, msg: &str) {
    if let Some(mut state) = load_job_state(job_id) {
        state.progress = Some(msg.to_string());
        save_job_state(&state);
    }
}

pub(crate) fn finish_job(job_id: &str, outcome: Result<String, String>) {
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
pub(crate) fn pid_is_alive(pid: u32) -> bool {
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
pub(crate) fn ensure_no_concurrent_job() -> Result<()> {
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
pub(crate) fn refresh_job_liveness(state: &mut JobState) {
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
