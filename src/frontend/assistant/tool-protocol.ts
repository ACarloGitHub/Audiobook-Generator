/**
 * The tool protocol of the Assistant chat: the same tool definitions the MCP
 * server hands an external agent, with the invocation style AuraWrite has
 * proven across every provider — a `<tool name="...">{...}` tag followed by one
 * JSON object. The parser takes the JSON by its balanced braces and does not
 * require a closing tag, so a model that leaks its own special-token closers
 * (or forgets the closing tag) still has its call executed and never shows the
 * markup in the chat.
 */
export interface ToolDefinition {
    name: string;
    description?: string;
    inputSchema?: unknown;
}

export interface ToolCall {
    name: string;
    args: Record<string, unknown>;
}

interface FoundCall extends ToolCall {
    start: number;
    end: number;
}

const TOOL_TAG_RE = /<tool\s+name=["']([^"']+)["']\s*>/g;
const SPECIAL_TOKEN_RE = /<\/?[｜|][^<>]*>/g;

// The model's own special-token invocation form, built without the literal
// token characters so this source never carries them.
const VBAR = String.fromCharCode(0xff5c);
const DSML_INVOKE_RE = new RegExp(
    "<" + VBAR + "DSML" + VBAR + "\\s*invoke\\s+name=[\\u0022']([^\\u0022']+)[\\u0022']\\s*>",
    "g",
);
const AFTER_TOKEN_RE = new RegExp("^\\s*<\\/?[\\uFF5C|][^<>]*>");
const DSML_PARAM_RE = new RegExp(
    "<" + VBAR + "DSML" + VBAR + "\\s*parameter\\s+name=[\\u0022']([^\\u0022'>\\s]+)[\\u0022'][^>]*>([\\s\\S]*?)<\\s*/\\s*" + VBAR + "DSML" + VBAR + "\\s*parameter\\s*>",
    "g",
);
const DSML_CLOSE_INVOKE_RE = new RegExp("<\\s*/\\s*" + VBAR + "DSML" + VBAR + "\\s*invoke\\s*>");
const TOOL_OPEN_RE = /<tool\b[^>]*>/i;
const TOOL_CLOSE_RE = new RegExp("<" + "/" + "tool\\b[^>]*>", "gi");

function balancedJsonSpan(text: string, from: number): number {
    if (text[from] !== "{") return -1;
    let depth = 0;
    let inString = false;
    let escaped = false;
    for (let i = from; i < text.length; i++) {
        const ch = text[i];
        if (inString) {
            if (escaped) escaped = false;
            else if (ch === "\\") escaped = true;
            else if (ch === '"') inString = false;
            continue;
        }
        if (ch === '"') {
            inString = true;
            continue;
        }
        if (ch === "{") depth++;
        else if (ch === "}") {
            depth--;
            if (depth === 0) return i + 1;
        }
    }
    return -1;
}

