/**
 * The Assistant chat: conversation with an agent inside the app, the character
 * panel beside it, the agent's tools (the same definitions abg-cli hands the
 * MCP server) and the optional internet search.
 */
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { escapeHtml } from "../helpers";
import { state } from "../state";
import type { CastCharacterView } from "../state";
import type { BookInfo } from "../types";
import { buildProvider, loadProviderSettings } from "../ai/ai-client";
import type { AIProvider, ChatMessage } from "../ai/providers";
import { estimateInputTokens } from "../ai/token-counter";
import { formatContextNumber, getContextWindow } from "../ai/context-window";
import { getActiveManualProfile } from "../ai/manual-providers";
import { loadBookCast } from "../cast-config";
import {
    buildToolInstructions,
    capToolResult,
    parseToolCalls,
    rebuildReply,
    type ToolCall,
    type ToolDefinition,
} from "./tool-protocol";

export interface ChatEntry {
    role: "user" | "assistant" | "tool" | "notice";
    content: string;
    toolName?: string;
    toolCalls?: ToolCall[];
    /** Reasoning the model returned with its reply, shown in a collapsible block. */
    thinking?: string;
    /** True when a tool entry carries an error instead of a result. */
    isError?: boolean;
}

const MAX_TOOL_ROUNDS = 10;
const WEB_SEARCH_KEY = "abg-assistant-web-search";

const SCAN_PROMPT =
    "Scan the book chapter by chapter: read each chapter with the book tool, fill or update each character's sheet " +
    "(name, role, description, notes, colour) with `cast action=sheet`, keep the reading position there so the scan " +
    "can be resumed, then add the marks chapter by chapter. Ask me before proposing voices.";

const WEB_QUERY_TOOL: ToolDefinition = {
    name: "web_query",
    description:
        "Search DuckDuckGo or read one page as text. action=search with query (and optional limit); action=fetch with url. " +
        "Only the words searched and the address read leave this computer.",
    inputSchema: {
        type: "object",
        properties: {
            action: { type: "string", enum: ["search", "fetch"] },
            query: { type: "string" },
            url: { type: "string" },
            limit: { type: "number" },
        },
        required: ["action"],
    },
};

let messages: ChatEntry[] = [];
let loadedKey: string | null = null;
let busy = false;
let cancelRequested = false;
let activeProvider: AIProvider | null = null;
let guideCache: string | null = null;
let toolsCache: ToolDefinition[] | null = null;
let statusMessage = "";
let lastBookInfo: BookInfo | null = null;

export function webSearchEnabled(): boolean {
    try {
        return localStorage.getItem(WEB_SEARCH_KEY) === "1";
    } catch {
        return false;
    }
}

function setWebSearch(on: boolean): void {
    try {
        localStorage.setItem(WEB_SEARCH_KEY, on ? "1" : "0");
    } catch {
        // storage unavailable: the switch still works for this session
    }
}

function chatKey(): string {
    return state.bookDir || "general";
}

/** Load the conversation saved for the loaded book (or the general one). */
export async function ensureChatLoaded(render: () => void): Promise<void> {
    const key = chatKey();
    if (loadedKey === key) return;
    loadedKey = key;
    messages = [];
    try {
        const raw = await invoke<string>("assistant_chat_load", { bookKey: key });
        const parsed: unknown = JSON.parse(raw);
        if (Array.isArray(parsed)) {
            messages = parsed.filter(
                (e): e is ChatEntry =>
                    !!e && typeof e === "object" && typeof (e as ChatEntry).content === "string",
            );
        }
    } catch (e) {
        console.warn("assistant_chat_load failed:", e);
    }
    render();
}

function saveChat(): void {
    const key = loadedKey ?? chatKey();
    void invoke("assistant_chat_save", { bookKey: key, content: JSON.stringify(messages) }).catch(
        (e) => console.warn("assistant_chat_save failed:", e),
    );
}

