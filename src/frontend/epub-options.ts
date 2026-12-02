import { open } from "@tauri-apps/plugin-dialog";
import { invoke } from "@tauri-apps/api/core";
import { escapeHtml } from "./helpers";
import { state } from "./state";
import type { BookInfo } from "./types";

export function renderEpub(): string {
  const wordGroupVisible = state.chunkStrategy === "Word Count Approx";
  const charGroupVisible = state.chunkStrategy === "Character Limit";

  return `
    <div class="card">
      <h2>Upload EPUB</h2>
      <button class="btn-secondary btn-large" id="pick-epub-btn">Drop File Here / Click to Upload</button>
      <p class="field-help" id="epub-path">${state.epubPath ? escapeHtml(state.epubPath) : "No document selected (EPUB, TXT, Markdown, DOCX, JSON)."}</p>
    </div>

    <div class="card">
      <h2>Audiobook Title</h2>
      <textarea class="text-input" rows="1" id="audiobook-title" placeholder="Enter title or leave blank">${escapeHtml(state.audioBookTitle)}</textarea>
    </div>

    <div class="card">
      <h2>Chunking strategy</h2>
      <div class="radio-row">
        <label class="radio-pill">
          <input type="radio" name="chunk-strategy" value="Word Count Approx" ${state.chunkStrategy === "Word Count Approx" ? "checked" : ""} />
          <span>Word Count Approx</span>
        </label>
        <label class="radio-pill">
          <input type="radio" name="chunk-strategy" value="Character Limit" ${state.chunkStrategy === "Character Limit" ? "checked" : ""} />
          <span>Character Limit</span>
        </label>
      </div>

      <div class="group ${wordGroupVisible ? "" : "hidden"}" id="word-count-group">
        <label class="field-label">Max Words</label>
        <input type="number" class="num-input" id="max-words" min="50" step="10" value="${state.chunkMaxWords}" />
      </div>

      <div class="group ${charGroupVisible ? "" : "hidden"}" id="char-limit-group">
        <label class="field-label">Max Chars</label>
        <input type="number" class="num-input" id="max-chars" min="100" step="50" value="${state.chunkMaxChars}" />
        <p class="field-help">Max value auto-loaded from the selected engine on Configuration. Override manually if needed.</p>
        ${renderCharCeilingHelp()}
      </div>
    </div>
  `;
}

function renderCharCeilingHelp(): string {
    const { text, color, hidden } = charCeilingHelp();
    return `<p id="char-ceiling-help" class="field-help${hidden ? " hidden" : ""}" style="color:${color}">${text}</p>`;
}

/**
 * Text and colour of the hint under Max Chars: it names the ceiling the engine
 * is validated for, and turns into a warning (never a silent clamp) when the
 * user types a bigger number by hand.
 */
function charCeilingHelp(): { text: string; color: string; hidden: boolean } {
    const ceiling = state.chunkMaxCharsCeiling;
    if (!ceiling) return { text: "", color: "inherit", hidden: true };
    const over = state.chunkMaxChars > ceiling;
    return over
        ? {
              text: `Above the ${ceiling} characters this engine is validated for: chunks may be cut mid-sentence.`,
              color: "var(--warn)",
              hidden: false,
          }
        : {
              text: `This engine is validated up to ${ceiling} characters per chunk.`,
              color: "inherit",
              hidden: false,
          };
}

function refreshCharCeilingHelp(): void {
    const el = document.getElementById("char-ceiling-help");
    if (!el) return;
    const { text, color, hidden } = charCeilingHelp();
    el.textContent = text;
    el.style.color = color;
    el.classList.toggle("hidden", hidden);
}

export function attachEpubListeners(render: () => void, onEpubLoaded: (info: BookInfo) => void): void {
  const pickEpubBtn = document.getElementById("pick-epub-btn");
  if (pickEpubBtn) {
    pickEpubBtn.addEventListener("click", async () => {
      try {
        const path = await open({ multiple: false, filters: [{ name: "Book or text document", extensions: ["epub", "txt", "md", "docx", "json"] }] });
        if (typeof path === "string") {
          state.epubPath = path;
          const info = await invoke<BookInfo>("load_epub", { path });
          // The book language drives the engine language (Qwen) and the
          // Audio8 hint; unknown documents keep the current choice.
          if (info.language) state.selectedLanguage = info.language;
          // Auto-fill the audiobook title (backup behavior): prefer the
          // book metadata title, fall back to the file name. The user can
          // still edit it afterwards.
          if (!state.audioBookTitle.trim()) {
            const fromFile = path.split(/[\\/]/).pop()?.replace(/\.[^.]+$/, "") ?? "";
            state.audioBookTitle = info.title.trim() || fromFile;
          }
          onEpubLoaded(info);
        }
      } catch (e) {
        console.warn("dialog open failed:", e);
      }
    });
  }

  const audiobookTitle = document.getElementById("audiobook-title") as HTMLTextAreaElement | null;
  if (audiobookTitle) {
    audiobookTitle.addEventListener("input", () => {
      state.audioBookTitle = audiobookTitle.value;
    });
  }

  for (const r of Array.from(document.querySelectorAll<HTMLInputElement>("input[name='chunk-strategy']"))) {
    r.addEventListener("change", () => {
      if (r.checked) {
        state.chunkStrategy = r.value as "Word Count Approx" | "Character Limit";
        render();
      }
    });
  }

  const maxW = document.getElementById("max-words") as HTMLInputElement | null;
  if (maxW) maxW.addEventListener("input", () => (state.chunkMaxWords = Number(maxW.value)));
  const maxC = document.getElementById("max-chars") as HTMLInputElement | null;
  if (maxC) maxC.addEventListener("input", () => {
    state.chunkMaxChars = Number(maxC.value);
    refreshCharCeilingHelp();
  });
}