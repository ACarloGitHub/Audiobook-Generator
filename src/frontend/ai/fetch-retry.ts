import { fetch as tauriFetch } from "@tauri-apps/plugin-http";
import { invoke } from "@tauri-apps/api/core";

export { tauriFetch };

export interface RetryOptions {
  maxAttempts?: number;
  baseDelayMs?: number;
  maxDelayMs?: number;
  shouldRetry?: (error: unknown, attempt: number) => boolean;
  onRetry?: (error: unknown, attempt: number, delayMs: number) => void;
  signal?: AbortSignal;
}

export interface FetchWithTimeoutOptions extends globalThis.RequestInit {
  connectTimeout?: number;
  requestTimeout?: number;
  maxRedirections?: number;
  proxy?: unknown;
  danger?: unknown;
}

const DEFAULT_MAX_ATTEMPTS = 3;
const DEFAULT_BASE_DELAY_MS = 1000;
const DEFAULT_MAX_DELAY_MS = 8000;
const DEFAULT_CONNECT_TIMEOUT_MS = 30_000;
const DEFAULT_REQUEST_TIMEOUT_MS = 180_000;

export function isTransientError(error: unknown): boolean {
  if (!error) return false;
  if (error instanceof Error) {
    if (error.name === "AbortError") return false;
    if (error.message && error.message.includes("Request timed out")) return false;
    if (error.message && error.message.includes("timed out after")) return false;
    const message = error.message || "";
    if (/HTTP\s+5\d\d/.test(message)) return true;
    if (/network|fetch|timeout|ECONNRESET|ETIMEDOUT|ENOTFOUND|EAI_AGAIN/i.test(message)) {
      return true;
    }
  }
  if (typeof error === "object" && error !== null) {
    const status = (error as { status?: number }).status;
    if (typeof status === "number" && status >= 500 && status < 600) return true;
  }
  return false;
}

function delay(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) {
    return Promise.reject(new DOMException("Aborted", "AbortError"));
  }
  return new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => {
      if (signal) signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      reject(new DOMException("Aborted", "AbortError"));
    };
    if (signal) signal.addEventListener("abort", onAbort, { once: true });
  });
}

export async function withRetry<T>(fn: () => Promise<T>, options: RetryOptions = {}): Promise<T> {
  const maxAttempts = Math.max(1, options.maxAttempts ?? DEFAULT_MAX_ATTEMPTS);
  const baseDelayMs = Math.max(0, options.baseDelayMs ?? DEFAULT_BASE_DELAY_MS);
  const maxDelayMs = Math.max(baseDelayMs, options.maxDelayMs ?? DEFAULT_MAX_DELAY_MS);
  const shouldRetry = options.shouldRetry ?? isTransientError;
  const onRetry = options.onRetry;
  const signal = options.signal;

  let lastError: unknown;
  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    if (signal?.aborted) {
      throw new DOMException("Aborted", "AbortError");
    }
    try {
      return await fn();
    } catch (error) {
      lastError = error;
      if (attempt >= maxAttempts || !shouldRetry(error, attempt)) {
        throw error;
      }
      const expoDelay = Math.min(maxDelayMs, baseDelayMs * Math.pow(2, attempt - 1));
      const jitter = Math.random() * 0.3 * expoDelay;
      const delayMs = Math.round(expoDelay + jitter);
      if (onRetry) onRetry(error, attempt, delayMs);
      await delay(delayMs, signal);
    }
  }
  throw lastError;
}

/** Addresses that live next to the user: loopback, the private ranges, mDNS
 *  names and bare machine names. Requests to these travel through our own Rust
 *  command; everything else keeps the `tauri-plugin-http` path. */
function isLocalAddress(url: string): boolean {
  let host: string;
  try {
    host = new URL(url).hostname.toLowerCase();
  } catch {
    return false;
  }
  const bare = host.replace(/^\[|\]$/g, "");
  if (bare === "localhost" || bare === "::1" || bare === "::" || bare === "0.0.0.0") return true;
  if (bare.endsWith(".localhost") || bare.endsWith(".local")) return true;
  if (/^127\./.test(bare)) return true;
  if (/^10\./.test(bare)) return true;
  if (/^192\.168\./.test(bare)) return true;
  if (/^172\.(1[6-9]|2\d|3[01])\./.test(bare)) return true;
  if (/^169\.254\./.test(bare)) return true;
  if (/^f[cd][0-9a-f]{2}:/.test(bare)) return true;
  // A name with no dot is a machine on this network, not a public service.
  return !bare.includes(".");
}

