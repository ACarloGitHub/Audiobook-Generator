/**
 * The tool protocol of the Assistant chat: the same tool definitions the MCP
 * server hands an external agent, written into the system prompt, and called
 * through explicit `<tool name="...">{...}</tool>` blocks in the reply.
 *
 * A text protocol works on every provider the panel already speaks (OpenAI,
 * Anthropic, Ollama, LM Studio, manual profiles) without per-service tool
 * fields, so one definition and one parser serve them all.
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

const TOOL_RE = /<tool\s+name=["']([^"']+)["']\s*>([\s\S]*?)<\/tool>/g;

/** Text added after the agent guide so any model can call the tools. */
export function buildToolInstructions(tools: ToolDefinition[]): string {
    if (tools.length === 0) return "";
    const lines = [
        "TOOLS: you can call the app's tools. To call one, write a block like this and nothing after it on that reply:",
        '<tool name="NAME">{"action":"..."}</tool>',
        "The app runs the tool and sends you its result in the next message; then continue.",
        "",
        ...tools.map(
            (t) =>
                `- ${t.name}: ${t.description ?? ""}\n  arguments schema: ${JSON.stringify(t.inputSchema ?? {})}`,
        ),
        "",
        "Never invent a tool result. If a tool reports an error, read it and adapt.",
    ];
    return lines.join("\n");
}

/** Pull every tool block out of a reply; `text` is the reply without them. */
export function parseToolCalls(reply: string): { calls: ToolCall[]; text: string } {
    const calls: ToolCall[] = [];
    const text = reply
        .replace(TOOL_RE, (_whole, name: string, body: string) => {
            const trimmed = body.trim();
            try {
                const parsed: unknown = trimmed ? JSON.parse(trimmed) : {};
                if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
                    calls.push({ name, args: parsed as Record<string, unknown> });
                } else {
                    calls.push({ name, args: { input: parsed } });
                }
            } catch {
                calls.push({ name, args: { __parse_error: trimmed.slice(0, 200) } });
            }
            return "";
        })
        .replace(/\n{3,}/g, "\n\n")
        .trim();
    return { calls, text };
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
