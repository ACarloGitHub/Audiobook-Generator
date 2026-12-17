/**
 * Ollama local provider (ported from AuraWrite, simplified to the local mode:
 * a manual profile covers any remote OpenAI-compatible service).
 */
import type { AIProvider, AIContext, AIResponse, ThinkingLevel } from "./providers";
import { buildSystemPrompt } from "./remote-providers";
import { withRetry, isValidHttpUrl, fetchWithTimeout } from "./fetch-retry";

function extractOllamaUsage(data: unknown): { inputTokens: number; outputTokens: number } | undefined {
  const d = data as { prompt_eval_count?: number; eval_count?: number };
  const input = typeof d.prompt_eval_count === "number" ? d.prompt_eval_count : 0;
  const output = typeof d.eval_count === "number" ? d.eval_count : 0;
  if (input === 0 && output === 0) return undefined;
  return { inputTokens: input, outputTokens: output };
}

const OLLAMA_BASE_URL = "http://localhost:11434";

/** Ollama's think field: false/true or a level string for models that take one. */
export function ollamaThinkField(level: ThinkingLevel | undefined): { think?: string } {
  if (!level || level === "off") return {};
  if (level === "high" || level === "max") return { think: "high" };
  return { think: level };
}

export class OllamaProvider implements AIProvider {
  name = "ollama";
  displayName = "Ollama (Local)";
  isLocal = true;

  private baseUrl: string;
  private model: string;
  private abortController: AbortController | null = null;

  constructor(model: string = "", baseUrl?: string) {
    this.model = model;
    this.baseUrl =
      baseUrl && baseUrl.trim() !== "" ? baseUrl.replace(/\/+$/, "") : OLLAMA_BASE_URL;
  }

  setModel(model: string): void {
    this.model = model;
  }

  setBaseUrl(baseUrl: string): void {
    this.baseUrl = (baseUrl || OLLAMA_BASE_URL).replace(/\/+$/, "");
  }

  async stream(prompt: string, context?: AIContext): Promise<AIResponse> {
    if (!isValidHttpUrl(this.baseUrl)) {
      return { content: "", done: false, error: `Ollama: invalid baseUrl "${this.baseUrl}". Must start with http:// or https://.` };
    }
    if (!this.model.trim()) {
      return { content: "", done: false, error: "Ollama: missing model name." };
    }

    this.abortController = new AbortController();
    const signal = this.abortController.signal;

    try {
      const body: Record<string, unknown> = {
        model: this.model,
        prompt: this.buildPrompt(prompt, context),
        stream: false,
        ...ollamaThinkField(context?.thinkingLevel),
      };

      const response = await withRetry(
        () => fetchWithTimeout(`${this.baseUrl}/api/generate`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
          signal,
        }),
        { signal },
      );

      if (!response.ok) {
        const errorText = await response.text();
        return {
          content: "",
          done: false,
          error: `Ollama error: ${response.status} - ${errorText}`,
        };
      }

      const data = await response.json();
      const content = data.response || "";
      const thinking = typeof data.thinking === "string" && data.thinking.trim()
        ? data.thinking
        : undefined;
      const usage = extractOllamaUsage(data);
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
      console.error(`[Ollama] Request failed:`, error);
      return {
        content: "",
        done: false,
        error: error instanceof Error ? error.message : String(error),
      };
    }
  }

  stop(): void {
    if (this.abortController) {
      this.abortController.abort();
      this.abortController = null;
    }
  }

  private buildPrompt(prompt: string, context?: AIContext): string {
    let fullPrompt = "";

    const instructions = buildSystemPrompt(context);
    if (instructions) {
      fullPrompt += instructions + "\n\n";
    }

    if (context?.messageHistory && context.messageHistory.length > 0) {
      fullPrompt += "[Conversation History]\n";
      for (const msg of context.messageHistory) {
        if (msg.role === "user") {
          fullPrompt += `User: ${msg.content}\n`;
        } else if (msg.role === "assistant") {
          if (context.preserveThinking && msg.thinking) {
            fullPrompt += `[Previous reasoning]\n${msg.thinking}\n`;
          }
          fullPrompt += `Assistant: ${msg.content}\n`;
        }
      }
      fullPrompt += "\n";
    }

    fullPrompt += `[User Request]\n${prompt}`;
    return fullPrompt;
  }
}
