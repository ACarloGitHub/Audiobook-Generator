import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { state } from "../state";
import type { EngineStatus } from "../types";
import { transcriptWordCount } from "./fields";
import { applyEngineDefaults } from "./defaults";
import { leaveCastEditing, saveCastCharacter, switchCastTarget } from "./cast";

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
                        state.referenceInfo = await invoke<import("../types").ReferenceInfo | null>(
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
                const ui = await invoke<import("../types").ZonosControlsUI>("zonos_voice_controls", {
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
