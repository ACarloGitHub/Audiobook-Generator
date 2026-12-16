import type { PanelId, GenerationParam } from "./types";

export interface AppState {
  currentPanel: PanelId;
  selectedEngineId: string;
  selectedLanguage: string;
  selectedVoiceId: string;
  selectedSeparator: string;
  replaceGuillemets: boolean;
  chunkStrategy: "Word Count Approx" | "Character Limit";
  chunkMinWords: number;
  chunkMaxWords: number;
  chunkMaxChars: number;
  /** Engine's declared ceiling for Max Chars (null when the engine declares none). */
  chunkMaxCharsCeiling: number | null;
  chunkMaxCharsByLang: Record<string, number>;
  speed: number;
  referenceWavPath: string | null;
  referenceTranscript: string;
  referenceInfo: import("./types").ReferenceInfo | null;
  epubPath: string | null;
  audioBookTitle: string;
  deleteIntermediateChunks: boolean;
  selectedChapters: Set<string>;
  demoOutputPath: string | null;
  testOutputPath: string | null;
  generateOutputPath: string | null;
  // Last generated audio, so the players survive panel switches.
  demoAudioPath: string | null;
  testAudioPath: string | null;
  engineVoices: import("./types").VoiceDescriptor[];
  engineSupportedLanguages: string[];
  engineVoiceCloning: boolean;
  qwenInstruct: string;
  outeSpeakerJsonPath: string | null;
  voxMode: "design" | "clone" | "ultimate";
  voxVoiceDescription: string;
  engineGeneration: Record<string, GenerationParam>;
  // ZONOS3-Mini: device choice, whether the recording of the user is used
  // instead of an official voice, and the optional voice-design controls.
  zonosDevice: "auto" | "gpu" | "cpu";
  zonosUseReference: boolean;
  zonosSteerInstalled: boolean;
  zonosControls: import("./types").ZonosControlsUI | null;
  zonosSteer: Record<string, number>;
  // User-edited advanced parameter values, keyed by input id
  // (e.g. "vox-temperature"). Persisted across panel switches; without
  // this, edits were stored on the DOM element and lost on re-render.
  engineParamOverrides: Record<string, string>;
  progressLog: string;
  generationRunning: boolean;
}

export const state: AppState = {
  currentPanel: "generate",
  selectedEngineId: "Qwen3-TTS-12Hz-0.6B-CustomVoice",
  selectedLanguage: "Auto",
  selectedVoiceId: "Serena",
  selectedSeparator: ".",
  replaceGuillemets: false,
  chunkStrategy: "Character Limit",
  chunkMinWords: 100,
  chunkMaxWords: 500,
  chunkMaxChars: 800,
  chunkMaxCharsCeiling: null,
  chunkMaxCharsByLang: {},
  speed: 1.0,
  referenceWavPath: null,
  referenceTranscript: "",
  referenceInfo: null,
  epubPath: null,
  audioBookTitle: "",
  deleteIntermediateChunks: false,
  selectedChapters: new Set(),
  demoOutputPath: null,
  testOutputPath: null,
  generateOutputPath: null,
  demoAudioPath: null,
  testAudioPath: null,
  engineVoices: [],
  engineSupportedLanguages: [],
  engineVoiceCloning: false,
  qwenInstruct: "",
  outeSpeakerJsonPath: null,
  voxMode: "design",
  voxVoiceDescription: "A calm middle-aged male narrator with a deep voice",
  engineGeneration: {},
  zonosDevice: "auto",
  zonosUseReference: false,
  zonosSteerInstalled: false,
  zonosControls: null,
  zonosSteer: {},
  engineParamOverrides: {},
  progressLog: "",
  generationRunning: false,
};

export const SEPARATOR_OPTIONS = [
  { value: ".", label: "Standard Period (.)" },
  { value: "|", label: "Pipe (|)" },
  { value: ";", label: "Semicolon (;)" },
  { value: "<sil>", label: "Silence Tag (<sil>)" },
  { value: "[PAUSE]", label: "Pause Tag ([PAUSE])" },
  { value: "_", label: "Underscore (_)" },
];

export const PANEL_TITLES: Record<PanelId, string> = {
  configuration: "Configuration",
  epub: "EPUB & Options",
  generate: "Generate",
  recovery: "Error Recovery",
  history: "History",
  demo: "Demo & Test",
  models: "Models",
  agents: "AI Agents",
  assistant: "Assistant",
  aurawrite: "AuraWrite",
};

export const NAV_ITEMS: { id: PanelId; label: string }[] = [
  { id: "configuration", label: "Configuration" },
  { id: "epub", label: "EPUB & Options" },
  { id: "generate", label: "Generate" },
  { id: "recovery", label: "Error Recovery" },
  { id: "demo", label: "Demo & Test" },
  { id: "models", label: "Models" },
  { id: "agents", label: "AI Agents" },
  { id: "assistant", label: "Assistant" },
  { id: "history", label: "History" },
  { id: "aurawrite", label: "AuraWrite" },
];