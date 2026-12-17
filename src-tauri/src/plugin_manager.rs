use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::base_plugin::BaseTTSPlugin;
use crate::config::models;

/// Re-exported so the rest of the app resolves the engine's paths the same way
/// it does for the other sidecar engines.
pub use crate::plugins::zonos3::plugin::{official_languages as zonos3_languages, voices as zonos3_voices, ZonosPaths};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginRegistryEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub plugin_type: String,
    pub engine_id: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineInfo {
    pub id: String,
    pub display_name: String,
    pub format: String,
    pub voice_cloning: bool,
    pub hardware: Vec<String>,
    pub license: String,
    pub languages: Vec<String>,
    pub installed: bool,
    pub size_mb: u32,
    pub voices: Vec<VoiceDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceDescriptor {
    pub id: String,
    pub display_name: String,
    pub language: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineDefaults {
    pub engine_id: String,
    pub chunk_strategy: String,
    pub chunk_min_words: Option<u32>,
    pub chunk_max_words: Option<u32>,
    pub chunk_max_chars: u32,
    /// Hard ceiling declared by the engine's own registry entry (or by the
    /// measurements recorded in `config/models.rs`). The UI shows it under the
    /// Max Chars field and warns above it; it never clamps silently.
    pub chunk_max_chars_ceiling: Option<u32>,
    pub chunk_max_chars_by_lang: HashMap<String, u32>,
    pub separator: String,
    pub replace_guillemets: bool,
    pub voice_cloning: bool,
    pub needs_reference_transcript: bool,
    pub supported_languages: Vec<String>,
    pub voices: Vec<VoiceDescriptor>,
    pub generation: serde_json::Map<String, serde_json::Value>,
}

pub struct PluginManager {
    plugins: HashMap<String, Arc<dyn BaseTTSPlugin>>,
    registry: Vec<PluginRegistryEntry>,
    app_data_dir: PathBuf,
}

impl PluginManager {
    pub fn new(app_data_dir: PathBuf) -> Self {
        let registry = Self::load_registry();
        let mut pm = Self {
            plugins: HashMap::new(),
            registry,
            app_data_dir,
        };
        pm.discover_installed_engines();
        pm
    }

    fn load_registry() -> Vec<PluginRegistryEntry> {
        let json = include_str!("../plugins/plugin_registry.json");
        serde_json::from_str(json).unwrap_or_else(|e| {
            eprintln!("[PluginManager] failed to parse plugin_registry.json: {e}");
            Vec::new()
        })
    }

    fn discover_installed_engines(&mut self) {
        // Qwen3-TTS (external process: llama.cpp + codec.cpp)
        // Register when the model files are on disk.
        let qwen_paths = QwenPaths::from_app_data(&crate::config::paths::storage_dir());
        for variant in &self.registry {
            if variant.engine_id == "qwen3tts" {
                let plugin = crate::plugins::qwen3tts::QwenPlugin::new(
                    qwen_paths.clone(),
                    &variant.name, );
                if plugin.is_installed() {
                    eprintln!(
                        "[PluginManager] registering {} (model files present)",
                        variant.name );
                    self.plugins .insert(variant.name.clone(), Arc::new(plugin));
                }
            }
        }

        // OuteTTS (llama-server backbone + DAC ONNX decoder)
        let oute_models_dir = crate::config::paths::models_dir().join("outetts");
        for variant in &self.registry {
            if variant.engine_id == "outetts" {
                let plugin = crate::plugins::outetts::OuteTTSPlugin::new(
                    oute_models_dir.clone(),
                    &variant.name, );
                if plugin.is_installed() {
                    eprintln!(
                        "[PluginManager] registering {} (model files present)",
                        variant.name );
                    self.plugins .insert(variant.name.clone(), Arc::new(plugin));
                }
            }
        }
        // VoxCPM2 (external process: voxcpm2-cli sidecar)
        let vox_paths = VoxCpm2Paths::from_app_data(&crate::config::paths::storage_dir());
        for variant in &self.registry {
            if variant.engine_id == "voxcpm2" {
                let plugin = crate::plugins::voxcpm2::VoxCpm2Plugin::new(
                    vox_paths.clone(),
                    &variant.name, );
                if plugin.is_installed() {
                    eprintln!(
                        "[PluginManager] registering {} (model files present)",
                        variant.name );
                    self.plugins .insert(variant.name.clone(), Arc::new(plugin));
                }
            }
        }
        // Audio8-TTS (external process: audiocpp_cli sidecar from audio.cpp)
        let audio8_paths = Audio8Paths::from_app_data(&crate::config::paths::storage_dir());
        for variant in &self.registry {
            if variant.engine_id == "audio8" {
                let plugin =
                    crate::plugins::audio8::Audio8Plugin::new(audio8_paths.clone(), &variant.name);
                if plugin.is_installed() {
                    eprintln!(
                        "[PluginManager] registering {} (model files present)",
                        variant.name );
                    self.plugins .insert(variant.name.clone(), Arc::new(plugin));
                }
            }
        }

        // ZONOS3-Mini (external process: the official native zonos3-server)
        let zonos3_paths = ZonosPaths::from_app_data(&crate::config::paths::storage_dir());
        for variant in &self.registry {
            if variant.engine_id == "zonos3" {
                let plugin =
                    crate::plugins::zonos3::ZonosPlugin::new(zonos3_paths.clone(), &variant.name);
                if plugin.is_installed() {
                    eprintln!(
                        "[PluginManager] registering {} (model files present)",
                        variant.name );
                    self.plugins .insert(variant.name.clone(), Arc::new(plugin));
                }
            }
        }
    }

    pub fn list_available_models(&self) -> Vec<String> {
        self.registry.iter().map(|e| e.name.clone()).collect()
    }

    pub fn get_plugin(&self, name: &str) -> Option<Arc<dyn BaseTTSPlugin>> {
        self.plugins.get(name).cloned()
    }

    pub fn refresh_installed(&mut self) {
        self.plugins.clear();
        self.discover_installed_engines();
    }

    pub fn catalogue(&self) -> Vec<EngineInfo> {
        let mut out = Vec::new();

        let configs = models::tts_model_config();
        let qwen_voices = qwen_preset_voices();

        let models_base = crate::config::paths::models_dir().join("qwen3tts");
        let tokenizer_path = models_base .join("tokenizer") .join("tokenizer-Q4_K_M.gguf");

        for entry in &self.registry {
            if entry.engine_id != "qwen3tts" {
                continue;
            }

            let variant_dir = models_base.join(&entry.name);
            let talker_exists = ["talker-Q4_K_M.gguf", "talker-Q8_0.gguf", "talker-BF16.gguf"] .iter() .any(|f| variant_dir.join(f).exists());
            let installed = talker_exists && tokenizer_path.exists();

            let _config = configs.get(entry.name.as_str());
            let size_mb = match entry.name.as_str() {
                n if n.contains("0.6B") => 629 + 255,
                n if n.contains("1.7B") => 1220 + 255,
                _ => 884,
            };
            let (display_name, mode_label) = parse_variant_name(&entry.name);

            let voices = if entry.name.contains("CustomVoice") {
                qwen_voices .iter() .map(|(id, desc, native)| VoiceDescriptor {
                        id: id.to_string(),
                        display_name: desc.to_string(),
                        language: native.to_string(),
                    }) .collect()
            } else {
                Vec::new()
            };

            out.push(EngineInfo {
                id: entry.name.clone(),
                display_name: display_name,
                format: "GGUF".into(),
                voice_cloning: entry.name.contains("Base"),
                hardware: vec!["CPU".into(), "CUDA".into(), "Vulkan".into()],
                license: "Apache 2.0".into(),
                languages: qwen_languages(),
                installed,
                size_mb,
                voices,
            });

            let _ = mode_label;
        }

        for entry in &self.registry {
            if entry.engine_id != "outetts" {
                continue;
            }

            let oute_base = crate::config::paths::models_dir().join("outetts");
            let variant_dir = oute_base.join(&entry.name);
            let backbone_exists = ["backbone-Q4_K_M.gguf", "backbone-Q8_0.gguf"] .iter() .any(|f| variant_dir.join(f).exists());
            let dac_exists = oute_base.join("dac").join("decoder.onnx").exists();
            let installed = backbone_exists && dac_exists;

            out.push(EngineInfo {
                id: entry.name.clone(),
                display_name: "OuteTTS 0.6B".into(),
                format: "GGUF + ONNX".into(),
                voice_cloning: true,
                hardware: vec!["CPU".into(), "CUDA".into(), "Vulkan".into()],
                license: "Apache 2.0".into(),
                languages: vec![
                    "Auto".into(), "English".into(), "Chinese".into(), "Dutch".into(),
                    "French".into(), "German".into(), "Hungarian".into(), "Italian".into(),
                    "Japanese".into(), "Korean".into(), "Latvian".into(), "Polish".into(),
                    "Russian".into(), "Spanish".into(),
                ],
                installed,
                size_mb: 402 + 100,
                voices: outetts_installed_voices(),
            });
        }

        for entry in &self.registry {
            if entry.engine_id != "voxcpm2" {
                continue;
            }

            let vox_base = crate::config::paths::models_dir().join("voxcpm2");
            let Some(quant_file) = voxcpm2_quant_for_engine(&entry.name) else {
                continue;
            };
            let (acoustic_name, acoustic_size) =
                voxcpm2_acoustic_file().unwrap_or_else(|| (String::new(), 0));
            let base_lm_exists = vox_base .join(&quant_file.base_name) .join(&quant_file.filename) .exists();
            let acoustic_exists = vox_base.join("acoustic").join(&acoustic_name).exists();
            let installed = base_lm_exists && acoustic_exists;

            out.push(EngineInfo {
                id: entry.name.clone(),
                display_name: format!("VoxCPM2 2B {}", quant_file.quant),
                format: "GGUF".into(),
                voice_cloning: true,
                hardware: vec!["CPU".into(), "CUDA".into()],
                license: "Apache 2.0".into(),
                languages: voxcpm2_languages(),
                installed,
                size_mb: quant_file.size_mb + acoustic_size,
                voices: Vec::new(),
            });
        }

        for entry in &self.registry {
            if entry.engine_id != "audio8" {
                continue;
            }

            let audio8_base = crate::config::paths::models_dir().join("audio8");
            let Some(quant_file) = audio8_quant_for_engine(&entry.name) else {
                continue;
            };
            let installed = audio8_base.join(&quant_file.filename).exists()
                && crate::sidecars::sidecar_binary(
                    "audio8",
                    if cfg!(windows) { "audiocpp_cli.exe" } else { "audiocpp_cli" }, ) .is_some();

            out.push(EngineInfo {
                id: entry.name.clone(),
                display_name: format!("Audio8-TTS-Realistic 0.6B {}", quant_file.quant),
                format: "GGUF".into(),
                voice_cloning: true,
                hardware: vec!["CUDA".into(), "Vulkan".into()],
                license: "Apache 2.0".into(),
                languages: audio8_languages(),
                installed,
                size_mb: quant_file.size_mb,
                voices: Vec::new(),
            });
        }

        for entry in &self.registry {
            if entry.engine_id != "zonos3" {
                continue;
            }

            let zonos_dir = crate::config::paths::models_dir().join("zonos3");
            let backbone = zonos_dir.join("backbone-ptq.gguf").exists();
            let decoder = zonos_dir.join("zac-keep2.gguf").exists();
            let binary = crate::sidecars::sidecar_binary(
                "zonos3",
                if cfg!(windows) { "zonos3-server.exe" } else { "zonos3-server" }, ) .is_some();
            let voices: Vec<VoiceDescriptor> = zonos3_voices() .into_iter() .filter(|(_, _, language, clip)| {
                    zonos_dir.join("voices").join(language).join(clip).exists()
                }) .map(|(id, name, language, _)| VoiceDescriptor {
                    id,
                    display_name: name,
                    language,
                }) .collect();

            out.push(EngineInfo {
                id: entry.name.clone(),
                display_name: "ZONOS3-Mini".into(),
                format: "GGUF".into(),
                voice_cloning: true,
                hardware: vec!["CUDA".into(), "Vulkan".into(), "Metal".into(), "CPU".into()],
                license: "Apache 2.0".into(),
                languages: zonos3_languages(),
                installed: backbone && decoder && binary,
                size_mb: 663 + 452 + 45,
                voices,
            });
        }

        out
    }

    pub fn app_data_dir(&self) -> &PathBuf {
        &self.app_data_dir
    }
}

const ENGINE_REGISTRY_JSON: &str = include_str!("../engine_registry.json");

/// Registry key of the engine behind a variant name
/// ("ZONOS3-Mini" -> "zonos3"). None for names we do not ship.
pub fn engine_key(engine_id: &str) -> Option<&'static str> {
    if engine_id.starts_with("Qwen3-TTS") {
        Some("qwen3tts")
    } else if engine_id.starts_with("OuteTTS") {
        Some("outetts")
    } else if engine_id.starts_with("VoxCPM2") {
        Some("voxcpm2")
    } else if engine_id.starts_with("Audio8") {
        Some("audio8")
    } else if engine_id.starts_with("ZONOS3") {
        Some("zonos3")
    } else {
        None
    }
}

fn registry_engine(engine_id: &str) -> Option<serde_json::Value> {
    let key = engine_key(engine_id)?;
    let raw = serde_json::from_str::<serde_json::Value>(ENGINE_REGISTRY_JSON).ok()?;
    raw.get("engines")?.get(key).cloned()
}

fn read_generation_params(engine_id: &str) -> serde_json::Map<String, serde_json::Value> {
    let Some(engine) = registry_engine(engine_id) else {
        return serde_json::Map::new();
    };

    let mut params = engine .get("parameters") .and_then(|p| p.as_object()) .cloned() .unwrap_or_default();

    if let Some(ctx_size) = engine.get("ctx_size") {
        params.insert("ctx_size".to_string(), ctx_size.clone());
    } else if let Some(ctx) = engine.get("context_window") {
        params.insert("ctx_size".to_string(), ctx.clone());
    }

    params
}

/// The reference-clip window an engine declares, in seconds: the length its
/// own documentation is written for.
///
/// Cloning engines imitate pauses and delivery as well as timbre, so a clip far
/// outside the window is not a small detail: it is the material the clone is
/// built from. The window lives here, in the registry, because it is model data.
pub fn reference_clip_seconds(engine_id: &str) -> Option<(f64, f64)> {
    let engine = registry_engine(engine_id)?;
    let block = engine.get("reference_clip_seconds")?;
    let min = block.get("min").and_then(|v| v.as_f64())?;
    let max = block.get("max").and_then(|v| v.as_f64())?;
    Some((min, max))
}

/// Measured rows for building a voice with this engine's controls: the doses and
/// what each one did to pitch, rate, brightness and duration. Objective data only —
/// no recommendations, which belong to the user's own notes.
pub fn voice_forge(engine_id: &str) -> Option<serde_json::Value> {
    registry_engine(engine_id)?.get("voice_forge").cloned()
}

/// The voice modes the registry declares for an engine, in the order they are
/// written: what each one needs, in which language, and how it is selected.
pub fn modes(engine_id: &str) -> Vec<serde_json::Value> {
    let Some(engine) = registry_engine(engine_id) else {
        return Vec::new();
    };
    engine .get("modes") .and_then(|m| m.as_array()) .cloned() .unwrap_or_default()
}

/// One entry per model file: id, quantisation, size and download URL as declared
/// in the registry. Nothing here is a recommendation.
pub fn variant_choices(engine_id: &str) -> Vec<serde_json::Value> {
    let Some(engine) = registry_engine(engine_id) else {
        return Vec::new();
    };
    let mut out: Vec<serde_json::Value> = Vec::new();
    for variant in engine.get("variants").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        let name = variant.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
        for file in variant.get("files").and_then(|f| f.as_array()).cloned().unwrap_or_default() {
            let quants = file.get("quants").and_then(|q| q.as_object()).cloned().unwrap_or_default();
            if quants.is_empty() {
                out.push(serde_json::json!({"id": name, "variant": name, "file": file.get("filename_template")}));
                continue;
            }
            for (quant, spec) in quants {
                out.push(serde_json::json!({
                    "id": if quant == "PTQ" { name.clone() } else { format!("{name} {quant}") },
                    "variant": name,
                    "quant": quant,
                    "size_mb": spec.get("size_mb"),
                    "url": spec.get("url"),
                }));
            }
        }
    }
    out.sort_by(|a, b| a["id"].as_str().unwrap_or("").cmp(b["id"].as_str().unwrap_or("")));
    out
}

