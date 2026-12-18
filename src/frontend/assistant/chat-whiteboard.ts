import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { escapeHtml } from "../helpers";
import { state } from "../state";
import type { CastCandidateView, CastCharacterView } from "../state";
import { loadBookCast } from "../cast-config";

export async function refreshVoiceArchive(): Promise<void> {
    try {
        state.voiceArchive = await invoke<{ folder: string; voices: import("../state").VoiceArchiveEntry[] }>(
            "voice_archive_list",
        );
    } catch (e) {
        console.warn("voice_archive_list failed:", e);
    }
}

function engineShort(engine: string): string {
    return engine
        .replace("Qwen3-TTS-12Hz-", "Qwen ")
        .replace("OuteTTS-1.0-", "OuteTTS ")
        .replace("Audio8-TTS-Realistic", "Audio8");
}

function candidateMeasures(cand: CastCandidateView): string {
    const m = cand.measures;
    if (!m) return "";
    const bits: string[] = [];
    if (typeof m.seconds === "number") bits.push(`${m.seconds}s`);
    if (typeof m.chars_per_second === "number") bits.push(`${m.chars_per_second} c/s`);
    if (typeof m.median_f0_hz === "number") bits.push(`${Math.round(m.median_f0_hz)} Hz`);
    return bits.join(" · ");
}

function audioTag(file: string | null | undefined): string {
    if (!file) return "";
    return `<audio controls preload="none" class="cand-audio" src="${escapeHtml(convertFileSrc(file))}"></audio>`;
}

function renderCandidateRow(character: CastCharacterView, cand: CastCandidateView): string {
    const label = cand.note || cand.voice || "candidate";
    const engine = cand.engine ? engineShort(cand.engine) : "book engine";
    const voice = cand.voice || (cand.reference_audio ? "reference" : "");
    const measures = candidateMeasures(cand);
    return `<div class="cand-row" draggable="true" data-drag-char="${escapeHtml(character.id)}" data-drag-cand="${escapeHtml(cand.id)}">
      <div class="cand-head">
        <span class="cand-label">${escapeHtml(label)}</span>
        <span class="cand-meta">${escapeHtml(engine)}${voice ? ` · ${escapeHtml(voice)}` : ""}${measures ? ` · ${escapeHtml(measures)}` : ""}</span>
      </div>
      ${audioTag(cand.file)}
      <div class="cand-actions">
        <button class="btn-primary cand-btn" data-use-cand="${escapeHtml(cand.id)}" data-character="${escapeHtml(character.id)}" title="Assign this voice to the character">Use</button>
        <button class="btn-secondary cand-btn" data-keep-cand="${escapeHtml(cand.id)}" data-character="${escapeHtml(character.id)}" title="Keep in the voice archive for other characters">Keep</button>
        <button class="btn-secondary cand-btn" data-del-cand="${escapeHtml(cand.id)}" data-character="${escapeHtml(character.id)}" title="Discard this proposal">✕</button>
      </div>
    </div>`;
}

