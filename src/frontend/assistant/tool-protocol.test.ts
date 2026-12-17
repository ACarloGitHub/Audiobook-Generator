import { describe, expect, it } from "vitest";
import {
    buildToolInstructions,
    capToolResult,
    cleanReplyText,
    parseToolCalls,
    rebuildReply,
} from "./tool-protocol";

// The model's own special-token closers, written without a literal closing
// sequence: this is what leaked in the first real failure.
const CLOSE = "<" + "/";
const DSML = (word: string) => `${CLOSE}｜DSML｜ ${word}>`;

describe("assistant tool protocol", () => {
    it("writes tools in the compact form: description and parameter names, not the schema", () => {
        const text = buildToolInstructions([
            {
                name: "cast",
                description: "Who speaks, and how.",
                inputSchema: {
                    type: "object",
                    description: "this prose must not be dumped into the prompt",
                    properties: { action: { type: "string" }, dir: { type: "string" }, marks: { type: "array" } },
                },
            },
            { name: "book", description: "Read the book.", inputSchema: { type: "object", properties: { action: {} } } },
        ]);
        expect(text).toContain("- cast: Who speaks, and how. Params: action, dir, marks");
        expect(text).toContain("- book: Read the book. Params: action");
        expect(text).not.toContain("this prose must not be dumped");
        expect(text).toContain("=== PATTERNS");
        expect(text).toContain('{"action": "sheet"');
        expect(buildToolInstructions([])).toBe("");
    });

    it("pulls a tool call out of a reply and keeps the text", () => {
        const reply = 'Let me look.\n<tool name="book">{"action":"chapters","dir":"Canto"}</tool>';
        const { calls, text } = parseToolCalls(reply);
        expect(calls).toEqual([{ name: "book", args: { action: "chapters", dir: "Canto" } }]);
        expect(text).toBe("Let me look.");
    });

    it("finds the call even when the closing tag is replaced by leaked special tokens", () => {
        const reply =
            '<tool name="book">{"action":"load","path":"W:\\\\Documenti\\\\book.epub"}' +
            DSML("parameter") +
            DSML("invoke") +
            DSML("calls");
        const { calls, text } = parseToolCalls(reply);
        expect(calls).toEqual([{ name: "book", args: { action: "load", path: "W:\\Documenti\\book.epub" } }]);
        expect(text).toBe("");
    });

    it("removes the call from the visible text when the closing tag is missing entirely", () => {
        const reply = 'Loading the book.\n<tool name="book">{"action":"load","path":"a b.epub"}';
        const { calls, text } = parseToolCalls(reply);
        expect(calls.length).toBe(1);
        expect(text).toBe("Loading the book.");
    });

    it("finds several calls and reports broken JSON instead of dropping it", () => {
        const reply =
            '<tool name="cast">{"action":"show"}</tool>\n<tool name="book">{"action": }</tool>';
        const { calls } = parseToolCalls(reply);
        expect(calls.length).toBe(2);
        expect(calls[0]).toEqual({ name: "cast", args: { action: "show" } });
        expect(calls[1].name).toBe("book");
        expect(String(calls[1].args.__parse_error)).toContain('"action":');
    });

    it("reads braces inside strings without losing the end of the object", () => {
        const reply = '<tool name="cast">{"action":"add","marks":[{"quote":"a } brace"}]}</tool>';
        const { calls } = parseToolCalls(reply);
        expect(calls.length).toBe(1);
        expect((calls[0].args.marks as Array<{ quote: string }>)[0].quote).toBe("a } brace");
    });

    it("a plain reply has no tool calls", () => {
        const { calls, text } = parseToolCalls("Just prose, no tools.");
        expect(calls).toEqual([]);
        expect(text).toBe("Just prose, no tools.");
    });

    it("cleans stray closing tags and special tokens from visible text", () => {
        const dirty = `Done ${DSML("calls")} and leftover ` + CLOSE + "tool> here";
        const clean = cleanReplyText(dirty);
        expect(clean).toContain("Done");
        expect(clean).toContain("here");
        expect(clean).not.toContain("DSML");
        expect(clean).not.toContain("tool>");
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

    const V = String.fromCharCode(0xff5c);
    const tok = (body: string): string => {
        const closing = body.startsWith("/");
        const name = closing ? body.slice(1) : body;
        const [word, ...rest] = name.split(" ");
        return "<" + (closing ? "/" : "") + V + "DSML" + V + " " + word + (rest.length ? " " + rest.join(" ") : "") + ">";
    };

    it("reads the model's native invoke form as a call and hides its tokens", () => {
        const reply =
            "Leggo il capitolo.\n" +
            tok('invoke name="book"') +
            tok('parameter name="input"') +
            '{"action":"text","chapter":"Capitolo 1"}' +
            tok("/parameter") +
            tok("/invoke") +
            tok("/calls");
        const { calls, text } = parseToolCalls(reply);
        expect(calls).toEqual([{ name: "book", args: { action: "text", chapter: "Capitolo 1" } }]);
        expect(text).toBe("Leggo il capitolo.");
    });

    it("keeps both forms, in the order they appear", () => {
        const reply =
            '<tool name="cast">{"action":"show"}</tool>\n' +
            tok('invoke name="book"') +
            '{"action":"chapters"}' +
            tok("/invoke") +
            tok("/calls");
        const { calls, text } = parseToolCalls(reply);
        expect(calls.map((c) => c.name)).toEqual(["cast", "book"]);
        expect(text).toBe("");
    });

    it("a lone native marker with no JSON is removed and produces no call", () => {
        const { calls, text } = parseToolCalls(`Fatto.\n${tok("/calls")}`);
        expect(calls).toEqual([]);
        expect(text).toBe("Fatto.");
    });

    it("reads the parameter-token form of an invoke as a call", () => {
        const openParam = (name: string, attrs = ""): string =>
            "<" + V + "DSML" + V + " parameter name=\"" + name + "\"" + attrs + ">";
        const reply =
            "Devo vedere le voci.\n" +
            tok('invoke name="configure"') +
            "\n" +
            openParam("action", ' string="true"') +
            "list_voices" +
            tok("/parameter") +
            "\n" +
            openParam("engine", ' string="true"') +
            "ZONOS3-Mini" +
            tok("/parameter") +
            "\n" +
            tok("/invoke") +
            "\n" +
            tok("/calls");
        const { calls, text } = parseToolCalls(reply);
        expect(calls).toEqual([{ name: "configure", args: { action: "list_voices", engine: "ZONOS3-Mini" } }]);
        expect(text).toBe("Devo vedere le voci.");
    });

    it("removes bogus tag closers such as tool parameter and tool invocation", () => {
        const close = "<" + "/";
        const dirty = `Fatto.\n${close}tool parameter>\n${close}tool invocation>`;
        expect(cleanReplyText(dirty)).toBe("Fatto.");
    });
});