/** Notices left by Configuration saves become visible entries of the chat. */
function syncNotices(): void {
    if (state.assistantNotices.length === 0) return;
    for (const notice of state.assistantNotices.splice(0)) {
        messages.push({ role: "notice", content: notice });
    }
    saveChat();
}

function providerHistory(entries: ChatEntry[]): ChatMessage[] {
    const out: ChatMessage[] = [];
    for (const e of entries) {
        if (e.role === "user") out.push({ role: "user", content: e.content });
        else if (e.role === "assistant") {
            out.push({
                role: "assistant",
                content: rebuildReply(e.content, e.toolCalls ?? []),
                ...(e.thinking ? { thinking: e.thinking } : {}),
            });
        } else if (e.role === "tool") {
            out.push({
                role: "user",
                content: e.isError
                    ? `[Error with ${e.toolName ?? "tool"}: ${e.content}]`
                    : `[Result from ${e.toolName ?? "tool"}: ${e.content}]`,
            });
        } else if (e.role === "notice") {
            out.push({ role: "user", content: `[Note from the app] ${e.content}` });
        }
    }
    return out;
}

async function getGuide(): Promise<string> {
    if (guideCache !== null) return guideCache;
    guideCache = await invoke<string>("agent_guide");
    return guideCache;
}

async function getTools(): Promise<ToolDefinition[]> {
    if (toolsCache !== null) return toolsCache;
    try {
        toolsCache = await invoke<ToolDefinition[]>("assistant_tools");
    } catch (e) {
        console.warn("assistant_tools failed:", e);
        toolsCache = [];
    }
    return toolsCache;
}

/** Run one tool call: the app's own tools through abg-cli, plus web_query. */
async function runTool(call: ToolCall): Promise<{ text: string; isError: boolean }> {
    try {
        let result: string;
        if (call.name === "web_query") {
            if (!webSearchEnabled()) {
                return { text: "internet search is switched off in the Assistant panel.", isError: true };
            }
            const action = String(call.args.action ?? "search");
            if (action === "fetch") {
                result = await invoke<string>("web_fetch", { url: String(call.args.url ?? "") });
            } else {
                const query = String(call.args.query ?? "");
                const limit = typeof call.args.limit === "number" ? call.args.limit : undefined;
                result =
                    limit === undefined
                        ? await invoke<string>("web_search", { query })
                        : await invoke<string>("web_search", { query, limit });
            }
        } else {
            result = await invoke<string>("assistant_call_tool", {
                tool: call.name,
                args: call.args,
            });
        }
        if (call.name === "cast" || call.name === "book" || call.name === "voice") {
            if (state.bookDir) state.bookCast = await loadBookCast(state.bookDir);
        }
        return { text: capToolResult(String(result ?? "")), isError: false };
    } catch (e) {
        return { text: e instanceof Error ? e.message : String(e), isError: true };
    }
}

