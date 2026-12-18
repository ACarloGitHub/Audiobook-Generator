import { escapeHtml } from "../helpers";
import { state } from "../state";
import {
    paramAuto,
    paramCheckbox,
    paramSlider,
    qwenModeFromEngineId,
    renderLanguageSelect,
    renderReferenceInfo,
    transcriptWordCount,
} from "./fields";

export function renderQwenControls(): string {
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

export function renderOuteControls(): string {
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

export function renderVoxControls(): string {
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
export function renderZonosControls(): string {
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
export function renderZonosVoiceDesign(): string {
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

export function renderZonosControl(c: import("../types").ZonosControl): string {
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

export function polesLabel(poles: string[]): string {
    return poles.length >= 2 ? `${poles[0]} ↔ ${poles[1]}` : poles.join(" ↔ ");
}

export function renderAudio8Controls(): string {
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
