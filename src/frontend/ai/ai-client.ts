/**
 * The AI connection layer for the Assistant panel: settings persisted in
 * localStorage (provider, model, address; manual profiles live in
 * manual-providers.ts under the same key), API keys kept only in the encrypted
 * store on the Rust side, building the active provider, and the Test verdict.
 */
import { invoke } from "@tauri-apps/api/core";
import {
  PROVIDER_DEFAULT_MODELS,
  PROVIDER_ORDER,
  getProviderBaseUrl,
  type AIProvider,
  type AIResponse,
  type ProviderId,
  type ThinkingLevel,
} from "./providers";
import {
  AnthropicProvider,
  DeepSeekProvider,
  LMStudioProvider,
  MiniMaxProvider,
  OpenAIProvider,
  OpenRouterProvider,
  ZAIProvider,
} from "./remote-providers";
import { OllamaProvider } from "./ollama-provider";
import { ManualProvider } from "./manual-provider";
import {
  MANUAL_PROVIDER,
  getActiveManualProfile,
  getManualProfiles,
  manualSecretName,
} from "./manual-providers";

/** Shared with manual-providers.ts (same JSON blob, different fields). */
export const AI_PREFERENCES_KEY = "abg-ai-preferences";

export interface ProviderSettings {
  provider: ProviderId;
  model: string;
  baseUrl: string;
  /** Thinking level chosen in Preferences; "off" sends no thinking request. */
  thinking?: ThinkingLevel;
  /** Pass the previous turns' reasoning back with the history. */
  preserveThinking?: boolean;
}

function storedThinking(value: unknown): ThinkingLevel {
  return value === "low" || value === "medium" || value === "high" || value === "max"
    ? value
    : "off";
}

