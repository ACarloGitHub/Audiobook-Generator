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
  /** Output folder of the loaded book (where cast/ lives), relative or absolute. */
  bookDir: string | null;
  /** The character list of the loaded book, read from its cast folder. */
  bookCast: CastView | null;
  /** Character being edited in Configuration (null = the book defaults). */
  selectedCastId: string | null;
  /** Book-default voice settings stashed while a character is edited. */
  castSessionStash: VoiceSettingsSnapshot | null;
  /** Settings of the character when it was loaded: the draft is dirty when
   *  the current settings differ from this baseline. */
  castDraftBaseline: CastSettings | null;
  /** Short notes for the Assistant chat (e.g. a character saved here). */
  assistantNotices: string[];
  /** Character to open in Configuration (set by the character panel shortcut). */
  pendingCastEdit: string | null;
  /** Library folder chosen by the user (books + voices), null until chosen. */
  libraryDir: string | null;
  /** Reusable voice archive (toolbox) shown in the Characters panel. */
  voiceArchive: { folder: string; voices: VoiceArchiveEntry[] } | null;
}

export interface CastDirectionView {
  controls?: Record<string, number> | null;
  accents?: Record<string, number> | null;
  instruct?: string | null;
}

export interface CastCandidateView {
  id: string;
  engine?: string | null;
  voice?: string | null;
  voice_ref?: string | null;
  reference_audio?: string | null;
  file?: string | null;
  note?: string | null;
  measures?: {
    seconds?: number | null;
    chars_per_second?: number | null;
    level_dbfs?: number | null;
    median_f0_hz?: number | null;
  } | null;
  created_at?: string | null;
}

export interface CastCharacterView {
  id: string;
  name?: string | null;
  engine?: string | null;
  language?: string | null;
  params?: Record<string, string> | null;
  voice_ref?: string | null;
  voice?: string | null;
  reference_audio?: string | null;
  direction?: CastDirectionView | null;
  color?: string | null;
  role?: string | null;
  description?: string | null;
  notes?: string | null;
  voice_set_by?: string | null;
  candidates?: CastCandidateView[] | null;
}

export interface VoiceArchiveEntry {
  id: string;
  name: string;
  description?: string | null;
  engine_id?: string | null;
  language?: string | null;
  voice?: string | null;
  reference_audio?: string | null;
}

export interface CastView {
  exists: boolean;
  book_dir?: string;
  default_speaker?: string | null;
  cast: CastCharacterView[];
  reading?: { chapter?: string | null; note?: string | null } | null;
  coverage?: { chapter: string; marks: number }[];
}

/** One character's voice settings, the unit Configuration writes on Save. */
export interface CastSettings {
  engine: string;
  voice: string | null;
  language: string | null;
  reference_audio: string | null;
  params: Record<string, string>;
  direction: CastDirectionView | null;
}

/** Voice-related fields of the Configuration panel, for stash/restore. */
export interface VoiceSettingsSnapshot {
  selectedEngineId: string;
  selectedLanguage: string;
  selectedVoiceId: string;
  referenceWavPath: string | null;
  referenceTranscript: string;
  referenceInfo: import("./types").ReferenceInfo | null;
  qwenInstruct: string;
  outeSpeakerJsonPath: string | null;
  voxMode: "design" | "clone" | "ultimate";
  voxVoiceDescription: string;
  zonosDevice: "auto" | "gpu" | "cpu";
  zonosUseReference: boolean;
  zonosControls: import("./types").ZonosControlsUI | null;
  zonosSteer: Record<string, number>;
  zonosSteerInstalled: boolean;
  engineVoices: import("./types").VoiceDescriptor[];
  engineSupportedLanguages: string[];
  engineVoiceCloning: boolean;
  engineGeneration: Record<string, GenerationParam>;
  engineParamOverrides: Record<string, string>;
  chunkStrategy: "Word Count Approx" | "Character Limit";
  chunkMinWords: number;
  chunkMaxWords: number;
  chunkMaxChars: number;
  chunkMaxCharsCeiling: number | null;
  chunkMaxCharsByLang: Record<string, number>;
  selectedSeparator: string;
  replaceGuillemets: boolean;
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
  bookDir: null,
  bookCast: null,
  selectedCastId: null,
  castSessionStash: null,
  castDraftBaseline: null,
  assistantNotices: [],
  pendingCastEdit: null,
  libraryDir: null,
  voiceArchive: null,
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
  { id: "assistant", label: "Assistant" },
  { id: "models", label: "Models" },
  { id: "agents", label: "AI Agents" },
  { id: "history", label: "History" },
  { id: "aurawrite", label: "AuraWrite" },
];