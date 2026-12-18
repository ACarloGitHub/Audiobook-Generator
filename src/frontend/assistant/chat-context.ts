import { getContextWindow } from "../ai/context-window";

/** Context usage of the conversation: provider count if known, estimate otherwise. */
export interface ContextStats {
    used: number;
    window: number;
    ratio: number;
    warn: boolean;
    danger: boolean;
}

export const CTX_WARN = 0.7;
export const CTX_DANGER = 0.85;

export function computeContextStats(
    provider: string,
    model: string,
    usedOverride: number,
    estimated: number,
): ContextStats | null {
    if (!model) return null;
    const entry = getContextWindow(provider, model);
    const used = usedOverride > 0 ? usedOverride : estimated;
    const contextWindow = entry.context;
    if (!contextWindow || contextWindow <= 0) {
        return { used, window: 0, ratio: 0, warn: false, danger: false };
    }
    const ratio = used / contextWindow;
    return {
        used,
        window: contextWindow,
        ratio,
        warn: ratio >= CTX_WARN,
        danger: ratio >= CTX_DANGER,
    };
}
