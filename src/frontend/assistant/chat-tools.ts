import type { ToolDefinition } from "./tool-protocol";

const WEB_SEARCH_KEY = "abg-assistant-web-search";

export const WEB_QUERY_TOOL: ToolDefinition = {
    name: "web_query",
    description:
        "Professional web sources first. action=wikipedia: search Wikipedia in the book's language and read the article (optional title); " +
        "action=search: DuckDuckGo, optional site (e.g. it.wikipedia.org) and limit, preferred encyclopedic sources come first; " +
        "action=fetch: read a URL as text. Use Wikipedia and encyclopedic/publisher sources; never rely on homework sites. " +
        "Only the query and the address read leave this computer.",
    inputSchema: {
        type: "object",
        properties: {
            action: { type: "string", enum: ["wikipedia", "search", "fetch"] },
            query: { type: "string" },
            url: { type: "string" },
            limit: { type: "number" },
            site: { type: "string" },
            title: { type: "string" },
            language: { type: "string" },
        },
        required: ["action"],
    },
};

/** What the executable lacks compared to the app, or null when it is current. */
export function cliOutdatedReason(tools: ToolDefinition[] | null): string | null {
    if (!tools) return null;
    const actions = (name: string): string[] => {
        const tool = tools.find((t) => t.name === name);
        const props = (
            tool?.inputSchema as { properties?: Record<string, { enum?: string[] }> } | undefined
        )?.properties;
        return props?.action?.enum ?? [];
    };
    const missing: string[] = [];
    if (!actions("configure").includes("set_library")) missing.push("configure set_library");
    if (!actions("book").includes("register")) missing.push("book register");
    if (!actions("cast").includes("sheet")) missing.push("cast sheet");
    if (!actions("cast").includes("candidates")) missing.push("cast candidates");
    return missing.length > 0 ? missing.join(", ") : null;
}

export function webSearchEnabled(): boolean {
    try {
        return localStorage.getItem(WEB_SEARCH_KEY) === "1";
    } catch {
        return false;
    }
}

export function setWebSearch(on: boolean): void {
    try {
        localStorage.setItem(WEB_SEARCH_KEY, on ? "1" : "0");
    } catch {
        // storage unavailable: the switch still works for this session
    }
}
