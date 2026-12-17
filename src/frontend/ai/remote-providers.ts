/**
 * Remote (and LM Studio local) providers, ported from AuraWrite and adapted:
 * the AuraWrite editor prompt and attachments are gone; the instructions come
 * from `context.systemPrompt` (one text, default in providers.ts).
 */
import type { AIProvider, AIContext, AIResponse, ThinkingLevel } from "./providers";
import { DEFAULT_SYSTEM_PROMPT } from "./providers";
import { withRetry, isValidHttpUrl, fetchWithTimeout } from "./fetch-retry";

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

export class OpenAIProvider implements AIProvider {
  name = "openai";
  displayName = "OpenAI";
  isLocal = false;

  private apiKey: string;
  private model: string;
  private baseUrl: string;
  private abortController: AbortController | null = null;

  constructor(
    apiKey: string,
    model: string = "gpt-4o",
    baseUrl: string = "https://api.openai.com/v1",
  ) {
    this.apiKey = apiKey;
    this.model = model;
    this.baseUrl = baseUrl;
  }

  setModel(model: string): void {
    this.model = model;
  }

  setApiKey(apiKey: string): void {
    this.apiKey = apiKey;
  }

  async stream(prompt: string, context?: AIContext): Promise<AIResponse> {
    if (!isValidHttpUrl(this.baseUrl)) {
      return { content: "", done: false, error: `OpenAI: invalid baseUrl "${this.baseUrl}". Must start with http:// or https://.` };
    }
    if (!this.apiKey.trim()) {
      return { content: "", done: false, error: "OpenAI: missing API key." };
    }
    this.abortController = new AbortController();
    const signal = this.abortController.signal;

    try {
      const response = await withRetry(
        () => fetchWithTimeout(`${this.baseUrl}/chat/completions`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${this.apiKey}`,
          },
          body: JSON.stringify({
            model: this.model,
            messages: buildOpenAICompatibleMessages(prompt, context),
            stream: false,
            ...thinkingRequestFields(context?.thinkingLevel, "openai"),
          }),
          signal,
        }),
        { signal },
      );

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({}));
        return {
          content: "",
          done: false,
          error: `OpenAI error: ${response.status} - ${errorData.error?.message || response.statusText}`,
        };
      }

      const data = await response.json();
      const content = data.choices?.[0]?.message?.content || "";
      const thinking = extractOpenAIStyleReasoning(data);
      const usage = extractOpenAICompatibleUsage(data);

      return {
        content,
        done: true,
        ...(thinking ? { thinking } : {}),
        ...(usage ? { usage } : {}),
      };
    } catch (error) {
      if (error instanceof Error && error.name === "AbortError") {
        return { content: "", done: true, error: "Request cancelled" };
      }
      console.error(`[OpenAI] Request failed:`, error);
      return { content: "", done: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  stop(): void {
    if (this.abortController) {
      this.abortController.abort();
      this.abortController = null;
    }
  }
}

export class AnthropicProvider implements AIProvider {
  name = "anthropic";
  displayName = "Anthropic";
  isLocal = false;

  private apiKey: string;
  private model: string;
  private baseUrl: string;
  private abortController: AbortController | null = null;

  constructor(
    apiKey: string,
    model: string = "claude-sonnet-4-20250514",
    baseUrl: string = "https://api.anthropic.com/v1",
  ) {
    this.apiKey = apiKey;
    this.model = model;
    this.baseUrl = baseUrl;
  }

  setModel(model: string): void {
    this.model = model;
  }

  setApiKey(apiKey: string): void {
    this.apiKey = apiKey;
  }

  async stream(prompt: string, context?: AIContext): Promise<AIResponse> {
    if (!isValidHttpUrl(this.baseUrl)) {
      return { content: "", done: false, error: `Anthropic: invalid baseUrl "${this.baseUrl}". Must start with http:// or https://.` };
    }
    if (!this.apiKey.trim()) {
      return { content: "", done: false, error: "Anthropic: missing API key." };
    }
    this.abortController = new AbortController();
    const signal = this.abortController.signal;

    try {
      const response = await withRetry(
        () => fetchWithTimeout(`${this.baseUrl}/messages`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "x-api-key": this.apiKey,
            "anthropic-version": "2023-06-01",
          },
          body: JSON.stringify({
            model: this.model,
            max_tokens: anthropicMaxTokens(context?.thinkingLevel),
            system: buildAnthropicSystemPrompt(context),
            messages: buildAnthropicMessages(prompt, context),
            ...thinkingRequestFields(context?.thinkingLevel, "anthropic"),
          }),
          signal,
        }),
        { signal },
      );

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({}));
        return {
          content: "",
          done: false,
          error: `Anthropic error: ${response.status} - ${errorData.error?.message || response.statusText}`,
        };
      }

