//! ZONOS3-Mini engine (Zyphra) — the official native C++/ggml server.
//!
//! Why the HTTP server and not the command line tool: `zonos3-cli` accepts no
//! sampling options (only `--max`, `--seed`, `--greedy`), so the Configuration
//! panel could not expose the model's own parameters. `zonos3-server` accepts
//! every official parameter per request (see servers/api/openapi.yaml) and
//! keeps the model loaded across chunks, which matters for a whole book.
//!
//! Facts verified on 2026-12-02 (see engine_registry.json → engines.zonos3):
//!   * `speaker_mode` must be "embedding": the checkpoint default
//!     ("reference") needs zac-encoder.gguf + ssl-teacher.gguf (5.5 GB) that
//!     we deliberately do not ship.
//!   * Official voices ship their `.embedding.npy`, so a preset only needs the
//!     server's own speaker id (`GET /v2/speakers`).
//!   * A user reference clip is uploaded as base64 audio and encoded by
//!     `spk-encoder.gguf` (needs ffmpeg for mp3/ogg: we point ZONOS3_FFMPEG at
//!     the bundled ffmpeg).
//!   * The server applies the official soft limiter at -1 dBFS and writes
//!     44.1 kHz mono WAV.
//!   * No `gpu_guard` here: measured 2.7x realtime on a Ryzen 7 5800X, so this
//!     engine is allowed to run on the CPU (Carlo's decision, 2026-12-02).

pub mod plugin;

pub use plugin::{synthesize_book, ZonosPlugin};