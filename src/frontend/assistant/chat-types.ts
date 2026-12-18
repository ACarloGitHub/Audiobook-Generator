import type { ToolCall } from "./tool-protocol";

export interface ChatEntry {
    role: "user" | "assistant" | "tool" | "notice";
    content: string;
    toolName?: string;
    toolCalls?: ToolCall[];
    /** Reasoning the model returned with its reply, shown in a collapsible block. */
    thinking?: string;
    /** True when a tool entry carries an error instead of a result. */
    isError?: boolean;
}

export interface SessionSummary {
    id: string;
    title: string;
    created_at: number;
    updated_at: number;
    closed: boolean;
}

export interface SessionFile {
    version: number;
    title: string;
    created_at: number;
    updated_at: number;
    closed: boolean;
    last_input_tokens: number;
    messages: ChatEntry[];
}