function findToolCalls(reply: string): FoundCall[] {
    const out: FoundCall[] = [];
    TOOL_TAG_RE.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = TOOL_TAG_RE.exec(reply)) !== null) {
        const name = match[1];
        let i = match.index + match[0].length;
        while (i < reply.length && /\s/.test(reply[i])) i++;
        const jsonEnd = balancedJsonSpan(reply, i);
        if (jsonEnd === -1) continue;
        const raw = reply.slice(i, jsonEnd);
        let args: Record<string, unknown>;
        try {
            const parsed: unknown = JSON.parse(raw);
            if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
                args = parsed as Record<string, unknown>;
            } else {
                args = { input: parsed };
            }
        } catch {
            args = { __parse_error: raw.slice(0, 200) };
        }
        // Swallow an optional closing tag right after the JSON.
        let end = jsonEnd;
        const closing = /^\s*<\/tool\s*>/i.exec(reply.slice(jsonEnd));
        if (closing) end = jsonEnd + closing[0].length;
        out.push({ name, args, start: match.index, end });
        TOOL_TAG_RE.lastIndex = end;
    }
    // The model's native tool-call form: an invoke token with the tool name,
    // then a JSON object, then its own closing tokens. Calls already taken from
    // our own tag form are not taken twice.
    DSML_INVOKE_RE.lastIndex = 0;
    let native: RegExpExecArray | null;
    while ((native = DSML_INVOKE_RE.exec(reply)) !== null) {
        const start = native.index;
        if (out.some((c) => start >= c.start && start < c.end)) continue;
        const name = native[1];
        const bodyStart = native.index + native[0].length;
        const between = reply.slice(bodyStart);
        const braceOffset = between.indexOf("{");
        let args: Record<string, unknown> | null = null;
        let end = bodyStart;
        // Form 1: the invoke token followed by a JSON object.
        if (
            braceOffset !== -1 &&
            between.slice(0, braceOffset).replace(/<[^<>]*>/g, "").trim() === ""
        ) {
            const brace = bodyStart + braceOffset;
            const jsonEnd = balancedJsonSpan(reply, brace);
            if (jsonEnd !== -1) {
                const raw = reply.slice(brace, jsonEnd);
                try {
                    const parsed: unknown = JSON.parse(raw);
                    args =
                        parsed && typeof parsed === "object" && !Array.isArray(parsed)
                            ? (parsed as Record<string, unknown>)
                            : { input: parsed };
                } catch {
                    args = { __parse_error: raw.slice(0, 200) };
                }
                end = jsonEnd;
            }
        }
        // Form 2: one parameter token per argument (name + value tokens).
        if (args === null) {
            const closeMatch = DSML_CLOSE_INVOKE_RE.exec(between);
            const region = closeMatch ? between.slice(0, closeMatch.index) : between;
            const fromParams: Record<string, unknown> = {};
            DSML_PARAM_RE.lastIndex = 0;
            let pm: RegExpExecArray | null;
            let lastEnd = -1;
            while ((pm = DSML_PARAM_RE.exec(region)) !== null) {
                const rawValue = pm[2].trim();
                let value: unknown = rawValue;
                try {
                    value = JSON.parse(rawValue);
                } catch {
                    // it is plain text, e.g. the action name
                }
                fromParams[pm[1]] = value;
                lastEnd = bodyStart + pm.index + pm[0].length;
            }
            if (Object.keys(fromParams).length === 0 || lastEnd === -1) continue;
            args = fromParams;
            end = lastEnd;
        }
        let after = AFTER_TOKEN_RE.exec(reply.slice(end));
        while (after) {
            end += after[0].length;
            after = AFTER_TOKEN_RE.exec(reply.slice(end));
        }
        out.push({ name, args, start, end });
        DSML_INVOKE_RE.lastIndex = end;
    }
    out.sort((a, b) => a.start - b.start);
    return out;
}

/** Remove tool blocks, stray closing tags and leaked special-token markup. */
export function cleanReplyText(text: string): string {
    return text
        .replace(TOOL_CLOSE_RE, "")
        .replace(new RegExp(TOOL_OPEN_RE.source, "gi"), "")
        .replace(SPECIAL_TOKEN_RE, "")
        .replace(/\n{3,}/g, "\n\n")
        .trim();
}

/** Pull every tool call out of a reply; `text` is the reply without them. */
export function parseToolCalls(reply: string): { calls: ToolCall[]; text: string } {
    const found = findToolCalls(reply);
    let text = reply;
    for (let k = found.length - 1; k >= 0; k--) {
        text = text.slice(0, found[k].start) + text.slice(found[k].end);
    }
    text = cleanReplyText(text);
    return { calls: found.map(({ name, args }) => ({ name, args })), text };
}

/** The reply rebuilt with its tool blocks, for the conversation history. */
export function rebuildReply(text: string, calls: ToolCall[]): string {
    if (calls.length === 0) return text;
    const blocks = calls.map((c) => `<tool name="${c.name}">${JSON.stringify(c.args)}</tool>`);
    return [text, ...blocks].filter((s) => s.trim() !== "").join("\n");
}

/** Cap a tool result so one huge page cannot fill the whole context. */
export function capToolResult(result: string, maxChars = 24_000): string {
    if (result.length <= maxChars) return result;
    return `${result.slice(0, maxChars)}\n[truncated: ${result.length - maxChars} more characters]`;
}

