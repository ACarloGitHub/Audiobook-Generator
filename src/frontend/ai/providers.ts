/**
 * The AI provider layer (ported from AuraWrite): one interface every service
 * speaks, built-in provider ids with their default addresses and models, and
 * the manual profile sentinel.
 */
import { MANUAL_PROVIDER } from "./manual-providers";

export interface AIProvider {
  name: string;
  displayName: string;
  isLocal: boolean;
  stream(prompt: string, context?: AIContext): Promise<AIResponse>;
  stop(): void;
}

/** How hard the model should think before answering. "off" sends no thinking request. */
export type ThinkingLevel = "off" | "low" | "medium" | "high" | "max";

export const THINKING_LEVELS: { id: ThinkingLevel; label: string }[] = [
  { id: "off", label: "Off (no thinking request)" },
  { id: "low", label: "Low" },
  { id: "medium", label: "Medium" },
  { id: "high", label: "High" },
  { id: "max", label: "Max" },
];

export interface ChatMessage {
  role: "user" | "assistant" | "system";
  content: string;
  /** Reasoning the model returned with this assistant turn. */
  thinking?: string;
}

export interface AIContext {
  /** The instructions handed to the model before the conversation (one text). */
  systemPrompt?: string;
  messageHistory?: ChatMessage[];
  /** Thinking level chosen in Preferences (provider-mapped). */
  thinkingLevel?: ThinkingLevel;
  /** Pass the previous turns' reasoning back with the history. */
  preserveThinking?: boolean;
}

export interface AIResponse {
  content: string;
  done: boolean;
  error?: string;
  thinking?: string;
  usage?: {
    inputTokens?: number;
    outputTokens?: number;
    totalTokens?: number;
  };
}

export type ProviderId =
  | "ollama"
  | "openai"
  | "anthropic"
  | "deepseek"
  | "openrouter"
  | "lmstudio"
  | "minimax"
  | "zai"
  | "manual";

export interface AIProviderConfig {
  provider: ProviderId;
  model: string;
  apiKey?: string;
  baseUrl?: string;
}

export const DEFAULT_SYSTEM_PROMPT =
  "You are an AI assistant inside Audiobook Generator, a local application that turns books into audiobooks. Answer clearly and briefly.";

export const PROVIDER_BASE_URLS: Record<string, string> = {
  ollama: "http://localhost:11434",
  openai: "https://api.openai.com/v1",
  anthropic: "https://api.anthropic.com/v1",
  deepseek: "https://api.deepseek.com",
  openrouter: "https://openrouter.ai/api/v1",
  lmstudio: "http://localhost:1234/v1",
  minimax: "https://api.minimax.io/v1",
  zai: "https://api.z.ai/api/paas/v4",
  manual: "",
};

export const PROVIDER_DEFAULT_MODELS: Record<string, string> = {
  ollama: "",
  openai: "gpt-4o",
  anthropic: "claude-sonnet-4-20250514",
  deepseek: "deepseek-chat",
  openrouter: "openai/gpt-4o",
  lmstudio: "",
  minimax: "MiniMax-M3",
  zai: "glm-5.1",
  manual: "",
};

export const PROVIDER_LABELS: Record<string, string> = {
  openai: "OpenAI and compatible",
  anthropic: "Anthropic and compatible",
  deepseek: "DeepSeek",
  openrouter: "OpenRouter",
  minimax: "MiniMax",
  zai: "Z.AI (GLM)",
  ollama: "Ollama (local)",
  lmstudio: "LM Studio",
  manual: "Manual (any server)",
};

export const PROVIDER_ORDER: ProviderId[] = [
  "openai",
  "anthropic",
  "deepseek",
  "openrouter",
  "minimax",
  "zai",
  "ollama",
  "lmstudio",
  "manual",
];

export function getProviderBaseUrl(provider: string, customBaseUrl?: string): string {
  const custom = (customBaseUrl || "").trim();
  const known = PROVIDER_BASE_URLS[provider];
  // The manual provider has no default endpoint: an empty URL must stay empty
  // so callers can report "missing base URL" instead of silently hitting the
  // Ollama port.
  const url =
    custom !== ""
      ? custom
      : known !== undefined
        ? known
        : provider === MANUAL_PROVIDER
          ? ""
          : PROVIDER_BASE_URLS.ollama;
  return url.replace(/\/+$/, "");
}
