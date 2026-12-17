/**
 * Assistant panel — the future chat panel.
 *
 * For now it holds one collapsible block, "Preferences — model connection":
 * provider, address (optional; empty means the provider's own address), API
 * key (filled from the encrypted store, masked, saved on change), model (typed
 * or picked from the service's list), context window when the service reports
 * it, and a Test button that answers in plain words. The chat will live in this
 * same panel and the preferences block will start collapsed.
 */
import { escapeHtml } from "./helpers";
import type { BookInfo } from "./types";
import { attachChatListeners, renderCharactersPane, renderChatPane } from "./assistant/chat";
import {
  PROVIDER_DEFAULT_MODELS,
  PROVIDER_LABELS,
  PROVIDER_ORDER,
  THINKING_LEVELS,
  getProviderBaseUrl,
  type ProviderId,
  type ThinkingLevel,
} from "./ai/providers";
import {
  deleteApiKey,
  getCachedApiKey,
  hasCachedApiKey,
  loadProviderSettings,
  preloadApiKeys,
  saveApiKey,
  saveProviderSettings,
  testConnection,
} from "./ai/ai-client";
import { listModelsForProvider, type ModelInfo } from "./ai/model-listing";
import {
  MANUAL_PROVIDER,
  foldDraftIntoProfiles,
  getActiveManualProfile,
  getManualProfile,
  getManualProfiles,
  manualSecretName,
  storeManualProfiles,
  type ManualApiType,
} from "./ai/manual-providers";
import {
  formatContextNumber,
  getContextWindow,
  resolveContextWindowFromAPI,
  setCachedContextWindow,
} from "./ai/context-window";

const KEYED_PROVIDERS: string[] = [
  "openai",
  "anthropic",
  "deepseek",
  "openrouter",
  "minimax",
  "zai",
];

interface AssistantView {
  models: ModelInfo[];
  listMessage: string;
  testMessage: string;
  testOutcome: "" | "ok" | "error";
  contextMessage: string;
  keyMessage: string;
  prefsOpen: boolean;
}

const view: AssistantView = {
  models: [],
  listMessage: "",
  testMessage: "",
  testOutcome: "",
  contextMessage: "",
  keyMessage: "",
  prefsOpen: false,
};

function providerOptions(selected: string): string {
  return PROVIDER_ORDER.map(
    (p) =>
      `<option value="${escapeHtml(p)}"${p === selected ? " selected" : ""}>${escapeHtml(
        PROVIDER_LABELS[p] || p,
      )}</option>`,
  ).join("");
}