/// Prosody conditioning the engine pins on every request, read-only.
///
/// These are not settings the user chooses: the values are measured once and
/// sent on every request so the model does not re-decide prosody per block. They
/// are reported so an agent can see what the engine is being told.
pub fn condition_defaults(engine_id: &str) -> Option<serde_json::Value> {
    let entry = registry_engine(engine_id)?;
    entry.get("condition_tokens")?.get("defaults").cloned()
}

/// Startup parameters (chosen before the engine starts) the registry declares
/// for an engine: e.g. ZONOS3's `device` (auto/gpu/cpu) and `voice_mode`.
/// Only engines whose `mode_specific_params` are user-facing return entries;
/// for the others that block describes modes, not parameters, and is ignored.
pub fn startup_params(engine_id: &str) -> serde_json::Map<String, serde_json::Value> {
    let Some(engine) = registry_engine(engine_id) else {
        return serde_json::Map::new();
    };
    let Some(block) = engine.get("mode_specific_params").and_then(|p| p.as_object()) else {
        return serde_json::Map::new();
    };
    let mut out = serde_json::Map::new();
    for (name, spec) in block {
        let user_facing = spec .get("type") .and_then(|t| t.as_str()) .map(|t| {
                matches!(t, "string" | "int" | "float" | "bool")
                    && spec.get("options").is_some()
            }) .unwrap_or(false);
        if user_facing {
            out.insert(name.clone(), spec.clone());
        }
    }
    out
}

