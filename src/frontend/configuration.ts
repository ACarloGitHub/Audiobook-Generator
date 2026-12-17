import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { escapeHtml } from "./helpers";
import { renderEngineStrip } from "./engine-strip";
import { state } from "./state";
import type { CastCharacterView } from "./state";
import type { EngineStatus, EngineDefaults } from "./types";
import {
    applyCharacterToState,
    characterSettingsFromState,
    isCharacterDirty,
    loadBookCast,
    restoreVoiceSettings,
    snapshotVoiceSettings,
} from "./cast-config";

type QwenMode = "Voice Clone" | "Custom Voice" | "Voice Design";

function qwenModeFromEngineId(id: string): QwenMode {
    if (id.includes("VoiceDesign")) return "Voice Design";
    if (id.includes("CustomVoice")) return "Custom Voice";
    return "Voice Clone";
}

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

// Default instruct for Qwen CustomVoice, pre-filled when empty: calm,
// even narration instead of the preset's theatrical default delivery.
const DEFAULT_NARRATION_INSTRUCT =
    "Read calmly and evenly, like a professional audiobook narrator";

function genDefault(key: string): string {
    const p = state.engineGeneration[key];
    if (!p || p.default === null || p.default === undefined) return "";
    return String(p.default);
}

// Slider + number field kept in sync, with min/max and a plain-language
// description from engine_registry.json (backup configuration_tab.py style).
// The number input keeps the canonical id so collectParamExtras and the
// override persistence keep working unchanged.
function paramSlider(id: string, label: string, regKey: string): string {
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

function paramCheckbox(id: string, label: string, regKey: string): string {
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
function languageOptions(): string[] {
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
function paramNumber(id: string, label: string, regKey: string): string {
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
function paramAuto(id: string, label: string, regKey: string): string {
    const p = state.engineGeneration[regKey];
    if (p?.min === undefined || p?.max === undefined) {
        return paramNumber(id, label, regKey);
    }
    return paramSlider(id, label, regKey);
}

function renderLanguageSelect(id: string, label: string, help?: string): string {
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
function renderReferenceInfo(transcriptId?: string, maxSeconds = 30): string {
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

function transcriptWordCount(): number {
    return state.referenceTranscript.trim().split(/\s+/).filter(Boolean).length;
}

function renderQwenControls(): string {
    const mode = qwenModeFromEngineId(state.selectedEngineId);
    const modeBadge = `<p class="field-help">Mode: <strong>${mode}</strong></p>`;

    let modeControls = "";

    if (mode === "Custom Voice") {
        // Voices (with official native language) come from the registry via
        // engine_defaults; fall back to bare names if none arrived yet.
        const voices = state.engineVoices.length > 0
            ? state.engineVoices.map((v) => ({ id: v.id, label: `${v.display_name} — native: ${v.language}` }))
            : ["Vivian", "Serena", "Uncle_Fu", "Dylan", "Eric", "Ryan", "Aiden", "Ono_Anna", "Sohee"]
                .map((v) => ({ id: v, label: v }));
        const voiceOptions = voices
            .map((v) => `<option value="${v.id}" ${state.selectedVoiceId === v.id ? "selected" : ""}>${escapeHtml(v.label)}</option>`)
            .join("");
        modeControls = `
          <div class="field-row">
            <label class="field-label">Preset Voice</label>
            <select class="select" id="qwen-speaker-select">${voiceOptions}</select>
            <p class="param-desc">Official notice: each preset voice gives its best quality in its native language. All voices can speak Italian, but accent and quality may degrade.</p>
          </div>
          ${renderLanguageSelect("qwen-language-select", "Language")}
          <div class="field-row">
            <label class="field-label">Additional Instructions (pre-filled — edit or delete as you like)</label>
            <input type="text" class="text-input" id="qwen-instruct-input" value="${escapeHtml(state.qwenInstruct || "Read calmly and evenly, like a professional audiobook narrator")}" />
          </div>
        `;
    } else if (mode === "Voice Clone") {
        modeControls = `
          <div class="field-row">
            <label class="field-label">Reference Audio (3-20s, .wav)</label>
            <button class="btn-secondary" id="pick-reference-wav-btn">${state.referenceWavPath ? escapeHtml(state.referenceWavPath) : "Click to select a WAV file"}</button>
          </div>
          <div class="field-row">
            <label class="field-label">Reference Transcription (optional — better quality if provided)</label>
            <textarea class="text-input" rows="2" id="qwen-ref-text" placeholder="Exact transcription of the reference audio">${escapeHtml(state.referenceTranscript || "")}</textarea>
          </div>
          ${renderReferenceInfo("qwen-ref-text", 20)}
          ${renderLanguageSelect("qwen-language-select", "Language")}
        `;
    } else if (mode === "Voice Design") {
        modeControls = `
          <p class="field-help">
            Voice Design invents a new voice on every run, so it cannot guarantee the same timbre across a book.
            Use it to create a short reference WAV, then switch to the Base model (Voice Clone) and use that WAV
            as the reference for the whole book.
          </p>
          <div class="field-row">
            <label class="field-label">Voice Description (in English)</label>
            <textarea class="text-input" rows="3" id="qwen-instruct-input">${escapeHtml(state.qwenInstruct || "A calm middle-aged male announcer with a deep voice")}</textarea>
          </div>
          ${renderLanguageSelect("qwen-language-select", "Language")}
        `;
    }

    return `
      ${modeBadge}
      ${modeControls}
      <details class="accordion">
        <summary>Advanced Settings</summary>
        ${paramSlider("qwen-temp", "Temperature", "temp")}
        ${paramSlider("qwen-top-k", "Top-K", "top_k")}
        ${paramSlider("qwen-top-p", "Top-P", "top_p")}
        ${paramSlider("qwen-rep-pen", "Repetition Penalty", "rep_pen")}
        ${paramSlider("qwen-max-new", "Max New Tokens", "max_new")}
        ${paramSlider("qwen-sub-temp", "Sub-talker Temperature", "sub_temp")}
        ${paramSlider("qwen-sub-top-k", "Sub-talker Top-K", "sub_top_k")}
        ${paramSlider("qwen-sub-top-p", "Sub-talker Top-P", "sub_top_p")}
        ${paramSlider("qwen-codec-chunk-dur", "Codec Decode Window (s)", "codec_chunk_dur")}
        ${paramSlider("qwen-codec-left-dur", "Codec Left Context (s)", "codec_left_dur")}
        ${paramCheckbox("qwen-greedy", "Greedy decoding (no sampling)", "greedy")}
        ${paramCheckbox("qwen-no-fa", "Disable Flash Attention", "no_fa")}
        ${paramCheckbox("qwen-clamp-fp16", "Clamp FP16 (older NVIDIA cards)", "clamp_fp16")}
        <div class="field-row">
          <label class="field-label">Seed (empty = random)</label>
          <input type="number" class="num-input" id="qwen-seed" placeholder="random" />
        </div>
      </details>
    `;
}

function renderOuteControls(): string {
    const speakers = [
        { id: "it-male-narrator", label: "IT — Male Narrator (Italian)" },
        { id: "en-female-1-neutral", label: "EN — Female 1 Neutral (Default English)" },
    ];
    if (!speakers.some((s) => s.id === state.selectedVoiceId)) {
        state.selectedVoiceId = speakers[0].id;
    }
    const speakerOptions = speakers
        .map((s) => `<option value="${s.id}" ${state.selectedVoiceId === s.id ? "selected" : ""}>${escapeHtml(s.label)}</option>`)
        .join("");

    return `
      <p class="field-help">Mode: <strong>Voice Clone</strong> — OuteTTS auto-detects the language from input text</p>
      <div class="field-row">
        <label class="field-label">Speaker / Voice</label>
        <select class="select" id="oute-speaker-select">${speakerOptions}</select>
      </div>
      <div class="field-row">
        <label class="field-label">Custom Speaker Profile (optional .json)</label>
        <button class="btn-secondary" id="pick-speaker-json-btn">${state.outeSpeakerJsonPath ? escapeHtml(state.outeSpeakerJsonPath) : "Import a custom speaker JSON file..."}</button>
      </div>
      <details class="accordion">
        <summary>Advanced Settings</summary>
        ${paramSlider("oute-temperature", "Temperature", "temperature")}
        ${paramSlider("oute-top-k", "Top-K", "top_k")}
        ${paramSlider("oute-top-p", "Top-P", "top_p")}
        ${paramSlider("oute-min-p", "Min-P", "min_p")}
        ${paramSlider("oute-rep-pen", "Repetition Penalty", "repetition_penalty")}
        ${paramSlider("oute-repeat-last-n", "Repetition Window (tokens)", "repeat_last_n")}
        ${paramSlider("oute-max-tokens", "Max Tokens", "max_tokens")}
        <div class="field-row">
          <label class="field-label">Seed (empty = one random seed per book)</label>
          <input type="number" class="num-input" id="oute-seed" placeholder="auto" />
        </div>
      </details>
    `;
}

function renderVoxControls(): string {
    const mode = state.voxMode;
    const modeOptions = [
        { id: "design", label: "Voice Design — voice from a text description" },
        { id: "clone", label: "Controllable Cloning — clone a reference voice" },
        { id: "ultimate", label: "Ultimate Cloning — reference + transcript (max fidelity)" },
    ]
        .map((m) => `<option value="${m.id}" ${mode === m.id ? "selected" : ""}>${m.label}</option>`)
        .join("");

    let descControls = "";
    if (mode === "design") {
        descControls = `
      <p class="field-help">
        Voice Design invents a new voice on every run and cannot guarantee the same timbre across a book.
        Use it to generate a short sample, then switch to Controllable Cloning and use that WAV as the
        reference for the whole book.
      </p>
      <div class="field-row">
        <label class="field-label">Voice Description (in English, required)</label>
        <textarea class="text-input" rows="2" id="vox-voice-description">${escapeHtml(state.voxVoiceDescription || "A calm middle-aged male narrator with a deep voice")}</textarea>
        <p class="param-desc">Voice Design has no reference sample, so the model invents the voice: name the language (e.g. "speaking Italian") and the intended delivery to steer accent and pace.</p>
      </div>`;
    }

    let cloneControls = "";
    if (mode === "clone" || mode === "ultimate") {
        cloneControls = `
          <div class="field-row">
            <label class="field-label">Reference Audio (WAV, 16-bit PCM, ~10-30s)</label>
            <button class="btn-secondary" id="pick-reference-wav-btn">${state.referenceWavPath ? escapeHtml(state.referenceWavPath) : "Click to select a WAV file"}</button>
          </div>
        `;
    }
    if (mode === "ultimate") {
        cloneControls += `
          <div class="field-row">
            <label class="field-label">Reference Transcription (required — exact text of the reference audio)</label>
            <textarea class="text-input" rows="2" id="vox-ref-text" placeholder="Exact transcription of the reference audio">${escapeHtml(state.referenceTranscript || "")}</textarea>
          </div>
        `;
    }

    return `
      <p class="field-help">VoxCPM2 auto-detects the language from input text (30 languages). Output is 48 kHz.</p>
      <div class="field-row">
        <label class="field-label">Voice Mode</label>
        <select class="select" id="vox-mode-select">${modeOptions}</select>
      </div>
      ${descControls}
      ${cloneControls}
      ${mode === "clone" || mode === "ultimate" ? renderReferenceInfo(mode === "ultimate" ? "vox-ref-text" : undefined) : ""}
      <details class="accordion">
        <summary>Advanced Settings</summary>
        ${paramSlider("vox-temperature", "Noise Temperature", "temperature")}
        ${paramSlider("vox-cfg", "CFG Guidance Scale", "cfg")}
        ${paramSlider("vox-timesteps", "CFM Timesteps", "timesteps")}
        ${paramSlider("vox-steps", "Max Decode Steps", "steps")}
        <div class="field-row">
          <label class="field-label">Seed (empty = random)</label>
          <input type="number" class="num-input" id="vox-seed" placeholder="random" />
        </div>
      </details>
    `;
}

// Audio8-TTS-Realistic: one mode only (voice clone). The reference recording
// and its exact transcript are both mandatory: the runtime refuses to start
// with a reference and no transcript, and without a reference the model invents
// a different voice on every call.
// ZONOS3-Mini (Zyphra): one mode (voice clone). The language is a first-class
// request field upstream, the voice comes from the official presets or from a
// recording of your own, and the optional voice-design bundle adds 25 controls
// whose labels are shown exactly as the runtime declares them.
function renderZonosControls(): string {
    const voices = state.engineVoices;
    const useReference = state.zonosUseReference || voices.length === 0;
    const voiceRows = voices
        .map(
            (v) =>
                `<option value="${escapeHtml(v.id)}" ${!useReference && state.selectedVoiceId === v.id ? "selected" : ""}>${escapeHtml(v.display_name)} — native: ${escapeHtml(v.language)}</option>`,
        )
        .join("");
    const deviceLabels: Record<string, string> = {
        auto: "Automatic (GPU when available, otherwise CPU)",
        gpu: "GPU only",
        cpu: "CPU only",
    };
    const deviceOptions = ["auto", "gpu", "cpu"]
        .map((d) => `<option value="${d}" ${state.zonosDevice === d ? "selected" : ""}>${deviceLabels[d]}</option>`)
        .join("");

    return `
      <p class="field-help">
        ZONOS3-Mini by Zyphra: 44 languages, voice cloning from a 5-60 s recording, 44.1 kHz output.
        Runs on a GPU or, more slowly, on the CPU. Zyphra declares no character limit: the engine budget is
        2000 frames (~133 s of audio) per request.
      </p>
      ${renderLanguageSelect(
          "zonos-language-select",
          "Language",
          "A first-class field of this engine: it drives text normalization and the pronunciation lexicon. The codes come from Zyphra's official language registry, and the book language preselects them.",
      )}
      <div class="field-row">
        <label class="field-label">Voice</label>
        <select class="select" id="zonos-voice-select">
          ${voiceRows}
          <option value="" ${useReference ? "selected" : ""}>My own reference recording</option>
        </select>
        <p class="field-help">${
            voices.length > 0
                ? "Official voices are downloaded from the Models panel (\"ZONOS3-Mini voices\")."
                : "No official voice downloaded yet: get them in the Models panel, or use a recording of your own."
        }</p>
        ${!useReference ? "" : `
          <button class="btn-secondary" id="pick-reference-wav-btn">${state.referenceWavPath ? escapeHtml(state.referenceWavPath) : "Click to select a WAV file"}</button>
          <p class="param-desc">
            A clean single-speaker recording of 5-60 s of continuous speech. The model copies the delivery of the
            sample, so avoid long pauses. The recording can be mp3, wav or ogg: the bundled ffmpeg converts it.
          </p>
          ${renderReferenceInfo(undefined, 60)}
        `}
      </div>
      <div class="field-row">
        <label class="field-label">Device</label>
        <select class="select" id="zonos-device-select">${deviceOptions}</select>
        <p class="field-help">The panel reports the device the engine actually uses once it starts. Measured on an RTX 3090: 13.6x real time; on a Ryzen 7 5800X: 2.7x real time.</p>
      </div>
      <details class="accordion">
        <summary>Advanced Settings</summary>
        ${paramAuto("zonos-temperature", "Temperature", "temperature")}
        ${paramAuto("zonos-topk", "Top-K", "topk")}
        ${paramAuto("zonos-top-p", "Top-P", "top_p")}
        ${paramAuto("zonos-min-p", "Min-P", "min_p")}
        ${paramAuto("zonos-repetition-penalty", "Repetition Penalty", "repetition_penalty")}
        ${paramAuto("zonos-repetition-window", "Repetition Window (frames)", "repetition_window")}
        ${paramAuto("zonos-repetition-codebooks", "Repetition Codebooks", "repetition_codebooks")}
        ${paramAuto("zonos-max-tokens", "Max Frames (15 frames = 1 s)", "max_tokens")}
        ${paramAuto("zonos-silence-prefill", "Silence Frames Before Speech", "silence_prefill_frames")}
        ${paramAuto("zonos-headroom-db", "Output Attenuation (dB)", "headroom_db")}
        ${paramAuto("zonos-seed", "Seed (-1 = random)", "seed")}
        ${paramCheckbox("zonos-text-norm", "Text Normalization (numbers, dates, abbreviations)", "text_normalization")}
        ${paramCheckbox("zonos-merge-paragraphs", "Join paragraphs into longer blocks (steadier voice, fewer seams)", "merge_paragraphs")}
        ${paramAuto("zonos-loudness", "Loudness (LUFS, prosody condition; keep constant per book)", "loudness")}
        ${paramAuto("zonos-fmax", "Bandwidth fmax (Hz; lower = duller voice)", "fmax")}
        ${paramAuto("zonos-speaking-rate", "Speaking rate (utf-8 bytes/s; also sizes the blocks)", "speaking_rate")}
        ${paramAuto("zonos-speaker-cfg", "Speaker guidance (1 = off, needs batch >= 2)", "speaker_cfg_scale")}
        ${paramAuto("zonos-controls-cfg", "Voice-design guidance (1 = off)", "controls_cfg_scale")}
        ${paramAuto("zonos-steer-hold", "Steer hold (0..1; needs the voice-design bundle)", "steer_hold")}
        ${paramAuto("zonos-steer-onset", "Steer onset (seconds)", "steer_onset_seconds")}
        ${paramAuto("zonos-steer-ramp", "Steer ramp (seconds)", "steer_ramp_seconds")}
        ${paramAuto("zonos-decoder", "Decoder (keep2_plain / full_mr)", "decoder")}
        ${paramAuto("zonos-decode-context", "Decode context (frames, reference prompts only)", "decode_context")}
        ${paramAuto("zonos-condition-buckets", "Condition buckets (advanced: loudness,fmax,speaking_rate ids)", "condition_buckets")}
        <p class="field-help">Every value above is Zyphra's own: defaults, ranges and descriptions come from generation.json and the request schema. Where no range is declared, the field is a free number on purpose.</p>
      </details>
      ${renderZonosVoiceDesign()}
    `;
}

/** The optional voice-design bundle (steer.gguf), rendered from the runtime. */
function renderZonosVoiceDesign(): string {
    if (!state.zonosSteerInstalled) {
        return `
        <div class="field-row">
          <label class="field-label">Voice Design</label>
          <p class="field-help">
            Not available yet: download "ZONOS3-Mini voice design" in the Models panel (205 KB) to unlock the
            engine's own controls — gender, age, pitch, intonation, texture, room, delivery and mood.
          </p>
        </div>`;
    }
    if (!state.zonosControls) {
        return `
        <div class="field-row">
          <label class="field-label">Voice Design</label>
          <button class="btn-secondary" id="zonos-load-controls-btn">Load voice-design controls</button>
          <p class="field-help">
            Reads the controls from the engine. This starts ZONOS3-Mini once (a few seconds) to ask it which
            controls its bundle declares, then releases it again.
          </p>
        </div>`;
    }
    const ui = state.zonosControls;
    const groups = (ui.groups ?? [])
        .map((group) => {
            const rows = (ui.controls ?? []).filter((c) => c.group === group.id);
            if (rows.length === 0) return "";
            const sliders = rows.map((c) => renderZonosControl(c)).join("");
            return `
            <details class="accordion" open>
              <summary>${escapeHtml(group.label)}</summary>
              ${sliders}
            </details>`;
        })
        .join("");
    return `
      <div class="field-row">
        <label class="field-label">Voice Design</label>
        <p class="field-help">
          The engine's own delivery controls. Leave everything at 0 for the plain cloned voice; each value
          moves the voice in the direction named by the labels. The range in brackets is the safe range the
          bundle declares.
        </p>
        <button class="btn-secondary" id="zonos-clear-controls-btn">Reset all to 0</button>
      </div>
      ${groups}`;
}

function renderZonosControl(c: import("./types").ZonosControl): string {
    const [min, max] = c.range ?? [0, 4];
    const safe = c.safe ? ` (safe ${c.safe[0]}..${c.safe[1]})` : "";
    const value = state.zonosSteer[c.id] ?? 0;
    const poles = c.poles ? ` — ${polesLabel(c.poles)}` : "";
    return `
      <div class="field-row param-row">
        <div class="param-head">
          <label class="field-label">${escapeHtml(c.label)}${escapeHtml(poles)}</label>
          <span class="param-range">min ${min} · max ${max}${escapeHtml(safe)}</span>
        </div>
        <div class="param-controls">
          <input type="range" class="param-slider" id="zonos-steer-${escapeHtml(c.id)}-range" min="${min}" max="${max}" step="1" value="${value}" />
          <input type="number" class="num-input param-num" id="zonos-steer-${escapeHtml(c.id)}" min="${min}" max="${max}" step="1" value="${value}" />
        </div>
      </div>`;
}

function polesLabel(poles: string[]): string {
    return poles.length >= 2 ? `${poles[0]} ↔ ${poles[1]}` : poles.join(" ↔ ");
}

function renderAudio8Controls(): string {
    return `
      <p class="field-help">Audio8-TTS-Realistic auto-detects the language from the input text (23 languages) and copies the pace of the reference voice. Output is 44.1 kHz.</p>
      ${renderLanguageSelect(
        "audio8-language-select",
        "Language",
        "Optional hint for the runtime (used for text normalization). Autodetect works for all 23 languages; the hint is accepted for Italian, English, French, German, Spanish, Dutch, Polish, Chinese, Cantonese, Japanese and Korean."
      )}
      <div class="field-row">
        <label class="field-label">Reference Audio (WAV, 10-30 s — about 20-30 spoken words)</label>
        <button class="btn-secondary" id="pick-reference-wav-btn">${state.referenceWavPath ? escapeHtml(state.referenceWavPath) : "Click to select a WAV file"}</button>
        <p class="param-desc">
          Use a clean single-speaker recording with <strong>continuous reading and no long pauses</strong>: the model copies the pace, the rhythm and the pauses of this sample.
          Keep it short (10-30 s, roughly 20-30 words) because the sample and the text share a 2048-token context.
          A long or pause-riddled sample is the usual cause of long pauses after a few words, or of a different voice between blocks.
        </p>
        ${renderReferenceInfo("audio8-ref-text")}
      </div>
      <div class="field-row">
        <label class="field-label">Reference Transcription (required — exact text of the reference audio)</label>
        <textarea class="text-input" rows="2" id="audio8-ref-text" placeholder="Exact transcription of the reference audio">${escapeHtml(state.referenceTranscript || "")}</textarea>
        <p class="field-help" id="audio8-ref-words">Transcript: ${transcriptWordCount()} words (recommended 20-30).</p>
      </div>
      <details class="accordion">
        <summary>Advanced Settings</summary>
        ${paramSlider("audio8-temperature", "Temperature", "temperature")}
        ${paramSlider("audio8-top-p", "Top P", "top_p")}
        ${paramSlider("audio8-top-k", "Top K", "top_k")}
        ${paramSlider("audio8-max-tokens", "Max Tokens per Block", "max_tokens")}
        <div class="field-row">
          <label class="field-label">Seed (empty = random)</label>
          <input type="number" class="num-input" id="audio8-seed" placeholder="random" />
        </div>
      </details>
    `;
}

/** The character chips and the edit banner: shown when the book has a cast. */
function renderCastBar(): string {
    const cast = state.bookCast;
    if (!cast || !cast.exists || cast.cast.length === 0) return "";
    const selected = cast.cast.find((c) => c.id === state.selectedCastId) ?? null;
    const dirty = selected ? isCharacterDirty(state) : false;
    const chips = [
        `<button class="cast-chip ${selected ? "" : "cast-chip-active"}" data-cast-id="" title="Book default settings">None</button>`,
        ...cast.cast.map((c) => {
            const color = c.color || "#8a8a8a";
            const label = c.name || c.id;
            return `<button class="cast-chip ${selected?.id === c.id ? "cast-chip-active" : ""}" data-cast-id="${escapeHtml(c.id)}" title="${escapeHtml(label)}"><span class="cast-dot" style="background:${escapeHtml(color)}"></span>${escapeHtml(label)}</button>`;
        }),
    ].join("");
    const banner = selected
        ? `<div class="cast-banner">
             <span>Editing <strong>${escapeHtml(selected.name || selected.id)}</strong>${dirty ? " — unsaved changes" : ""}</span>
             <span class="cast-banner-actions">
               <button class="btn-primary" id="cast-save-btn" ${dirty ? "" : "disabled"}>Save</button>
               <button class="btn-secondary" id="cast-discard-btn">Discard</button>
             </span>
           </div>`
        : `<p class="field-help">Editing the book's default settings. Pick a character to set its own engine, voice and parameters; Save writes them for that character only.</p>`;
    return `<div class="field-row cast-bar">
        <label class="field-label">Characters</label>
        <div class="cast-chips">${chips}</div>
        ${banner}
      </div>`;
}

/** Head back to the book-default settings, dropping any character draft. */
function leaveCastEditing(): void {
    if (state.castSessionStash) restoreVoiceSettings(state, state.castSessionStash);
    state.selectedCastId = null;
    state.castSessionStash = null;
    state.castDraftBaseline = null;
}

/** Switch between "None" and one character, asking before losing a draft. */
async function switchCastTarget(id: string, render: () => void): Promise<void> {
    if ((state.selectedCastId ?? "") === id) return;
    if (state.selectedCastId && isCharacterDirty(state)) {
        if (!confirm("Discard the unsaved changes to this character?")) return;
    }
    if (state.selectedCastId !== null) leaveCastEditing();
    if (id) {
        const char: CastCharacterView | undefined = state.bookCast?.cast.find((c) => c.id === id);
        if (!char) {
            render();
            return;
        }
        state.castSessionStash = snapshotVoiceSettings(state);
        state.selectedCastId = id;
        const engine = char.engine || state.selectedEngineId;
        await applyEngineDefaults(engine);
        applyCharacterToState(state, char);
        state.castDraftBaseline = characterSettingsFromState(state);
    }
    render();
}

/** Save the character draft into the book's cast, then return to defaults. */
async function saveCastCharacter(render: () => void): Promise<void> {
    const id = state.selectedCastId;
    if (!id || !state.bookDir) return;
    const settings = characterSettingsFromState(state);
    try {
        const result = await invoke<{
            ok: boolean;
            errors: string[];
            warnings: string[];
            notice?: string;
        }>("cast_save_character", {
            bookDir: state.bookDir,
            id,
            engine: settings.engine,
            voice: settings.voice,
            language: settings.language,
            referenceAudio: settings.reference_audio,
            params: settings.params,
            direction: settings.direction,
        });
        if (!result.ok) {
            alert(`Cannot save this character:\n${result.errors.join("\n")}`);
            return;
        }
        if (result.notice) state.assistantNotices.push(result.notice);
        state.bookCast = await loadBookCast(state.bookDir);
        leaveCastEditing();
        render();
    } catch (e) {
        alert(`Save failed: ${e}`);
    }
}

export async function applyEngineDefaults(engineId: string): Promise<void> {
    try {
        const d = await invoke<EngineDefaults>("engine_defaults", { engineId });
        state.chunkStrategy = d.chunk_strategy as "Word Count Approx" | "Character Limit";
        state.chunkMaxChars = d.chunk_max_chars;
        state.chunkMaxCharsCeiling = d.chunk_max_chars_ceiling ?? null;
        state.chunkMaxCharsByLang = d.chunk_max_chars_by_lang ?? {};
        if (d.chunk_min_words !== null) state.chunkMinWords = d.chunk_min_words;
        if (d.chunk_max_words !== null) state.chunkMaxWords = d.chunk_max_words;
        state.selectedSeparator = d.separator;
        state.replaceGuillemets = d.replace_guillemets;
        state.engineVoices = d.voices;
        state.engineSupportedLanguages = d.supported_languages;
        state.engineVoiceCloning = d.voice_cloning;
        state.engineGeneration = d.generation ?? {};

        if (d.voices.length > 0 && !state.selectedVoiceId) {
            state.selectedVoiceId = d.voices[0].id;
        }

        // ZONOS3-Mini: the official voices are an optional download, so the
        // panel starts on "my own recording" until one is on disk; the
        // voice-design bundle is reported by the backend (it is a file).
        if (engineId.startsWith("ZONOS3")) {
            if (d.voices.length === 0) {
                state.zonosUseReference = true;
                state.selectedVoiceId = "";
            } else {
                state.zonosUseReference = false;
                if (!d.voices.some((v) => v.id === state.selectedVoiceId)) {
                    state.selectedVoiceId = d.voices[0].id;
                }
            }
            state.zonosControls = null; // re-read on demand, never cached across engines
            state.zonosSteer = {};
            state.zonosSteerInstalled = await invoke<boolean>("zonos_steer_installed").catch(() => false);
        }

        // Pre-fill a calm-narration instruct for Qwen CustomVoice when the
        // field is empty. The user can edit or delete it; it is re-applied
        // on engine change if left empty.
        if (engineId.includes("CustomVoice") && !state.qwenInstruct) {
            state.qwenInstruct = DEFAULT_NARRATION_INSTRUCT;
        }
    } catch (e) {
        console.warn("engine_defaults failed:", e);
    }
}

export function attachConfigurationListeners(render: () => void): void {
    if (state.pendingCastEdit !== null) {
        const id = state.pendingCastEdit;
        state.pendingCastEdit = null;
        void switchCastTarget(id, render);
    }
    for (const chip of Array.from(document.querySelectorAll<HTMLButtonElement>(".cast-chip"))) {
        chip.addEventListener("click", () => {
            void switchCastTarget(chip.dataset.castId ?? "", render);
        });
    }
    const saveBtn = document.getElementById("cast-save-btn");
    if (saveBtn) {
        saveBtn.addEventListener("click", () => {
            void saveCastCharacter(render);
        });
    }
    const discardBtn = document.getElementById("cast-discard-btn");
    if (discardBtn) {
        discardBtn.addEventListener("click", () => {
            leaveCastEditing();
            render();
        });
    }

    const engineSelect = document.getElementById("engine-select") as HTMLSelectElement | null;
    if (engineSelect) {
        engineSelect.addEventListener("change", async () => {
            const status = await refreshEngineStatus();
            const selected = status.engines.find((e) => e.id === engineSelect.value);
            if (!selected || !selected.installed) {
                engineSelect.value = state.selectedEngineId;
                return;
            }
            state.selectedEngineId = engineSelect.value;
            await applyEngineDefaults(state.selectedEngineId);
            render();
        });
    }

    const speakerSelect = document.getElementById("qwen-speaker-select") as HTMLSelectElement | null;
    if (speakerSelect) {
        speakerSelect.addEventListener("change", () => {
            state.selectedVoiceId = speakerSelect.value;
        });
    }

    for (const id of ["qwen-language-select", "audio8-language-select", "zonos-language-select"]) {
        const langSelect = document.getElementById(id) as HTMLSelectElement | null;
        if (langSelect) {
            langSelect.addEventListener("change", () => {
                state.selectedLanguage = langSelect.value;
            });
        }
    }

    const instructInput = document.getElementById("qwen-instruct-input") as HTMLInputElement | HTMLTextAreaElement | null;
    if (instructInput) {
        instructInput.addEventListener("input", () => {
            state.qwenInstruct = instructInput.value;
        });
    }

    const refTextInput = document.getElementById("qwen-ref-text") as HTMLTextAreaElement | null;
    if (refTextInput) {
        refTextInput.addEventListener("input", () => {
            state.referenceTranscript = refTextInput.value;
        });
    }

    const pickRefBtn = document.getElementById("pick-reference-wav-btn");
    if (pickRefBtn) {
        pickRefBtn.addEventListener("click", async () => {
            try {
                const path = await open({
                    multiple: false,
                    filters: [{ name: "WAV audio", extensions: ["wav"] }],
                });
                if (typeof path === "string") {
                    state.referenceWavPath = path;
                    try {
                        state.referenceInfo = await invoke<import("./types").ReferenceInfo | null>(
                            "inspect_reference_audio",
                            { path },
                        );
                    } catch (e) {
                        state.referenceInfo = null;
                        console.warn("inspect_reference_audio failed:", e);
                    }
                    render();
                }
            } catch (e) {
                console.warn("dialog open failed:", e);
            }
        });
    }

    const advIds = ["qwen-temp", "qwen-top-k", "qwen-top-p", "qwen-rep-pen", "qwen-max-new", "qwen-seed",
        "qwen-sub-temp", "qwen-sub-top-k", "qwen-sub-top-p", "qwen-codec-chunk-dur", "qwen-codec-left-dur",
        "oute-temperature", "oute-top-k", "oute-top-p", "oute-min-p", "oute-rep-pen", "oute-repeat-last-n",
        "oute-max-tokens", "oute-seed",
        "vox-temperature", "vox-cfg", "vox-timesteps", "vox-steps", "vox-seed",
        "zonos-temperature", "zonos-topk", "zonos-top-p", "zonos-min-p",
        "zonos-repetition-penalty", "zonos-repetition-window", "zonos-repetition-codebooks",
        "zonos-max-tokens", "zonos-silence-prefill", "zonos-headroom-db", "zonos-seed",
        "zonos-merge-paragraphs", "zonos-loudness", "zonos-fmax", "zonos-speaking-rate",
        "zonos-speaker-cfg", "zonos-controls-cfg", "zonos-steer-hold", "zonos-steer-onset",
        "zonos-steer-ramp", "zonos-decoder", "zonos-decode-context", "zonos-condition-buckets"];
    for (const id of advIds) {
        const el = document.getElementById(id) as HTMLInputElement | null;
        if (!el) continue;
        const slider = document.getElementById(`${id}-range`) as HTMLInputElement | null;
        // Re-apply the saved override: the HTML template renders the
        // registry default, which would otherwise mask the user's value
        // after every panel switch (and win over the override when the
        // panel is open during generation).
        const saved = state.engineParamOverrides[id];
        if (saved !== undefined) {
            el.value = saved;
            if (slider) slider.value = saved;
        }
        // Clamp to the registry min/max so an out-of-range value typed by
        // hand can never reach the engine.
        const clamped = (raw: string): string => {
            const n = parseFloat(raw);
            if (Number.isNaN(n)) return raw;
            const min = el.min !== "" ? parseFloat(el.min) : -Infinity;
            const max = el.max !== "" ? parseFloat(el.max) : Infinity;
            const c = Math.min(max, Math.max(min, n));
            return String(c);
        };
        el.addEventListener("input", () => {
            const v = clamped(el.value);
            if (v !== el.value) el.value = v;
            if (slider) slider.value = v;
            state.engineParamOverrides[id] = v;
        });
        if (slider) {
            slider.addEventListener("input", () => {
                el.value = slider.value;
                state.engineParamOverrides[id] = slider.value;
            });
        }
    }

    const outeSpeakerSelect = document.getElementById("oute-speaker-select") as HTMLSelectElement | null;
    if (outeSpeakerSelect) {
        outeSpeakerSelect.addEventListener("change", () => {
            state.selectedVoiceId = outeSpeakerSelect.value;
        });
    }

    const pickSpeakerJsonBtn = document.getElementById("pick-speaker-json-btn");
    if (pickSpeakerJsonBtn) {
        pickSpeakerJsonBtn.addEventListener("click", async () => {
            try {
                const path = await open({
                    multiple: false,
                    filters: [{ name: "Speaker JSON", extensions: ["json"] }],
                });
                if (typeof path === "string") {
                    state.outeSpeakerJsonPath = path;
                    render();
                }
            } catch (e) {
                console.warn("dialog open failed:", e);
            }
        });
    }

    const voxModeSelect = document.getElementById("vox-mode-select") as HTMLSelectElement | null;
    if (voxModeSelect) {
        voxModeSelect.addEventListener("change", () => {
            state.voxMode = voxModeSelect.value as "design" | "clone" | "ultimate";
            render();
        });
    }

    const voxDescInput = document.getElementById("vox-voice-description") as HTMLTextAreaElement | null;
    if (voxDescInput) {
        voxDescInput.addEventListener("input", () => {
            state.voxVoiceDescription = voxDescInput.value;
        });
    }

    const voxRefTextInput = document.getElementById("vox-ref-text") as HTMLTextAreaElement | null;
    if (voxRefTextInput) {
        voxRefTextInput.addEventListener("input", () => {
            state.referenceTranscript = voxRefTextInput.value;
        });
    }

    const audio8RefTextInput = document.getElementById("audio8-ref-text") as HTMLTextAreaElement | null;
    if (audio8RefTextInput) {
        audio8RefTextInput.addEventListener("input", () => {
            state.referenceTranscript = audio8RefTextInput.value;
            const words = document.getElementById("audio8-ref-words");
            if (words) {
                const n = transcriptWordCount();
                words.textContent = `Transcript: ${n} words (recommended 20-30).`;
            }
        });
    }

    // Boolean engine flags: persisted like the numeric overrides so a panel
    // switch does not silently disable them.
    for (const id of ["qwen-greedy", "qwen-no-fa", "qwen-clamp-fp16", "zonos-text-norm", "zonos-merge-paragraphs"]) {
        const el = document.getElementById(id) as HTMLInputElement | null;
        if (!el) continue;
        const saved = state.engineParamOverrides[id];
        if (saved !== undefined) el.checked = saved === "true";
        el.addEventListener("change", () => {
            state.engineParamOverrides[id] = el.checked ? "true" : "false";
        });
    }

    // ---- ZONOS3-Mini: voice choice, device, voice-design controls ----
    const zonosVoiceSelect = document.getElementById("zonos-voice-select") as HTMLSelectElement | null;
    if (zonosVoiceSelect) {
        zonosVoiceSelect.addEventListener("change", () => {
            const value = zonosVoiceSelect.value;
            state.zonosUseReference = value === "";
            if (value) state.selectedVoiceId = value;
            render();
        });
    }

    const zonosDeviceSelect = document.getElementById("zonos-device-select") as HTMLSelectElement | null;
    if (zonosDeviceSelect) {
        zonosDeviceSelect.addEventListener("change", () => {
            const value = zonosDeviceSelect.value;
            state.zonosDevice = value === "gpu" || value === "cpu" ? value : "auto";
        });
    }

    // The key that keeps the slider and the number field in step, for both the
    // advanced parameters and the voice-design controls (state.zonosSteer
    // instead of the engine-wide override map).
    const wireSlider = (
        id: string,
        store: (value: string) => void,
    ): void => {
        const el = document.getElementById(id) as HTMLInputElement | null;
        if (!el) return;
        const slider = document.getElementById(`${id}-range`) as HTMLInputElement | null;
        const clamp = (raw: string): string => {
            const n = parseFloat(raw);
            if (Number.isNaN(n)) return raw;
            const min = el.min !== "" ? parseFloat(el.min) : -Infinity;
            const max = el.max !== "" ? parseFloat(el.max) : Infinity;
            return String(Math.min(max, Math.max(min, n)));
        };
        el.addEventListener("input", () => {
            const v = clamp(el.value);
            if (v !== el.value) el.value = v;
            if (slider) slider.value = v;
            store(v);
        });
        if (slider) {
            slider.addEventListener("input", () => {
                el.value = slider.value;
                store(slider.value);
            });
        }
    };

    for (const control of state.zonosControls?.controls ?? []) {
        wireSlider(`zonos-steer-${control.id}`, (value) => {
            const n = Number(value);
            if (Number.isNaN(n) || n === 0) {
                delete state.zonosSteer[control.id];
            } else {
                state.zonosSteer[control.id] = n;
            }
        });
    }

    const loadControlsBtn = document.getElementById("zonos-load-controls-btn");
    if (loadControlsBtn) {
        loadControlsBtn.addEventListener("click", async () => {
            const label = loadControlsBtn.textContent;
            loadControlsBtn.textContent = "Loading controls...";
            try {
                const ui = await invoke<import("./types").ZonosControlsUI>("zonos_voice_controls", {
                    engineId: state.selectedEngineId,
                    device: state.zonosDevice,
                });
                state.zonosControls = ui;
            } catch (e) {
                alert(`Could not read the voice-design controls: ${e}`);
                loadControlsBtn.textContent = label;
            }
            render();
        });
    }

    const clearControlsBtn = document.getElementById("zonos-clear-controls-btn");
    if (clearControlsBtn) {
        clearControlsBtn.addEventListener("click", () => {
            state.zonosSteer = {};
            render();
        });
    }

    const releaseBtn = document.getElementById("release-engine-btn");
    if (releaseBtn) {
        releaseBtn.addEventListener("click", async () => {
            try {
                await invoke("unload_engine", { engineId: state.selectedEngineId, modelId: state.selectedEngineId });
                render();
            } catch (e) {
                alert(`Failed to release engine: ${e}`);
            }
        });
    }
}

async function refreshEngineStatus(): Promise<EngineStatus> {
    try {
        return await invoke<EngineStatus>("engine_status");
    } catch (e) {
        console.error("engine_status failed:", e);
        return {
            active_engine: null, active_model: null, vram_bytes: null, loaded_at: null,
            engines: [], hardware: { os: "unknown", arch: "unknown", gpus: [] },
        };
    }
}
