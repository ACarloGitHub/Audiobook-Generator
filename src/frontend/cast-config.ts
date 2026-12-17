/**
 * Per-character editing in Configuration: reading and writing one character's
 * voice settings from the shared panel fields, with the book-default settings
 * stashed while a character is being edited.
 *
 * The pure helpers (settings from state, snapshot/restore, dirty check) take
 * the state as an argument so they can be tested without a window or Tauri.
 */
import { invoke } from "@tauri-apps/api/core";
import type {
    AppState,
    CastCharacterView,
    CastDirectionView,
    CastSettings,
    CastView,
    VoiceSettingsSnapshot,
} from "./state";

export type EngineFamily = "qwen" | "oute" | "vox" | "zonos" | "audio8" | "unknown";

export function engineFamily(engineId: string): EngineFamily {
    if (engineId.startsWith("Qwen3-TTS")) return "qwen";
    if (engineId.startsWith("OuteTTS")) return "oute";
    if (engineId.startsWith("VoxCPM2")) return "vox";
    if (engineId.startsWith("ZONOS3")) return "zonos";
    if (engineId.startsWith("Audio8")) return "audio8";
    return "unknown";
}

/** Input id in the Configuration panel ↔ engine parameter key sent to the engine. */
export const ENGINE_PARAM_IDS: Record<Exclude<EngineFamily, "unknown">, [string, string][]> = {
    qwen: [
        ["qwen-temp", "temp"],
        ["qwen-top-k", "top_k"],
        ["qwen-top-p", "top_p"],
        ["qwen-rep-pen", "rep_pen"],
        ["qwen-max-new", "max_new"],
        ["qwen-sub-temp", "sub_temp"],
        ["qwen-sub-top-k", "sub_top_k"],
        ["qwen-sub-top-p", "sub_top_p"],
        ["qwen-codec-chunk-dur", "codec_chunk_dur"],
        ["qwen-codec-left-dur", "codec_left_dur"],
        ["qwen-seed", "seed"],
        ["qwen-greedy", "greedy"],
        ["qwen-no-fa", "no_fa"],
        ["qwen-clamp-fp16", "clamp_fp16"],
    ],
    oute: [
        ["oute-temperature", "temperature"],
        ["oute-top-k", "top_k"],
        ["oute-top-p", "top_p"],
        ["oute-min-p", "min_p"],
        ["oute-rep-pen", "repetition_penalty"],
        ["oute-repeat-last-n", "repeat_last_n"],
        ["oute-max-tokens", "max_tokens"],
        ["oute-seed", "seed"],
    ],
    vox: [
        ["vox-temperature", "temperature"],
        ["vox-cfg", "cfg"],
        ["vox-timesteps", "timesteps"],
        ["vox-steps", "steps"],
        ["vox-seed", "seed"],
    ],
    zonos: [
        ["zonos-temperature", "temperature"],
        ["zonos-topk", "topk"],
        ["zonos-top-p", "top_p"],
        ["zonos-min-p", "min_p"],
        ["zonos-repetition-penalty", "repetition_penalty"],
        ["zonos-repetition-window", "repetition_window"],
        ["zonos-repetition-codebooks", "repetition_codebooks"],
        ["zonos-max-tokens", "max_tokens"],
        ["zonos-silence-prefill", "silence_prefill_frames"],
        ["zonos-headroom-db", "headroom_db"],
        ["zonos-seed", "seed"],
        ["zonos-text-norm", "text_normalization"],
        ["zonos-merge-paragraphs", "merge_paragraphs"],
        ["zonos-loudness", "loudness"],
        ["zonos-fmax", "fmax"],
        ["zonos-speaking-rate", "speaking_rate"],
        ["zonos-speaker-cfg", "speaker_cfg_scale"],
        ["zonos-controls-cfg", "controls_cfg_scale"],
        ["zonos-steer-hold", "steer_hold"],
        ["zonos-steer-onset", "steer_onset_seconds"],
        ["zonos-steer-ramp", "steer_ramp_seconds"],
        ["zonos-decoder", "decoder"],
        ["zonos-decode-context", "decode_context"],
        ["zonos-condition-buckets", "condition_buckets"],
    ],
    audio8: [
        ["audio8-temperature", "temperature"],
        ["audio8-top-p", "top_p"],
        ["audio8-top-k", "top_k"],
        ["audio8-max-tokens", "max_tokens"],
        ["audio8-seed", "seed"],
    ],
};

function effectiveLanguage(s: AppState): string | null {
    const selected = s.selectedLanguage;
    if (!selected || selected === "Auto") return null;
    if (s.engineSupportedLanguages.length > 0 && !s.engineSupportedLanguages.includes(selected)) {
        return null;
    }
    return selected;
}

function effectiveVoice(s: AppState): string | null {
    if (s.selectedEngineId.startsWith("ZONOS3") && s.zonosUseReference) return null;
    return s.selectedVoiceId || null;
}

function effectiveReference(s: AppState): string | null {
    if (s.selectedEngineId.startsWith("VoxCPM2") && s.voxMode === "design") return null;
    if (s.selectedEngineId.startsWith("ZONOS3") && !s.zonosUseReference) return null;
    return s.referenceWavPath;
}