function readStored(): Record<string, unknown> {
  const raw = localStorage.getItem(AI_PREFERENCES_KEY);
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" ? (parsed as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

function writeStored(patch: Record<string, unknown>): void {
  const stored = readStored();
  for (const [key, value] of Object.entries(patch)) stored[key] = value;
  try {
    localStorage.setItem(AI_PREFERENCES_KEY, JSON.stringify(stored));
  } catch {
    // localStorage may be full or disabled; the UI keeps the values in the form
  }
}

export function loadProviderSettings(): ProviderSettings {
  const stored = readStored();
  const rawProvider = typeof stored.aiProvider === "string" ? stored.aiProvider : "";
  const provider = (PROVIDER_ORDER as string[]).includes(rawProvider)
    ? (rawProvider as ProviderId)
    : "ollama";
  return {
    provider,
    model: typeof stored.aiModel === "string" ? stored.aiModel : PROVIDER_DEFAULT_MODELS[provider] || "",
    baseUrl: typeof stored.aiBaseUrl === "string" ? stored.aiBaseUrl : "",
    thinking: storedThinking(stored.aiThinking),
    preserveThinking: stored.aiPreserveThinking !== false,
  };
}

export function saveProviderSettings(settings: ProviderSettings): void {
  writeStored({
    aiProvider: settings.provider,
    aiModel: settings.model,
    aiBaseUrl: settings.baseUrl,
    ...(settings.thinking !== undefined ? { aiThinking: settings.thinking } : {}),
    ...(settings.preserveThinking !== undefined ? { aiPreserveThinking: settings.preserveThinking } : {}),
  });
}

// ---------------------------------------------------------------------------
// API keys: the in-memory cache mirrors the encrypted store (`secrets_*`).

let cachedApiKeys: Record<string, string> = {};

function secretKey(namespace: string): string {
  return `ai-api-key:${namespace}`;
}

async function loadSecretIntoCache(namespace: string): Promise<void> {
  try {
    const k = await invoke<string | null>("secrets_get", { key: secretKey(namespace) });
    if (k) cachedApiKeys[namespace] = k;
  } catch (e) {
    console.error(`[secrets] failed to load key for ${namespace}:`, e);
  }
}

/** Read every stored key into memory: the providers need it without a prompt. */
export async function preloadApiKeys(): Promise<void> {
  cachedApiKeys = {};
  for (const p of PROVIDER_ORDER) {
    if (p === MANUAL_PROVIDER) continue;
    await loadSecretIntoCache(p);
  }
  for (const profile of getManualProfiles()) {
    await loadSecretIntoCache(manualSecretName(profile.name));
  }
}

/** Effective key namespace of a provider ("manual" -> the active profile). */
export function effectiveProviderName(provider: string): string {
  if (provider === MANUAL_PROVIDER) {
    const profile = getActiveManualProfile();
    return profile ? manualSecretName(profile.name) : MANUAL_PROVIDER;
  }
  return provider;
}

export function getCachedApiKey(namespace: string): string {
  return cachedApiKeys[namespace] || "";
}

export function hasCachedApiKey(namespace: string): boolean {
  return !!cachedApiKeys[namespace];
}

/** Save a key into the encrypted store. An empty value never deletes a key. */
export async function saveApiKey(namespace: string, value: string): Promise<void> {
  const trimmed = value.trim();
  if (!trimmed) return;
  cachedApiKeys[namespace] = trimmed;
  await invoke("secrets_set", { key: secretKey(namespace), value: trimmed });
}

/** Explicitly remove a stored key. */
export async function deleteApiKey(namespace: string): Promise<void> {
  delete cachedApiKeys[namespace];
  try {
    await invoke("secrets_delete", { key: secretKey(namespace) });
  } catch (e) {
    console.error(`[secrets] failed to delete key for ${namespace}:`, e);
  }
}

// ---------------------------------------------------------------------------
// Building the active provider.

export function buildProvider(settings: ProviderSettings): AIProvider | null {
  const provider = settings.provider;
  const baseUrl = getProviderBaseUrl(provider, settings.baseUrl);
  const model = settings.model.trim() || PROVIDER_DEFAULT_MODELS[provider] || "";
  const apiKey = getCachedApiKey(effectiveProviderName(provider));

  switch (provider) {
    case "openai":
      return new OpenAIProvider(apiKey, model, baseUrl);
    case "anthropic":
      return new AnthropicProvider(apiKey, model, baseUrl);
    case "deepseek":
      return new DeepSeekProvider(apiKey, model, baseUrl);
    case "openrouter":
      return new OpenRouterProvider(apiKey, model, baseUrl);
    case "minimax":
      return new MiniMaxProvider(apiKey, model, baseUrl);
    case "zai":
      return new ZAIProvider(apiKey, model, baseUrl);
    case "ollama":
      return new OllamaProvider(model, baseUrl);
    case "lmstudio":
      return new LMStudioProvider(model, baseUrl);
    case "manual": {
      const profile = getActiveManualProfile();
      return new ManualProvider({
        profileName: profile?.name || "Manual",
        apiType: profile?.apiType || "openai",
        baseUrl: profile?.baseUrl || baseUrl,
        apiKey,
        model: profile?.model || model,
      });
    }
  }
  return null;
}

// ---------------------------------------------------------------------------
// The Test button: a minimal request, a verdict in plain words.

export const TEST_PROMPT = "Reply with the single word OK.";

export type TestOutcome = "answered" | "no-address" | "refused" | "not-ready";

export interface ConnectionTestResult {
  ok: boolean;
  outcome: TestOutcome;
  message: string;
}

const NOT_READY_PATTERNS = [
  "missing api key",
  "missing model",
  "missing model name",
  "no base url",
  "no model set",
  "no base url set",
  "invalid baseurl",
  "invalid base url",
];

const UNREACHABLE_PATTERNS = [
  "request failed",
  "request timed out",
  "timed out",
  "timeout",
  "econnrefused",
  "connection refused",
  "failed to fetch",
  "error sending request",
  "tcp connect error",
  "network",
  "did not answer",
  "os error",
  "dns error",
];

/** Turn the provider's answer (or its error text) into one clear verdict. */
export function classifyTestResponse(response: AIResponse): ConnectionTestResult {
  if (!response.error) {
    const text = (response.content || "").trim();
    return {
      ok: true,
      outcome: "answered",
      message: text ? `Answered: ${text.slice(0, 200)}` : "Answered (empty reply)",
    };
  }
  const error = response.error.trim();
  const lower = error.toLowerCase();
  if (NOT_READY_PATTERNS.some((p) => lower.includes(p))) {
    return { ok: false, outcome: "not-ready", message: `Not ready: ${error}` };
  }
  if (UNREACHABLE_PATTERNS.some((p) => lower.includes(p))) {
    return {
      ok: false,
      outcome: "no-address",
      message: `The address did not answer — check that the server is running and that the port is right. (${error})`,
    };
  }
  return { ok: false, outcome: "refused", message: `The server refused: ${error}` };
}

export async function testConnection(settings: ProviderSettings): Promise<ConnectionTestResult> {
  const provider = buildProvider(settings);
  if (!provider) {
    return { ok: false, outcome: "not-ready", message: "Not ready: unknown provider." };
  }
  try {
    const response = await provider.stream(TEST_PROMPT, {});
    return classifyTestResponse(response);
  } catch (error) {
    return classifyTestResponse({
      content: "",
      done: false,
      error: error instanceof Error ? error.message : String(error),
    });
  }
}
