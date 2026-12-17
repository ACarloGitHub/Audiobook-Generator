import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { escapeHtml, hardwareLine } from "./helpers";
import { renderEngineStrip } from "./engine-strip";
import { state } from "./state";
import type { EngineStatus, ModelListEntry } from "./types";

export async function loadModels(): Promise<ModelListEntry[]> {
  return await invoke<ModelListEntry[]>("list_models");
}

/**
 * Downloads currently running, keyed by the Models-panel row name.
 *
 * This state must live OUTSIDE the rendered HTML: the panel is re-rendered
 * from scratch whenever anything else changes (another download finishing,
 * an engine status refresh), and a button whose "downloading" state only
 * existed in the DOM reverted to "Download" while the transfer was still
 * running — the user then clicked it again and two writers fought over the
 * same .part file.
 */
interface ActiveDownload {
  bytes: number;
  total: number;
  file: string;
}
const downloadsInFlight = new Map<string, ActiveDownload>();

/** Per-million style percentage, or null while the size is still unknown. */
function downloadPercent(info: ActiveDownload): number | null {
  if (!info.total) return null;
  return Math.min(100, Math.floor((info.bytes / info.total) * 100));
}

function downloadButtonLabel(info: ActiveDownload | undefined): string {
  if (!info) return "Download";
  const pct = downloadPercent(info);
  return pct === null ? "Downloading..." : `Downloading... ${pct}%`;
}

/** Any download running right now? Then no new one may start. */
function downloadInProgress(): boolean {
  return downloadsInFlight.size > 0;
}

/** True once the backend progress listener is registered (it must be only once). */
let modelsProgressListening = false;
let wizardProgressListening = false;

/**
 * Paint the live percentage on the row's button without re-rendering the panel,
 * so a 1.16 GB download does not rebuild the whole page (and wipe the log).
 */
function updateRowProgress(model: string, file: string, bytes: number, total: number): void {
  const info = downloadsInFlight.get(model);
  if (!info) return;
  info.bytes = bytes;
  info.total = total;
  info.file = file;
  const selector = `button[data-downloading][data-model="${model.replace(/"/g, '\\"')}"]`;
  const button = document.querySelector(selector) as HTMLButtonElement | null;
  if (button) button.textContent = downloadButtonLabel(info);
}

