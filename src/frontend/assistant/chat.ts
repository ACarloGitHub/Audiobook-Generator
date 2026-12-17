/**
 * The Assistant chat: conversations per book (sessions, context counter, close
 * & summarize with the agent register), the Characters whiteboard beside it
 * (voice proposals, archive toolbox), the tools (the same definitions abg-cli
 * hands the MCP server) and the optional internet search.
 */
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { escapeHtml } from "../helpers";
import { state } from "../state";
import type { CastCandidateView, CastCharacterView } from "../state";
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

interface SessionSummary {
    id: string;
    title: string;
    created_at: number;
    updated_at: number;
    closed: boolean;
}

interface SessionFile {
    version: number;
    title: string;
    created_at: number;
    updated_at: number;
    closed: boolean;
    last_input_tokens: number;
    messages: ChatEntry[];
}

const MAX_TOOL_ROUNDS = 10;
const MAX_REGISTER_CHARS = 6000;
const WEB_SEARCH_KEY = "abg-assistant-web-search";

const SCAN_PROMPT =
    "Scan the book chapter by chapter: read each chapter with the book tool, fill or update each character's sheet " +
    "(name, role, description, notes, colour) with `cast action=sheet`, keep the reading position there so the scan " +
    "can be resumed, then add the marks chapter by chapter. Ask me before proposing voices.";

const CLOSE_PROMPT =
    "Before closing this session, update the book register with `book action=register` (write the `content` you want " +
    "to keep): decisions, reasons, next steps, anything the next session needs to know. Then reply with one short " +
    "confirmation.";

const WEB_QUERY_TOOL: ToolDefinition = {
    name: "web_query",
    description:
        "Professional web sources first. action=wikipedia: search Wikipedia in the book's language and read the article (optional title); " +
        "action=search: DuckDuckGo, optional site (e.g. it.wikipedia.org) and limit, preferred encyclopedic sources come first; " +
        "action=fetch: read a URL as text. Use Wikipedia and encyclopedic/publisher sources; never rely on homework sites. " +
        "Only the query and the address read leave this computer.",
    inputSchema: {
        type: "object",
        properties: {
            action: { type: "string", enum: ["wikipedia", "search", "fetch"] },
            query: { type: "string" },
            url: { type: "string" },
            limit: { type: "number" },
            site: { type: "string" },
            title: { type: "string" },
            language: { type: "string" },
        },
        required: ["action"],
    },
};

/** What the executable lacks compared to the app, or null when it is current. */
export function cliOutdatedReason(tools: ToolDefinition[] | null): string | null {
    if (!tools) return null;
    const actions = (name: string): string[] => {
        const tool = tools.find((t) => t.name === name);
        const props = (
            tool?.inputSchema as { properties?: Record<string, { enum?: string[] }> } | undefined
        )?.properties;
        return props?.action?.enum ?? [];
    };
    const missing: string[] = [];
    if (!actions("configure").includes("set_library")) missing.push("configure set_library");
    if (!actions("book").includes("register")) missing.push("book register");
    if (!actions("cast").includes("sheet")) missing.push("cast sheet");
    if (!actions("cast").includes("candidates")) missing.push("cast candidates");
    return missing.length > 0 ? missing.join(", ") : null;
}

let messages: ChatEntry[] = [];
let sessionId: string | null = null;
let sessionCreatedAt = 0;
let sessionClosed = false;
let lastInputTokens = 0;
let sessionList: SessionSummary[] = [];
let loadedKey: string | null = null;
let busy = false;
let cancelRequested = false;
let activeProvider: AIProvider | null = null;
let guideCache: string | null = null;
let toolsCache: ToolDefinition[] | null = null;
let statusMessage = "";
let stepText = "";
let lastBookInfo: BookInfo | null = null;
let archiveTriedFor: string | null = null;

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

// ---------------------------------------------------------------------------
// Sessions of a book