function renderCharacterRow(c: CastCharacterView): string {
    const color = c.color || "#8a8a8a";
    const name = c.name || c.id;
    const voice = c.voice || (c.reference_audio ? "reference" : "");
    const engine = c.engine ? engineShort(c.engine) : "book engine";
    const assigned = voice ? `${engine} · ${voice}` : "voice to choose";
    const byUser = c.voice_set_by === "user" ? " (chosen by you)" : "";
    const candidates = (c.candidates ?? []).map((cand) => renderCandidateRow(c, cand)).join("");
    const sheet = `<details class="char-sheet-box">
        <summary>Description</summary>
        ${c.description ? `<p class="char-desc">${escapeHtml(c.description)}</p>` : `<p class="field-help">No description yet: the agent fills it while reading or after a web search.</p>`}
        ${c.role ? `<p class="field-help">Role: ${escapeHtml(c.role)}</p>` : ""}
        ${c.notes ? `<p class="field-help">Notes: ${escapeHtml(c.notes)}</p>` : ""}
      </details>`;
    return `<div class="char-row" data-drop-character="${escapeHtml(c.id)}">
      <div class="char-line">
        <span class="cast-dot" style="background:${escapeHtml(color)}"></span>
        <div class="char-body">
          <div class="char-name">${escapeHtml(name)}${c.role ? ` <span class="char-role">${escapeHtml(c.role)}</span>` : ""}</div>
          <div class="char-voice">${escapeHtml(assigned)}${escapeHtml(byUser)}</div>
        </div>
        <button class="btn-secondary char-configure" data-cast-edit="${escapeHtml(c.id)}" title="Set this character's engine, voice and parameters in Configuration">Configure</button>
      </div>
      ${sheet}
      ${candidates ? `<div class="cand-list">${candidates}</div>` : ""}
    </div>`;
}

function archiveHtml(): string {
    const archive = state.voiceArchive;
    const voices = archive?.voices ?? [];
    const rows = voices
        .map((v) => {
            const clip = v.reference_audio && archive ? `${archive.folder.replace(/[\\/]$/, "")}/${v.reference_audio}` : null;
            return `<div class="cand-row archive-row">
              <div class="cand-head">
                <span class="cand-label">${escapeHtml(v.name)}</span>
                <span class="cand-meta">${escapeHtml(v.engine_id ? engineShort(v.engine_id) : "")}${v.voice ? ` · ${escapeHtml(v.voice)}` : ""}${v.language ? ` · ${escapeHtml(v.language)}` : ""}</span>
              </div>
              ${v.description ? `<div class="char-desc">${escapeHtml(v.description)}</div>` : ""}
              ${audioTag(clip)}
              <div class="cand-actions">
                <button class="btn-secondary cand-btn" data-del-archive="${escapeHtml(v.id)}" title="Delete this voice from the archive">Delete</button>
              </div>
            </div>`;
        })
        .join("");
    return `<details class="archive-box">
      <summary>Voice archive (${voices.length}) — voices kept for reuse</summary>
      <div class="btn-row" style="margin:6px 0">
        <button class="btn-secondary" id="archive-open-folder">Open voices folder</button>
        <span class="field-help">${escapeHtml(archive?.folder ?? "")}</span>
      </div>
      ${rows || `<p class="field-help">The archive is empty: keep a proposal with "Keep" or a recording with voice action=add.</p>`}
    </details>`;
}

/** Characters pane content (the outer pane element is in renderAssistant). */
export function renderCharactersPane(): string {
    const cast = state.bookCast;
    const chars = cast && cast.exists ? cast.cast : [];
    const rows =
        chars.length === 0
            ? `<p class="field-help">No characters yet. Load a book and press "Scan book": the agent reads it chapter by chapter and fills a sheet for every character.</p>`
            : chars.map((c) => renderCharacterRow(c)).join("");
    const reading = cast?.reading;
    const readingHtml =
        reading && (reading.chapter || reading.note)
            ? `<p class="field-help">Reading position: ${escapeHtml(reading.chapter ?? "")}${
                  reading.note ? ` — ${escapeHtml(reading.note)}` : ""
              }</p>`
            : "";
    const covered = (cast?.coverage ?? []).filter((r) => r.marks > 0).length;
    const total = cast?.coverage?.length ?? 0;
    const coverageHtml =
        total > 0 ? `<p class="field-help">Marks in ${covered} of ${total} chapters.</p>` : "";
    return `<div class="assistant-pane-head">
        <h2>Characters</h2>
        <button class="btn-secondary" id="assistant-scan-btn" ${state.bookDir ? "" : "disabled"} title="Read the book chapter by chapter and fill the character sheets">Scan book</button>
      </div>
      ${readingHtml}
      ${coverageHtml}
      <div class="char-list">${rows}</div>
      ${archiveHtml()}`;
}

