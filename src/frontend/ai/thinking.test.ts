import { describe, expect, it } from "vitest";
import {
  anthropicMaxTokens,
  extractAnthropicText,
  extractAnthropicThinking,
  thinkingRequestFields,
} from "./remote-providers";
import { ollamaThinkField } from "./ollama-provider";

describe("thinking options per provider", () => {
  it("maps the level to each provider's own fields", () => {
    expect(thinkingRequestFields("off", "openai")).toEqual({});
    expect(thinkingRequestFields("low", "openai")).toEqual({ reasoning_effort: "low" });
    expect(thinkingRequestFields("max", "openai")).toEqual({ reasoning_effort: "high" });

    expect(thinkingRequestFields("off", "deepseek")).toEqual({ thinking: { type: "disabled" } });
    expect(thinkingRequestFields("low", "deepseek")).toEqual({
      thinking: { type: "enabled" },
      reasoning_effort: "low",
    });
    expect(thinkingRequestFields("medium", "deepseek")).toEqual({
      thinking: { type: "enabled" },
      reasoning_effort: "high",
    });
    expect(thinkingRequestFields("max", "deepseek")).toEqual({
      thinking: { type: "enabled" },
      reasoning_effort: "max",
    });

    expect(thinkingRequestFields("off", "anthropic")).toEqual({});
    expect(thinkingRequestFields("medium", "anthropic")).toEqual({
      thinking: { type: "enabled", budget_tokens: 4096 },
    });
  });

  it("keeps Anthropic max_tokens above the thinking budget", () => {
    expect(anthropicMaxTokens("off")).toBe(4096);
    expect(anthropicMaxTokens("low")).toBeGreaterThan(1024);
    expect(anthropicMaxTokens("max")).toBeGreaterThan(16000);
  });

  it("reads the Anthropic answer even when a thinking block comes first", () => {
    const data = {
      content: [
        { type: "thinking", thinking: "Let me think." },
        { type: "text", text: "The answer " },
        { type: "text", text: "is 42." },
      ],
    };
    expect(extractAnthropicText(data)).toBe("The answer is 42.");
    expect(extractAnthropicThinking(data)).toBe("Let me think.");
  });

  it("maps the Ollama think field and omits it when off", () => {
    expect(ollamaThinkField("off")).toEqual({});
    expect(ollamaThinkField("low")).toEqual({ think: "low" });
    expect(ollamaThinkField("high")).toEqual({ think: "high" });
    expect(ollamaThinkField("max")).toEqual({ think: "high" });
  });
});
