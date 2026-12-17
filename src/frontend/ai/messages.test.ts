import { describe, expect, it } from "vitest";
import {
  buildAnthropicMessages,
  buildOpenAICompatibleMessages,
  buildSystemPrompt,
} from "./remote-providers";
import { DEFAULT_SYSTEM_PROMPT } from "./providers";

describe("message building", () => {
  it("puts the system prompt first, then the history, then the user prompt", () => {
    const messages = buildOpenAICompatibleMessages("Now", {
      systemPrompt: "You are the guide.",
      messageHistory: [
        { role: "user", content: "Hi" },
        { role: "assistant", content: "Hello" },
      ],
    });
    expect(messages.map((m) => m.role)).toEqual(["system", "user", "assistant", "user"]);
    expect(messages[0].content).toBe("You are the guide.");
    expect(messages[3].content).toBe("Now");
  });

  it("falls back to the default instructions when none are given", () => {
    expect(buildSystemPrompt({})).toBe(DEFAULT_SYSTEM_PROMPT);
    const messages = buildOpenAICompatibleMessages("Hello");
    expect(messages[0].content).toBe(DEFAULT_SYSTEM_PROMPT);
  });

  it("keeps only user and assistant turns for the Anthropic dialect", () => {
    const messages = buildAnthropicMessages("Now", {
      systemPrompt: "Guide",
      messageHistory: [
        { role: "system", content: "ignored here" },
        { role: "user", content: "Hi" },
        { role: "assistant", content: "Hello" },
      ],
    });
    expect(messages.map((m) => m.role)).toEqual(["user", "assistant", "user"]);
  });
});

describe("preserve thinking", () => {
  it("passes the previous reasoning back as reasoning_content only when the switch is on", () => {
    const context = {
      systemPrompt: "Guide",
      preserveThinking: true,
      messageHistory: [
        { role: "user" as const, content: "Hi" },
        { role: "assistant" as const, content: "Hello", thinking: "I should greet." },
      ],
    };
    const kept = buildOpenAICompatibleMessages("Next", context);
    const assistant = kept.find((m) => m.role === "assistant");
    expect(assistant?.reasoning_content).toBe("I should greet.");

    const dropped = buildOpenAICompatibleMessages("Next", { ...context, preserveThinking: false });
    const assistantDropped = dropped.find((m) => m.role === "assistant");
    expect(assistantDropped?.reasoning_content).toBeUndefined();
  });
});