/** The character settings currently shown in the Configuration panel. */
export function characterSettingsFromState(s: AppState): CastSettings {
    const engine = s.selectedEngineId;
    const family = engineFamily(engine);
    const params: Record<string, string> = {};
    if (family !== "unknown") {
        for (const [id, key] of ENGINE_PARAM_IDS[family]) {
            const value = s.engineParamOverrides[id];
            if (value !== undefined && value !== "") params[key] = value;
        }
    }
    let direction: CastDirectionView | null = null;
    if (family === "qwen") {
        const instruct = s.qwenInstruct.trim();
        if (instruct && !engine.includes("Base")) direction = { instruct };
    } else if (family === "vox") {
        params["voice_mode"] = s.voxMode;
        if (s.voxMode === "design" && s.voxVoiceDescription.trim()) {
            direction = { instruct: s.voxVoiceDescription.trim() };
        }
    } else if (family === "zonos") {
        params["device"] = s.zonosDevice;
        const controls: Record<string, number> = {};
        for (const [key, value] of Object.entries(s.zonosSteer)) {
            if (value) controls[key] = value;
        }
        if (Object.keys(controls).length > 0) direction = { controls };
    }
    return {
        engine,
        voice: effectiveVoice(s),
        language: effectiveLanguage(s),
        reference_audio: effectiveReference(s),
        params,
        direction,
    };
}

/** Canonical text of a settings object, for comparing two settings. */
export function settingsKey(settings: CastSettings): string {
    const clean: Record<string, unknown> = {
        engine: settings.engine,
        voice: settings.voice ?? null,
        language: settings.language ?? null,
        reference_audio: settings.reference_audio ?? null,
        params: Object.fromEntries(
            Object.entries(settings.params)
                .filter(([, v]) => v !== "")
                .sort(([a], [b]) => a.localeCompare(b)),
        ),
        direction: settings.direction
            ? {
                  controls: settings.direction.controls ?? null,
                  accents: settings.direction.accents ?? null,
                  instruct: settings.direction.instruct?.trim() || null,
              }
            : null,
    };
    return JSON.stringify(clean);
}

/** True when the panel differs from the character as it was loaded. */
export function isCharacterDirty(s: AppState): boolean {
    if (!s.selectedCastId || !s.castDraftBaseline) return false;
    return settingsKey(characterSettingsFromState(s)) !== settingsKey(s.castDraftBaseline);
}

function clone<T>(value: T): T {
    return JSON.parse(JSON.stringify(value)) as T;
}

/** Copy every field a character edit can touch out of the live state. */
export function snapshotVoiceSettings(s: AppState): VoiceSettingsSnapshot {
    return clone({
        selectedEngineId: s.selectedEngineId,
        selectedLanguage: s.selectedLanguage,
        selectedVoiceId: s.selectedVoiceId,
        referenceWavPath: s.referenceWavPath,
        referenceTranscript: s.referenceTranscript,
        referenceInfo: s.referenceInfo,
        qwenInstruct: s.qwenInstruct,
        outeSpeakerJsonPath: s.outeSpeakerJsonPath,
        voxMode: s.voxMode,
        voxVoiceDescription: s.voxVoiceDescription,
        zonosDevice: s.zonosDevice,
        zonosUseReference: s.zonosUseReference,
        zonosControls: s.zonosControls,
        zonosSteer: s.zonosSteer,
        zonosSteerInstalled: s.zonosSteerInstalled,
        engineVoices: s.engineVoices,
        engineSupportedLanguages: s.engineSupportedLanguages,
        engineVoiceCloning: s.engineVoiceCloning,
        engineGeneration: s.engineGeneration,
        engineParamOverrides: s.engineParamOverrides,
        chunkStrategy: s.chunkStrategy,
        chunkMinWords: s.chunkMinWords,
        chunkMaxWords: s.chunkMaxWords,
        chunkMaxChars: s.chunkMaxChars,
        chunkMaxCharsCeiling: s.chunkMaxCharsCeiling,
        chunkMaxCharsByLang: s.chunkMaxCharsByLang,
        selectedSeparator: s.selectedSeparator,
        replaceGuillemets: s.replaceGuillemets,
    });
}

/** Put the book-default settings back after a character edit. */
export function restoreVoiceSettings(s: AppState, snapshot: VoiceSettingsSnapshot): void {
    Object.assign(s, clone(snapshot));
}

/**
 * Load one character's record into the Configuration fields (after the
 * engine defaults for `char.engine` were fetched).
 */
export function applyCharacterToState(s: AppState, char: CastCharacterView): void {
    const engine = char.engine || s.selectedEngineId;
    s.selectedEngineId = engine;
    const family = engineFamily(engine);
    if (family !== "unknown") {
        for (const [id, key] of ENGINE_PARAM_IDS[family]) {
            const value = char.params?.[key];
            if (value !== undefined && value !== "") s.engineParamOverrides[id] = value;
            else delete s.engineParamOverrides[id];
        }
    }
    if (family === "zonos") {
        const device = char.params?.["device"];
        s.zonosDevice = device === "gpu" || device === "cpu" ? device : "auto";
        s.zonosUseReference = !char.voice;
        s.zonosSteer = {};
        for (const [key, value] of Object.entries(char.direction?.controls ?? {})) {
            const n = Number(value);
            if (n) s.zonosSteer[key] = n;
        }
        s.selectedVoiceId = char.voice ?? "";
    } else if (family === "vox") {
        const mode = char.params?.["voice_mode"];
        s.voxMode = mode === "clone" || mode === "ultimate" ? mode : "design";
        s.voxVoiceDescription = char.direction?.instruct ?? "";
        s.selectedVoiceId = "";
    } else {
        s.selectedVoiceId = char.voice ?? s.engineVoices[0]?.id ?? "";
        if (family === "qwen") s.qwenInstruct = char.direction?.instruct ?? "";
    }
    s.referenceWavPath = char.reference_audio ?? null;
    s.referenceInfo = null;
    s.selectedLanguage = char.language ?? "Auto";
}

/** Read the loaded book's cast folder, with coverage. */
export async function loadBookCast(bookDir: string): Promise<CastView | null> {
    try {
        return await invoke<CastView>("cast_for_book", { bookDir });
    } catch (e) {
        console.warn("cast_for_book failed:", e);
        return null;
    }
}
