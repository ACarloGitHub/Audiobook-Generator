// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { classifyTestResponse, loadProviderSettings, saveProviderSettings } from "./ai-client";
import {
  foldDraftIntoProfiles,
  getActiveManualProfile,
  getManualProfiles,
  storeManualProfiles,
} from "./manual-providers";

describe("Test verdict in plain words", () => {
  it("reports an answer", () => {
    const result = classifyTestResponse({ content: "OK", done: true });
    expect(result.ok).toBe(true);
    expect(result.outcome).toBe("answered");
    expect(result.message).toContain("OK");
  });

  it("reports an unreachable address", () => {
    const result = classifyTestResponse({
      content: "",
      done: false,
      error: "Request failed: error sending request for url (http://127.0.0.1:9999/v1/chat/completions)",
    });
    expect(result.ok).toBe(false);
    expect(result.outcome).toBe("no-address");
    expect(result.message).toContain("did not answer");
  });

  it("reports a server refusal with its own words", () => {
    const result = classifyTestResponse({
      content: "",
      done: false,
      error: "OpenAI error: 401 - Incorrect API key provided",
    });
    expect(result.ok).toBe(false);
    expect(result.outcome).toBe("refused");
    expect(result.message).toContain("Incorrect API key provided");
  });

  it("reports an incomplete configuration separately", () => {
    const result = classifyTestResponse({
      content: "",
      done: false,
      error: "OpenAI: missing API key.",
    });
    expect(result.ok).toBe(false);
    expect(result.outcome).toBe("not-ready");
  });
});

describe("settings storage", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("round-trips provider, model and address and never stores a key", () => {
    saveProviderSettings({ provider: "manual", model: "m1", baseUrl: "http://127.0.0.1:8080/v1" });
    const loaded = loadProviderSettings();
    expect(loaded).toEqual({
      provider: "manual",
      model: "m1",
      baseUrl: "http://127.0.0.1:8080/v1",
      thinking: "off",
      preserveThinking: true,
    });
    const raw = localStorage.getItem("abg-ai-preferences") || "";
    expect(raw).not.toMatch(/api[-_ ]?key/i);
  });

  it("round-trips the thinking level and the preserve switch", () => {
    saveProviderSettings({ provider: "ollama", model: "m", baseUrl: "", thinking: "high", preserveThinking: false });
    const loaded = loadProviderSettings();
    expect(loaded.thinking).toBe("high");
    expect(loaded.preserveThinking).toBe(false);
  });

  it("folds a manual profile and sanitises what is read", () => {
    const { profiles, activeName } = foldDraftIntoProfiles({
      name: "llama local",
      apiType: "openai",
      baseUrl: "http://127.0.0.1:8080/v1",
      model: "m1",
      contextSize: 0,
    });
    storeManualProfiles(profiles, activeName);
    const stored = getManualProfiles();
    expect(stored).toHaveLength(1);
    expect(stored[0].name).toBe("llama local");
    expect(getActiveManualProfile()?.baseUrl).toBe("http://127.0.0.1:8080/v1");
  });
});