fn read_outetts_char_limit() -> u32 {
    let Ok(raw) = serde_json::from_str::<serde_json::Value>(ENGINE_REGISTRY_JSON) else {
        return 350;
    };
    let Some(engine) = raw.get("engines").and_then(|e| e.get("outetts")) else {
        return 350;
    };
    let Some(variant) = engine .get("variants") .and_then(|v| v.as_array()) .and_then(|v| v.first())
    else {
        return 350;
    };
    variant .get("char_limit_recommended") .and_then(|c| c.as_u64()) .unwrap_or(350) as u32
}

fn read_voxcpm2_char_limit() -> u32 {
    let Ok(raw) = serde_json::from_str::<serde_json::Value>(ENGINE_REGISTRY_JSON) else {
        return 800;
    };
    let Some(engine) = raw.get("engines").and_then(|e| e.get("voxcpm2")) else {
        return 800;
    };
    let Some(variant) = engine .get("variants") .and_then(|v| v.as_array()) .and_then(|v| v.first())
    else {
        return 800;
    };
    variant .get("char_limit_recommended") .and_then(|c| c.as_u64()) .unwrap_or(800) as u32
}

fn voxcpm2_languages() -> Vec<String> {
    let mut langs = vec!["Auto".to_string()];
    let Ok(raw) = serde_json::from_str::<serde_json::Value>(ENGINE_REGISTRY_JSON) else {
        return langs;
    };
    if let Some(arr) = raw .get("engines") .and_then(|e| e.get("voxcpm2")) .and_then(|e| e.get("languages")) .and_then(|l| l.as_array())
    {
        for l in arr {
            if let Some(s) = l.as_str() {
                langs.push(s.to_string());
            }
        }
    }
    langs
}