function renderPreferencesCard(): string {
  const settings = loadProviderSettings();
  const provider = settings.provider;
  const isManual = provider === MANUAL_PROVIDER;
  const profiles = getManualProfiles();
  const active = getActiveManualProfile();
  const shownName = active?.name || "";
  const shownApiType: ManualApiType = active?.apiType || "openai";
  const shownBaseUrl = isManual ? (active?.baseUrl ?? "") : settings.baseUrl;
  const shownModel = isManual ? (active?.model ?? "") : settings.model;
  const defaultBase = isManual ? "" : getProviderBaseUrl(provider, "") || "";
  const keyNamespace = isManual
    ? active?.name
      ? manualSecretName(active.name)
      : ""
    : provider;
  const savedKey = keyNamespace ? getCachedApiKey(keyNamespace) : "";
  const datalistNames = profiles
    .map((p) => `<option value="${escapeHtml(p.name)}"></option>`)
    .join("");

  const thinkingOptions = THINKING_LEVELS.map(
    (t) =>
      `<option value="${escapeHtml(t.id)}"${settings.thinking === t.id ? " selected" : ""}>${escapeHtml(t.label)}</option>`,
  ).join("");
  const preserveThinking = settings.preserveThinking !== false;

  return `
    <details class="card" id="ai-prefs-details"${view.prefsOpen ? " open" : ""}>
      <summary class="prefs-summary">Preferences — model connection</summary>
      <p class="field-help">
        Connect an AI model for the Assistant. Use a cloud provider with an API key, or a local
        server (Ollama, LM Studio, or any OpenAI-compatible server) by address and port.
        Keys are stored encrypted on this computer.
      </p>

      <div class="field-row">
        <label class="field-label" for="ai-provider">Provider</label>
        <select class="select" id="ai-provider">${providerOptions(provider)}</select>
      </div>

      <div class="field-row" id="ai-manual-group" style="display: ${isManual ? "" : "none"}">
        <label class="field-label" for="ai-manual-name">Profile name</label>
        <input class="text-input" id="ai-manual-name" list="ai-manual-names" value="${escapeHtml(
          shownName,
        )}" placeholder="e.g. llama.cpp local" />
        <datalist id="ai-manual-names">${datalistNames}</datalist>
        <label class="field-label" for="ai-manual-api-type">API type</label>
        <select class="select" id="ai-manual-api-type">
          <option value="openai"${shownApiType === "openai" ? " selected" : ""}>OpenAI-compatible</option>
          <option value="anthropic"${shownApiType === "anthropic" ? " selected" : ""}>Anthropic</option>
        </select>
        <p class="field-help">Pick an existing profile name or type a new one.</p>
      </div>

      <div class="field-row">
        <label class="field-label" for="ai-base-url">Address (optional)</label>
        <input class="text-input" id="ai-base-url" value="${escapeHtml(shownBaseUrl)}"
          placeholder="${escapeHtml(defaultBase || "http://127.0.0.1:8080/v1")}" />
        <p class="field-help" id="ai-base-url-hint"></p>
      </div>

      <div class="field-row">
        <label class="field-label" for="ai-api-key">API key</label>
        <input class="text-input" id="ai-api-key" type="password" autocomplete="off"
          placeholder="Type a key to save it" value="${escapeHtml(savedKey)}" />
        <div class="btn-row">
          <button class="btn-secondary" id="ai-key-clear">Clear key</button>
        </div>
        <p class="field-help" id="ai-key-status"></p>
      </div>

      <div class="field-row">
        <label class="field-label" for="ai-model">Model</label>
        <div class="btn-row" style="margin-top: 0">
          <input class="text-input" id="ai-model" value="${escapeHtml(shownModel)}" placeholder="model name or id" />
          <button class="btn-secondary" id="ai-model-refresh" title="Load the model list from the service">↻</button>
        </div>
        <select class="select" id="ai-model-select" style="display: none; margin-top: 6px"></select>
        <p class="field-help" id="ai-model-status"></p>
        <p class="field-help" id="ai-context"></p>
      </div>

      <div class="field-row">
        <label class="field-label" for="ai-thinking-level">Thinking</label>
        <select class="select" id="ai-thinking-level">${thinkingOptions}</select>
        <p class="field-help">How hard the model should think before answering, in each provider's own terms (reasoning_effort; Anthropic budget; Ollama think). Off sends no thinking request.</p>
      </div>
      <div class="field-row">
        <label class="checkbox-row">
          <input type="checkbox" id="ai-preserve-thinking"${preserveThinking ? " checked" : ""} />
          <span>Preserve thinking between turns</span>
        </label>
        <p class="field-help">Pass the previous turns' reasoning back with the history (DeepSeek reasoning_content, Ollama history text).</p>
      </div>
    </details>
  `;
}

export function renderAssistant(bookInfo: BookInfo | null): string {
  return `<div class="assistant-split" id="assistant-split">
    <aside class="assistant-pane assistant-chars-pane" id="assistant-chars-pane">
      ${renderCharactersPane()}
    </aside>
    <div class="assistant-divider" id="assistant-divider" title="Drag to resize — double-click to reset"></div>
    <section class="assistant-pane assistant-chat-pane" id="assistant-chat-pane">
      ${renderChatPane(bookInfo)}
    </section>
  </div>
  <div class="assistant-preferences" id="assistant-preferences">
    ${renderPreferencesCard()}
  </div>`;
}

