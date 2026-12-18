const SPLIT_KEY = "abg-assistant-split";
const SPLIT_DEFAULT = 0.38;
const SPLIT_MIN = 0.2;
const SPLIT_MAX = 0.8;

/** Clamp the characters pane share of the width. */
export function clampSplitRatio(ratio: number): number {
    if (!Number.isFinite(ratio)) return SPLIT_DEFAULT;
    return Math.min(SPLIT_MAX, Math.max(SPLIT_MIN, ratio));
}

function loadSplitRatio(): number {
    try {
        const raw = localStorage.getItem(SPLIT_KEY);
        if (raw !== null) return clampSplitRatio(Number(raw));
    } catch {
        // storage unavailable: default
    }
    return SPLIT_DEFAULT;
}

function saveSplitRatio(ratio: number): void {
    try {
        localStorage.setItem(SPLIT_KEY, String(ratio));
    } catch {
        // ignored
    }
}

function applySplitRatio(ratio: number): void {
    const chars = document.getElementById("assistant-chars-pane");
    const chat = document.getElementById("assistant-chat-pane");
    if (chars) chars.style.flexGrow = String(ratio);
    if (chat) chat.style.flexGrow = String(1 - ratio);
}

export function attachDivider(render: () => void): void {
    applySplitRatio(loadSplitRatio());
    const divider = document.getElementById("assistant-divider");
    const split = document.getElementById("assistant-split");
    if (!divider || !split) return;
    let dragging = false;
    const setFromClientX = (clientX: number): number => {
        const rect = split.getBoundingClientRect();
        if (rect.width <= 0) return SPLIT_DEFAULT;
        const ratio = clampSplitRatio((clientX - rect.left) / rect.width);
        applySplitRatio(ratio);
        return ratio;
    };
    divider.addEventListener("pointerdown", (e) => {
        dragging = true;
        divider.setPointerCapture(e.pointerId);
        divider.classList.add("assistant-divider-active");
        e.preventDefault();
    });
    divider.addEventListener("pointermove", (e) => {
        if (!dragging) return;
        setFromClientX(e.clientX);
    });
    const endDrag = (e: PointerEvent): void => {
        if (!dragging) return;
        dragging = false;
        divider.classList.remove("assistant-divider-active");
        const ratio = setFromClientX(e.clientX);
        saveSplitRatio(ratio);
        render();
    };
    divider.addEventListener("pointerup", endDrag);
    divider.addEventListener("pointercancel", () => {
        dragging = false;
        divider.classList.remove("assistant-divider-active");
    });
    divider.addEventListener("dblclick", () => {
        applySplitRatio(SPLIT_DEFAULT);
        saveSplitRatio(SPLIT_DEFAULT);
        render();
    });
}
