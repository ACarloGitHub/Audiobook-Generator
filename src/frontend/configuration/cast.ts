import { invoke } from "@tauri-apps/api/core";
import { escapeHtml } from "../helpers";
import { state } from "../state";
import type { CastCharacterView } from "../state";
import {
    applyCharacterToState,
    characterSettingsFromState,
    isCharacterDirty,
    loadBookCast,
    restoreVoiceSettings,
    snapshotVoiceSettings,
} from "../cast-config";
import { applyEngineDefaults } from "./defaults";

/** The character chips and the edit banner: shown when the book has a cast. */
export function renderCastBar(): string {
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
export function leaveCastEditing(): void {
    if (state.castSessionStash) restoreVoiceSettings(state, state.castSessionStash);
    state.selectedCastId = null;
    state.castSessionStash = null;
    state.castDraftBaseline = null;
}

/** Switch between "None" and one character, asking before losing a draft. */
export async function switchCastTarget(id: string, render: () => void): Promise<void> {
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
export async function saveCastCharacter(render: () => void): Promise<void> {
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