export async function sendMessage(text: string, render: () => void): Promise<void> {
    const trimmed = text.trim();
    if (!trimmed || busy) return;
    if (state.generationRunning) {
        statusMessage = "A generation is running: the chat stays still until it ends.";
        render();
        return;
    }
    const settings = loadProviderSettings();
    const provider = buildProvider(settings);
    messages.push({ role: "user", content: trimmed });
    saveChat();
    if (!provider) {
        messages.push({
            role: "assistant",
            content:
                "Model connection is incomplete: open the gear (Preferences) and choose a provider, a model, and a key if the service needs one.",
        });
        saveChat();
        render();
        return;
    }
    const history = providerHistory(messages.slice(0, -1));
    busy = true;
    cancelRequested = false;
    activeProvider = provider;
    statusMessage = "";
    render();
    try {
        const guide = await getGuide();
        const tools = await getTools();
        const toolList = webSearchEnabled() ? [...tools, WEB_QUERY_TOOL] : [...tools];
        const systemPrompt = `${guide}\n\n${bookContext()}\n\n${buildToolInstructions(toolList)}`;
        let prompt = trimmed;
        for (let round = 0; round < MAX_TOOL_ROUNDS && !cancelRequested; round++) {
            const response = await provider.stream(prompt, {
                systemPrompt,
                messageHistory: history,
                thinkingLevel: settings.thinking ?? "off",
                preserveThinking: settings.preserveThinking !== false,
            });
            if (cancelRequested) break;
            const raw = response.content ?? "";
            if (response.error && raw.trim() === "") {
                messages.push({ role: "assistant", content: `The model did not answer: ${response.error}` });
                break;
            }
            const { calls, text } = parseToolCalls(raw);
            const thinking = response.thinking?.trim() || undefined;
            if (calls.length === 0) {
                messages.push({
                    role: "assistant",
                    content: text || raw.trim() || "(empty reply)",
                    thinking,
                });
                break;
            }
            messages.push({ role: "assistant", content: text, toolCalls: calls, thinking });
            history.push({ role: "user", content: prompt });
            history.push({ role: "assistant", content: raw, ...(thinking ? { thinking } : {}) });
            saveChat();
            render();
            const results: string[] = [];
            for (const call of calls) {
                if (cancelRequested) break;
                messages.push({ role: "tool", toolName: call.name, content: "…" });
                render();
                const outcome = await runTool(call);
                const last = messages[messages.length - 1];
                if (last && last.role === "tool") {
                    last.content = outcome.text;
                    last.isError = outcome.isError;
                }
                results.push(
                    outcome.isError
                        ? `[Error with ${call.name}: ${outcome.text}]`
                        : `[Result from ${call.name}: ${outcome.text}]`,
                );
                saveChat();
                render();
            }
            const called = calls.map((c) => c.name).join(", ");
            prompt = `You called the following tool(s): ${called}\n\nHere are the results:\n${results.join("\n")}\n\nBased on these results, answer the user's question in their language, briefly.`;
            if (!results.length) break;
        }
        if (cancelRequested) {
            messages.push({ role: "notice", content: "Stopped." });
        }
    } catch (e) {
        messages.push({
            role: "assistant",
            content: `Something went wrong: ${e instanceof Error ? e.message : String(e)}`,
        });
    } finally {
        busy = false;
        activeProvider = null;
        cancelRequested = false;
        saveChat();
        render();
    }
}

/** What the agent knows about the loaded book: titles, source file, output folder. */
function bookContext(): string {
    if (!lastBookInfo) {
        return "No book is loaded in the app: ask the user to open one (Open ebook) before reading, casting or generating.";
    }
    const chapterNames = lastBookInfo.chapters
        .slice(0, 12)
        .map((c) => `"${c.title}"`)
        .join(", ");
    const more = lastBookInfo.chapters.length > 12 ? `, … (${lastBookInfo.chapters.length} total)` : "";
    return [
        `BOOK IN THE APP: "${lastBookInfo.title}" — ${lastBookInfo.chapters.length} chapter(s): ${chapterNames}${more}.`,
        `Source ebook file (pass it as 'path' to book action=load): ${state.epubPath ?? "(not available)"}`,
        `Book output folder (pass it as 'dir' to the cast tool): ${state.bookDir ?? "(not available)"}`,
    ].join("\n");
}

export function stopReply(): void {
    cancelRequested = true;
    activeProvider?.stop();
}

/** Free the memory of the agent's local model, or say why there is none to free. */
export async function releaseModelMemory(): Promise<string> {
    const settings = loadProviderSettings();
    const provider = settings.provider;
    if (!["ollama", "lmstudio", "manual"].includes(provider)) {
        return "The model runs on a remote service: there is no memory to free on this computer.";
    }
    const model = settings.model || "";
    try {
        const res = await invoke<{ ok: boolean; message: string }>("assistant_release_model", {
            provider,
            baseUrl: settings.baseUrl || null,
            model: model || null,
        });
        return res.message;
    } catch (e) {
        return e instanceof Error ? e.message : String(e);
    }
}