/// One downloadable BaseLM quantization of the voxcpm2 engine,
/// parsed data-driven from engine_registry.json.
#[derive(Debug, Clone)]
pub struct VoxQuantFile {
    pub base_name: String,
    pub quant: String,
    pub filename: String,
    pub size_mb: u32,
}

/// All voxcpm2 BaseLM quant files from engine_registry.json,
/// sorted by size ascending (smallest = legacy default quant).
pub fn voxcpm2_registry_files() -> Vec<VoxQuantFile> {
    let Ok(raw) = serde_json::from_str::<serde_json::Value>(ENGINE_REGISTRY_JSON) else {
        return Vec::new();
    };
    let Some(variant) = raw .get("engines") .and_then(|e| e.get("voxcpm2")) .and_then(|e| e.get("variants")) .and_then(|v| v.as_array()) .and_then(|v| v.first())
    else {
        return Vec::new();
    };
    let Some(base_name) = variant.get("name").and_then(|n| n.as_str()) else {
        return Vec::new();
    };
    let Some(file) = variant.get("files").and_then(|f| f.as_array()).and_then(|f| f.first()) else {
        return Vec::new();
    };
    let Some(template) = file.get("filename_template").and_then(|t| t.as_str()) else {
        return Vec::new();
    };
    let Some(quants) = file.get("quants").and_then(|q| q.as_object()) else {
        return Vec::new();
    };
    let mut out: Vec<VoxQuantFile> = quants .iter() .map(|(quant, info)| VoxQuantFile {
            base_name: base_name.to_string(),
            quant: quant.clone(),
            filename: template.replace("{quant}", quant),
            size_mb: info .get("size_mb") .and_then(|s| s.as_u64()) .unwrap_or(0) as u32,
        }) .collect();
    out.sort_by_key(|f| f.size_mb);
    out
}

/// Map a voxcpm2 engine id (e.g. "VoxCPM2 Q8_0") to its BaseLM quant file.
/// The bare variant name ("VoxCPM2", saved before per-quant selection
/// existed) maps to the smallest quant, which was the only one available
/// at that time.
pub fn voxcpm2_quant_for_engine(engine_id: &str) -> Option<VoxQuantFile> {
    let files = voxcpm2_registry_files();
    if let Some(f) = files .iter() .find(|f| format!("{} {}", f.base_name, f.quant) == engine_id)
    {
        return Some(f.clone());
    }
    if files.first().map(|f| f.base_name.as_str()) == Some(engine_id) {
        return files.into_iter().next();
    }
    None
}

/// Shared voxcpm2 Acoustic file (filename, size_mb) from engine_registry.json.
pub fn voxcpm2_acoustic_file() -> Option<(String, u32)> {
    let raw = serde_json::from_str::<serde_json::Value>(ENGINE_REGISTRY_JSON).ok()?;
    let file = raw .get("engines")? .get("voxcpm2")? .get("shared_files")? .as_array()? .first()? .get("files")? .as_array()? .first()?;
    let filename = file.get("filename")?.as_str()?.to_string();
    let size_mb = file.get("size_mb")?.as_u64()? as u32;
    Some((filename, size_mb))
}

/// Audio8 GGUF files declared in engine_registry.json, smallest first.
pub fn audio8_registry_files() -> Vec<VoxQuantFile> {
    let Ok(raw) = serde_json::from_str::<serde_json::Value>(ENGINE_REGISTRY_JSON) else {
        return Vec::new();
    };
    let Some(variant) = raw .get("engines") .and_then(|e| e.get("audio8")) .and_then(|e| e.get("variants")) .and_then(|v| v.as_array()) .and_then(|v| v.first())
    else {
        return Vec::new();
    };
    let Some(base_name) = variant.get("name").and_then(|n| n.as_str()) else {
        return Vec::new();
    };
    let Some(file) = variant.get("files").and_then(|f| f.as_array()).and_then(|f| f.first()) else {
        return Vec::new();
    };
    let Some(template) = file.get("filename_template").and_then(|t| t.as_str()) else {
        return Vec::new();
    };
    let Some(quants) = file.get("quants").and_then(|q| q.as_object()) else {
        return Vec::new();
    };
    let mut out: Vec<VoxQuantFile> = quants .iter() .map(|(quant, info)| VoxQuantFile {
            base_name: base_name.to_string(),
            quant: quant.clone(),
            filename: template.replace("{quant}", &quant.to_lowercase()),
            size_mb: info.get("size_mb").and_then(|s| s.as_u64()).unwrap_or(0) as u32,
        }) .collect();
    out.sort_by_key(|f| f.size_mb);
    out
}