function parameterNames(schema: unknown): string {
    const props = (schema as { properties?: Record<string, unknown> } | undefined)?.properties;
    if (!props) return "";
    return Object.keys(props).join(", ");
}

/** One concrete example per common action: without them the model talks instead of acting. */
const TOOL_PATTERNS = `=== PATTERNS (adapt to the user's language) ===
- Load the book (path = the source ebook path given above):
  <tool name="book">{"action": "load", "path": "C:\\\\books\\\\mybook.epub"}</tool>
- Chapters, then the text that will be spoken, paged:
  <tool name="book">{"action": "chapters"}</tool>
  <tool name="book">{"action": "text", "chapter": "Chapter 1", "offset": 0, "limit": 4000}</tool>
- Count a quotation before anchoring a mark to it:
  <tool name="book">{"action": "find", "chapter": "Chapter 1", "quote": "exact words"}</tool>
- Write the cast once (every character may name its own engine):
  <tool name="cast">{"action": "set", "dir": "C:\\\\Audiobook Generator\\\\My Book", "default_speaker": "narrator", "cast": [{"id": "narrator", "name": "Narrator", "voice": "Ginevra_it_F_1"}, {"id": "marta", "name": "Marta", "engine": "Qwen3-TTS-12Hz-0.6B-CustomVoice", "voice": "Serena"}]}</tool>
- Fill one character's sheet, or leave where the reading got to:
  <tool name="cast">{"action": "sheet", "id": "marta", "role": "Protagonist", "description": "young woman, clear voice", "notes": "", "color": "#c0504d", "reading": {"chapter": "Chapter 1", "note": "read up to the end of chapter 1"}}</tool>
- Add the marks of ONE chapter, then validate:
  <tool name="cast">{"action": "add", "dir": "C:\\\\Audiobook Generator\\\\My Book", "chapter": "Chapter 1", "marks": [{"quote": "exact words", "occurrence": 1, "speaker": "marta"}]}</tool>
  <tool name="cast">{"action": "validate", "dir": "C:\\\\Audiobook Generator\\\\My Book"}</tool>
- Engine sheet, parameters, installed voices:
  <tool name="configure">{"action": "describe", "engine": "ZONOS3-Mini"}</tool>
  <tool name="configure">{"action": "get_parameters", "engine": "ZONOS3-Mini"}</tool>
- Audition two to four candidate voices, then record the user's verdict:
  <tool name="voice">{"action": "audition", "text": "short passage", "candidates": ["Serena", "Vivian"]}</tool>
  <tool name="voice">{"action": "note", "engine": "ZONOS3-Mini", "voice": "Ginevra_it_F_1", "verdict": "warm, unhurried"}</tool>
- Internet search and page read (only when the switch is on):
  <tool name="web_query">{"action": "search", "query": "book title characters", "limit": 5}</tool>
  <tool name="web_query">{"action": "fetch", "url": "https://example.org/page"}</tool>`;

/**
 * The tool section of the system prompt, in the compact form AuraWrite uses:
 * name, description and parameter NAMES per tool (not the whole JSON schema),
 * then the patterns.
 */
export function buildToolInstructions(tools: ToolDefinition[]): string {
    if (tools.length === 0) return "";
    const lines = [
        "TOOLS: you can call the app's tools. To call one, write a tag with the tool name followed by ONE line of JSON:",
        '<tool name="NAME">{"action": "..."}</tool>',
        "Several tags in one reply are allowed; emit one tag per step, in order. The app runs them and sends you the results in the next message; then answer the user.",
        "",
        ...tools.map((t) => {
            const params = parameterNames(t.inputSchema);
            const description = (t.description ?? "").replace(/\s+/g, " ").trim();
            return `- ${t.name}: ${description}${params ? ` Params: ${params}` : ""}`;
        }),
        "",
        TOOL_PATTERNS,
        "",
        "RULES: after the tool results, answer the user's question in their language, briefly; never invent a tool result; if a tool reports an error, read it and adapt; do not call the same tool twice with the same arguments.",
    ];
    return lines.join("\n");
}