function messagesHtml(): string {
    if (messages.length === 0) {
        return `<p class="field-help chat-empty">No messages yet. Ask about the loaded book, or press "Scan book" to let the agent read it chapter by chapter and fill the character sheets.</p>`;
    }
    return messages
        .map((m) => {
            if (m.role === "tool") {
                const clean = m.content.replace(/^\[INSTRUCTION:[^\]]*\]\s*/i, "").trim();
                const firstLine = clean.split("\n")[0];
                const summary = firstLine.length > 160 ? `${firstLine.slice(0, 160)}…` : firstLine;
                return `<details class="chat-msg chat-tool${m.isError ? " chat-tool-error" : ""}"${m.isError ? " open" : ""}>
                  <summary><span class="chat-tool-name">tool · ${escapeHtml(m.toolName ?? "")}</span> ${escapeHtml(summary)}</summary>
                  <pre>${escapeHtml(clean)}</pre>
                </details>`;
            }
            if (m.role === "notice") {
                return `<div class="chat-msg chat-notice">${escapeHtml(m.content)}</div>`;
            }
            const thinking = m.thinking
                ? `<details class="chat-thinking"><summary>Thinking</summary><pre>${escapeHtml(m.thinking)}</pre></details>`
                : "";
            const calls = m.toolCalls?.length
                ? `<div class="chat-calls">${m.toolCalls
                      .map((c) => `<span class="chat-call">→ ${escapeHtml(c.name)}</span>`)
                      .join("")}</div>`
                : "";
            const body = m.content
                ? `<div class="chat-text">${escapeHtml(m.content)}</div>`
                : "";
            return `<div class="chat-msg chat-${m.role}">${thinking}${body}${calls}</div>`;
        })
        .join("");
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
      <div class="char-list">${rows}</div>`;
}

function engineShort(engine: string): string {
    return engine.replace("Qwen3-TTS-12Hz-", "Qwen ").replace("OuteTTS-1.0-", "OuteTTS ").replace("Audio8-TTS-Realistic", "Audio8");
}

function renderCharacterRow(c: CastCharacterView): string {
    const color = c.color || "#8a8a8a";
    const name = c.name || c.id;
    const voice = c.voice || (c.reference_audio ? "reference" : "");
    const engine = c.engine ? engineShort(c.engine) : "book engine";
    const assigned = voice ? `${engine} · ${voice}` : "voice to choose";
    const byUser = c.voice_set_by === "user" ? " (chosen by you)" : "";
    return `<div class="char-row">
      <span class="cast-dot" style="background:${escapeHtml(color)}"></span>
      <div class="char-body">
        <div class="char-name">${escapeHtml(name)}${c.role ? ` <span class="char-role">${escapeHtml(c.role)}</span>` : ""}</div>
        ${c.description ? `<div class="char-desc">${escapeHtml(c.description)}</div>` : ""}
        <div class="char-voice">${escapeHtml(assigned)}${escapeHtml(byUser)}</div>
      </div>
      <button class="btn-secondary char-configure" data-cast-edit="${escapeHtml(c.id)}" title="Set this character's engine, voice and parameters in Configuration">Configure</button>
    </div>`;
}

/** How much of the model's window the conversation is using, with a warning. */
function contextUsageHtml(): string {
    const settings = loadProviderSettings();
    const model =
        settings.provider === "manual"
            ? getActiveManualProfile()?.model || settings.model
            : settings.model;
    if (!model) return "";
    const entry = getContextWindow(settings.provider, model);
    const used = estimateInputTokens("", {
        systemPrompt: guideCache ?? "",
        messageHistory: providerHistory(messages),
    }).inputTokens;
    if (!entry.context || entry.context <= 0) {
        return `<p class="field-help">Context used: about ${formatContextNumber(used)} tokens.</p>`;
    }
    const ratio = used / entry.context;
    const warn =
        ratio >= 0.75
            ? " — close to the model's window: ask the agent to write what matters into the sheets, or start a new conversation."
            : "";
    return `<p class="field-help${ratio >= 0.75 ? " chat-context-warn" : ""}">Context used: about ${formatContextNumber(
        used,
    )} of ${formatContextNumber(entry.context)} tokens (${Math.round(ratio * 100)}%)${warn}</p>`;
}

/** Chat pane content (the outer pane element is in renderAssistant). */
export function renderChatPane(bookInfo: BookInfo | null): string {
    lastBookInfo = bookInfo;
    syncNotices();
    const settings = loadProviderSettings();
    const localProvider = ["ollama", "lmstudio", "manual"].includes(settings.provider);
    const bookLine = bookInfo
        ? `Book: <strong>${escapeHtml(bookInfo.title)}</strong> · ${bookInfo.chapters.length} chapters`
        : "No book loaded.";
    const web = webSearchEnabled();
    const status = statusMessage ? `<p class="field-help">${escapeHtml(statusMessage)}</p>` : "";
    const usage = contextUsageHtml();
    return `
      <div class="assistant-pane-head">
        <h2>Chat</h2>
        <span class="cast-banner-actions">
          <button class="btn-secondary" id="assistant-web-toggle" title="${
              web
                  ? "Internet search is on: the search words and the pages read leave this computer"
                  : "Internet search is off: the agent cannot reach the internet"
          }">${web ? "Internet search: ON" : "Internet search: OFF"}</button>
          <button class="btn-secondary" id="assistant-release-btn" ${localProvider ? "" : "disabled"} title="${
              localProvider
                  ? "Ask the local server to unload the model and free its memory"
                  : "The model runs remotely: there is no memory to free here"
          }">Release model memory</button>
        </span>
      </div>
      <div class="assistant-book-row">
        <span class="field-help">${bookLine}</span>
        <button class="btn-secondary" id="assistant-open-book-btn">Open ebook…</button>
      </div>
      ${status}
      ${usage}
      <div class="chat-log" id="chat-log">${messagesHtml()}</div>
      <div class="chat-input-row">
        <textarea class="text-input" id="chat-input" rows="2" placeholder="Write to the assistant… (Enter to send, Shift+Enter for a new line)" ${
            busy || state.generationRunning ? "disabled" : ""
        }></textarea>
        <button class="btn-primary" id="chat-send-btn" ${busy || state.generationRunning ? "disabled" : ""}>Send</button>
        <button class="btn-secondary" id="chat-stop-btn" ${busy ? "" : "disabled"}>Stop</button>
      </div>
    `;
}

const SPLIT_KEY = "abg-assistant-split";
const SPLIT_DEFAULT = 0.38;
const SPLIT_MIN = 0.2;
const SPLIT_MAX = 0.8;

/** Clamp the characters pane share of the width. */
export function clampSplitRatio(ratio: number): number {
    if (!Number.isFinite(ratio)) return SPLIT_DEFAULT;
    return Math.min(SPLIT_MAX, Math.max(SPLIT_MIN, ratio));
}

function loadSplitRatio(): number {
    try {
        const raw = localStorage.getItem(SPLIT_KEY);
        if (raw !== null) return clampSplitRatio(Number(raw));
    } catch {
        // storage unavailable: default
    }
    return SPLIT_DEFAULT;
}

function saveSplitRatio(ratio: number): void {
    try {
        localStorage.setItem(SPLIT_KEY, String(ratio));
    } catch {
        // ignored
    }
}

function applySplitRatio(ratio: number): void {
    const chars = document.getElementById("assistant-chars-pane");
    const chat = document.getElementById("assistant-chat-pane");
    if (chars) chars.style.flexGrow = String(ratio);
    if (chat) chat.style.flexGrow = String(1 - ratio);
}

function attachDivider(render: () => void): void {
    applySplitRatio(loadSplitRatio());
    const divider = document.getElementById("assistant-divider");
    const split = document.getElementById("assistant-split");
    if (!divider || !split) return;
    let dragging = false;
    const setFromClientX = (clientX: number): number => {
        const rect = split.getBoundingClientRect();
        if (rect.width <= 0) return SPLIT_DEFAULT;
        const ratio = clampSplitRatio((clientX - rect.left) / rect.width);
        applySplitRatio(ratio);
        return ratio;
    };
    divider.addEventListener("pointerdown", (e) => {
        dragging = true;
        divider.setPointerCapture(e.pointerId);
        divider.classList.add("assistant-divider-active");
        e.preventDefault();
    });
    divider.addEventListener("pointermove", (e) => {
        if (!dragging) return;
        setFromClientX(e.clientX);
    });
    const endDrag = (e: PointerEvent): void => {
        if (!dragging) return;
        dragging = false;
        divider.classList.remove("assistant-divider-active");
        const ratio = setFromClientX(e.clientX);
        saveSplitRatio(ratio);
        render();
    };
    divider.addEventListener("pointerup", endDrag);
    divider.addEventListener("pointercancel", () => {
        dragging = false;
        divider.classList.remove("assistant-divider-active");
    });
    divider.addEventListener("dblclick", () => {
        applySplitRatio(SPLIT_DEFAULT);
        saveSplitRatio(SPLIT_DEFAULT);
        render();
    });
}

export function attachChatListeners(render: () => void): void {
    void ensureChatLoaded(render);
    attachDivider(render);

    const input = document.getElementById("chat-input") as HTMLTextAreaElement | null;
    const sendBtn = document.getElementById("chat-send-btn");
    const stopBtn = document.getElementById("chat-stop-btn");
    const submit = (): void => {
        if (!input) return;
        const text = input.value;
        input.value = "";
        void sendMessage(text, render);
    };
    if (sendBtn) sendBtn.addEventListener("click", submit);
    if (input) {
        input.addEventListener("keydown", (e) => {
            if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                submit();
            }
        });
    }
    if (stopBtn) stopBtn.addEventListener("click", () => stopReply());

    const openBtn = document.getElementById("assistant-open-book-btn");
    if (openBtn) {
        openBtn.addEventListener("click", async () => {
            try {
                const path = await open({
                    multiple: false,
                    filters: [{ name: "Book or text document", extensions: ["epub", "txt", "md", "docx", "json"] }],
                });
                if (typeof path === "string") {
                    window.dispatchEvent(new CustomEvent("book:open-requested", { detail: { path } }));
                }
            } catch (e) {
                console.warn("dialog open failed:", e);
            }
        });
    }

    const scanBtn = document.getElementById("assistant-scan-btn");
    if (scanBtn) {
        scanBtn.addEventListener("click", () => {
            void sendMessage(SCAN_PROMPT, render);
        });
    }

    const webBtn = document.getElementById("assistant-web-toggle");
    if (webBtn) {
        webBtn.addEventListener("click", () => {
            setWebSearch(!webSearchEnabled());
            toolsCache = null;
            render();
        });
    }

    const releaseBtn = document.getElementById("assistant-release-btn");
    if (releaseBtn) {
        releaseBtn.addEventListener("click", async () => {
            statusMessage = "Releasing the model memory…";
            render();
            statusMessage = await releaseModelMemory();
            render();
        });
    }

    for (const btn of Array.from(document.querySelectorAll<HTMLButtonElement>("[data-cast-edit]"))) {
        btn.addEventListener("click", () => {
            state.pendingCastEdit = btn.dataset.castEdit ?? null;
            state.currentPanel = "configuration";
            render();
        });
    }

    const log = document.getElementById("chat-log");
    if (log) log.scrollTop = log.scrollHeight;
}