/// Map an audio8 engine id (e.g. "Audio8-TTS-Realistic Q8_0") to its GGUF.
pub fn audio8_quant_for_engine(engine_id: &str) -> Option<VoxQuantFile> {
    let files = audio8_registry_files();
    if let Some(f) = files .iter() .find(|f| format!("{} {}", f.base_name, f.quant) == engine_id)
    {
        return Some(f.clone());
    }
    if files.first().map(|f| f.base_name.as_str()) == Some(engine_id) {
        return files.into_iter().next();
    }
    None
}

/// Languages advertised by the Audio8 engine, read from engine_registry.json.
pub fn audio8_languages() -> Vec<String> {
    let raw: serde_json::Value = match serde_json::from_str(ENGINE_REGISTRY_JSON) {
        Ok(v) => v,
        Err(_) => return vec!["Auto".into()],
    };
    raw.get("engines") .and_then(|e| e.get("audio8")) .and_then(|e| e.get("languages")) .and_then(|l| l.as_array()) .map(|a| {
            a.iter() .filter_map(|s| s.as_str()) .map(|s| s.to_string()) .collect()
        }) .unwrap_or_else(|| vec!["Auto".into()])
}

/// Languages advertised by an engine, read from engine_registry.json.
fn registry_languages(engine_key: &str) -> Option<Vec<String>> {
    let raw: serde_json::Value = serde_json::from_str(ENGINE_REGISTRY_JSON).ok()?;
    raw.get("engines")? .get(engine_key)? .get("languages")? .as_array() .map(|a| {
            a.iter() .filter_map(|s| s.as_str()) .map(|s| s.to_string()) .collect()
        })
}

/// Qwen3-TTS languages with "Auto" first (the engine accepts `auto` plus the
/// names in the GGUF language table).
pub fn qwen_languages() -> Vec<String> {
    let mut langs = registry_languages("qwen3tts").unwrap_or_else(|| {
        vec![
            "Chinese".into(), "English".into(), "German".into(), "Italian".into(),
            "Portuguese".into(), "Spanish".into(), "Japanese".into(), "Korean".into(),
            "French".into(), "Russian".into(),
        ]
    });
    if !langs.iter().any(|l| l == "Auto") {
        langs.insert(0, "Auto".into());
    }
    langs
}

/// Official voices that are present on disk, for the Configuration panel.
pub fn zonos3_installed_voices() -> Vec<VoiceDescriptor> {
    let voices_dir = crate::config::paths::models_dir().join("zonos3").join("voices");
    zonos3_voices() .into_iter() .filter(|(_, _, language, clip)| voices_dir.join(language).join(clip).exists()) .map(|(id, name, language, _)| VoiceDescriptor {
            id,
            display_name: name,
            language,
        }) .collect()
}

/// Speaker profiles shipped with OuteTTS that are on disk, one per file in
/// `models/outetts/speakers/`. The runtime has no cloning: a profile name is the
/// only way to give this engine a voice, so this list is what the cast and the
/// Configuration panel can offer. The file stem is the id the engine takes.
pub fn outetts_installed_voices() -> Vec<VoiceDescriptor> {
    let speakers_dir = crate::config::paths::models_dir().join("outetts").join("speakers");
    let Ok(entries) = std::fs::read_dir(&speakers_dir) else {
        return Vec::new();
    };
    let mut voices: Vec<VoiceDescriptor> = entries .filter_map(|entry| entry.ok()) .map(|entry| entry.path()) .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json")) .filter_map(|path| {
            let id = path.file_stem()?.to_str()?.to_string();
            // The profile name carries its language first, e.g. `it-male-narrator`.
            let language = id.split('-').next().unwrap_or("unknown").to_string();
            Some(VoiceDescriptor {
                display_name: id.replace('-', " "),
                id,
                language,
            })
        }) .collect();
    voices.sort_by(|a, b| a.id.cmp(&b.id));
    voices
}

