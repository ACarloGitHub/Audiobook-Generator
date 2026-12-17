import { describe, expect, it } from "vitest";

// Node test environment: a tiny localStorage so the context-window cache works.
if (typeof (globalThis as { localStorage?: unknown }).localStorage === "undefined") {
    const store = new Map<string, string>();
    (globalThis as { localStorage?: unknown }).localStorage = {
        getItem: (k: string) => store.get(k) ?? null,
        setItem: (k: string, v: string) => { store.set(k, String(v)); },
        removeItem: (k: string) => { store.delete(k); },
        clear: () => { store.clear(); },
    };
}

import { clampSplitRatio, computeContextStats, CTX_DANGER, CTX_WARN } from "./chat";
import { getContextWindow } from "../ai/context-window";

describe("assistant panes resize", () => {
  it("keeps the characters share inside the allowed range", () => {
    expect(clampSplitRatio(0.38)).toBe(0.38);
    expect(clampSplitRatio(0.05)).toBe(0.2);
    expect(clampSplitRatio(0.95)).toBe(0.8);
    expect(clampSplitRatio(Number.NaN)).toBeGreaterThan(0.2);
  });
});

describe("assistant context counter", () => {
  it("prefers the provider count over the estimate", () => {
    const stats = computeContextStats("openai", "gpt-4o", 1000, 50000);
    expect(stats?.used).toBe(1000);
    const estimated = computeContextStats("openai", "gpt-4o", 0, 50000);
    expect(estimated?.used).toBe(50000);
  });

  it("raises the warning at 70% and the strong warning at 85%", () => {
    const context = getContextWindow("openai", "gpt-4o").context;
    expect(context).toBeGreaterThan(0);
    const below = computeContextStats("openai", "gpt-4o", Math.floor(context * (CTX_WARN - 0.05)), 0);
    expect(below?.warn).toBe(false);
    expect(below?.danger).toBe(false);
    const warning = computeContextStats("openai", "gpt-4o", Math.ceil(context * CTX_WARN), 0);
    expect(warning?.warn).toBe(true);
    expect(warning?.danger).toBe(false);
    const danger = computeContextStats("openai", "gpt-4o", Math.ceil(context * CTX_DANGER), 0);
    expect(danger?.danger).toBe(true);
  });

  it("returns nothing without a model", () => {
    expect(computeContextStats("openai", "", 1000, 1000)).toBeNull();
  });
});

import { cliOutdatedReason } from "./chat";

describe("stale abg-cli detection", () => {
    it("has nothing to report when every new action is present", () => {
        const tools = [
            { name: "configure", inputSchema: { properties: { action: { enum: ["set", "set_library"] } } } },
            { name: "book", inputSchema: { properties: { action: { enum: ["load", "register"] } } } },
            { name: "cast", inputSchema: { properties: { action: { enum: ["set", "sheet", "candidates"] } } } },
        ];
        expect(cliOutdatedReason(tools)).toBeNull();
    });

    it("names the missing actions of an old executable", () => {
        const tools = [
            { name: "configure", inputSchema: { properties: { action: { enum: ["set"] } } } },
            { name: "book", inputSchema: { properties: { action: { enum: ["load"] } } } },
            { name: "cast", inputSchema: { properties: { action: { enum: ["set", "add"] } } } },
        ];
        const reason = cliOutdatedReason(tools);
        expect(reason).toContain("configure set_library");
        expect(reason).toContain("book register");
        expect(reason).toContain("cast sheet");
        expect(reason).toContain("cast candidates");
    });
});
