import type { AIProvider, AIContext, AIResponse } from "./providers";
import { withRetry, isValidHttpUrl, fetchWithTimeout } from "./fetch-retry";
import { extractOpenAIStyleReasoning, extractOpenAICompatibleUsage, thinkingRequestFields, buildOpenAICompatibleMessages } from "./remote-helpers";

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