pub fn defaults_for(engine_id: &str) -> EngineDefaults {
    let configs = models::tts_model_config();
    let generation = read_generation_params(engine_id);
    let chunk_max_chars_ceiling = configs .get(engine_id) .and_then(|c| c.char_limit_max) .map(|v| v as u32);

    if engine_id.starts_with("Audio8-TTS") {
        return EngineDefaults {
            engine_id: engine_id.into(),
            chunk_strategy: "Character Limit".into(),
            chunk_min_words: None,
            chunk_max_words: None,
            // Measured: 400 chars per call is stable; 450 collapses
            // in one run out of three. Fewer, longer chunks also mean fewer
            // audible seams, so we sit at the ceiling and never above it.
            chunk_max_chars: 400,
            chunk_max_chars_ceiling,
            chunk_max_chars_by_lang: HashMap::new(),
            separator: ".".into(),
            replace_guillemets: false,
            voice_cloning: configs .get(engine_id) .and_then(|c| c.voice_cloning) .unwrap_or(true),
            needs_reference_transcript: configs .get(engine_id) .and_then(|c| c.needs_reference_transcript) .unwrap_or(true),
            supported_languages: audio8_languages(),
            voices: Vec::new(),
            generation,
        };
    }

    if engine_id.starts_with("VoxCPM2") {
        return EngineDefaults {
            engine_id: engine_id.into(),
            chunk_strategy: "Character Limit".into(),
            chunk_min_words: None,
            chunk_max_words: None,
            chunk_max_chars: read_voxcpm2_char_limit(),
            chunk_max_chars_ceiling,
            chunk_max_chars_by_lang: HashMap::new(),
            separator: ".".into(),
            replace_guillemets: false,
            voice_cloning: true,
            needs_reference_transcript: false,
            supported_languages: voxcpm2_languages(),
            voices: Vec::new(),
            generation,
        };
    }

    if engine_id.starts_with("OuteTTS") {
        return EngineDefaults {
            engine_id: engine_id.into(),
            chunk_strategy: "Character Limit".into(),
            chunk_min_words: None,
            chunk_max_words: None,
            chunk_max_chars: read_outetts_char_limit(),
            chunk_max_chars_ceiling,
            chunk_max_chars_by_lang: HashMap::new(),
            separator: ".".into(),
            replace_guillemets: false,
            // The registry is the truth: this runtime reads a speaker profile and
            // cannot clone, so a reference recording is not a voice for it.
            voice_cloning: configs .get(engine_id) .and_then(|c| c.voice_cloning) .unwrap_or(false),
            needs_reference_transcript: configs .get(engine_id) .and_then(|c| c.needs_reference_transcript) .unwrap_or(false),
            supported_languages: vec![
                "Auto".into(), "English".into(), "Chinese".into(), "Dutch".into(),
                "French".into(), "German".into(), "Hungarian".into(), "Italian".into(),
                "Japanese".into(), "Korean".into(), "Latvian".into(), "Polish".into(),
                "Russian".into(), "Spanish".into(),
            ],
            // The profiles actually on disk: this engine has no cloning, so a
            // profile is the only voice it can be given.
            voices: outetts_installed_voices(),
            generation,
        };
    }

    if engine_id.starts_with("ZONOS3") {
        let config = configs.get(engine_id);
        return EngineDefaults {
            engine_id: engine_id.into(),
            chunk_strategy: "Character Limit".into(),
            chunk_min_words: None,
            chunk_max_words: None,
            // 1200 is our measured, conservative value; 2000 is the ceiling
            // derived from Zyphra's official 2000-frame (~133 s) budget.
            // Zyphra declares no character limit of its own.
            chunk_max_chars: config .and_then(|c| c.char_limit_recommended) .unwrap_or(1200) as u32,
            chunk_max_chars_ceiling: config .and_then(|c| c.char_limit_max) .map(|v| v as u32) .or(Some(2000)),
            chunk_max_chars_by_lang: HashMap::new(),
            separator: ".".into(),
            replace_guillemets: false,
            voice_cloning: true,
            needs_reference_transcript: false,
            supported_languages: zonos3_languages(),
            // Only the official voices that are actually on disk: a preset whose
            // clip/embedding was not downloaded cannot be synthesized.
            voices: zonos3_installed_voices(),
            generation,
        };
    }

    let config = configs.get(engine_id);
    let chunk_max_chars = config .and_then(|c| c.char_limit_recommended) .unwrap_or(800) as u32;

    let separator = config.map(|c| c.separator.clone()).unwrap_or_else(|| ".".into());
    let replace_guillemets = config.map(|c| c.replace_guillemets).unwrap_or(false);
    let voice_cloning = config.and_then(|c| c.voice_cloning).unwrap_or(false);
    let needs_ref = config.and_then(|c| c.needs_reference_transcript).unwrap_or(false);

    let qwen_voices = qwen_preset_voices();
    let voices: Vec<VoiceDescriptor> = qwen_voices .iter() .map(|(id, desc, native)| VoiceDescriptor {
            id: id.to_string(),
            display_name: desc.to_string(),
            language: native.to_string(),
        }) .collect();

    EngineDefaults {
        engine_id: engine_id.into(),
        chunk_strategy: "Character Limit".into(),
        chunk_min_words: None,
        chunk_max_words: None,
        chunk_max_chars,
        chunk_max_chars_ceiling,
        chunk_max_chars_by_lang: HashMap::new(),
        separator,
        replace_guillemets,
        voice_cloning,
        needs_reference_transcript: needs_ref,
        supported_languages: qwen_languages(),
        voices,
        generation,
    }
}

fn parse_variant_name(name: &str) -> (String, Option<String>) {
    // "Qwen3-TTS-12Hz-0.6B-CustomVoice" -> ("Qwen3-TTS 0.6B Custom Voice", Some("Custom Voice"))
    let parts: Vec<&str> = name.split('-').collect();
    if parts.len() >= 5 {
        let size = parts[3]; // "0.6B" or "1.7B"
        let mode = parts[4..].join(" "); // "CustomVoice" or "Base" or "VoiceDesign"
        let mode_label = match mode.as_str() {
            "Base" => "Voice Clone",
            "CustomVoice" => "Custom Voice",
            "VoiceDesign" => "Voice Design",
            _ => &mode,
        };
        (format!("Qwen3-TTS {} {}", size, mode_label), Some(mode_label.to_string()))
    } else {
        (name.to_string(), None)
    }
}

fn qwen_preset_voices() -> Vec<(String, String, String)> {
    // Voice names and their OFFICIAL native languages live in
    // engine_registry.json (mode_specific_params.customvoice.
    // speaker_native_languages). Nothing model-specific is hardcoded here.
    if let Ok(raw) = serde_json::from_str::<serde_json::Value>(ENGINE_REGISTRY_JSON) {
        if let Some(map) = raw .pointer("/engines/qwen3tts/mode_specific_params/customvoice/speaker_native_languages") .and_then(|m| m.as_object())
        {
            let voices: Vec<(String, String, String)> = map .iter() .map(|(id, val)| {
                    let native = val.as_str().unwrap_or("unknown").to_string();
                    (id.clone(), id.replace('_', " "), native)
                }) .collect();
            if !voices.is_empty() {
                return voices;
            }
        }
    }
    // Fallback when the registry entry is missing: names only.
    ["Vivian", "Serena", "Uncle_Fu", "Dylan", "Eric", "Ryan", "Aiden", "Ono_Anna", "Sohee"] .iter() .map(|s| (s.to_string(), s.replace('_', " "), "unknown".to_string())) .collect()
}

#[derive(Debug, Clone)]
pub struct Audio8Paths {
    pub models_dir: PathBuf,
}

