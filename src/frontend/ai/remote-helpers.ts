import type { AIContext, ThinkingLevel } from "./providers";
import { DEFAULT_SYSTEM_PROMPT } from "./providers";

export function extractOpenAIStyleReasoning(data: unknown): string | undefined {
  const message = (data as { choices?: Array<{ message?: { reasoning?: string; reasoning_content?: string } }> })?.choices?.[0]?.message;
  if (!message || typeof message !== "object") return undefined;
  const candidates = [message.reasoning, message.reasoning_content];
  for (const value of candidates) {
    if (typeof value === "string" && value.trim()) return value;
  }
  return undefined;
}

export function extractAnthropicThinking(data: unknown): string | undefined {
  const blocks = (data as { content?: Array<{ type?: string; thinking?: string }> })?.content;
  if (!Array.isArray(blocks)) return undefined;
  const parts: string[] = [];
  for (const block of blocks) {
    if (block && typeof block === "object" && block.type === "thinking" && typeof block.thinking === "string") {
      parts.push(block.thinking);
    }
  }
  return parts.length > 0 ? parts.join("\n") : undefined;
}

export function extractOpenAICompatibleUsage(data: unknown): { inputTokens: number; outputTokens: number } | undefined {
  const usage = (data as { usage?: { prompt_tokens?: number; completion_tokens?: number } })?.usage;
  if (!usage) return undefined;
  const input = typeof usage.prompt_tokens === "number" ? usage.prompt_tokens : 0;
  const output = typeof usage.completion_tokens === "number" ? usage.completion_tokens : 0;
  if (input === 0 && output === 0) return undefined;
  return { inputTokens: input, outputTokens: output };
}

export function extractAnthropicUsage(data: unknown): { inputTokens: number; outputTokens: number } | undefined {
  const usage = (data as { usage?: { input_tokens?: number; output_tokens?: number } })?.usage;
  if (!usage) return undefined;
  const input = typeof usage.input_tokens === "number" ? usage.input_tokens : 0;
  const output = typeof usage.output_tokens === "number" ? usage.output_tokens : 0;
  if (input === 0 && output === 0) return undefined;
  return { inputTokens: input, outputTokens: output };
}

const ANTHROPIC_THINKING_BUDGETS: Record<Exclude<ThinkingLevel, "off">, number> = {
  low: 1024,
  medium: 4096,
  high: 8192,
  max: 16000,
};

/**
 * Request fields for the thinking level, in the dialect's own names (checked
 * against the provider docs): OpenAI-compatible reasoning_effort; DeepSeek
 * thinking {type} plus reasoning_effort; Anthropic thinking {type, budget_tokens}.
 * "off" sends nothing, except DeepSeek where thinking is on by default.
 */
export function thinkingRequestFields(
  level: ThinkingLevel | undefined,
  dialect: "openai" | "deepseek" | "anthropic",
): Record<string, unknown> {
  if (!level || level === "off") {
    return dialect === "deepseek" ? { thinking: { type: "disabled" } } : {};
  }
  if (dialect === "anthropic") {
    return { thinking: { type: "enabled", budget_tokens: ANTHROPIC_THINKING_BUDGETS[level] } };
  }
  if (dialect === "deepseek") {
    const effort = level === "low" ? "low" : level === "max" ? "max" : "high";
    return { thinking: { type: "enabled" }, reasoning_effort: effort };
  }
  const effort = level === "max" ? "high" : level;
  return { reasoning_effort: effort };
}

/** Anthropic needs max_tokens above the thinking budget. */
export function anthropicMaxTokens(level: ThinkingLevel | undefined): number {
  if (!level || level === "off") return 4096;
  return ANTHROPIC_THINKING_BUDGETS[level] + 4096;
}

/** Anthropic answers with blocks: collect the text ones (thinking is separate). */
export function extractAnthropicText(data: unknown): string {
  const blocks = (data as { content?: Array<{ type?: string; text?: string }> })?.content;
  if (!Array.isArray(blocks)) return "";
  return blocks
    .filter((b) => b && typeof b === "object" && b.type === "text" && typeof b.text === "string")
    .map((b) => b.text as string)
    .join("");
}

/** The instructions every model receives, in one place for every dialect. */
export function buildSystemPrompt(context?: AIContext): string {
  const custom = context?.systemPrompt?.trim();
  return custom ? custom : DEFAULT_SYSTEM_PROMPT;
}

export function buildOpenAICompatibleMessages(
  prompt: string,
  context?: AIContext,
): Array<{ role: string; content: string; reasoning_content?: string }> {
  const messages: Array<{ role: string; content: string; reasoning_content?: string }> = [
    { role: "system", content: buildSystemPrompt(context) },
  ];

  if (context?.messageHistory && context.messageHistory.length > 0) {
    for (const msg of context.messageHistory) {
      const entry: { role: string; content: string; reasoning_content?: string } = {
        role: msg.role,
        content: msg.content,
      };
      // DeepSeek (and compatible servers) read the previous reasoning back
      // under reasoning_content when preserve thinking is on.
      if (msg.role === "assistant" && context.preserveThinking && msg.thinking) {
        entry.reasoning_content = msg.thinking;
      }
      messages.push(entry);
    }
  }

  messages.push({ role: "user", content: prompt });
  return messages;
}


export function buildAnthropicSystemPrompt(context?: AIContext): string {
  return buildSystemPrompt(context);
}

export function buildAnthropicMessages(
  prompt: string,
  context?: AIContext,
): Array<{ role: string; content: string }> {
  const messages: Array<{ role: string; content: string }> = [];

  if (context?.messageHistory && context.messageHistory.length > 0) {
    for (const msg of context.messageHistory) {
      if (msg.role === "user" || msg.role === "assistant") {
        messages.push({ role: msg.role, content: msg.content });
      }
    }
  }

  messages.push({ role: "user", content: prompt });
  return messages;
}

