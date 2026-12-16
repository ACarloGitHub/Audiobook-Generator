export type PanelId =
  | "configuration"
  | "epub"
  | "generate"
  | "recovery"
  | "history"
  | "demo"
  | "models"
  | "agents"
  | "assistant"
  | "aurawrite";

export interface EngineInfo {
  id: string;
  display_name: string;
  format: "ONNX" | "GGUF" | "Safetensors";
  voice_cloning: boolean;
  hardware: string[];
  license: string;
  languages: string[];
  installed: boolean;
  size_mb: number;
  voices?: VoiceDescriptor[];
}

export interface EngineStatus {
  active_engine: string | null;
  active_model: string | null;
  vram_bytes: number | null;
  loaded_at: string | null;
  engines: EngineInfo[];
  hardware: HardwareSummary;
}

export interface HardwareSummary {
  os: string;
  arch: string;
  gpus: GpuInfo[];
}

export interface GpuInfo {
  vendor: string;
  model: string;
  vram_bytes: number;
  backend: string;
}

export interface VoiceDescriptor {
  id: string;
  display_name: string;
  language: string;
}

export interface EngineDefaults {
  engine_id: string;
  chunk_strategy: string;
  chunk_min_words: number | null;
  chunk_max_words: number | null;
  chunk_max_chars: number;
  chunk_max_chars_ceiling?: number | null;
  chunk_max_chars_by_lang: Record<string, number>;
  separator: string;
  replace_guillemets: boolean;
  voice_cloning: boolean;
  needs_reference_transcript: boolean;
  supported_languages: string[];
  voices: VoiceDescriptor[];
  generation: Record<string, GenerationParam>;
}

export interface GenerationParam {
  type: "float" | "int" | "string" | "bool" | "file";
  default: number | string | boolean | null;
  min?: number;
  max?: number;
  step?: number;
  description?: string;
  cli_flag?: string;
  options?: string[];
  required?: boolean;
}

export interface ChapterSummary {
  title: string;
  char_count: number;
}

export interface BookInfo {
  title: string;
  /** English language label resolved from the document metadata. */
  language?: string | null;
  chapters: ChapterSummary[];
}

/** Result of `inspect_reference_audio`. */
export interface ReferenceInfo {
  duration_seconds: number;
  sample_rate: number;
  channels: number;
  peak: number;
  longest_silence_seconds: number;
  silence_ratio: number;
}

export interface BookErrorSummary {
  book_title: string;
  book_dir: string;
  chapters_with_errors: ChapterErrorSummary[];
}

export interface ChapterErrorSummary {
  title: string;
  failed_chunks: number;
  total_chunks: number;
  needs_merge: boolean;
}

export interface FailedChunkInfo {
  chapter: string;
  chunk_index: number;
  text: string;
  error: string;
}

// A job from the persistent history (jobs_history.json), as serialized by
// the Rust backend (snake_case field names).
export interface HistoryJobView {
  id: string;
  aurawrite_book_id: string | null;
  title: string;
  source_document: string | null;
  book_dir: string;
  engine_id: string | null;
  voice: string | null;
  language: string | null;
  reference_audio: string | null;
  reference_transcript: string | null;
  params: Record<string, string>;
  converted_chapters: string[];
  chapter_titles: string[];
  created_at: string | null;
  updated_at: string | null;
  completed_at: string | null;
  dir_exists: boolean;
  status: "missing" | "completed" | "in_progress";
  converted_count: number;
  total_count: number;
}

export interface ModelListEntry {
  name: string;
  engine_id: string;
  format: string;
  license: string;
  size_mb: number;
  installed: boolean;
  essential_present: boolean;
  dest: string;
  supported: boolean;
  note: string | null;
}

/** One delivery control declared by the ZONOS3-Mini voice-design bundle. */
export interface ZonosControl {
  id: string;
  group: string;
  label: string;
  type: "bipolar" | "unipolar";
  poles?: string[];
  range?: [number, number];
  safe?: [number, number];
  spannable?: boolean;
}

export interface ZonosControlGroup {
  id: string;
  label: string;
  hue?: string;
}

/** `ui` block of GET /v2/controls, shown verbatim (labels in English). */
export interface ZonosControlsUI {
  groups: ZonosControlGroup[];
  controls: ZonosControl[];
  accents?: unknown[];
  presets?: unknown[];
}
