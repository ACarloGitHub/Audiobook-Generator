import { escapeHtml } from "./helpers";
import { renderEngineStrip } from "./engine-strip";
import { state } from "./state";
import type { EngineStatus } from "./types";
import { renderCastBar } from "./configuration/cast";
import {
    renderAudio8Controls,
    renderOuteControls,
    renderQwenControls,
    renderVoxControls,
    renderZonosControls,
} from "./configuration/controls";

export { applyEngineDefaults } from "./configuration/defaults";
export { attachConfigurationListeners } from "./configuration/listeners";

export function renderConfiguration(status: EngineStatus): string {
    const engineOptions = status.engines
        .map((e) => {
            const label = e.installed
                ? `${e.display_name} · ${e.format} · ${e.license} · ${e.size_mb} MB`
                : `${e.display_name} — not downloaded`;
            const attr = e.installed ? "" : "disabled";
            const sel = e.id === state.selectedEngineId && e.installed ? "selected" : "";
            return `<option value="${escapeHtml(e.id)}" ${attr} ${sel}>${escapeHtml(label)}</option>`;
        })
        .join("");

    const isQwen = state.selectedEngineId.startsWith("Qwen3-TTS");
    const isOute = state.selectedEngineId.startsWith("OuteTTS");
    const isVox = state.selectedEngineId.startsWith("VoxCPM2");
    const isAudio8 = state.selectedEngineId.startsWith("Audio8");
    const isZonos = state.selectedEngineId.startsWith("ZONOS3");
    const qwenControls = isQwen ? renderQwenControls() : "";
    const outeControls = isOute ? renderOuteControls() : "";
    const voxControls = isVox ? renderVoxControls() : "";
    const audio8Controls = isAudio8 ? renderAudio8Controls() : "";
    const zonosControls = isZonos ? renderZonosControls() : "";

    return `
    ${renderEngineStrip(status)}
    <div class="card">
      <h2>TTS Engine and Voice</h2>
      ${renderCastBar()}
      <label class="field-label">TTS Model</label>
      <select id="engine-select" class="select">${engineOptions}</select>

      <p class="field-help">
        Engine is loaded automatically when you click Generate Audiobook. Use the engine strip header to release VRAM between books.
      </p>

      ${qwenControls}
      ${outeControls}
      ${voxControls}
      ${audio8Controls}
      ${zonosControls}
    </div>
  `;
}