impl Audio8Paths {
    pub fn from_app_data(app_data: &std::path::Path) -> Self {
        Self {
            models_dir: app_data.join("models").join("audio8"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VoxCpm2Paths {
    pub models_dir: PathBuf,
    pub acoustic_dir: PathBuf,
}

impl VoxCpm2Paths {
    pub fn from_app_data(app_data: &std::path::Path) -> Self {
        let base = app_data.join("models").join("voxcpm2");
        Self {
            models_dir: base.clone(),
            acoustic_dir: base.join("acoustic"),
        }
    }
}
#[derive(Debug, Clone)]
pub struct QwenPaths {
    pub models_dir: PathBuf,
    pub tokenizer_dir: PathBuf,
}

impl QwenPaths {
    pub fn from_app_data(app_data: &std::path::Path) -> Self {
        let base = app_data.join("models").join("qwen3tts");
        Self {
            models_dir: base.clone(),
            tokenizer_dir: base.join("tokenizer"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vox_quant_for_engine_maps_per_quant_ids() {
        let f = voxcpm2_quant_for_engine("VoxCPM2 Q8_0").expect("Q8_0");
        assert_eq!(f.quant, "Q8_0");
        assert_eq!(f.base_name, "VoxCPM2");
        assert_eq!(f.filename, "VoxCPM2-BaseLM-Q8_0.gguf");
        assert_eq!(f.size_mb, 1647);

        let f = voxcpm2_quant_for_engine("VoxCPM2 F16").expect("F16");
        assert_eq!(f.quant, "F16");
        assert_eq!(f.filename, "VoxCPM2-BaseLM-F16.gguf");
        assert_eq!(f.size_mb, 3097);
    }

    #[test]
    fn vox_quant_for_engine_bare_id_maps_to_smallest_quant() {
        // Legacy engine ids saved before per-quant selection existed.
        let f = voxcpm2_quant_for_engine("VoxCPM2").expect("legacy bare id");
        assert_eq!(f.quant, "Q8_0");
    }

    #[test]
    fn vox_quant_for_engine_rejects_unknown_ids() {
        assert!(voxcpm2_quant_for_engine("VoxCPM2 Q4_K_M").is_none());
        assert!(voxcpm2_quant_for_engine("Qwen3-TTS-12Hz-0.6B-Base").is_none());
    }

    #[test]
    fn vox_acoustic_file_comes_from_registry() {
        let (filename, size_mb) = voxcpm2_acoustic_file().expect("acoustic in registry");
        assert_eq!(filename, "VoxCPM2-Acoustic-F16.gguf");
        assert_eq!(size_mb, 1740);
    }
}

#[cfg(test)]
mod audio8_registry_tests {
    use super::*;

    #[test]
    fn audio8_quant_for_engine_maps_per_quant_ids() {
        let f = audio8_quant_for_engine("Audio8-TTS-Realistic Q8_0").expect("Q8_0");
        assert_eq!(f.quant, "Q8_0");
        assert_eq!(f.filename, "audio8-tts-realistic-0.6b-q8_0.gguf");
        assert_eq!(f.size_mb, 1429);

        let f = audio8_quant_for_engine("Audio8-TTS-Realistic BF16").expect("BF16");
        assert_eq!(f.quant, "BF16");
        assert_eq!(f.filename, "audio8-tts-realistic-0.6b-bf16.gguf");
    }

    #[test]
    fn audio8_bare_name_maps_to_smallest_quant() {
        let f = audio8_quant_for_engine("Audio8-TTS-Realistic").expect("bare");
        assert_eq!(f.quant, "Q8_0");
    }

    #[test]
    fn audio8_languages_include_italian() {
        let langs = audio8_languages();
        assert!(langs.iter().any(|l| l == "Italian"), "languages: {langs:?}");
        assert!(langs.len() >= 20, "expected 23 languages, got {}", langs.len());
    }

    #[test]
    fn chunk_ceilings_are_the_ones_each_engine_was_validated_for() {
        // The ceiling reaches the UI so the Max Chars field can warn instead of
        // clamping silently. Values come from config/models.rs.
        let qwen = defaults_for("Qwen3-TTS-12Hz-0.6B-CustomVoice");
        assert_eq!(qwen.chunk_max_chars, 800);
        assert_eq!(qwen.chunk_max_chars_ceiling, Some(1000));

        let audio8 = defaults_for("Audio8-TTS-Realistic Q8_0");
        assert_eq!(audio8.chunk_max_chars_ceiling, Some(400));

        // No entry in config/models.rs means no declared ceiling.
        assert_eq!(defaults_for("Unknown-Engine").chunk_max_chars_ceiling, None);
    }

    #[test]
    fn qwen_languages_come_from_the_registry_with_auto_first() {
        let langs = qwen_languages();
        assert_eq!(langs.first().map(String::as_str), Some("Auto"));
        assert!(langs.iter().any(|l| l == "Italian"), "languages: {langs:?}");
        assert!(langs.len() >= 11, "expected Auto + 10 languages, got {}", langs.len());
    }

    #[test]
    fn audio8_defaults_require_reference_transcript() {
        let d = defaults_for("Audio8-TTS-Realistic Q8_0");
        assert!(d.needs_reference_transcript);
        assert_eq!(d.chunk_max_chars, 400);
    }

    #[test]
    fn prosody_conditions_are_reported_only_where_the_engine_declares_them() {
        let zonos = condition_defaults("ZONOS3-Mini").expect("Zonos pins conditions");
        assert!(zonos.get("loudness").is_some(), "{zonos}");
        assert!(zonos.get("speaking_rate").is_some(), "{zonos}");
        // Engines whose prompts carry no condition rows report nothing.
        assert!(condition_defaults("OuteTTS-1.0-0.6B").is_none());
        assert!(condition_defaults("VoxCPM2 F16").is_none());
        assert!(condition_defaults("Unknown-Engine").is_none());
    }

    #[test]
    fn engine_key_maps_every_shipped_variant() {
        assert_eq!(engine_key("Qwen3-TTS-12Hz-0.6B-Base"), Some("qwen3tts"));
        assert_eq!(engine_key("OuteTTS-0.6B"), Some("outetts"));
        assert_eq!(engine_key("VoxCPM2 F16"), Some("voxcpm2"));
        assert_eq!(engine_key("Audio8-TTS-Realistic Q8_0"), Some("audio8"));
        assert_eq!(engine_key("ZONOS3-Mini"), Some("zonos3"));
        assert_eq!(engine_key("Voxtral-TTS-4B-q4"), None);
    }

    #[test]
    fn startup_params_only_expose_real_parameters() {
        // ZONOS3 declares user-facing startup parameters: the backend and the
        // voice mode. The other engines' `mode_specific_params` describe modes,
        // not parameters, so they must not leak into the list.
        let zonos = startup_params("ZONOS3-Mini");
        assert!(zonos.contains_key("device"), "keys: {:?}", zonos.keys());
        assert!(zonos.contains_key("voice_mode"));

        assert!(startup_params("Qwen3-TTS-12Hz-0.6B-Base").is_empty());
        assert!(startup_params("Audio8-TTS-Realistic Q8_0").is_empty());
        assert!(startup_params("Unknown-Engine").is_empty());
    }

    #[test]
    fn zonos_parameters_keep_the_ranges_the_engine_declares() {
        let params = defaults_for("ZONOS3-Mini").generation;
        let max_tokens = params.get("max_tokens").expect("max_tokens missing");
        assert_eq!(max_tokens.get("min").and_then(|v| v.as_u64()), Some(1));
        assert_eq!(max_tokens.get("max").and_then(|v| v.as_u64()), Some(2000));

        let headroom = params.get("headroom_db").expect("headroom_db missing");
        assert_eq!(headroom.get("max").and_then(|v| v.as_f64()), Some(24.0));
    }

    #[test]
    fn voxtral_is_retired_and_not_shipped() {
        let raw: serde_json::Value =
            serde_json::from_str(ENGINE_REGISTRY_JSON).expect("registry must parse");
        let engines = raw.get("engines").and_then(|e| e.as_object()).expect("engines");
        assert!(!engines.contains_key("voxtral"), "voxtral must not be an active engine");
        let retired = raw .get("retired_engines") .and_then(|e| e.as_object()) .expect("retired_engines");
        let entry = retired.get("voxtral").expect("voxtral must be listed as retired");
        let reason = entry.get("reason").and_then(|r| r.as_str()).unwrap_or_default();
        assert!(
            reason.to_lowercase().contains("non-commercial"),
            "the reason must state the licence that excluded it: {reason}" );
    }
}

/// The user's own complaint map: a file created empty at first use, filled by the
/// agent that works with that user. It never ships with the app — the app ships no
/// opinion about how a voice should sound.
pub fn complaint_map_path() -> PathBuf {
    crate::config::paths::app_data_dir().join("complaint_map.json")
}

pub fn load_complaint_map() -> serde_json::Value {
    let path = complaint_map_path();
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
            return value;
        }
    }
    let empty = serde_json::json!({"version": 1, "entries": []});
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        &path,
        serde_json::to_string_pretty(&empty).unwrap_or_else(|_| "{}".to_string()), );
    empty
}

/// The user's own record of what they heard: one row per verdict they gave about a
/// voice, an engine or a language. Written only by the agent that works with them,
/// after they have listened. Never ships with the app: taste is not model data.
pub fn quality_notes_path() -> PathBuf {
    crate::config::paths::app_data_dir().join("quality_notes.json")
}

pub fn load_quality_notes() -> serde_json::Value {
    load_quality_notes_at(&quality_notes_path())
}

/// Same as `load_quality_notes` but on an explicit path, so tests work in a
/// temporary folder instead of the user's own register.
pub fn load_quality_notes_at(path: &std::path::Path) -> serde_json::Value {
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
            return value;
        }
    }
    let empty = serde_json::json!({"version": 1, "entries": []});
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        path,
        serde_json::to_string_pretty(&empty).unwrap_or_else(|_| "{}".to_string()), );
    empty
}

/// Append one row to the personal quality register and give it back. The engine
/// name is validated by the caller, which owns the list of engines.
pub fn append_quality_note_at(
    path: &std::path::Path,
    entry: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut notes = load_quality_notes_at(path);
    let entries = notes
        .get_mut("entries")
        .and_then(|e| e.as_array_mut())
        .ok_or_else(|| format!("{} is not a quality register (no entries array)", path.display()))?;
    entries.push(entry.clone());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = serde_json::to_string_pretty(&notes).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(entry)
}

pub fn append_quality_note(entry: serde_json::Value) -> Result<serde_json::Value, String> {
    append_quality_note_at(&quality_notes_path(), entry)
}

/// A fresh plugin instance for an engine variant, without touching the shared
/// registry: a run that mixes engines needs one live instance per engine.
pub fn plugin_for_engine(
    engine_id: &str,
) -> Option<std::sync::Arc<dyn crate::base_plugin::BaseTTSPlugin>> {
    use crate::config::paths::{models_dir, storage_dir};
    use std::sync::Arc;
    if engine_id.starts_with("Qwen3-TTS") {
        let p = crate::plugins::qwen3tts::QwenPlugin::new(QwenPaths::from_app_data(&storage_dir()), engine_id);
        return p.is_installed().then(|| Arc::new(p) as Arc<dyn crate::base_plugin::BaseTTSPlugin>);
    }
    if engine_id.starts_with("VoxCPM2") {
        let p = crate::plugins::voxcpm2::VoxCpm2Plugin::new(VoxCpm2Paths::from_app_data(&storage_dir()), engine_id);
        return p.is_installed().then(|| Arc::new(p) as Arc<dyn crate::base_plugin::BaseTTSPlugin>);
    }
    if engine_id.starts_with("Audio8") {
        let p = crate::plugins::audio8::Audio8Plugin::new(Audio8Paths::from_app_data(&storage_dir()), engine_id);
        return p.is_installed().then(|| Arc::new(p) as Arc<dyn crate::base_plugin::BaseTTSPlugin>);
    }
    if engine_id.starts_with("ZONOS3") {
        let p = crate::plugins::zonos3::ZonosPlugin::new(ZonosPaths::from_app_data(&storage_dir()), engine_id);
        return p.is_installed().then(|| Arc::new(p) as Arc<dyn crate::base_plugin::BaseTTSPlugin>);
    }
    if engine_id.starts_with("OuteTTS") {
        let p = crate::plugins::outetts::OuteTTSPlugin::new(models_dir().join("outetts"), engine_id);
        return p.is_installed().then(|| Arc::new(p) as Arc<dyn crate::base_plugin::BaseTTSPlugin>);
    }
    None
}