/**
 * One request to a local server, sent by the Rust side as a desktop client sends
 * it: only the headers the caller asked for, no Origin.
 *
 * `tauri-plugin-http` stamps `Origin: http://tauri.localhost` on every request;
 * local AI servers (llama.cpp and the others) refuse an origin they do not know,
 * so the chat never reached the model. The Stop button reaches the running
 * request by the id we choose here.
 */
async function localRequest(url: string, options: Record<string, unknown>): Promise<Response> {
  // `crypto.randomUUID` is not available in every WebView: a counter and a
  // random tail name the request just as well.
  const requestId = `ai-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  const signal = options.signal as AbortSignal | undefined;
  if (signal?.aborted) throw new DOMException("Aborted", "AbortError");

  const method = typeof options.method === "string" ? options.method : "GET";
  const headers: Array<[string, string]> = [];
  const rawHeaders = options.headers;
  if (rawHeaders instanceof Headers) {
    rawHeaders.forEach((value, name) => headers.push([name, value]));
  } else if (Array.isArray(rawHeaders)) {
    for (const [name, value] of rawHeaders as Array<[string, string]>) {
      headers.push([name, String(value)]);
    }
  } else if (rawHeaders && typeof rawHeaders === "object") {
    for (const [name, value] of Object.entries(rawHeaders as Record<string, string>)) {
      headers.push([name, String(value)]);
    }
  }

  const body = typeof options.body === "string" ? options.body : null;
  if (options.body !== undefined && body === null) {
    // A body that is not text (a stream): the plugin carries it as before.
    return tauriFetch(url, options);
  }
  const timeoutMs = typeof options.requestTimeout === "number" ? options.requestTimeout : 180_000;

  const onAbort = () => {
    void invoke("ai_http_cancel", { requestId });
  };
  signal?.addEventListener("abort", onAbort, { once: true });
  try {
    const answer = await invoke<{ status: number; status_text: string; body: string }>(
      "ai_http_request",
      { requestId, url, method, headers, body, timeoutMs },
    );
    // A 204 and a 304 cannot carry a body: the Response constructor refuses one.
    const bodyInit = answer.status === 204 || answer.status === 304 ? null : answer.body;
    return new Response(bodyInit, {
      status: answer.status,
      statusText: answer.status_text,
    });
  } finally {
    signal?.removeEventListener("abort", onAbort);
  }
}

function send(
  url: string,
  options: Record<string, unknown>,
  requestTimeout: number,
): Promise<Response> {
  if (isLocalAddress(url)) return localRequest(url, { ...options, requestTimeout });
  return tauriFetch(url, options);
}

export async function fetchWithTimeout(
  url: string,
  options: FetchWithTimeoutOptions = {},
): Promise<Response> {
  const connectTimeout = options.connectTimeout ?? DEFAULT_CONNECT_TIMEOUT_MS;
  const requestTimeout = options.requestTimeout ?? DEFAULT_REQUEST_TIMEOUT_MS;

  const controller = new AbortController();
  const outerSignal = options.signal;

  let timedOut = false;

  const onLinkAbort = () => {
    controller.abort();
  };

  if (outerSignal) {
    if (outerSignal.aborted) {
      controller.abort();
    } else {
      outerSignal.addEventListener("abort", onLinkAbort, { once: true });
    }
  }

  const {
    connectTimeout: _ct,
    requestTimeout: _rt,
    maxRedirections,
    proxy,
    danger,
    signal: _s,
    ...fetchOptions
  } = options as FetchWithTimeoutOptions & { signal?: AbortSignal };

  const tauriOptions: Record<string, unknown> = {
    ...fetchOptions,
    signal: controller.signal,
    connectTimeout,
  };
  if (maxRedirections !== undefined) tauriOptions.maxRedirections = maxRedirections;
  if (proxy !== undefined) tauriOptions.proxy = proxy;
  if (danger !== undefined) tauriOptions.danger = danger;

  const timeoutId = setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, requestTimeout);

  try {
    const response = await Promise.race([
      send(url, tauriOptions, requestTimeout),
      new Promise<never>((_, reject) => {
        const onAbort = () => {
          reject(
            timedOut
              ? new Error(`Request timed out after ${requestTimeout / 1000}s`)
              : new DOMException("Aborted", "AbortError"),
          );
        };
        controller.signal.addEventListener("abort", onAbort, { once: true });
        if (controller.signal.aborted) {
          onAbort();
        }
      }),
    ]);
    return response;
  } finally {
    clearTimeout(timeoutId);
    if (outerSignal) {
      outerSignal.removeEventListener("abort", onLinkAbort);
    }
  }
}

export function isValidHttpUrl(value: string): boolean {
  if (!value || typeof value !== "string") return false;
  const trimmed = value.trim();
  if (!trimmed) return false;
  try {
    const url = new URL(trimmed);
    return url.protocol === "http:" || url.protocol === "https:";
  } catch {
    return false;
  }
}