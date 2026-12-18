import { invoke } from "@tauri-apps/api/core";
import { state } from "../state";
import type { EngineDefaults } from "../types";
import { DEFAULT_NARRATION_INSTRUCT } from "./fields";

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