function newSessionId(): string {
    return `s-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

function titleOf(): string {
    const first = messages.find((m) => m.role === "user");
    if (!first) return "New chat";
    const text = first.content.replace(/\s+/g, " ").trim();
    return text.length > 48 ? `${text.slice(0, 48)}…` : text;
}

async function reloadSessionList(): Promise<void> {
    try {
        sessionList = await invoke<SessionSummary[]>("assistant_sessions_list", { bookKey: chatKey() });
    } catch {
        sessionList = [];
    }
}

function saveChat(): void {
    if (!sessionId) return;
    const file: SessionFile = {
        version: 1,
        title: titleOf(),
        created_at: sessionCreatedAt || Date.now(),
        updated_at: Date.now(),
        closed: sessionClosed,
        last_input_tokens: lastInputTokens,
        messages,
    };
    void invoke("assistant_session_save", {
        bookKey: chatKey(),
        sessionId,
        content: JSON.stringify(file),
    })
        .then(() => reloadSessionList())
        .catch((e) => console.warn("assistant_session_save failed:", e));
}

async function openSession(id: string): Promise<void> {
    try {
        const raw = await invoke<string>("assistant_session_load", {
            bookKey: chatKey(),
            sessionId: id,
        });
        const parsed: unknown = JSON.parse(raw);
        if (!parsed || typeof parsed !== "object") return;
        const file = parsed as Partial<SessionFile>;
        if (!Array.isArray(file.messages)) return;
        sessionId = id;
        messages = file.messages.filter(
            (e): e is ChatEntry => !!e && typeof e.content === "string" && typeof e.role === "string",
        );
        sessionCreatedAt = file.created_at ?? Date.now();
        sessionClosed = file.closed === true;
        lastInputTokens = file.last_input_tokens ?? 0;
    } catch (e) {
        console.warn("assistant_session_load failed:", e);
    }
}

async function newSession(): Promise<void> {
    sessionId = newSessionId();
    messages = [];
    sessionCreatedAt = Date.now();
    sessionClosed = false;
    lastInputTokens = 0;
    // A session is saved only from the first user message: no empty shells.
    await reloadSessionList();
}

/** Load the sessions of the book (or the general list) when the book changes. */
export async function ensureChatLoaded(render: () => void): Promise<void> {
    const key = chatKey();
    if (loadedKey === key) return;
    loadedKey = key;
    messages = [];
    sessionId = null;
    sessionClosed = false;
    lastInputTokens = 0;
    await reloadSessionList();
    const pick = sessionList.find((s) => !s.closed) ?? sessionList[0];
    if (pick) await openSession(pick.id);
    else await newSession();
    if (archiveTriedFor !== key) {
        archiveTriedFor = key;
        await refreshVoiceArchive();
    }
    render();
}

async function refreshVoiceArchive(): Promise<void> {
    try {
        state.voiceArchive = await invoke<{ folder: string; voices: import("../state").VoiceArchiveEntry[] }>(
            "voice_archive_list",
        );
    } catch (e) {
        console.warn("voice_archive_list failed:", e);
    }
}

/** Notices left by Configuration saves become visible entries of the chat. */
function syncNotices(): void {
    if (state.assistantNotices.length === 0) return;
    for (const notice of state.assistantNotices.splice(0)) {
        messages.push({ role: "notice", content: notice });
    }
    saveChat();
}

/** One line of the debug trace of this session (app data, temporary aid). */
function debugTrace(entry: Record<string, unknown>): void {
    if (!sessionId) return;
    const line = JSON.stringify({ ts: Date.now(), ...entry });
    void invoke("assistant_debug_append", { bookKey: chatKey(), sessionId, line }).catch(
        () => undefined,
    );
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
                return {
                    text: "internet search is switched off in the Assistant panel.",
                    isError: true,
                };
            }
            const action = String(call.args.action ?? "search");
            if (action === "wikipedia") {
                result = await invoke<string>("web_wikipedia", {
                    query: String(call.args.query ?? call.args.title ?? ""),
                    language:
                        typeof call.args.language === "string"
                            ? call.args.language
                            : lastBookInfo?.language ?? null,
                    title: typeof call.args.title === "string" ? call.args.title : null,
                });
            } else if (action === "fetch") {
                result = await invoke<string>("web_fetch", { url: String(call.args.url ?? "") });
            } else {
                const query = String(call.args.query ?? "");
                const limit = typeof call.args.limit === "number" ? call.args.limit : undefined;
                const site = typeof call.args.site === "string" ? call.args.site : undefined;
                result = await invoke<string>("web_search", {
                    query,
                    ...(limit === undefined ? {} : { limit }),
                    ...(site ? { site } : {}),
                });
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
        if (call.name === "voice") {
            await refreshVoiceArchive();
        }
        if (call.name === "configure") {
            window.dispatchEvent(new CustomEvent("library-changed"));
        }
        return { text: capToolResult(String(result ?? "")), isError: false };
    } catch (e) {
        return { text: e instanceof Error ? e.message : String(e), isError: true };
    }
}

/** What the agent knows about the loaded book and the library folder. */
function bookContext(): string {
    const lines: string[] = [];
    if (!lastBookInfo) {
        lines.push(
            "No book is loaded in the app: ask the user to open one (Open ebook) before reading, casting or generating.",
        );
    } else {
        const chapterNames = lastBookInfo.chapters
            .slice(0, 12)
            .map((c) => `"${c.title}"`)
            .join(", ");
        const more =
            lastBookInfo.chapters.length > 12
                ? `, … (${lastBookInfo.chapters.length} total)`
                : "";
        lines.push(
            `BOOK IN THE APP: "${lastBookInfo.title}" — ${lastBookInfo.chapters.length} chapter(s): ${chapterNames}${more}.`,
        );
        lines.push(
            `Source ebook file (pass it as 'path' to book action=load): ${state.epubPath ?? "(not available)"}`,
        );
        lines.push(
            `Book output folder (pass it as 'dir' to the cast tool and book action=register): ${state.bookDir ?? "(not available)"}`,
        );
    }
    lines.push(
        state.libraryDir
            ? `Library folder: ${state.libraryDir}`
            : "Library folder: NOT SET — ask the user where to keep books and audio files the first time, then save it with configure action=set_library and dir.",
    );
    return lines.join("\n");
}

async function registerSection(): Promise<string> {
    if (!state.bookDir) return "";
    try {
        const reg = await invoke<{ text: string; stale: boolean }>("assistant_register_load", {
            bookKey: chatKey(),
            bookDir: state.bookDir,
        });
        const text = (reg.text ?? "").trim().slice(0, MAX_REGISTER_CHARS);
        if (!text && !reg.stale) return "\n\nBOOK REGISTER: (empty)";
        return `\n\nBOOK REGISTER (your own notes for this book; stale=${reg.stale ? "YES: refresh it with book action=register after checking cast and voices" : "no"}):\n${text || "(empty)"}`;
    } catch {
        return "";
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
    if (!sessionId) await newSession();
    const settings = loadProviderSettings();
    const provider = buildProvider(settings);
    messages.push({ role: "user", content: trimmed });
    saveChat();
    if (!provider) {
        messages.push({
            role: "assistant",
            content:
                "Model connection is incomplete: open Preferences and choose a provider, a model, and a key if the service needs one.",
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
    stepText = "waiting for the model…";
    render();
    try {
        const guide = await getGuide();
        const tools = await getTools();
        const outdated = cliOutdatedReason(tools);
        if (outdated) {
            messages.push({
                role: "assistant",
                content: `The abg-cli executable is older than the app (missing: ${outdated}). Rebuild it with "cargo build --bin abg-cli" (or reinstall the app), then try again.`,
            });
            return;
        }
        const toolList = webSearchEnabled() ? [...tools, WEB_QUERY_TOOL] : [...tools];
        const register = await registerSection();
        const systemPrompt = `${guide}\n\n${bookContext()}${register}\n\n${buildToolInstructions(toolList)}`;
        let prompt = trimmed;
        for (let round = 0; round < MAX_TOOL_ROUNDS && !cancelRequested; round++) {
            const started = Date.now();
            debugTrace({
                kind: "request",
                round,
                provider: settings.provider,
                model: settings.model,
                thinking: settings.thinking ?? "off",
                preserveThinking: settings.preserveThinking !== false,
                systemPrompt,
                history,
                prompt,
            });
            stepText = "waiting for the model…";
            render();
            const response = await provider.stream(prompt, {
                systemPrompt,
                messageHistory: history,
                thinkingLevel: settings.thinking ?? "off",
                preserveThinking: settings.preserveThinking !== false,
            });
            debugTrace({
                kind: "response",
                round,
                elapsedMs: Date.now() - started,
                content: response.content ?? "",
                thinking: response.thinking ?? null,
                error: response.error ?? null,
                usage: response.usage ?? null,
            });
            if (response.usage?.inputTokens && response.usage.inputTokens > 0) {
                lastInputTokens = response.usage.inputTokens;
            }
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
                    content: text.trim()
                        ? text
                        : "(the model stopped without answering — try again)",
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
                stepText = `tool: ${call.name}`;
                messages.push({ role: "tool", toolName: call.name, content: "…" });
                render();
                const toolStarted = Date.now();
                debugTrace({ kind: "tool_call", round, name: call.name, args: call.args });
                const outcome = await runTool(call);
                debugTrace({
                    kind: "tool_result",
                    round,
                    name: call.name,
                    isError: outcome.isError,
                    elapsedMs: Date.now() - toolStarted,
                    text: outcome.text,
                });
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
        stepText = "";
        saveChat();
        render();
    }
}

export function stopReply(): void {
    cancelRequested = true;
    activeProvider?.stop();
}

/** Ask the agent to write the register, close this session and open a new one. */
export async function closeAndSummarize(render: () => void): Promise<void> {
    if (busy) return;
    if (!sessionId) return;
    await sendMessage(CLOSE_PROMPT, render);
    if (cancelRequested) return;
    sessionClosed = true;
    saveChat();
    debugTrace({ kind: "session", event: "closed", sessionId });
    await newSession();
    debugTrace({ kind: "session", event: "new", sessionId });
    render();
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

// ---------------------------------------------------------------------------
// Characters whiteboard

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

// ---------------------------------------------------------------------------
// Chat pane

/** Context usage of the conversation: provider count if known, estimate otherwise. */
export interface ContextStats {
    used: number;
    window: number;
    ratio: number;
    warn: boolean;
    danger: boolean;
}

export const CTX_WARN = 0.7;
export const CTX_DANGER = 0.85;

export function computeContextStats(
    provider: string,
    model: string,
    usedOverride: number,
    estimated: number,
): ContextStats | null {
    if (!model) return null;
    const entry = getContextWindow(provider, model);
    const used = usedOverride > 0 ? usedOverride : estimated;
    const contextWindow = entry.context;
    if (!contextWindow || contextWindow <= 0) {
        return { used, window: 0, ratio: 0, warn: false, danger: false };
    }
    const ratio = used / contextWindow;
    return {
        used,
        window: contextWindow,
        ratio,
        warn: ratio >= CTX_WARN,
        danger: ratio >= CTX_DANGER,
    };
}

function contextStatsHtml(): string {
    const settings = loadProviderSettings();
    const model =
        settings.provider === "manual"
            ? getActiveManualProfile()?.model || settings.model
            : settings.model;
    const estimated = estimateInputTokens("", {
        systemPrompt: guideCache ?? "",
        messageHistory: providerHistory(messages),
    }).inputTokens;
    const stats = computeContextStats(settings.provider, model, lastInputTokens, estimated);
    if (!stats) return "";
    if (stats.window <= 0) {
        return `<p class="field-help">Context used: about ${formatContextNumber(stats.used)} tokens.</p>`;
    }
    const pct = Math.round(stats.ratio * 100);
    const cls = stats.danger ? " chat-context-danger" : stats.warn ? " chat-context-warn" : "";
    const advice = stats.warn
        ? stats.danger
            ? " — almost full: close the session now (the register keeps what matters)."
            : " — getting full: close the session and summarize when this step is done."
        : "";
    return `<p class="field-help${cls}">Context: ${formatContextNumber(stats.used)} of ${formatContextNumber(stats.window)} tokens (${pct}%)${advice}</p>`;
}

function sessionTitle(id: string): string {
    const found = sessionList.find((s) => s.id === id);
    return found?.title || "New chat";
}

function sessionSelectHtml(): string {
    if (sessionList.length === 0) return "";
    return `<select class="select chat-session-select" id="chat-session-select" title="Conversations of this book">
        ${sessionList
            .map(
                (s) =>
                    `<option value="${escapeHtml(s.id)}"${s.id === sessionId ? " selected" : ""}>${escapeHtml(
                        `${s.title} — ${new Date(s.updated_at || s.created_at).toLocaleString()}`,
                    )}${s.closed ? " (closed)" : ""}</option>`,
            )
            .join("")}
      </select>`;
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
    const usage = contextStatsHtml();
    const title = sessionId ? sessionTitle(sessionId) : "New chat";
    const outdated = cliOutdatedReason(toolsCache);
    const outdatedHtml = outdated
        ? `<p class="field-help chat-context-danger">The abg-cli executable is older than the app (missing: ${escapeHtml(
              outdated,
          )}). Rebuild it with "cargo build --bin abg-cli" or reinstall the app.</p>`
        : "";
    return `
      <div class="assistant-pane-head">
        <h2>Chat${sessionClosed ? " (closed)" : ""}</h2>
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
      <div class="chat-session-row">
        <span class="chat-session-title" title="${escapeHtml(title)}">${escapeHtml(title)}</span>
        ${sessionSelectHtml()}
        <button class="btn-secondary" id="chat-new-btn" ${busy || state.generationRunning ? "disabled" : ""} title="Start a new conversation">New chat</button>
        <button class="btn-secondary" id="chat-close-summarize-btn" ${busy || state.generationRunning ? "disabled" : ""} title="Let the agent write the register, then start a new conversation">Close &amp; summarize</button>
        <button class="btn-secondary" id="chat-delete-btn" ${busy ? "disabled" : ""} title="Delete this conversation">✕</button>
      </div>
      ${status}
      ${outdatedHtml}
      ${usage}
      ${busy ? `<div class="chat-working"><span class="chat-spinner"></span>The agent is working…${stepText ? ` <span class="chat-step">${escapeHtml(stepText)}</span>` : ""}</div>` : ""}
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

// ---------------------------------------------------------------------------
// Candidates and archive actions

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

function attachCandidateHandlers(render: () => void): void {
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

export function attachChatListeners(render: () => void): void {
    void ensureChatLoaded(render);
    if (toolsCache === null) {
        void getTools().then(() => render());
    }
    attachDivider(render);
    attachCandidateHandlers(render);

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

    // Sessions: new, reopen, delete, close & summarize.
    const newBtn = document.getElementById("chat-new-btn");
    if (newBtn) {
        newBtn.addEventListener("click", async () => {
            if (busy) return;
            await newSession();
            render();
        });
    }
    const closeBtn = document.getElementById("chat-close-summarize-btn");
    if (closeBtn) {
        closeBtn.addEventListener("click", () => {
            void closeAndSummarize(render);
        });
    }
    const deleteBtn = document.getElementById("chat-delete-btn");
    if (deleteBtn) {
        deleteBtn.addEventListener("click", async () => {
            if (busy || !sessionId) return;
            if (!confirm("Delete this conversation? Its debug trace is deleted too.")) return;
            const id = sessionId;
            try {
                await invoke("assistant_session_delete", { bookKey: chatKey(), sessionId: id });
            } catch (e) {
                alert(`Could not delete: ${e}`);
                return;
            }
            await reloadSessionList();
            const pick = sessionList.find((s) => !s.closed) ?? sessionList[0];
            if (pick) await openSession(pick.id);
            else await newSession();
            render();
        });
    }
    const select = document.getElementById("chat-session-select") as HTMLSelectElement | null;
    if (select) {
        select.addEventListener("change", async () => {
            if (busy || !select.value) return;
            await openSession(select.value);
            render();
        });
    }

    const log = document.getElementById("chat-log");
    if (log) log.scrollTop = log.scrollHeight;
}
