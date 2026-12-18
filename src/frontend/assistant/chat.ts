/**
 * The Assistant chat: conversations per book (sessions, context counter, close
 * & summarize with the agent register), the Characters whiteboard beside it
 * (voice proposals, archive toolbox), the tools (the same definitions abg-cli
 * hands the MCP server) and the optional internet search.
 */
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { escapeHtml } from "../helpers";
import { state } from "../state";
import type { BookInfo } from "../types";
import { buildProvider, loadProviderSettings } from "../ai/ai-client";
import type { AIProvider, ChatMessage } from "../ai/providers";
import { estimateInputTokens } from "../ai/token-counter";
import { formatContextNumber } from "../ai/context-window";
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
import type { ChatEntry, SessionFile, SessionSummary } from "./chat-types";
import { attachCandidateHandlers, refreshVoiceArchive } from "./chat-whiteboard";
import { computeContextStats } from "./chat-context";
import { attachDivider } from "./chat-split";
import { cliOutdatedReason, setWebSearch, webSearchEnabled, WEB_QUERY_TOOL } from "./chat-tools";
import { renderChatPaneHtml, sessionSelectHtml } from "./chat-view";

export type { ChatEntry } from "./chat-types";
export { computeContextStats, CTX_DANGER, CTX_WARN } from "./chat-context";
export { clampSplitRatio } from "./chat-split";
export { cliOutdatedReason } from "./chat-tools";
export { renderCharactersPane } from "./chat-whiteboard";
const MAX_TOOL_ROUNDS = 10;
const MAX_REGISTER_CHARS = 6000;
const SCAN_PROMPT =
    "Scan the book chapter by chapter: read each chapter with the book tool, fill or update each character's sheet " +
    "(name, role, description, notes, colour) with `cast action=sheet`, keep the reading position there so the scan " +
    "can be resumed, then add the marks chapter by chapter. Ask me before proposing voices.";

const CLOSE_PROMPT =
    "Before closing this session, update the book register with `book action=register` (write the `content` you want " +
    "to keep): decisions, reasons, next steps, anything the next session needs to know. Then reply with one short " +
    "confirmation.";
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
/** Chat pane content (the outer pane element is in renderAssistant). */
export function renderChatPane(bookInfo: BookInfo | null): string {
    lastBookInfo = bookInfo;
    syncNotices();
    const settings = loadProviderSettings();
    const localProvider = ["ollama", "lmstudio", "manual"].includes(settings.provider);
    const bookLine = bookInfo
        ? `Book: <strong>${escapeHtml(bookInfo.title)}</strong> · ${bookInfo.chapters.length} chapters`
        : "No book loaded.";
    return renderChatPaneHtml({
        bookLine,
        status: statusMessage,
        outdated: cliOutdatedReason(toolsCache) ?? "",
        usage: contextStatsHtml(),
        title: sessionId ? sessionTitle(sessionId) : "New chat",
        sessionSelect: sessionSelectHtml(sessionList, sessionId),
        messages,
        busy,
        generationRunning: state.generationRunning,
        sessionClosed,
        localProvider,
        web: webSearchEnabled(),
        stepText,
    });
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