export function renderModels(status: EngineStatus, models: ModelListEntry[]): string {
  const installedCount = models.filter((m) => m.installed).length;
  const missingCount = models.length - installedCount;

  const engineRows = models
    .map((m) => {
      const statusBadge = m.installed
        ? `<span class="status-dot status-installed"></span> installed`
        : m.supported
        ? `<span class="status-dot status-missing"></span> not installed`
        : `<span class="status-dot status-planned"></span> planned`;
      const active = downloadsInFlight.get(m.name);
      const actionBtn = m.installed
        ? `<button class="btn-secondary btn-small" data-action="remove" data-model="${escapeHtml(m.name)}">Remove</button>`
        : m.supported
        ? active
          ? `<button class="btn-primary btn-small" disabled data-downloading="1" data-model="${escapeHtml(m.name)}">${escapeHtml(downloadButtonLabel(active))}</button>`
          : `<button class="btn-primary btn-small" data-action="download" data-model="${escapeHtml(m.name)}"${downloadInProgress() ? " disabled" : ""}>Download</button>`
        : `<span class="field-help">not yet implemented</span>`;
      const noteHtml = m.note ? `<br/><span class="field-help">${escapeHtml(m.note)}</span>` : "";
      return `
        <tr>
          <td><strong>${escapeHtml(m.name)}</strong><br/><span class="field-help">${escapeHtml(m.format)} · ${escapeHtml(m.license)}</span>${noteHtml}</td>
          <td>${m.size_mb} MB</td>
          <td>${statusBadge}</td>
          <td>${actionBtn}</td>
        </tr>`;
    })
    .join("");

  return `
    ${renderEngineStrip(status)}

    <div class="card">
      <div class="row">
        <div class="col">
          <label class="field-label">Summary</label>
          <textarea class="text-input" rows="3" readonly>Total models: ${models.length}
Installed: ${installedCount}
Not installed: ${missingCount}</textarea>
        </div>
        <div class="col-auto">
          <button class="btn-secondary btn-large" id="models-update-btn">🔄 Update Status</button>
        </div>
      </div>
    </div>

    <div class="card">
      <h2>Models</h2>
      <p class="field-help" id="models-path-display">Loading models path...</p>
      <div class="row" style="align-items: center; gap: 8px; margin-bottom: 8px;">
        <button class="btn-secondary" id="storage-change-btn">📁 Change storage folder…</button>
        <button class="btn-secondary" id="storage-reset-btn" hidden>Reset to default</button>
        <label class="field-help" style="display: inline-flex; align-items: center; gap: 4px;">
          <input type="checkbox" id="storage-move-check" checked /> Move existing files
        </label>
      </div>
      <p class="field-help" id="storage-status"></p>
      <h2 style="margin-top:16px">Library folder (books + voices)</h2>
      <p class="field-help" id="library-path-display">Loading library folder…</p>
      <div class="row" style="align-items: center; gap: 8px; margin-bottom: 8px;">
        <button class="btn-secondary" id="library-change-btn">📁 Change library folder…</button>
        <button class="btn-secondary" id="library-open-btn">Open folder</button>
      </div>
      <p class="field-help" id="library-status"></p>
      <table class="models-table">
        <thead>
          <tr>
            <th>Model</th>
            <th>Size</th>
            <th>Status</th>
            <th>Action</th>
          </tr>
        </thead>
        <tbody>${engineRows}</tbody>
      </table>
      <label class="field-label">Download Log</label>
      <textarea class="text-input log-area" id="models-download-log" rows="8" readonly placeholder="Download details will appear here..."></textarea>
    </div>

    <div class="card">
      <h2>Runtime Binaries</h2>
      <p class="field-help" id="models-runtime-status">
        Checking...
      </p>
      <div class="btn-row">
        <button class="btn-secondary" id="models-runtime-refresh">🔄 Refresh</button>
      </div>
      <details class="accordion">
        <summary>Manual Instructions</summary>
        <p class="field-help">
          Engine binaries (<code>llama-server</code>, <code>qwen-tts</code>,
          <code>voxcpm2-cli</code>, <code>audiocpp_cli</code>) ship inside the
          installer and are never downloaded. They are looked up in this order:
          the storage folder above (<code>resources/&lt;engine&gt;</code>), the app
          installation folder, the per-user app data folder. If an engine is
          reported missing, check the storage folder and press Refresh; if the
          files are really gone, reinstall the app.
        </p>
        <p class="field-help">
          FFmpeg is optional and not bundled: install it yourself and the app will
          find it in <code>PATH</code>, in the app resources or in
          <code>bin/ffmpeg</code> inside the app data folder. Without it, chapters
          are saved as WAV instead of MP3.
          <a href="https://ffmpeg.org/download.html#build-windows" target="_blank" rel="noopener">Download FFmpeg (official packages)</a>
        </p>
      </details>
    </div>

    <div class="card">
      <h2>Hardware</h2>
      <p class="field-help">${escapeHtml(hardwareLine(status))}</p>
    </div>
  `;
}

function appendLog(line: string): void {
  const log = document.getElementById("models-download-log") as HTMLTextAreaElement | null;
  if (!log) return;
  if (log.value.length > 0) log.value += "\n";
  log.value += line;
  log.scrollTop = log.scrollHeight;
}

async function refreshRuntimeStatus(): Promise<void> {
  const el = document.getElementById("models-runtime-status");
  if (!el) return;
  try {
    const deps = await invoke<{ ffmpeg_installed: boolean; llama_server_installed: boolean; audio8_installed?: boolean }>("check_dependencies");
    el.innerHTML = `
      FFmpeg: ${deps.ffmpeg_installed ? "✅ installed" : "not found — chapters will be saved as WAV"}<br/>
      llama-server: ${deps.llama_server_installed ? "✅ installed" : "❌ missing (reinstall the app)"}<br/>
      audiocpp_cli (Audio8): ${deps.audio8_installed ? "✅ installed" : "❌ missing (reinstall the app)"}
    `;
  } catch (e) {
    el.textContent = `Error checking runtime: ${e}`;
  }
}

