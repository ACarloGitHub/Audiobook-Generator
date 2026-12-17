import { describe, expect, it } from "vitest";
import { clampSplitRatio } from "./chat";

describe("assistant panes resize", () => {
  it("keeps the characters share inside the allowed range", () => {
    expect(clampSplitRatio(0.38)).toBe(0.38);
    expect(clampSplitRatio(0.05)).toBe(0.2);
    expect(clampSplitRatio(0.95)).toBe(0.8);
    expect(clampSplitRatio(Number.NaN)).toBeGreaterThan(0.2);
  });
});
