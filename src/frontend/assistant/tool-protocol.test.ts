import { describe, expect, it } from "vitest";
import {
    buildToolInstructions,
    capToolResult,
    parseToolCalls,
    rebuildReply,
} from "./tool-protocol";

describe("assistant tool protocol", () => {
    it("lists every tool with its schema in the instructions", () => {
        const text = buildToolInstructions([
            { name: "cast", description: "Who speaks", inputSchema: { type: "object", properties: { action: { type: "string" } } } },
            { name: "book", description: "Read the book", inputSchema: { type: "object" } },
        ]);
        expect(text).toContain("<tool name=\"NAME\">");
        expect(text).toContain("- cast: Who speaks");
        expect(text).toContain("\"action\":{\"type\":\"string\"}");
        expect(text).toContain("- book: Read the book");
        expect(buildToolInstructions([])).toBe("");
    });

    it("pulls a tool call out of a reply and keeps the text", () => {
        const reply = 'Let me look.\n<tool name="book">{"action":"chapters","dir":"Canto"}</tool>';
        const { calls, text } = parseToolCalls(reply);
        expect(calls).toEqual([{ name: "book", args: { action: "chapters", dir: "Canto" } }]);
        expect(text).toBe("Let me look.");
    });

    it("finds several calls and reports broken JSON instead of dropping it", () => {
        const reply =
            '<tool name="cast">{"action":"show"}</tool>\n<tool name="book">{"action": }</tool>';
        const { calls } = parseToolCalls(reply);
        expect(calls.length).toBe(2);
        expect(calls[0]).toEqual({ name: "cast", args: { action: "show" } });
        expect(calls[1].name).toBe("book");
        expect(String(calls[1].args.__parse_error)).toContain("\"action\":");
    });

    it("a plain reply has no tool calls", () => {
        const { calls, text } = parseToolCalls("Just prose, no tools.");
        expect(calls).toEqual([]);
        expect(text).toBe("Just prose, no tools.");
    });

    it("rebuilds the history reply with its tool blocks", () => {
        const rebuilt = rebuildReply("Let me look.", [{ name: "book", args: { action: "chapters" } }]);
        expect(rebuilt).toContain("Let me look.");
        expect(rebuilt).toContain('<tool name="book">{"action":"chapters"}</tool>');
    });

    it("caps a huge tool result with a note", () => {
        const capped = capToolResult("x".repeat(100), 20);
        expect(capped.startsWith("x".repeat(20))).toBe(true);
        expect(capped).toContain("truncated");
    });
});
