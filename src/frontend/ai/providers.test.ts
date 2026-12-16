import { describe, expect, it } from "vitest";
import { PROVIDER_ORDER, getProviderBaseUrl } from "./providers";

describe("provider addresses", () => {
  it("uses the built-in default when no address is typed", () => {
    expect(getProviderBaseUrl("openai", "")).toBe("https://api.openai.com/v1");
    expect(getProviderBaseUrl("ollama", "")).toBe("http://localhost:11434");
    expect(getProviderBaseUrl("lmstudio", "")).toBe("http://localhost:1234/v1");
  });

  it("keeps the address the user typed, without trailing slashes", () => {
    expect(getProviderBaseUrl("openai", "http://127.0.0.1:8080/v1/")).toBe("http://127.0.0.1:8080/v1");
    expect(getProviderBaseUrl("ollama", "http://192.168.1.5:11434")).toBe("http://192.168.1.5:11434");
  });

  it("leaves the manual provider without a default endpoint", () => {
    expect(getProviderBaseUrl("manual", "")).toBe("");
  });

  it("does not list the app-managed local llama.cpp provider", () => {
    expect(PROVIDER_ORDER).not.toContain("local-llamacpp");
    expect(PROVIDER_ORDER).toContain("manual");
  });
});
