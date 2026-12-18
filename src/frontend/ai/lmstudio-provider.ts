import type { AIProvider, AIContext, AIResponse } from "./providers";
import { withRetry, isValidHttpUrl, fetchWithTimeout } from "./fetch-retry";
import { extractOpenAIStyleReasoning, extractOpenAICompatibleUsage, thinkingRequestFields, buildOpenAICompatibleMessages } from "./remote-helpers";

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

