//! One place that runs a book synthesis for an engine, shared by the app
//! command and the CLI worker.
//!
//! The caller prepares the request and the progress callback; the dispatch
//! to the mixed-engine run, to the engine's own book loop or to an error
//! lives here only.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{bail, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Qwen3Tts,
    VoxCpm2,
    OuteTts,
    Audio8,
    Zonos3,
}

/// Which engine family a book is generated with, from the engine id.
pub fn engine_kind(engine_id: &str) -> Option<EngineKind> {
    if engine_id.starts_with("Qwen3-TTS") {
        Some(EngineKind::Qwen3Tts)
    } else if engine_id.starts_with("VoxCPM2") {
        Some(EngineKind::VoxCpm2)
    } else if engine_id.starts_with("OuteTTS") {
        Some(EngineKind::OuteTts)
    } else if engine_id.starts_with("Audio8") {
        Some(EngineKind::Audio8)
    } else if engine_id.starts_with("ZONOS3") {
        Some(EngineKind::Zonos3)
    } else {
        None
    }
}

/// Everything needed to synthesize one book with one engine.
pub struct BookSynthesis<'a> {
    pub engine: &'a str,
    pub epub_path: &'a Path,
    pub output_dir: &'a Path,
    pub max_words: usize,
    pub max_chars: usize,
    pub ffmpeg: Option<&'a Path>,
    pub voice: Option<&'a str>,
    pub language: Option<&'a str>,
    pub reference_audio: Option<&'a str>,
    pub extra: &'a HashMap<String, String>,
    pub only: Option<&'a [String]>,
}

/// Run the book synthesis for the request's engine. A cast that names engines
/// other than the book engine goes through the mixed-engine run; otherwise
/// each engine family has its own book loop and argument order.
pub fn synthesize_book(
    request: &BookSynthesis<'_>,
    progress: Option<Box<dyn FnMut(&str) + Send>>,
) -> Result<usize> {
    if crate::direction::cast_uses_other_engine(request.output_dir, request.engine) {
        let make = |id: &str| crate::plugin_manager::plugin_for_engine(id);
        return crate::book_run::synthesize_book(crate::book_run::MixedRun {
            epub_path: request.epub_path,
            output_dir: request.output_dir,
            max_words: request.max_words,
            max_chars: request.max_chars,
            ffmpeg: request.ffmpeg,
            book_engine: request.engine,
            voice: request.voice,
            language: request.language,
            reference_audio: request.reference_audio,
            extra: request.extra,
            only: request.only,
            progress,
            make_plugin: &make,
        });
    }
    let kind = match engine_kind(request.engine) {
        Some(kind) => kind,
        None => bail!("engine '{}' does not support book generation", request.engine),
    };
    let storage = crate::config::paths::storage_dir();
    match kind {
        EngineKind::Qwen3Tts => {
            let paths = crate::plugin_manager::QwenPaths::from_app_data(&storage);
            let plugin = crate::plugins::qwen3tts::QwenPlugin::new(paths, request.engine);
            crate::plugins::qwen3tts::synthesize_book(
                &plugin,
                request.epub_path,
                request.output_dir,
                request.max_words,
                request.max_chars,
                request.ffmpeg,
                request.voice,
                request.language,
                request.reference_audio,
                request.only,
                request.extra,
                progress,
            )
        }
        EngineKind::VoxCpm2 => {
            let paths = crate::plugin_manager::VoxCpm2Paths::from_app_data(&storage);
            let plugin = crate::plugins::voxcpm2::VoxCpm2Plugin::new(paths, request.engine);
            crate::plugins::voxcpm2::synthesize_book(
                &plugin,
                request.epub_path,
                request.output_dir,
                request.max_words,
                request.max_chars,
                request.ffmpeg,
                request.reference_audio,
                request.language,
                request.only,
                request.extra,
                progress,
            )
        }
        EngineKind::OuteTts => {
            let models_dir = crate::config::paths::models_dir().join("outetts");
            let plugin = crate::plugins::outetts::OuteTTSPlugin::new(models_dir, request.engine);
            crate::plugins::outetts::synthesize_book(
                &plugin,
                request.epub_path,
                request.output_dir,
                request.max_words,
                request.max_chars,
                request.ffmpeg,
                request.language,
                request.only,
                request.extra,
                progress,
            )
        }
        EngineKind::Audio8 => {
            let paths = crate::plugin_manager::Audio8Paths::from_app_data(&storage);
            let plugin = crate::plugins::audio8::Audio8Plugin::new(paths, request.engine);
            crate::plugins::audio8::synthesize_book(
                &plugin,
                request.epub_path,
                request.output_dir,
                request.max_words,
                request.max_chars,
                request.ffmpeg,
                request.reference_audio,
                request.language,
                request.only,
                request.extra,
                progress,
            )
        }
        EngineKind::Zonos3 => {
            let paths = crate::plugin_manager::ZonosPaths::from_app_data(&storage);
            let plugin = crate::plugins::zonos3::ZonosPlugin::new(paths, request.engine);
            crate::plugins::zonos3::synthesize_book(
                &plugin,
                request.epub_path,
                request.output_dir,
                request.max_words,
                request.max_chars,
                request.ffmpeg,
                request.voice,
                request.language,
                request.reference_audio,
                request.only,
                request.extra,
                progress,
            )
        }
    }
}

#[cfg(all(test, feature = "local-tests"))]
#[path = "../../AudiobookGenerator-Tests/rust/book_synthesis_tests.rs"]
mod tests;
