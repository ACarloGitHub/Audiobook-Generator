import { describe, expect, it } from "vitest";
import { state } from "./state";
import type { AppState, CastCharacterView } from "./state";
import {
    applyCharacterToState,
    characterSettingsFromState,
    isCharacterDirty,
    restoreVoiceSettings,
    settingsKey,
    snapshotVoiceSettings,
} from "./cast-config";

function freshState(): AppState {
    return JSON.parse(JSON.stringify(state)) as AppState;
}

function qwenDefaults(s: AppState): void {
    s.engineVoices = [
        { id: "Serena", display_name: "Serena", language: "Chinese" },
        { id: "Vivian", display_name: "Vivian", language: "Chinese" },
    ];
    s.engineSupportedLanguages = ["Auto", "Chinese", "English", "Italian"];
    s.engineGeneration = {};
}

function qwenCharacter(): CastCharacterView {
    return {
        id: "marta",
        name: "Marta",
        engine: "Qwen3-TTS-12Hz-0.6B-CustomVoice",
        voice: "Vivian",
        language: "Italian",
        reference_audio: null,
        params: { temp: "0.6" },
        direction: { instruct: "Read slowly." },
        color: "#c0504d",
    };
}

describe("configuration per character", () => {
    it("loads a character into the panel fields without being dirty", () => {
        const s = freshState();
        s.selectedEngineId = "ZONOS3-Mini";
        s.selectedVoiceId = "Ginevra_it_F_1";
        s.selectedLanguage = "Italian";
        qwenDefaults(s);
        s.selectedEngineId = "Qwen3-TTS-12Hz-0.6B-CustomVoice";

        const char = qwenCharacter();
        applyCharacterToState(s, char);
        s.selectedCastId = char.id;
        s.castDraftBaseline = characterSettingsFromState(s);

        expect(isCharacterDirty(s)).toBe(false);
        const settings = characterSettingsFromState(s);
        expect(settings.engine).toBe("Qwen3-TTS-12Hz-0.6B-CustomVoice");
        expect(settings.voice).toBe("Vivian");
        expect(settings.language).toBe("Italian");
        expect(settings.params.temp).toBe("0.6");
        expect(settings.direction?.instruct).toBe("Read slowly.");
    });

    it("becomes dirty when a parameter is changed and clean again when undone", () => {
        const s = freshState();
        qwenDefaults(s);
        const char = qwenCharacter();
        applyCharacterToState(s, char);
        s.selectedCastId = char.id;
        s.castDraftBaseline = characterSettingsFromState(s);

        s.engineParamOverrides["qwen-temp"] = "0.9";
        expect(isCharacterDirty(s)).toBe(true);
        const changed = characterSettingsFromState(s);
        expect(changed.params.temp).toBe("0.9");

        s.engineParamOverrides["qwen-temp"] = "0.6";
        expect(isCharacterDirty(s)).toBe(false);
    });

    it("stashes the book-default settings while a character is edited and restores them", () => {
        const s = freshState();
        s.selectedEngineId = "ZONOS3-Mini";
        s.selectedVoiceId = "Ginevra_it_F_1";
        s.selectedLanguage = "Italian";
        s.zonosSteer = { gender: 2 };
        s.zonosDevice = "gpu";
        s.referenceWavPath = "C:/clips/voce.wav";
        s.engineParamOverrides = { "zonos-temperature": "0.7" };
        s.chunkMaxChars = 1234;

        const before = settingsKey(characterSettingsFromState(s));
        const stash = snapshotVoiceSettings(s);

        // Edit a Qwen character on top of the Zonos session.
        qwenDefaults(s);
        s.selectedEngineId = "Qwen3-TTS-12Hz-0.6B-CustomVoice";
        applyCharacterToState(s, qwenCharacter());
        s.engineParamOverrides["qwen-temp"] = "0.9";

        restoreVoiceSettings(s, stash);
        expect(characterSettingsFromState(s).engine).toBe("ZONOS3-Mini");
        expect(s.selectedVoiceId).toBe("Ginevra_it_F_1");
        expect(s.zonosSteer).toEqual({ gender: 2 });
        expect(s.zonosDevice).toBe("gpu");
        expect(s.chunkMaxChars).toBe(1234);
        expect(settingsKey(characterSettingsFromState(s))).toBe(before);
    });

    it("keeps the Zonos controls and vox mode in the character settings", () => {
        const s = freshState();
        qwenDefaults(s);
        s.selectedEngineId = "ZONOS3-Mini";
        s.selectedVoiceId = "";
        s.zonosUseReference = true;
        s.zonosSteer = { gender: -2, pace: 1 };
        s.zonosDevice = "auto";
        const zonos = characterSettingsFromState(s);
        expect(zonos.voice).toBeNull();
        expect(zonos.reference_audio).not.toBe(undefined);
        expect(settingsKey(zonos)).toContain("\"gender\":-2");

        s.selectedEngineId = "VoxCPM2";
        s.voxMode = "design";
        s.voxVoiceDescription = "A calm voice";
        const vox = characterSettingsFromState(s);
        expect(vox.params.voice_mode).toBe("design");
        expect(vox.direction?.instruct).toBe("A calm voice");
        expect(vox.reference_audio).toBeNull();
    });
});
