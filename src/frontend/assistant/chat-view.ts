import { escapeHtml } from "../helpers";
import type { ChatEntry, SessionSummary } from "./chat-types";

export function messagesHtml(messages: ChatEntry[]): string {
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

export function sessionSelectHtml(sessionList: SessionSummary[], sessionId: string | null): string {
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

export interface ChatPaneView {
    bookLine: string;
    status: string;
    outdated: string;
    usage: string;
    title: string;
    sessionSelect: string;
    messages: ChatEntry[];
    busy: boolean;
    generationRunning: boolean;
    sessionClosed: boolean;
    localProvider: boolean;
    web: boolean;
    stepText: string;
}

/** Chat pane content (the outer pane element is in renderAssistant). */
export function renderChatPaneHtml(v: ChatPaneView): string {
    const status = v.status ? `<p class="field-help">${escapeHtml(v.status)}</p>` : "";
    const outdatedHtml = v.outdated
        ? `<p class="field-help chat-context-danger">The abg-cli executable is older than the app (missing: ${escapeHtml(
              v.outdated,
          )}). Rebuild it with "cargo build --bin abg-cli" or reinstall the app.</p>`
        : "";
    return `
      <div class="assistant-pane-head">
        <h2>Chat${v.sessionClosed ? " (closed)" : ""}</h2>
        <span class="cast-banner-actions">
          <button class="btn-secondary" id="assistant-web-toggle" title="${
              v.web
                  ? "Internet search is on: the search words and the pages read leave this computer"
                  : "Internet search is off: the agent cannot reach the internet"
          }">${v.web ? "Internet search: ON" : "Internet search: OFF"}</button>
          <button class="btn-secondary" id="assistant-release-btn" ${v.localProvider ? "" : "disabled"} title="${
              v.localProvider
                  ? "Ask the local server to unload the model and free its memory"
                  : "The model runs remotely: there is no memory to free here"
          }">Release model memory</button>
        </span>
      </div>
      <div class="assistant-book-row">
        <span class="field-help">${v.bookLine}</span>
        <button class="btn-secondary" id="assistant-open-book-btn">Open ebook…</button>
      </div>
      <div class="chat-session-row">
        <span class="chat-session-title" title="${escapeHtml(v.title)}">${escapeHtml(v.title)}</span>
        ${v.sessionSelect}
        <button class="btn-secondary" id="chat-new-btn" ${v.busy || v.generationRunning ? "disabled" : ""} title="Start a new conversation">New chat</button>
        <button class="btn-secondary" id="chat-close-summarize-btn" ${v.busy || v.generationRunning ? "disabled" : ""} title="Let the agent write the register, then start a new conversation">Close &amp; summarize</button>
        <button class="btn-secondary" id="chat-delete-btn" ${v.busy ? "disabled" : ""} title="Delete this conversation">✕</button>
      </div>
      ${status}
      ${outdatedHtml}
      ${v.usage}
      ${v.busy ? `<div class="chat-working"><span class="chat-spinner"></span>The agent is working…${v.stepText ? ` <span class="chat-step">${escapeHtml(v.stepText)}</span>` : ""}</div>` : ""}
      <div class="chat-log" id="chat-log">${messagesHtml(v.messages)}</div>
      <div class="chat-input-row">
        <textarea class="text-input" id="chat-input" rows="2" placeholder="Write to the assistant… (Enter to send, Shift+Enter for a new line)" ${
            v.busy || v.generationRunning ? "disabled" : ""
        }></textarea>
        <button class="btn-primary" id="chat-send-btn" ${v.busy || v.generationRunning ? "disabled" : ""}>Send</button>
        <button class="btn-secondary" id="chat-stop-btn" ${v.busy ? "" : "disabled"}>Stop</button>
      </div>
    `;
}