export function attachAssistantListeners(render: () => void): void {
  attachChatListeners(render);
  const providerEl = document.getElementById("ai-provider") as HTMLSelectElement | null;
  const baseUrlEl = document.getElementById("ai-base-url") as HTMLInputElement | null;
  const modelEl = document.getElementById("ai-model") as HTMLInputElement | null;
  if (!providerEl || !baseUrlEl || !modelEl) return;

  const detailsEl = document.getElementById("ai-prefs-details") as HTMLDetailsElement | null;
  const manualGroup = document.getElementById("ai-manual-group");
  const manualNameEl = document.getElementById("ai-manual-name") as HTMLInputElement | null;
  const manualTypeEl = document.getElementById("ai-manual-api-type") as HTMLSelectElement | null;
  const keyEl = document.getElementById("ai-api-key") as HTMLInputElement | null;
  const keyStatusEl = document.getElementById("ai-key-status");
  const baseUrlHintEl = document.getElementById("ai-base-url-hint");
  const modelSelectEl = document.getElementById("ai-model-select") as HTMLSelectElement | null;
  const listMessageEl = document.getElementById("ai-model-status");
  const contextEl = document.getElementById("ai-context");
  const testResultEl = document.getElementById("ai-test-result");
  const testBtn = document.getElementById("ai-test") as HTMLButtonElement | null;
  const refreshBtn = document.getElementById("ai-model-refresh") as HTMLButtonElement | null;
  const keyClearBtn = document.getElementById("ai-key-clear") as HTMLButtonElement | null;

  const currentProvider = (): ProviderId => providerEl.value as ProviderId;
  const isManual = (): boolean => currentProvider() === MANUAL_PROVIDER;

  detailsEl?.addEventListener("toggle", () => {
    view.prefsOpen = detailsEl.open;
  });

  const thinkingEl = document.getElementById("ai-thinking-level") as HTMLSelectElement | null;
  const preserveEl = document.getElementById("ai-preserve-thinking") as HTMLInputElement | null;

  function currentSettings() {
    const saved = loadProviderSettings();
    return {
      provider: currentProvider(),
      model: modelEl!.value.trim(),
      baseUrl: baseUrlEl!.value.trim(),
      thinking: (thinkingEl?.value as ThinkingLevel | undefined) ?? saved.thinking ?? "off",
      preserveThinking: preserveEl ? preserveEl.checked : saved.preserveThinking !== false,
    };
  }

  function keyNamespace(): string {
    if (isManual()) {
      const name = manualNameEl?.value.trim() || "";
      return name ? manualSecretName(name) : "";
    }
    return currentProvider();
  }

  /** Show the saved key of the current provider/profile in the masked field. */
  function refreshKeyField(): void {
    if (!keyEl) return;
    const ns = keyNamespace();
    keyEl.value = ns ? getCachedApiKey(ns) : "";
  }

  function syncManualProfile(): void {
    if (!isManual() || !manualNameEl || !manualTypeEl) return;
    const name = manualNameEl.value.trim();
    if (!name) return;
    const apiType: ManualApiType = manualTypeEl.value === "anthropic" ? "anthropic" : "openai";
    const { profiles, activeName } = foldDraftIntoProfiles({
      name,
      apiType,
      baseUrl: baseUrlEl!.value.trim(),
      model: modelEl!.value.trim(),
      contextSize: 0,
    });
    storeManualProfiles(profiles, activeName);
    paintManualNames(profiles.map((p) => p.name));
  }

  function persist(): void {
    if (isManual()) syncManualProfile();
    saveProviderSettings(currentSettings());
  }

  function paintManualNames(names: string[]): void {
    const list = document.getElementById("ai-manual-names");
    if (!list) return;
    list.innerHTML = names.map((n) => `<option value="${escapeHtml(n)}"></option>`).join("");
  }

  function paintBaseUrlHint(): void {
    if (!baseUrlHintEl) return;
    if (isManual()) {
      baseUrlHintEl.textContent =
        "Needed for a manual profile: the full address including the port and the version path when the service has one (e.g. http://127.0.0.1:8080/v1).";
      baseUrlEl!.placeholder = "http://127.0.0.1:8080/v1";
      return;
    }
    const def = getProviderBaseUrl(currentProvider(), "") || "";
    baseUrlHintEl.textContent = def
      ? `Optional. Leave empty for the provider's own address: ${def}`
      : "Optional.";
    baseUrlEl!.placeholder = def || "http://127.0.0.1:8080/v1";
  }

  function paintKeyStatus(): void {
    if (!keyStatusEl) return;
    if (view.keyMessage) {
      keyStatusEl.textContent = view.keyMessage;
      return;
    }
    const ns = keyNamespace();
    if (!ns) {
      keyStatusEl.textContent = "Type the profile name first: the key is stored under its name.";
      return;
    }
    if (hasCachedApiKey(ns)) {
      keyStatusEl.textContent = "A key is saved.";
      return;
    }
    keyStatusEl.textContent = KEYED_PROVIDERS.includes(currentProvider())
      ? "No key saved: this provider needs one."
      : "No key saved (usually not needed for a local server).";
  }

  function paintModels(): void {
    if (!modelSelectEl) return;
    if (view.models.length === 0) {
      modelSelectEl.style.display = "none";
      modelSelectEl.innerHTML = "";
      return;
    }
    modelSelectEl.innerHTML =
      `<option value="">Pick a model from the list…</option>` +
      view.models
        .map(
          (m) =>
            `<option value="${escapeHtml(m.id)}">${escapeHtml(m.displayName || m.id)}${
              m.contextLength ? ` — ${formatContextNumber(m.contextLength)}` : ""
            }</option>`,
        )
        .join("");
    modelSelectEl.style.display = "";
  }

  function paintListMessage(): void {
    if (listMessageEl) listMessageEl.textContent = view.listMessage;
  }

  async function refreshContext(): Promise<void> {
    if (!contextEl) return;
    const settings = currentSettings();
    const model = isManual() ? getActiveManualProfile()?.model || settings.model : settings.model;
    if (!model) {
      view.contextMessage = "";
      contextEl.textContent = "";
      return;
    }
    const provider = currentProvider();
    const baseUrl = getProviderBaseUrl(provider, settings.baseUrl);
    const key = getCachedApiKey(keyNamespace());
    const apiType: ManualApiType | undefined = isManual()
      ? ((manualTypeEl?.value as ManualApiType) || "openai")
      : undefined;
    let message = "";
    try {
      const fromApi = await resolveContextWindowFromAPI(provider, model, key, baseUrl, apiType);
      if (fromApi && fromApi > 0) {
        setCachedContextWindow(provider, model, fromApi);
        message = `Context window: ${formatContextNumber(fromApi)} tokens (reported by the service).`;
      }
    } catch {
      // unreachable service: fall through to the known table below
    }
    if (!message) {
      const entry = getContextWindow(provider, model);
      if (entry.source === "known" || entry.source === "configured" || entry.source === "api") {
        message = `Context window: ${formatContextNumber(entry.context)} tokens.`;
      }
    }
    view.contextMessage = message;
    contextEl.textContent = message;
  }

  function paintTest(): void {
    if (!testResultEl) return;
    testResultEl.textContent = view.testMessage;
    testResultEl.style.color =
      view.testOutcome === "ok" ? "var(--success)" : view.testOutcome === "error" ? "var(--danger)" : "";
  }

  function loadManualProfileIntoFields(profileName: string): void {
    const profile = getManualProfile(profileName);
    if (!profile) return;
    if (manualNameEl) manualNameEl.value = profile.name;
    if (manualTypeEl) manualTypeEl.value = profile.apiType;
    baseUrlEl!.value = profile.baseUrl;
    modelEl!.value = profile.model;
  }

  providerEl.addEventListener("change", () => {
    const manualNow = isManual();
    if (manualGroup) manualGroup.style.display = manualNow ? "" : "none";
    if (manualNow) {
      loadManualProfileIntoFields(getActiveManualProfile()?.name || "");
    } else {
      // A built-in provider starts from its own defaults; the address stays
      // optional and the field is left empty for the provider's own address.
      baseUrlEl.value = "";
      modelEl.value = PROVIDER_DEFAULT_MODELS[currentProvider()] || "";
    }
    view.models = [];
    view.listMessage = "";
    view.contextMessage = "";
    view.keyMessage = "";
    view.testMessage = "";
    view.testOutcome = "";
    paintModels();
    paintListMessage();
    paintTest();
    paintBaseUrlHint();
    refreshKeyField();
    paintKeyStatus();
    persist();
    void refreshContext();
  });

  thinkingEl?.addEventListener("change", () => {
    persist();
  });
  preserveEl?.addEventListener("change", () => {
    persist();
  });

  baseUrlEl.addEventListener("change", () => {
    persist();
    void refreshContext();
  });
  modelEl.addEventListener("change", () => {
    persist();
    void refreshContext();
  });

  manualNameEl?.addEventListener("change", () => {
    const name = manualNameEl.value.trim();
    if (name && getManualProfile(name)) loadManualProfileIntoFields(name);
    persist();
    view.keyMessage = "";
    refreshKeyField();
    paintKeyStatus();
    void refreshContext();
  });
  manualTypeEl?.addEventListener("change", () => {
    persist();
    void refreshContext();
  });

  // Typing a new key and leaving the field saves it; an empty field never
  // deletes a stored key (Clear key is the explicit gesture).
  keyEl?.addEventListener("change", () => {
    void (async () => {
      view.keyMessage = "";
      const value = keyEl.value.trim();
      if (!value) {
        paintKeyStatus();
        return;
      }
      const ns = keyNamespace();
      if (!ns) {
        view.keyMessage = "Name the profile first.";
        paintKeyStatus();
        return;
      }
      if (value === getCachedApiKey(ns)) {
        paintKeyStatus();
        return;
      }
      try {
        await saveApiKey(ns, value);
        view.keyMessage = "Key saved.";
      } catch (e) {
        view.keyMessage = `Could not save the key: ${e instanceof Error ? e.message : String(e)}`;
      }
      paintKeyStatus();
    })();
  });

  keyClearBtn?.addEventListener("click", () => {
    void (async () => {
      const ns = keyNamespace();
      if (!ns) return;
      await deleteApiKey(ns);
      if (keyEl) keyEl.value = "";
      view.keyMessage = "Key removed.";
      paintKeyStatus();
    })();
  });

  refreshBtn?.addEventListener("click", () => {
    void (async () => {
      persist();
      const settings = currentSettings();
      const provider = currentProvider();
      const baseUrl = getProviderBaseUrl(provider, settings.baseUrl);
      const key = getCachedApiKey(keyNamespace());
      const apiType: ManualApiType | undefined = isManual()
        ? ((manualTypeEl?.value as ManualApiType) || "openai")
        : undefined;
      if (refreshBtn) refreshBtn.disabled = true;
      view.listMessage = "Loading the model list…";
      paintListMessage();
      try {
        const list = await listModelsForProvider(provider, baseUrl, key, apiType);
        view.models = list;
        view.listMessage =
          list.length > 0
            ? `${list.length} model(s) found.`
            : "The service answered but listed no models: type the model name.";
        if (list.length > 0 && !modelEl.value.trim()) {
          modelEl.value = list[0].id;
          persist();
        }
      } catch (e) {
        view.models = [];
        view.listMessage = `Could not read the model list: ${
          e instanceof Error ? e.message : String(e)
        } — type the model name by hand.`;
      }
      paintModels();
      paintListMessage();
      if (refreshBtn) refreshBtn.disabled = false;
      void refreshContext();
    })();
  });

  modelSelectEl?.addEventListener("change", () => {
    if (!modelSelectEl.value) return;
    modelEl.value = modelSelectEl.value;
    persist();
    void refreshContext();
  });

  testBtn?.addEventListener("click", () => {
    void (async () => {
      persist();
      view.testMessage = "Testing…";
      view.testOutcome = "";
      paintTest();
      if (testBtn) testBtn.disabled = true;
      const result = await testConnection(currentSettings());
      view.testMessage = result.message;
      view.testOutcome = result.ok ? "ok" : "error";
      paintTest();
      if (testBtn) testBtn.disabled = false;
    })();
  });

  void preloadApiKeys().then(() => {
    // Fill the masked key field once the encrypted store has been read, unless
    // the person is already typing in it.
    if (keyEl && document.activeElement !== keyEl) refreshKeyField();
    paintKeyStatus();
    void refreshContext();
  });
  paintBaseUrlHint();
  paintKeyStatus();
  paintModels();
  paintListMessage();
  paintTest();
  if (contextEl) contextEl.textContent = view.contextMessage;
}
