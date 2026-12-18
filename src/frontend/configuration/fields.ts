import { escapeHtml } from "../helpers";
import { state } from "../state";

export type QwenMode = "Voice Clone" | "Custom Voice" | "Voice Design";

export function qwenModeFromEngineId(id: string): QwenMode {
    if (id.includes("VoiceDesign")) return "Voice Design";
    if (id.includes("CustomVoice")) return "Custom Voice";
    return "Voice Clone";
}

// even narration instead of the preset's theatrical default delivery.
export const DEFAULT_NARRATION_INSTRUCT =
    "Read calmly and evenly, like a professional audiobook narrator";

export function genDefault(key: string): string {
    const p = state.engineGeneration[key];
    if (!p || p.default === null || p.default === undefined) return "";
    return String(p.default);
}

// Slider + number field kept in sync, with min/max and a plain-language
// description from engine_registry.json (backup configuration_tab.py style).
// The number input keeps the canonical id so collectParamExtras and the
// override persistence keep working unchanged.
export function paramSlider(id: string, label: string, regKey: string): string {
    const p = state.engineGeneration[regKey];
    const min = p?.min ?? 0;
    const max = p?.max ?? 100;
    const step = p?.step ?? 1;
    const value = state.engineParamOverrides[id] ?? genDefault(regKey);
    const desc = p?.description
        ? `<p class="param-desc">${escapeHtml(p.description)}</p>`
        : "";
    return `
      <div class="field-row param-row">
        <div class="param-head">
          <label class="field-label">${label}</label>
          <span class="param-range">min ${min} · max ${max}</span>
        </div>
        <div class="param-controls">
          <input type="range" class="param-slider" id="${id}-range" min="${min}" max="${max}" step="${step}" value="${value}" />
          <input type="number" class="num-input param-num" id="${id}" min="${min}" max="${max}" step="${step}" value="${value}" />
        </div>
        ${desc}
      </div>
    `;
}

export function paramCheckbox(id: string, label: string, regKey: string): string {
    const def = state.engineGeneration[regKey]?.default;
    const override = state.engineParamOverrides[id];
    const checked = override !== undefined ? override === "true" : def === true;
    const desc = state.engineGeneration[regKey]?.description
        ? `<p class="param-desc">${escapeHtml(state.engineGeneration[regKey]!.description!)}</p>`
        : "";
    return `
      <div class="field-row param-row">
        <label class="checkbox-row">
          <input type="checkbox" id="${id}" ${checked ? "checked" : ""} />
          <span>${label}</span>
        </label>
        ${desc}
      </div>
    `;
}

/** Languages available for the selected engine, with "Auto" first. */
export function languageOptions(): string[] {
    const base = state.engineSupportedLanguages.length > 0
        ? [...state.engineSupportedLanguages]
        : ["Auto", "Chinese", "English", "German", "Italian", "Portuguese", "Spanish", "Japanese", "Korean", "French", "Russian"];
    if (!base.includes("Auto")) base.unshift("Auto");
    return base;
}

/**
 * Number field without an invented range: used for the parameters Zyphra
 * publishes a default for but no minimum/maximum. A slider here would mean
 * inventing bounds the model does not declare.
 */
export function paramNumber(id: string, label: string, regKey: string): string {
    const p = state.engineGeneration[regKey];
    const value = state.engineParamOverrides[id] ?? genDefault(regKey);
    const desc = p?.description ? `<p class="param-desc">${escapeHtml(p.description)}</p>` : "";
    const step = p?.type === "float" ? "0.01" : "1";
    return `
      <div class="field-row">
        <label class="field-label">${label}</label>
        <input type="number" class="num-input" id="${id}" step="${step}" value="${value}" />
        ${desc}
      </div>
    `;
}

/** Slider when the engine declares a range, plain number field otherwise. */
export function paramAuto(id: string, label: string, regKey: string): string {
    const p = state.engineGeneration[regKey];
    if (p?.min === undefined || p?.max === undefined) {
        return paramNumber(id, label, regKey);
    }
    return paramSlider(id, label, regKey);
}

export function renderLanguageSelect(id: string, label: string, help?: string): string {
    const langs = languageOptions();
    // If the book language is not supported by this engine, show "Auto"
    // instead of an arbitrary first entry.
    const current = langs.includes(state.selectedLanguage) ? state.selectedLanguage : "Auto";
    const options = langs
        .map((l) => `<option value="${escapeHtml(l)}" ${current === l ? "selected" : ""}>${escapeHtml(l)}</option>`)
        .join("");
    return `
      <div class="field-row">
        <label class="field-label">${label}</label>
        <select class="select" id="${id}">${options}</select>
        ${help ? `<p class="field-help">${help}</p>` : ""}
      </div>
    `;
}

/** Reference recording summary + warnings (duration, pauses, transcript). */
export function renderReferenceInfo(transcriptId?: string, maxSeconds = 30): string {
    if (!state.referenceWavPath) return "";
    const info = state.referenceInfo;
    if (!info) {
        return `<p class="field-help">Reference selected, but it is not a readable PCM WAV.</p>`;
    }
    const warnings: string[] = [];
    if (info.duration_seconds < 3) {
        warnings.push(`The reference is only ${info.duration_seconds.toFixed(1)} s: use at least 3 s of continuous speech.`);
    }
    if (info.duration_seconds > maxSeconds) {
        warnings.push(`The reference is ${info.duration_seconds.toFixed(1)} s: keep it within 3-${maxSeconds} s, it shares the engine context with the text.`);
    }
    if (info.longest_silence_seconds > 1.5) {
        warnings.push(`It contains a ${info.longest_silence_seconds.toFixed(1)} s pause: the model imitates it, which is the usual cause of long pauses after a few words. Prefer a continuous reading.`);
    } else if (info.silence_ratio > 0.35) {
        warnings.push(`${(info.silence_ratio * 100).toFixed(0)}% of the sample is silence: a continuous reading gives a steadier narration.`);
    }
    if (info.peak > 0.98) {
        warnings.push("The recording is close to clipping: lower its level before cloning, clipped samples degrade the voice.");
    }
    if (info.peak < 0.05) {
        warnings.push(`The recording is very quiet (peak ${(info.peak * 100).toFixed(0)}%): normalize it before cloning.`);
    }
    if (transcriptId) {
        const words = state.referenceTranscript.trim().split(/\s+/).filter(Boolean).length;
        if (words > 30) {
            warnings.push(`The transcript has ${words} words: keep the sample around 20-30 words.`);
        }
    }
    const summary = `${info.duration_seconds.toFixed(1)} s · ${info.sample_rate} Hz · ${info.channels} ch · longest pause ${info.longest_silence_seconds.toFixed(1)} s`;
    const warningHtml = warnings
        .map((w) => `<p class="param-desc" style="color:#b45309">⚠ ${escapeHtml(w)}</p>`)
        .join("");
    return `<p class="field-help">Reference: ${escapeHtml(summary)}</p>${warningHtml}`;
}

export function transcriptWordCount(): number {
    return state.referenceTranscript.trim().split(/\s+/).filter(Boolean).length;
}
