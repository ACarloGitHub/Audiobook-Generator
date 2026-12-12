import { state } from "./state";

export function $(sel: string): HTMLElement {
  const el = document.querySelector(sel);
  if (!el) throw new Error(`Missing element: ${sel}`);
  return el as HTMLElement;
}

export function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#039;");
}

export function ts(): string {
  const d = new Date();
  const pad = (n: number) => n.toString().padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function bytesToGB(n: number | null): string {
  if (n === null || n === undefined) return "?";
  return (n / 1024 / 1024 / 1024).toFixed(2);
}

export function pickOutputDir(bookTitle: string): string {
  const safe = bookTitle.replace(/[^a-zA-Z0-9-_ ]/g, "_").trim() || "audiobook";
  return safe;
}

export function hardwareLine(status: import("./types").EngineStatus): string {
  const hw = status.hardware;
  const gpu = hw.gpus[0];
  if (!gpu) return `${hw.os} · ${hw.arch} · no GPU detected`;
  return `${hw.os} · ${gpu.vendor} ${gpu.model} · ${bytesToGB(gpu.vram_bytes)} GB VRAM`;
}

// Log textareas are re-created on every full re-render (e.g. when the
// engine loads mid-generation). Always look the element up fresh: writing
// to a stale reference would silently swallow the log lines.
export function appendLog(id: string, line: string): void {
  const el = document.getElementById(id) as HTMLTextAreaElement | null;
  if (el) {
    el.value += line;
    el.scrollTop = el.scrollHeight;
  }
}

export function setLog(id: string, text: string): void {
  const el = document.getElementById(id) as HTMLTextAreaElement | null;
  if (el) {
    el.value = text;
    el.scrollTop = el.scrollHeight;
  }
}

// Resolve an advanced-parameter value: live DOM input first (Configuration
// panel open), then the user's saved override, then the registry default.
// Without the override layer, edits were lost on every panel switch.
export function paramValue(id: string, registryKey?: string): string | undefined {
  const el = document.getElementById(id) as HTMLInputElement | null;
  if (el && el.value) return el.value;
  const override = state.engineParamOverrides[id];
  if (override) return override;
  if (registryKey) {
    const def = state.engineGeneration[registryKey]?.default;
    if (def !== undefined && def !== null) return String(def);
  }
  return undefined;
}

// Boolean parameters (checkboxes) follow the same resolution order as the
// numeric sliders: live DOM, saved override, registry default.
export function boolParam(id: string, registryKey?: string): boolean {
  const el = document.getElementById(id) as HTMLInputElement | null;
  if (el) return el.checked;
  const override = state.engineParamOverrides[id];
  if (override !== undefined) return override === "true";
  if (registryKey) return state.engineGeneration[registryKey]?.default === true;
  return false;
}

// Language actually sent to the engine: the selected label when the engine
// declares it, otherwise "Auto" (null). Without this, a Qwen book in an
// unsupported language makes qwen-tts exit with "unknown language".
export function effectiveLanguage(): string | null {
  const selected = state.selectedLanguage;
  if (!selected || selected === "Auto") return null;
  if (state.engineSupportedLanguages.length > 0 && !state.engineSupportedLanguages.includes(selected)) {
    return null;
  }
  return selected;
}

// Voice actually sent to the engine. ZONOS3-Mini offers both official presets
// and a recording of your own: when the recording is chosen, no preset name may
// travel with it, or the engine would clone the wrong one.
export function effectiveVoiceId(): string | null {
  if (state.selectedEngineId.startsWith("ZONOS3") && state.zonosUseReference) {
    return null;
  }
  return state.selectedVoiceId || null;
}

// Reference recording actually sent to the engine: never for VoxCPM2 voice
// design (it invents the voice) and never for ZONOS3-Mini when a preset voice
// is selected instead.
export function effectiveReferenceAudio(): string | null {
  if (state.selectedEngineId.startsWith("VoxCPM2") && state.voxMode === "design") {
    return null;
  }
  if (state.selectedEngineId.startsWith("ZONOS3") && !state.zonosUseReference) {
    return null;
  }
  return state.referenceWavPath;
}

// Build the `extra` parameter map for the selected engine from the shared
// paramValue resolver. Used by Demo, Test and Generate so all three send
// exactly the same values the user sees in Configuration.
export function collectParamExtras(): Record<string, string> {
  const extra: Record<string, string> = {};
  const put = (id: string, key: string, regKey?: string) => {
    const v = paramValue(id, regKey);
    if (v) extra[key] = v;
  };
  const flag = (id: string, key: string, regKey?: string) => {
    if (boolParam(id, regKey)) extra[key] = "true";
  };
  if (state.selectedEngineId.startsWith("Qwen3-TTS")) {
    const instruct = paramValue("qwen-instruct-input") || state.qwenInstruct?.trim();
    if (instruct) extra["instruct"] = instruct;
    const refText = paramValue("qwen-ref-text") || state.referenceTranscript?.trim();
    if (refText) extra["ref_text"] = refText;
    put("qwen-temp", "temp", "temp");
    put("qwen-top-k", "top_k", "top_k");
    put("qwen-top-p", "top_p", "top_p");
    put("qwen-rep-pen", "rep_pen", "rep_pen");
    put("qwen-max-new", "max_new", "max_new");
    put("qwen-sub-temp", "sub_temp", "sub_temp");
    put("qwen-sub-top-k", "sub_top_k", "sub_top_k");
    put("qwen-sub-top-p", "sub_top_p", "sub_top_p");
    put("qwen-codec-chunk-dur", "codec_chunk_dur", "codec_chunk_dur");
    put("qwen-codec-left-dur", "codec_left_dur", "codec_left_dur");
    put("qwen-seed", "seed");
    flag("qwen-greedy", "greedy", "greedy");
    flag("qwen-no-fa", "no_fa", "no_fa");
    flag("qwen-clamp-fp16", "clamp_fp16", "clamp_fp16");
  } else if (state.selectedEngineId.startsWith("OuteTTS")) {
    put("oute-temperature", "temperature", "temperature");
    put("oute-top-k", "top_k", "top_k");
    put("oute-top-p", "top_p", "top_p");
    put("oute-min-p", "min_p", "min_p");
    put("oute-rep-pen", "repetition_penalty", "repetition_penalty");
    put("oute-repeat-last-n", "repeat_last_n", "repeat_last_n");
    put("oute-max-tokens", "max_tokens", "max_tokens");
    put("oute-seed", "seed");
    if (state.outeSpeakerJsonPath) {
      extra["speaker_json"] = state.outeSpeakerJsonPath;
    } else if (state.selectedVoiceId) {
      extra["speaker"] = state.selectedVoiceId;
    }
    const ctx = state.engineGeneration["ctx_size"]?.default;
    if (ctx !== undefined && ctx !== null) extra["ctx_size"] = String(ctx);
  } else if (state.selectedEngineId.startsWith("ZONOS3")) {
    // Every sampling value travels with the official request field name.
    put("zonos-temperature", "temperature", "temperature");
    put("zonos-topk", "topk", "topk");
    put("zonos-top-p", "top_p", "top_p");
    put("zonos-min-p", "min_p", "min_p");
    put("zonos-repetition-penalty", "repetition_penalty", "repetition_penalty");
    put("zonos-repetition-window", "repetition_window", "repetition_window");
    put("zonos-repetition-codebooks", "repetition_codebooks", "repetition_codebooks");
    put("zonos-max-tokens", "max_tokens", "max_tokens");
    put("zonos-silence-prefill", "silence_prefill_frames", "silence_prefill_frames");
    put("zonos-headroom-db", "headroom_db", "headroom_db");
    put("zonos-seed", "seed");
    const textNorm = document.getElementById("zonos-text-norm") as HTMLInputElement | null;
    if (textNorm) extra["text_normalization"] = textNorm.checked ? "true" : "false";
    // Prosody conditions and the other Zonos request fields: every one of them
    // is a real setting, sent as-is when the user fills it.
    put("zonos-loudness", "loudness");
    put("zonos-fmax", "fmax");
    put("zonos-speaking-rate", "speaking_rate");
    put("zonos-speaker-cfg", "speaker_cfg_scale");
    put("zonos-controls-cfg", "controls_cfg_scale");
    put("zonos-steer-hold", "steer_hold");
    put("zonos-steer-onset", "steer_onset_seconds");
    put("zonos-steer-ramp", "steer_ramp_seconds");
    put("zonos-decoder", "decoder");
    put("zonos-decode-context", "decode_context");
    put("zonos-condition-buckets", "condition_buckets");
    // Longer blocks: every request boundary is a fresh prosody decision, so
    // joining paragraphs within the budget makes the voice steadier.
    const merge = document.getElementById("zonos-merge-paragraphs") as HTMLInputElement | null;
    if (merge) extra["merge_paragraphs"] = merge.checked ? "true" : "false";
    extra["device"] = state.zonosDevice;
    // Voice-design doses: only what the user actually moved.
    const steer: Record<string, number> = {};
    for (const [id, value] of Object.entries(state.zonosSteer)) {
      if (value) steer[id] = value;
    }
    if (Object.keys(steer).length > 0) extra["steer"] = JSON.stringify(steer);
  } else if (state.selectedEngineId.startsWith("Audio8")) {
    // Reference + transcript are both mandatory for this engine.
    const refText = paramValue("audio8-ref-text") || state.referenceTranscript?.trim();
    if (refText) extra["ref_text"] = refText;
    put("audio8-temperature", "temperature", "temperature");
    put("audio8-top-p", "top_p", "top_p");
    put("audio8-top-k", "top_k", "top_k");
    put("audio8-max-tokens", "max_tokens", "max_tokens");
    put("audio8-seed", "seed");
  } else if (state.selectedEngineId.startsWith("VoxCPM2")) {
    extra["voice_mode"] = state.voxMode;
    if (state.voxMode === "design") {
      const desc = paramValue("vox-voice-description") || state.voxVoiceDescription?.trim();
      if (desc) extra["voice_description"] = desc;
    }
    if (state.voxMode === "ultimate") {
      const refText = paramValue("vox-ref-text") || state.referenceTranscript?.trim();
      if (refText) extra["prompt_text"] = refText;
    }
    put("vox-temperature", "temperature", "temperature");
    put("vox-cfg", "cfg", "cfg");
    put("vox-timesteps", "timesteps", "timesteps");
    put("vox-steps", "steps", "steps");
    put("vox-seed", "seed");
  }
  return extra;
}