      const data = await response.json();
      const content = extractAnthropicText(data);
      const thinking = extractAnthropicThinking(data);
      const usage = extractAnthropicUsage(data);

      return {
        content,
        done: true,
        ...(thinking ? { thinking } : {}),
        ...(usage ? { usage } : {}),
      };
    } catch (error) {
      if (error instanceof Error && error.name === "AbortError") {
        return { content: "", done: true, error: "Request cancelled" };
      }
      console.error(`[Anthropic] Request failed:`, error);
      return { content: "", done: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  stop(): void {
    if (this.abortController) {
      this.abortController.abort();
      this.abortController = null;
    }
  }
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

export class DeepSeekProvider implements AIProvider {
  name = "deepseek";
  displayName = "DeepSeek";
  isLocal = false;

  private apiKey: string;
  private model: string;
  private baseUrl: string;
  private abortController: AbortController | null = null;

  constructor(
    apiKey: string,
    model: string = "deepseek-chat",
    baseUrl: string = "https://api.deepseek.com",
  ) {
    this.apiKey = apiKey;
    this.model = model;
    this.baseUrl = baseUrl;
  }

  async stream(prompt: string, context?: AIContext): Promise<AIResponse> {
    if (!isValidHttpUrl(this.baseUrl)) {
      return { content: "", done: false, error: `DeepSeek: invalid baseUrl "${this.baseUrl}". Must start with http:// or https://.` };
    }
    if (!this.apiKey.trim()) {
      return { content: "", done: false, error: "DeepSeek: missing API key." };
    }
    this.abortController = new AbortController();
    const signal = this.abortController.signal;

    try {
      const response = await withRetry(
        () => fetchWithTimeout(`${this.baseUrl}/chat/completions`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${this.apiKey}`,
          },
          body: JSON.stringify({
            model: this.model,
            messages: buildOpenAICompatibleMessages(prompt, context),
            stream: false,
            ...thinkingRequestFields(context?.thinkingLevel, "deepseek"),
          }),
          signal,
        }),
        { signal },
      );

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({}));
        return { content: "", done: false, error: `DeepSeek error: ${response.status} - ${errorData.error?.message || response.statusText}` };
      }

      const data = await response.json();
      const content = data.choices?.[0]?.message?.content || "";
      const thinking = extractOpenAIStyleReasoning(data);
      const usage = extractOpenAICompatibleUsage(data);
      return { content, done: true, ...(thinking ? { thinking } : {}), ...(usage ? { usage } : {}) };
    } catch (error) {
      if (error instanceof Error && error.name === "AbortError") {
        return { content: "", done: true, error: "Request cancelled" };
      }
      console.error(`[DeepSeek] Request failed:`, error);
      return { content: "", done: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  stop(): void {
    if (this.abortController) { this.abortController.abort(); this.abortController = null; }
  }
}

export class OpenRouterProvider implements AIProvider {
  name = "openrouter";
  displayName = "OpenRouter";
  isLocal = false;

  private apiKey: string;
  private model: string;
  private baseUrl: string;
  private abortController: AbortController | null = null;

  constructor(
    apiKey: string,
    model: string = "openai/gpt-4o",
    baseUrl: string = "https://openrouter.ai/api/v1",
  ) {
    this.apiKey = apiKey;
    this.model = model;
    this.baseUrl = baseUrl;
  }

  async stream(prompt: string, context?: AIContext): Promise<AIResponse> {
    if (!isValidHttpUrl(this.baseUrl)) {
      return { content: "", done: false, error: `OpenRouter: invalid baseUrl "${this.baseUrl}". Must start with http:// or https://.` };
    }
    if (!this.apiKey.trim()) {
      return { content: "", done: false, error: "OpenRouter: missing API key." };
    }
    this.abortController = new AbortController();
    const signal = this.abortController.signal;

    try {
      const response = await withRetry(
        () => fetchWithTimeout(`${this.baseUrl}/chat/completions`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${this.apiKey}`,
          },
          body: JSON.stringify({
            model: this.model,
            messages: buildOpenAICompatibleMessages(prompt, context),
            stream: false,
            ...thinkingRequestFields(context?.thinkingLevel, "openai"),
          }),
          signal,
        }),
        { signal },
      );

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({}));
        return { content: "", done: false, error: `OpenRouter error: ${response.status} - ${errorData.error?.message || response.statusText}` };
      }

      const data = await response.json();
      const content = data.choices?.[0]?.message?.content || "";
      const thinking = extractOpenAIStyleReasoning(data);
      const usage = extractOpenAICompatibleUsage(data);
      return { content, done: true, ...(thinking ? { thinking } : {}), ...(usage ? { usage } : {}) };
    } catch (error) {
      if (error instanceof Error && error.name === "AbortError") {
        return { content: "", done: true, error: "Request cancelled" };
      }
      console.error(`[OpenRouter] Request failed:`, error);
      return { content: "", done: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  stop(): void {
    if (this.abortController) { this.abortController.abort(); this.abortController = null; }
  }
}

export class LMStudioProvider implements AIProvider {
  name = "lmstudio";
  displayName = "LM Studio";
  isLocal = true;

  private model: string;
  private baseUrl: string;
  private abortController: AbortController | null = null;

  constructor(
    model: string = "",
    baseUrl: string = "http://localhost:1234/v1",
  ) {
    this.model = model;
    this.baseUrl = this.normalizeBaseUrl(baseUrl);
  }

  private normalizeBaseUrl(url: string): string {
    let normalized = url.replace(/\/+$/, "");
    if (!normalized.match(/\/v1\/?$/)) {
      normalized = normalized + "/v1";
    }
    return normalized;
  }

  async stream(prompt: string, context?: AIContext): Promise<AIResponse> {
    if (!isValidHttpUrl(this.baseUrl)) {
      return { content: "", done: false, error: `LM Studio: invalid baseUrl "${this.baseUrl}". Must start with http:// or https://.` };
    }
    if (!this.model.trim()) {
      return { content: "", done: false, error: "LM Studio: missing model name. Type the model id exposed by your local server." };
    }
    this.abortController = new AbortController();
    const signal = this.abortController.signal;

    try {
      const body: Record<string, unknown> = {
        messages: buildOpenAICompatibleMessages(prompt, context),
        stream: false,
        model: this.model || "local-model",
        ...thinkingRequestFields(context?.thinkingLevel, "openai"),
      };

      const response = await withRetry(
        () => fetchWithTimeout(`${this.baseUrl}/chat/completions`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
          signal,
        }),
        { signal },
      );

      const data = await response.json().catch(() => null);
      if (!data) {
        return { content: "", done: false, error: `LM Studio error: empty response (status ${response.status})` };
      }
      if (data.error) {
        const errMsg = typeof data.error === "string" ? data.error : (data.error.message || JSON.stringify(data.error));
        if (errMsg.includes("Unexpected endpoint or method")) {
          return {
            content: "",
            done: false,
            error: `LM Studio endpoint error: baseUrl must end with /v1. URL: ${this.baseUrl}/chat/completions. Server: ${errMsg}`,
          };
        }
        return { content: "", done: false, error: `LM Studio error: ${errMsg}` };
      }
      if (!response.ok) {
        return { content: "", done: false, error: `LM Studio error: HTTP ${response.status} ${response.statusText}` };
      }
      const content = data.choices?.[0]?.message?.content || "";
      const thinking = extractOpenAIStyleReasoning(data);
      const usage = extractOpenAICompatibleUsage(data);
      return { content, done: true, ...(thinking ? { thinking } : {}), ...(usage ? { usage } : {}) };
    } catch (error) {
      if (error instanceof Error && error.name === "AbortError") {
        return { content: "", done: true, error: "Request cancelled" };
      }
      console.error(`[LMStudio] Request failed:`, error);
      return { content: "", done: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  stop(): void {
    if (this.abortController) { this.abortController.abort(); this.abortController = null; }
  }
}

export class MiniMaxProvider implements AIProvider {
  name = "minimax";
  displayName = "MiniMax";
  isLocal = false;
  private apiKey: string;
  private model: string;
  private baseUrl: string;
  private abortController: AbortController | null = null;

  constructor(
    apiKey: string = "",
    model: string = "MiniMax-M3",
    baseUrl: string = "https://api.minimax.io/v1",
  ) {
    this.apiKey = apiKey;
    this.model = model;
    this.baseUrl = baseUrl.replace(/\/+$/, "");
  }

  setModel(model: string): void {
    this.model = model;
  }

  setApiKey(apiKey: string): void {
    this.apiKey = apiKey;
  }

  setBaseUrl(baseUrl: string): void {
    this.baseUrl = baseUrl.replace(/\/+$/, "");
  }

  async stream(prompt: string, context?: AIContext): Promise<AIResponse> {
    if (!isValidHttpUrl(this.baseUrl)) {
      return { content: "", done: false, error: `MiniMax: invalid baseUrl "${this.baseUrl}". Must start with http:// or https://.` };
    }
    if (!this.apiKey.trim()) {
      return { content: "", done: false, error: "MiniMax: missing API key. Add your MiniMax API key in the Assistant panel." };
    }
    if (!this.model.trim()) {
      return { content: "", done: false, error: "MiniMax: missing model name. Default: MiniMax-M3." };
    }
    this.abortController = new AbortController();
    const signal = this.abortController.signal;

    try {
      const body: Record<string, unknown> = {
        messages: buildOpenAICompatibleMessages(prompt, context),
        stream: false,
        model: this.model,
        ...thinkingRequestFields(context?.thinkingLevel, "openai"),
      };

      const response = await withRetry(
        () => fetchWithTimeout(`${this.baseUrl}/chat/completions`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "Authorization": `Bearer ${this.apiKey}`,
          },
          body: JSON.stringify(body),
          signal,
        }),
        { signal },
      );

      const data = await response.json().catch(() => null);
      if (!data) {
        return { content: "", done: false, error: `MiniMax error: empty response (status ${response.status})` };
      }
      if (data.error) {
        const errMsg = typeof data.error === "string" ? data.error : (data.error.message || JSON.stringify(data.error));
        return { content: "", done: false, error: `MiniMax error: ${errMsg}` };
      }
      if (!response.ok) {
        return { content: "", done: false, error: `MiniMax error: HTTP ${response.status} ${response.statusText}` };
      }
      const content = data.choices?.[0]?.message?.content || "";
      const thinking = extractOpenAIStyleReasoning(data);
      const usage = extractOpenAICompatibleUsage(data);
      return { content, done: true, ...(thinking ? { thinking } : {}), ...(usage ? { usage } : {}) };
    } catch (error) {
      if (error instanceof Error && error.name === "AbortError") {
        return { content: "", done: true, error: "Request cancelled" };
      }
      console.error(`[MiniMax] Request failed:`, error);
      return { content: "", done: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  stop(): void {
    if (this.abortController) { this.abortController.abort(); this.abortController = null; }
  }
}

export class ZAIProvider implements AIProvider {
  name = "zai";
  displayName = "Z.ai (GLM)";
  isLocal = false;
  private apiKey: string;
  private model: string;
  private baseUrl: string;
  private abortController: AbortController | null = null;

  constructor(
    apiKey: string = "",
    model: string = "glm-5.1",
    baseUrl: string = "https://api.z.ai/api/paas/v4",
  ) {
    this.apiKey = apiKey;
    this.model = model;
    this.baseUrl = baseUrl.replace(/\/+$/, "");
  }

  setModel(model: string): void {
    this.model = model;
  }

  setApiKey(apiKey: string): void {
    this.apiKey = apiKey;
  }

  setBaseUrl(baseUrl: string): void {
    this.baseUrl = baseUrl.replace(/\/+$/, "");
  }

  async stream(prompt: string, context?: AIContext): Promise<AIResponse> {
    if (!isValidHttpUrl(this.baseUrl)) {
      return { content: "", done: false, error: `Z.ai: invalid baseUrl "${this.baseUrl}". Must start with http:// or https://.` };
    }
    if (!this.apiKey.trim()) {
      return { content: "", done: false, error: "Z.ai: missing API key. Add your Z.ai API key in the Assistant panel." };
    }
    if (!this.model.trim()) {
      return { content: "", done: false, error: "Z.ai: missing model name. Default: glm-5.1." };
    }
    this.abortController = new AbortController();
    const signal = this.abortController.signal;

    try {
      const body: Record<string, unknown> = {
        messages: buildOpenAICompatibleMessages(prompt, context),
        stream: false,
        model: this.model,
        ...thinkingRequestFields(context?.thinkingLevel, "openai"),
      };

      const response = await withRetry(
        () => fetchWithTimeout(`${this.baseUrl}/chat/completions`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "Authorization": `Bearer ${this.apiKey}`,
          },
          body: JSON.stringify(body),
          signal,
        }),
        { signal },
      );

      const data = await response.json().catch(() => null);
      if (!data) {
        return { content: "", done: false, error: `Z.ai error: empty response (status ${response.status})` };
      }
      if (data.error) {
        const errMsg = typeof data.error === "string" ? data.error : (data.error.message || JSON.stringify(data.error));
        return { content: "", done: false, error: `Z.ai error: ${errMsg}` };
      }
      if (!response.ok) {
        return { content: "", done: false, error: `Z.ai error: HTTP ${response.status} ${response.statusText}` };
      }
      const content = data.choices?.[0]?.message?.content || "";
      const thinking = extractOpenAIStyleReasoning(data);
      const usage = extractOpenAICompatibleUsage(data);
      return { content, done: true, ...(thinking ? { thinking } : {}), ...(usage ? { usage } : {}) };
    } catch (error) {
      if (error instanceof Error && error.name === "AbortError") {
        return { content: "", done: true, error: "Request cancelled" };
      }
      console.error(`[ZAI] Request failed:`, error);
      return { content: "", done: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  stop(): void {
    if (this.abortController) { this.abortController.abort(); this.abortController = null; }
  }
}