export function attachModelsListeners(refresh: () => Promise<void>): void {
  const updateBtn = document.getElementById("models-update-btn");
  if (updateBtn) {
    updateBtn.addEventListener("click", async () => {
      await refresh();
    });
  }

  const runtimeRefresh = document.getElementById("models-runtime-refresh");
  if (runtimeRefresh) {
    runtimeRefresh.addEventListener("click", () => {
      refreshRuntimeStatus();
    });
  }

  // Per-model download/remove buttons
  document.querySelectorAll("button[data-action][data-model]").forEach((btn) => {
    btn.addEventListener("click", async (ev) => {
      const target = ev.currentTarget as HTMLButtonElement;
      const action = target.dataset.action;
      const model = target.dataset.model;
      if (!action || !model) return;
      if (action === "download") {
        if (downloadInProgress()) {
          appendLog(`[${new Date().toLocaleTimeString()}] Wait: another download is still running.`);
          return;
        }
        // Claim the row before the first await: from here on every re-render
        // draws this row as "Downloading..." and disables the other buttons.
        downloadsInFlight.set(model, { bytes: 0, total: 0, file: "" });
        target.disabled = true;
        target.textContent = downloadButtonLabel(downloadsInFlight.get(model));
        for (const other of document.querySelectorAll("button[data-action='download']")) {
          (other as HTMLButtonElement).disabled = true;
        }
      } else {
        target.disabled = true;
        target.textContent = "Removing...";
      }
      const original = action === "download" ? "Download" : "Remove";
      try {
        if (action === "download") {
          appendLog(`[${new Date().toLocaleTimeString()}] Downloading ${model}...`);
          await invoke("download_model", { name: model });
          appendLog(`[${new Date().toLocaleTimeString()}] ${model} installed successfully.`);
        } else if (action === "remove") {
          appendLog(`[${new Date().toLocaleTimeString()}] Removing ${model}...`);
          await invoke("remove_model", { name: model });
          appendLog(`[${new Date().toLocaleTimeString()}] ${model} removed.`);
        }
        downloadsInFlight.delete(model);
        await refresh();
      } catch (e) {
        appendLog(`[${new Date().toLocaleTimeString()}] ERROR: ${e}`);
        downloadsInFlight.delete(model);
        target.disabled = false;
        target.textContent = original;
        // Another download may now start again.
        for (const other of document.querySelectorAll("button[data-action='download']")) {
          (other as HTMLButtonElement).disabled = false;
        }
      }
    });
  });

  // Per-file download progress from backend.
  //
  // Registered ONCE for the whole app run: this module re-attaches its
  // listeners after every render, and registering again each time made every
  // progress line appear multiple times in the log.
  if (!modelsProgressListening) {
    modelsProgressListening = true;
    listen<{ model: string; file: string; phase: string; bytes: number; total: number; speed_bps: number; eta_seconds: number | null }>(
      "model-progress",
      (event) => {
        const p = event.payload;
        if (p.phase === "already_present") {
          appendLog(`  ${p.file}: already on disk`);
        } else if (p.phase === "downloading" || p.phase === "resuming") {
          const pct = p.total > 0 ? `(${(p.bytes / p.total * 100).toFixed(1)}%)` : "";
          appendLog(`  ${p.file}: ${p.bytes} bytes ${pct}`);
          updateRowProgress(p.model, p.file, p.bytes, p.total);
        } else if (p.phase === "done") {
          appendLog(`  ${p.file}: done (${p.bytes} bytes total)`);
          updateRowProgress(p.model, p.file, p.total || p.bytes, p.total || p.bytes);
        } else if (p.phase === "error") {
          appendLog(`  ERROR: ${p.file}`);
        }
      }
    );
  }

  // Also listen for the wizard's download-progress events so the same log
  // captures any wizard activity triggered while the user is on the Models tab.
  // Registered once, like the model-progress listener above.
  if (!wizardProgressListening) {
    wizardProgressListening = true;
    listen<{ id: string; name: string; phase: string; bytes: number; total: number; speed_bps: number; eta_seconds: number | null }>(
      "download-progress",
      (event) => {
        const p = event.payload;
        if (p.phase === "downloading" || p.phase === "resuming") {
          const pct = p.total > 0 ? `(${(p.bytes / p.total * 100).toFixed(1)}%)` : "";
          appendLog(`  [wizard] ${p.name}: ${p.bytes} bytes ${pct}`);
        } else if (p.phase === "extracting") {
          appendLog(`  [wizard] Extracting ${p.name}...`);
        } else if (p.phase === "done") {
          appendLog(`  [wizard] ${p.name} installed.`);
        }
      }
    );
  }

  // Show models directory path + storage folder controls
  const refreshStorageDisplay = async () => {
    try {
      const info = await invoke<{ current: string; default: string; is_custom: boolean }>("get_storage_dir");
      const el = document.getElementById("models-path-display");
      if (el) el.textContent = `Storage folder (models + engines): ${info.current}`;
      const resetBtn = document.getElementById("storage-reset-btn") as HTMLButtonElement | null;
      if (resetBtn) resetBtn.hidden = !info.is_custom;
    } catch {
      const el = document.getElementById("models-path-display");
      if (el) el.textContent = "Storage folder: unknown";
    }
  };

  const setStorageStatus = (msg: string) => {
    const el = document.getElementById("storage-status");
    if (el) el.textContent = msg;
  };

  const applyStorageChange = async (path: string | null) => {
    const move = (document.getElementById("storage-move-check") as HTMLInputElement | null)?.checked ?? true;
    setStorageStatus("Applying… (moving large files can take a while)");
    try {
      const newPath = await invoke<string>("set_storage_dir", { path, moveExisting: move });
      setStorageStatus(`Storage folder is now: ${newPath}`);
      await refreshStorageDisplay();
    } catch (e) {
      setStorageStatus(`Failed to change storage folder: ${e}`);
    }
  };

  document.getElementById("storage-change-btn")?.addEventListener("click", async () => {
    const chosen = await openDialog({ directory: true, title: "Choose the storage folder for models and engines" });
    if (typeof chosen === "string" && chosen.length > 0) {
      await applyStorageChange(chosen);
    }
  });

  document.getElementById("storage-reset-btn")?.addEventListener("click", async () => {
    await applyStorageChange(null);
  });

  // Library folder: books and the reusable voice archive live here.
  const refreshLibraryDisplay = async () => {
    const el = document.getElementById("library-path-display");
    try {
      const info = await invoke<{ current: string | null }>("get_library_dir");
      state.libraryDir = info.current ?? null;
      if (el) {
        el.textContent = info.current
          ? `Library folder: ${info.current} (Books/ and Reference_Voices/ inside)`
          : "Library folder: not set yet. The agent asks the user the first time; or choose it here.";
      }
    } catch {
      if (el) el.textContent = "Library folder: unknown";
    }
  };
  const setLibraryStatus = (msg: string) => {
    const el = document.getElementById("library-status");
    if (el) el.textContent = msg;
  };
  document.getElementById("library-change-btn")?.addEventListener("click", async () => {
    const chosen = await openDialog({ directory: true, title: "Choose the library folder for books and voices" });
    if (typeof chosen === "string" && chosen.length > 0) {
      try {
        setLibraryStatus("Applying…");
        const info = await invoke<{ current: string | null }>("set_library_dir", { path: chosen });
        state.libraryDir = info.current ?? null;
        window.dispatchEvent(new CustomEvent("library-changed"));
        await refreshLibraryDisplay();
        setLibraryStatus("Library folder set.");
      } catch (e) {
        setLibraryStatus(`Failed to change library folder: ${e}`);
      }
    }
  });
  document.getElementById("library-open-btn")?.addEventListener("click", async () => {
    try {
      await invoke("open_library_folder", { path: null });
    } catch (e) {
      setLibraryStatus(`Failed to open the folder: ${e}`);
    }
  });
  void refreshLibraryDisplay();

  void refreshStorageDisplay();

  // Initial runtime check
  refreshRuntimeStatus();
}