async function castAction(
    command: string,
    args: Record<string, unknown>,
    render: () => void,
): Promise<void> {
    try {
        const result = await invoke<{ ok: boolean; errors?: string[]; notice?: string }>(command, args);
        if (!result.ok) {
            alert(`Cannot do that:\n${(result.errors ?? []).join("\n")}`);
            return;
        }
        if (result.notice) state.assistantNotices.push(result.notice);
        if (state.bookDir) state.bookCast = await loadBookCast(state.bookDir);
    } catch (e) {
        alert(`Failed: ${e}`);
    }
    render();
}

export function attachCandidateHandlers(render: () => void): void {
    for (const btn of Array.from(document.querySelectorAll<HTMLButtonElement>("[data-use-cand]"))) {
        btn.addEventListener("click", () => {
            void castAction(
                "cast_use_candidate",
                {
                    bookDir: state.bookDir,
                    characterId: btn.dataset.character,
                    candidateId: btn.dataset.useCand,
                },
                render,
            );
        });
    }
    for (const btn of Array.from(document.querySelectorAll<HTMLButtonElement>("[data-keep-cand]"))) {
        btn.addEventListener("click", () => {
            void castAction(
                "cast_keep_candidate",
                {
                    bookDir: state.bookDir,
                    characterId: btn.dataset.character,
                    candidateId: btn.dataset.keepCand,
                },
                render,
            ).then(() => refreshVoiceArchive()).then(() => render());
        });
    }
    for (const btn of Array.from(document.querySelectorAll<HTMLButtonElement>("[data-del-cand]"))) {
        btn.addEventListener("click", () => {
            void castAction(
                "cast_remove_candidate",
                {
                    bookDir: state.bookDir,
                    characterId: btn.dataset.character,
                    candidateId: btn.dataset.delCand,
                },
                render,
            );
        });
    }
    // Drag a proposal from one character to another.
    let dragPayload: { char: string; cand: string } | null = null;
    for (const row of Array.from(document.querySelectorAll<HTMLElement>("[data-drag-cand]"))) {
        row.addEventListener("dragstart", (e) => {
            dragPayload = { char: row.dataset.dragChar ?? "", cand: row.dataset.dragCand ?? "" };
            e.dataTransfer?.setData("text/plain", `${dragPayload.char}|${dragPayload.cand}`);
        });
    }
    for (const charRow of Array.from(document.querySelectorAll<HTMLElement>("[data-drop-character]"))) {
        charRow.addEventListener("dragover", (e) => {
            if (dragPayload) e.preventDefault();
        });
        charRow.addEventListener("drop", (e) => {
            e.preventDefault();
            const target = charRow.dataset.dropCharacter ?? "";
            if (!dragPayload || !target || dragPayload.char === target) return;
            const payload = dragPayload;
            dragPayload = null;
            void castAction(
                "cast_move_candidate",
                {
                    bookDir: state.bookDir,
                    fromCharacter: payload.char,
                    candidateId: payload.cand,
                    toCharacter: target,
                },
                render,
            );
        });
    }
    for (const btn of Array.from(document.querySelectorAll<HTMLButtonElement>("[data-del-archive]"))) {
        btn.addEventListener("click", async () => {
            if (!confirm("Delete this voice from the archive?")) return;
            try {
                await invoke("voice_archive_remove", { id: btn.dataset.delArchive });
                await refreshVoiceArchive();
            } catch (e) {
                alert(`Could not delete: ${e}`);
            }
            render();
        });
    }
    const openArchive = document.getElementById("archive-open-folder");
    if (openArchive) {
        openArchive.addEventListener("click", async () => {
            try {
                await invoke("open_library_folder", { path: state.voiceArchive?.folder ?? null });
            } catch (e) {
                alert(`Could not open the folder: ${e}`);
            }
        });
    }
}
