import type { AIProvider, AIContext, AIResponse } from "./providers";
import { withRetry, isValidHttpUrl, fetchWithTimeout } from "./fetch-retry";
import { extractAnthropicThinking, extractAnthropicUsage, thinkingRequestFields, anthropicMaxTokens, extractAnthropicText, buildAnthropicSystemPrompt, buildAnthropicMessages } from "./remote-helpers";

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

