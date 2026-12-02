use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::wizard::download_to_file_async;

/// Default quantization for downloads.
const DEFAULT_QUANT: &str = "Q4_K_M";

/// The engine registry JSON (verified download links + parameters).
/// Loaded at compile time so it is always in sync with the binary.
const ENGINE_REGISTRY: &str = include_str!("../engine_registry.json");

/// Parse only the qwen3tts engine from the registry JSON.
/// Other engines (OuteTTS, etc.) have different
/// shared_files structures and would break strict deserialization.
/// By parsing as Value first and extracting only qwen3tts, we
/// isolate ourselves from incompatible engine definitions.
fn parse_qwen_engine() -> Result<EngineDef, String> {
    let raw: serde_json::Value = serde_json::from_str(ENGINE_REGISTRY)
        .map_err(|e| format!("parse engine_registry.json: {e}"))?;
    let qwen_val = raw
        .get("engines")
        .and_then(|e| e.get("qwen3tts"))
        .ok_or_else(|| "qwen3tts not found in engine_registry.json".to_string())?;
    serde_json::from_value(qwen_val.clone())
        .map_err(|e| format!("parse qwen3tts engine definition: {e}"))
}

/// Parse the outetts engine from the registry JSON.
/// OuteTTS has a different shared_files structure (DAC ONNX, not GGUF quants).
fn parse_oute_engine() -> Result<OuteEngineDef, String> {
    let raw: serde_json::Value = serde_json::from_str(ENGINE_REGISTRY)
        .map_err(|e| format!("parse engine_registry.json: {e}"))?;
    let oute_val = raw
        .get("engines")
        .and_then(|e| e.get("outetts"))
        .ok_or_else(|| "outetts not found in engine_registry.json".to_string())?;
    serde_json::from_value(oute_val.clone())
        .map_err(|e| format!("parse outetts engine definition: {e}"))
}

/// Parse the voxcpm2 engine from the registry JSON.
/// VoxCPM2 has its own structure (BaseLM quant files + shared Acoustic file);
/// parsing is isolated so other engines cannot break it.
fn parse_voxcpm2_engine() -> Result<VoxEngineDef, String> {
    let raw: serde_json::Value = serde_json::from_str(ENGINE_REGISTRY)
        .map_err(|e| format!("parse engine_registry.json: {e}"))?;
    let vox_val = raw
        .get("engines")
        .and_then(|e| e.get("voxcpm2"))
        .ok_or_else(|| "voxcpm2 not found in engine_registry.json".to_string())?;
    serde_json::from_value(vox_val.clone())
        .map_err(|e| format!("parse voxcpm2 engine definition: {e}"))
}

/// Parse the audio8 engine from the registry JSON. Audio8 has one variant and
/// per-quantisation GGUFs, no shared files; parsing is isolated like the other
/// engines so a change in one JSON structure cannot break the others.
fn parse_audio8_engine() -> Result<Audio8EngineDef, String> {
    let raw: serde_json::Value = serde_json::from_str(ENGINE_REGISTRY)
        .map_err(|e| format!("parse engine_registry.json: {e}"))?;
    let val = raw
        .get("engines")
        .and_then(|e| e.get("audio8"))
        .ok_or_else(|| "audio8 not found in engine_registry.json".to_string())?;
    serde_json::from_value(val.clone())
        .map_err(|e| format!("parse audio8 engine definition: {e}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Audio8EngineDef {
    variants: Vec<VoxVariantDef>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

/// Default Audio8 quantization for downloads.
const AUDIO8_DEFAULT_QUANT: &str = "Q8_0";

/// Map a Models-panel row name ("Audio8-TTS-Realistic Q8_0") to its
/// (variant, quant) pair.
fn audio8_row_quant<'a>(
    name: &str,
    def: &'a Audio8EngineDef,
) -> Option<(&'a VoxVariantDef, String)> {
    for variant in &def.variants {
        let file = variant.files.first()?;
        if name == variant.name {
            return Some((variant, AUDIO8_DEFAULT_QUANT.to_string()));
        }
        if let Some(quant) = name.strip_prefix(&format!("{} ", variant.name)) {
            if file.quants.contains_key(quant) {
                return Some((variant, quant.to_string()));
            }
        }
    }
    None
}

/// Local filename for a quantisation. The registry template is
/// "audio8-tts-realistic-0.6b-{quant}.gguf" and the published files are
/// lowercase ("...-q8_0.gguf"), so the quant is lowercased here.
fn audio8_filename(variant: &VoxVariantDef, quant: &str) -> Option<String> {
    variant
        .files
        .first()
        .map(|f| f.filename_template.replace("{quant}", &quant.to_lowercase()))
}

/// Directory holding the Audio8 GGUFs.
fn audio8_dir(app: &AppHandle) -> PathBuf {
    app_models_root(app).join("audio8")
}

// ---------------------------------------------------------------------------
// ZONOS3-Mini (Zyphra): one backbone + two shared companions, plus two
// optional groups (the 27 official voices and the voice-design bundle).
// Parsing is Value-based and isolated here, so the other engines' JSON
// structure cannot break it (and vice versa).
// ---------------------------------------------------------------------------

const ZONOS3_ROW: &str = "ZONOS3-Mini";
const ZONOS3_VOICES_ROW: &str = "ZONOS3-Mini voices";
const ZONOS3_STEER_ROW: &str = "ZONOS3-Mini voice design";

fn parse_zonos3_engine() -> Result<serde_json::Value, String> {
    let raw: serde_json::Value = serde_json::from_str(ENGINE_REGISTRY)
        .map_err(|e| format!("parse engine_registry.json: {e}"))?;
    raw.get("engines")
        .and_then(|e| e.get("zonos3"))
        .cloned()
        .ok_or_else(|| "zonos3 not found in engine_registry.json".to_string())
}

fn zonos3_dir(app: &AppHandle) -> PathBuf {
    app_models_root(app).join("zonos3")
}

fn zonos3_voices_dir(app: &AppHandle) -> PathBuf {
    zonos3_dir(app).join("voices")
}

/// One downloadable file of the engine: file name on disk + URL.
struct ZonosRemoteFile {
    filename: String,
    url: String,
}

/// The three files the engine needs before it can synthesize anything:
/// the backbone, the 44.1 kHz decoder and the speaker encoder.
fn zonos3_core_files() -> Result<Vec<ZonosRemoteFile>, String> {
    let entry = parse_zonos3_engine()?;
    let mut out = Vec::new();

    let file = entry
        .pointer("/variants/0/files/0")
        .ok_or_else(|| "zonos3: backbone entry missing in the registry".to_string())?;
    let filename = file
        .get("filename_template")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "zonos3: backbone filename_template missing".to_string())?;
    let quant = file
        .pointer("/quants/PTQ")
        .ok_or_else(|| "zonos3: backbone quant PTQ missing".to_string())?;
    out.push(ZonosRemoteFile {
        filename: filename.to_string(),
        url: quant
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "zonos3: backbone url missing".to_string())?
            .to_string(),
    });

    for shared in entry
        .get("shared_files")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        let filename = shared.get("filename").and_then(|v| v.as_str());
        let url = shared.get("url").and_then(|v| v.as_str());
        if let (Some(filename), Some(url)) = (filename, url) {
            out.push(ZonosRemoteFile {
                filename: filename.to_string(),
                url: url.to_string(),
            });
        }
    }
    if out.len() < 3 {
        return Err(format!(
            "zonos3: expected 3 required files in the registry, found {}",
            out.len()
        ));
    }
    Ok(out)
}

/// One official voice: clip + its ready-made embedding, both stored under
/// `voices/<language>/` so the server lists them itself.
struct ZonosVoiceFile {
    language: String,
    filename: String,
    url: String,
}

fn zonos3_voice_files() -> Result<Vec<ZonosVoiceFile>, String> {
    let entry = parse_zonos3_engine()?;
    let voices = entry
        .pointer("/voices_bundle/voices")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "zonos3: voices_bundle.voices missing in the registry".to_string())?;
    let mut out = Vec::new();
    for voice in voices {
        let language = voice.get("language").and_then(|v| v.as_str());
        for (file_key, url_key) in [
            ("clip_file", "clip_url"),
            ("embedding_file", "embedding_url"),
        ] {
            if let (Some(filename), Some(url)) = (
                voice.get(file_key).and_then(|v| v.as_str()),
                voice.get(url_key).and_then(|v| v.as_str()),
            ) {
                out.push(ZonosVoiceFile {
                    language: language.unwrap_or("Other").to_string(),
                    filename: filename.to_string(),
                    url: url.to_string(),
                });
            }
        }
    }
    if out.is_empty() {
        return Err("zonos3: no voice files declared in the registry".to_string());
    }
    Ok(out)
}

fn zonos3_steer_file() -> Result<ZonosRemoteFile, String> {
    let entry = parse_zonos3_engine()?;
    let steer = entry
        .get("optional_files")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .find(|f| f.get("name").and_then(|n| n.as_str()) == Some("steer"))
        .ok_or_else(|| "zonos3: steer file not declared in the registry".to_string())?;
    Ok(ZonosRemoteFile {
        filename: steer
            .get("filename")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "zonos3: steer filename missing".to_string())?
            .to_string(),
        url: steer
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "zonos3: steer url missing".to_string())?
            .to_string(),
    })
}

fn zonos3_core_installed(app: &AppHandle) -> bool {
    zonos3_core_files()
        .map(|files| files.iter().all(|f| zonos3_dir(app).join(&f.filename).exists()))
        .unwrap_or(false)
}

fn zonos3_voices_installed(app: &AppHandle) -> bool {
    zonos3_voice_files()
        .map(|files| {
            files
                .iter()
                .all(|f| zonos3_voices_dir(app).join(&f.language).join(&f.filename).exists())
        })
        .unwrap_or(false)
}

fn zonos3_steer_installed(app: &AppHandle) -> bool {
    zonos3_steer_file()
        .map(|f| zonos3_dir(app).join(&f.filename).exists())
        .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VoxEngineDef {
    variants: Vec<VoxVariantDef>,
    shared_files: Vec<OuteSharedFileDef>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VoxVariantDef {
    name: String,
    files: Vec<FileDef>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

/// Default BaseLM quantization for VoxCPM2 downloads.
const VOX_DEFAULT_QUANT: &str = "Q8_0";

/// Map a Models-panel row name to its (variant, quant) pair for voxcpm2.
/// Rows are "<variant> <quant>" (e.g. "VoxCPM2 Q8_0", "VoxCPM2 F16"), one
/// per quantization like the Qwen3-TTS rows per variant. The bare variant
/// name ("VoxCPM2") falls back to the default quant for backward
/// compatibility with downloads triggered before the per-quant rows.
fn vox_row_quant<'a>(name: &str, vox: &'a VoxEngineDef) -> Option<(&'a VoxVariantDef, String)> {
    for variant in &vox.variants {
        let file = variant.files.first()?;
        if name == variant.name {
            return Some((variant, VOX_DEFAULT_QUANT.to_string()));
        }
        if let Some(quant) = name.strip_prefix(&format!("{} ", variant.name)) {
            if file.quants.contains_key(quant) {
                return Some((variant, quant.to_string()));
            }
        }
    }
    None
}

/// Local filename of a variant's BaseLM GGUF for a given quantization,
/// rendered from the registry's filename_template (never hardcoded).
fn vox_base_lm_filename(variant: &VoxVariantDef, quant: &str) -> Option<String> {
    variant
        .files
        .first()
        .map(|f| f.filename_template.replace("{quant}", quant))
}

/// Directory where a VoxCPM2 variant's BaseLM GGUF lives.
fn vox_variant_dir(app: &AppHandle, variant_name: &str) -> PathBuf {
    app_models_root(app)
        .join("voxcpm2")
        .join(variant_name)
}

/// Directory where the shared VoxCPM2 Acoustic GGUF lives.
fn vox_acoustic_dir(app: &AppHandle) -> PathBuf {
    app_models_root(app)
        .join("voxcpm2")
        .join("acoustic")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OuteEngineDef {
    variants: Vec<OuteVariantDef>,
    shared_files: Vec<OuteSharedFileDef>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OuteVariantDef {
    name: String,
    files: Vec<FileDef>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OuteSharedFileDef {
    name: String,
    files: Vec<OuteNamedFile>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OuteNamedFile {
    name: String,
    filename: String,
    url: String,
    size_mb: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EngineDef {
    variants: Vec<VariantDef>,
    shared_files: Vec<SharedFileDef>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VariantDef {
    name: String,
    gguf_repo: String,
    files: Vec<FileDef>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SharedFileDef {
    name: String,
    filename_template: String,
    quants: std::collections::HashMap<String, QuantInfo>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileDef {
    name: String,
    filename_template: String,
    quants: std::collections::HashMap<String, QuantInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QuantInfo {
    size_mb: u32,
    url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelDownloadResult {
    pub model_name: String,
    pub installed: bool,
    pub total_bytes: u64,
    pub files: Vec<String>,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelListEntry {
    pub name: String,
    pub engine_id: String,
    pub format: String,
    pub license: String,
    pub size_mb: u32,
    pub installed: bool,
    pub essential_present: bool,
    pub dest: String,
    pub supported: bool,
    pub note: Option<String>,
}

/// Short filename for a talker GGUF in a given quantization.
/// E.g. quant="Q4_K_M" → "talker-Q4_K_M.gguf"
fn talker_filename(quant: &str) -> String {
    format!("talker-{}.gguf", quant)
}

/// Short filename for the tokenizer GGUF in a given quantization.
fn tokenizer_filename(quant: &str) -> String {
    format!("tokenizer-{}.gguf", quant)
}

/// Directory where a specific variant's talker GGUF lives.
fn variant_dir(app: &AppHandle, variant_name: &str) -> PathBuf {
    app_models_root(app)
        .join("qwen3tts")
        .join(variant_name)
}

/// Directory where the shared tokenizer GGUF lives.
fn tokenizer_dir(app: &AppHandle) -> PathBuf {
    app_models_root(app)
        .join("qwen3tts")
        .join("tokenizer")
}

/// Directory where an OuteTTS variant's backbone GGUF lives.
fn oute_variant_dir(app: &AppHandle, variant_name: &str) -> PathBuf {
    app_models_root(app)
        .join("outetts")
        .join(variant_name)
}

/// Directory where the shared DAC ONNX decoder lives.
fn oute_dac_dir(app: &AppHandle) -> PathBuf {
    app_models_root(app)
        .join("outetts")
        .join("dac")
}

pub fn list_models(app: &AppHandle) -> Vec<ModelListEntry> {
    let mut out = Vec::new();

    let qwen = match parse_qwen_engine() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("[model_manager] {e}");
            return out;
        }
    };

    for variant in &qwen.variants {
        let vdir = variant_dir(app, &variant.name);
        let tdir = tokenizer_dir(app);

        let talker_name = talker_filename(DEFAULT_QUANT);
        let tok_name = tokenizer_filename(DEFAULT_QUANT);

        let essential_present =
            vdir.join(&talker_name).exists() && tdir.join(&tok_name).exists();
        let installed = essential_present;

        let size_mb = variant
            .files
            .first()
            .and_then(|f| f.quants.get(DEFAULT_QUANT))
            .map(|q| q.size_mb)
            .unwrap_or(0)
            + qwen
                .shared_files
                .first()
                .and_then(|f| f.quants.get(DEFAULT_QUANT))
                .map(|q| q.size_mb)
                .unwrap_or(0);

        out.push(ModelListEntry {
            name: variant.name.clone(),
            engine_id: "qwen3tts".into(),
            format: "GGUF".into(),
            license: "Apache 2.0".into(),
            size_mb,
            installed,
            essential_present,
            dest: vdir.to_string_lossy().to_string(),
            supported: true,
            note: None,
        });
    }

    if let Ok(oute) = parse_oute_engine() {
        for variant in &oute.variants {
            let vdir = oute_variant_dir(app, &variant.name);
            let ddir = oute_dac_dir(app);

            let backbone_name = format!("backbone-{}.gguf", DEFAULT_QUANT);
            let dac_name = "decoder.onnx";

            let essential_present =
                vdir.join(&backbone_name).exists() && ddir.join(dac_name).exists();

            let backbone_size = variant
                .files
                .first()
                .and_then(|f| f.quants.get(DEFAULT_QUANT))
                .map(|q| q.size_mb)
                .unwrap_or(0);
            let dac_size = oute
                .shared_files
                .first()
                .and_then(|sf| sf.files.first())
                .map(|f| f.size_mb)
                .unwrap_or(0);

            out.push(ModelListEntry {
                name: variant.name.clone(),
                engine_id: "outetts".into(),
                format: "GGUF + ONNX".into(),
                license: "Apache 2.0".into(),
                size_mb: backbone_size + dac_size,
                installed: essential_present,
                essential_present,
                dest: vdir.to_string_lossy().to_string(),
                supported: true,
                note: None,
            });
        }
    }

    if let Ok(vox) = parse_voxcpm2_engine() {
        for variant in &vox.variants {
            let vdir = vox_variant_dir(app, &variant.name);
            let adir = vox_acoustic_dir(app);

            // The Acoustic F16 GGUF is shared between all BaseLM quants
            // (same pattern as the shared Qwen3-TTS tokenizer), so each row
            // reports the combined BaseLM + Acoustic size, like Qwen3 rows do.
            let acoustic_file = vox.shared_files.first().and_then(|sf| sf.files.first());
            let acoustic_present = acoustic_file
                .map(|f| adir.join(&f.filename).exists())
                .unwrap_or(false);
            let acoustic_size = acoustic_file.map(|f| f.size_mb).unwrap_or(0);

            let Some(base_lm_file) = variant.files.first() else {
                continue;
            };

            // One row per quantization; smaller downloads first.
            let mut quants: Vec<(&String, &QuantInfo)> = base_lm_file.quants.iter().collect();
            quants.sort_by_key(|(_, q)| q.size_mb);

            for (quant_name, quant) in quants {
                let local_name = base_lm_file.filename_template.replace("{quant}", quant_name);
                let essential_present = vdir.join(&local_name).exists() && acoustic_present;

                out.push(ModelListEntry {
                    name: format!("{} {}", variant.name, quant_name),
                    engine_id: "voxcpm2".into(),
                    format: "GGUF".into(),
                    license: "Apache 2.0".into(),
                    size_mb: quant.size_mb + acoustic_size,
                    installed: essential_present,
                    essential_present,
                    dest: vdir.to_string_lossy().to_string(),
                    supported: true,
                    note: None,
                });
            }
        }
    }

    if let Ok(a8) = parse_audio8_engine() {
        for variant in &a8.variants {
            let dir = audio8_dir(app);
            let Some(file) = variant.files.first() else {
                continue;
            };
            let mut quants: Vec<(&String, &QuantInfo)> = file.quants.iter().collect();
            quants.sort_by_key(|(_, q)| q.size_mb);

            for (quant_name, quant) in quants {
                let local_name = audio8_filename(variant, quant_name).unwrap_or_default();
                let present = dir.join(&local_name).exists();

                out.push(ModelListEntry {
                    name: format!("{} {}", variant.name, quant_name),
                    engine_id: "audio8".into(),
                    format: "GGUF".into(),
                    license: "Apache 2.0".into(),
                    size_mb: quant.size_mb,
                    installed: present,
                    essential_present: present,
                    dest: dir.to_string_lossy().to_string(),
                    supported: true,
                    note: None,
                });
            }
        }
    }

    // ZONOS3-Mini: the model row, the optional official voices and the optional
    // voice-design bundle are three separate rows, like the other engines.
    if parse_zonos3_engine().is_ok() {
        let dir = zonos3_dir(app);
        let core_installed = zonos3_core_installed(app);
        out.push(ModelListEntry {
            name: ZONOS3_ROW.into(),
            engine_id: "zonos3".into(),
            format: "GGUF".into(),
            license: "Apache 2.0".into(),
            size_mb: 663 + 452 + 45,
            installed: core_installed,
            essential_present: core_installed,
            dest: dir.to_string_lossy().to_string(),
            supported: true,
            note: None,
        });
        out.push(ModelListEntry {
            name: ZONOS3_VOICES_ROW.into(),
            engine_id: "zonos3".into(),
            format: "audio + embeddings".into(),
            license: "Apache 2.0".into(),
            size_mb: 21,
            installed: zonos3_voices_installed(app),
            essential_present: true,
            dest: zonos3_voices_dir(app).to_string_lossy().to_string(),
            supported: true,
            note: Some("Optional: the 27 official voices (Italian Ginevra and Lorenzo among them).".into()),
        });
        out.push(ModelListEntry {
            name: ZONOS3_STEER_ROW.into(),
            engine_id: "zonos3".into(),
            format: "GGUF".into(),
            license: "Apache 2.0".into(),
            size_mb: 1,
            installed: zonos3_steer_installed(app),
            essential_present: true,
            dest: dir.to_string_lossy().to_string(),
            supported: true,
            note: Some("Optional: enables the voice-design controls (gender, age, texture, mood, pace, accent).".into()),
        });
    }

    out
}

pub fn is_model_installed(name: &str, app: &AppHandle) -> bool {
    list_models(app)
        .iter()
        .any(|m| m.name == name && m.installed)
}

pub fn remove_model(name: &str, app: &AppHandle) -> Result<(), String> {
    // ZONOS3-Mini rows: the core row removes the three model files (never the
    // voices), the voices row its clips/embeddings, the steer row its bundle.
    if name == ZONOS3_ROW {
        if let Ok(files) = zonos3_core_files() {
            for file in files {
                let path = zonos3_dir(app).join(&file.filename);
                if path.exists() {
                    std::fs::remove_file(&path)
                        .map_err(|e| format!("failed to remove {}: {e}", path.display()))?;
                }
            }
        }
        let _ = app.emit("engine-status-changed", ());
        return Ok(());
    }
    if name == ZONOS3_VOICES_ROW {
        let dir = zonos3_voices_dir(app);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)
                .map_err(|e| format!("failed to remove {}: {e}", dir.display()))?;
        }
        let _ = app.emit("engine-status-changed", ());
        return Ok(());
    }
    if name == ZONOS3_STEER_ROW {
        if let Ok(file) = zonos3_steer_file() {
            let path = zonos3_dir(app).join(&file.filename);
            if path.exists() {
                std::fs::remove_file(&path)
                    .map_err(|e| format!("failed to remove {}: {e}", path.display()))?;
            }
        }
        let _ = app.emit("engine-status-changed", ());
        return Ok(());
    }

    // Audio8 per-quant rows: each row is one standalone GGUF.
    if let Ok(a8) = parse_audio8_engine() {
        if let Some((variant, quant)) = audio8_row_quant(name, &a8) {
            if let Some(local_name) = audio8_filename(variant, &quant) {
                let path = audio8_dir(app).join(&local_name);
                if path.exists() {
                    std::fs::remove_file(&path)
                        .map_err(|e| format!("failed to remove {}: {e}", path.display()))?;
                }
            }
            return Ok(());
        }
    }
    // VoxCPM2 per-quant rows: remove only that row's BaseLM file; the shared
    // Acoustic GGUF is removed only when no BaseLM quant remains installed
    // (same shared-file rule as the Qwen3-TTS tokenizer).
    if let Ok(vox) = parse_voxcpm2_engine() {
        if let Some((variant, quant)) = vox_row_quant(name, &vox) {
            let vdir = vox_variant_dir(app, &variant.name);
            if name == variant.name {
                // Legacy bare row name: remove every BaseLM of the variant.
                if vdir.exists() {
                    std::fs::remove_dir_all(&vdir)
                        .map_err(|e| format!("failed to remove {}: {e}", vdir.display()))?;
                }
            } else if let Some(local_name) = vox_base_lm_filename(variant, &quant) {
                let path = vdir.join(&local_name);
                if path.exists() {
                    std::fs::remove_file(&path)
                        .map_err(|e| format!("failed to remove {}: {e}", path.display()))?;
                }
            }

            let any_base_lm_left = variant
                .files
                .first()
                .map(|f| {
                    f.quants
                        .keys()
                        .any(|q| vdir.join(f.filename_template.replace("{quant}", q)).exists())
                })
                .unwrap_or(false);
            if !any_base_lm_left {
                if vdir.exists() {
                    std::fs::remove_dir_all(&vdir)
                        .map_err(|e| format!("failed to remove {}: {e}", vdir.display()))?;
                }
                let adir = vox_acoustic_dir(app);
                if adir.exists() {
                    std::fs::remove_dir_all(&adir)
                        .map_err(|e| format!("failed to remove {}: {e}", adir.display()))?;
                }
            }
            let _ = app.emit("engine-status-changed", ());
            return Ok(());
        }
    }

    let dest_path = variant_dir(app, name);
    if dest_path.exists() {
        std::fs::remove_dir_all(&dest_path)
            .map_err(|e| format!("failed to remove {}: {e}", dest_path.display()))?;
    }
    let oute_path = oute_variant_dir(app, name);
    if oute_path.exists() {
        std::fs::remove_dir_all(&oute_path)
            .map_err(|e| format!("failed to remove {}: {e}", oute_path.display()))?;
    }
    let _ = app.emit("engine-status-changed", ());
    Ok(())
}

pub async fn download_model(
    name: &str,
    app: &AppHandle,
) -> Result<ModelDownloadResult, String> {
    // One download per row at a time. The UI disables the buttons, but the
    // backend must not rely on that: two writers on the same `<file>.part`
    // would corrupt the download, and a stale window could ask twice.
    let _claim = claim_download(name)?;
    download_model_claimed(name, app).await
}

/// Marks a row as downloading until the returned claim is dropped.
#[derive(Debug)]
struct DownloadClaim(String);

impl Drop for DownloadClaim {
    fn drop(&mut self) {
        if let Ok(mut set) = download_claims().lock() {
            set.remove(&self.0);
        }
    }
}

fn download_claims() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static CLAIMS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    CLAIMS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

fn claim_download(name: &str) -> Result<DownloadClaim, String> {
    let mut set = download_claims()
        .lock()
        .map_err(|_| "download lock poisoned".to_string())?;
    if !set.insert(name.to_string()) {
        return Err(format!(
            "'{name}' is already downloading. Wait for it to finish: starting a second one would write the same file twice."
        ));
    }
    Ok(DownloadClaim(name.to_string()))
}

async fn download_model_claimed(
    name: &str,
    app: &AppHandle,
) -> Result<ModelDownloadResult, String> {
    if name == ZONOS3_ROW || name == ZONOS3_VOICES_ROW || name == ZONOS3_STEER_ROW {
        return download_zonos3(name, app).await;
    }

    if let Ok(a8) = parse_audio8_engine() {
        if let Some((variant, quant)) = audio8_row_quant(name, &a8) {
            return download_audio8_model(variant, &quant, app).await;
        }
    }

    if let Ok(vox) = parse_voxcpm2_engine() {
        if let Some((variant, quant)) = vox_row_quant(name, &vox) {
            return download_voxcpm2_model(variant, &quant, &vox, app).await;
        }
    }

    if let Ok(oute) = parse_oute_engine() {
        if oute.variants.iter().any(|v| v.name == name) {
            return download_outetts_model(name, &oute, app).await;
        }
    }

    let qwen = parse_qwen_engine()?;

    let variant = qwen
        .variants
        .iter()
        .find(|v| v.name == name)
        .ok_or_else(|| format!("variant '{}' not found in registry", name))?;

    // The qwen-tts binary ships inside the installer (bundled sidecar);
    // here we only download the GGUF model files.
    let dest_root = variant_dir(app, &variant.name);
    std::fs::create_dir_all(&dest_root)
        .map_err(|e| format!("create dest dir: {e}"))?;

    let mut total_bytes: u64 = 0;
    let mut files: Vec<String> = Vec::new();

    // Download talker GGUF
    if let Some(talker_file) = variant.files.first() {
        if let Some(quant) = talker_file.quants.get(DEFAULT_QUANT) {
            let local_name = talker_filename(DEFAULT_QUANT);
            let dest = dest_root.join(&local_name);
            if dest.exists() {
                let _ = app.emit("model-progress", serde_json::json!({
                    "model": name, "file": local_name, "phase": "already_present",
                    "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
                }));
            } else {
                download_to_file_async(
                    app,
                    &format!("{}:{}", name, local_name),
                    &local_name,
                    &quant.url,
                    &dest,
                )
                .await?;
            }
            let size = std::fs::metadata(&dest)
                .map(|m| m.len())
                .unwrap_or(0);
            total_bytes += size;
            files.push(local_name);
        }
    }

    // Download shared tokenizer
    if let Some(tokenizer_file) = qwen.shared_files.first() {
        if let Some(quant) = tokenizer_file.quants.get(DEFAULT_QUANT) {
            let tdir = tokenizer_dir(app);
            std::fs::create_dir_all(&tdir)
                .map_err(|e| format!("create tokenizer dir: {e}"))?;
            let local_name = tokenizer_filename(DEFAULT_QUANT);
            let dest = tdir.join(&local_name);
            if dest.exists() {
                let _ = app.emit("model-progress", serde_json::json!({
                    "model": name, "file": local_name, "phase": "already_present",
                    "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
                }));
            } else {
                download_to_file_async(
                    app,
                    &format!("{}:tokenizer", name),
                    &local_name,
                    &quant.url,
                    &dest,
                )
                .await?;
            }
            let size = std::fs::metadata(&dest)
                .map(|m| m.len())
                .unwrap_or(0);
            total_bytes += size;
            files.push(local_name);
        }
    }

    let _ = app.emit("engine-status-changed", ());

    Ok(ModelDownloadResult {
        model_name: name.to_string(),
        installed: true,
        total_bytes,
        files,
        path: dest_root.to_string_lossy().to_string(),
    })
}

/// Download BaseLM GGUF (selected quantization) + shared Acoustic GGUF
/// for a VoxCPM2 variant. The Acoustic file is shared between quants and
/// is skipped when already on disk.
async fn download_audio8_model(
    variant: &VoxVariantDef,
    quant_name: &str,
    app: &AppHandle,
) -> Result<ModelDownloadResult, String> {
    let name = variant.name.as_str();
    let dest_root = audio8_dir(app);
    std::fs::create_dir_all(&dest_root).map_err(|e| format!("create dest dir: {e}"))?;

    let file = variant
        .files
        .first()
        .ok_or_else(|| format!("audio8 variant '{}' declares no files", variant.name))?;
    let quant = file.quants.get(quant_name).ok_or_else(|| {
        format!(
            "quant '{}' not found for audio8 variant '{}'",
            quant_name, variant.name
        )
    })?;
    let local_name = audio8_filename(variant, quant_name)
        .ok_or_else(|| "audio8 filename_template missing in the registry".to_string())?;
    let dest = dest_root.join(&local_name);

    if dest.exists() {
        let _ = app.emit(
            "model-progress",
            serde_json::json!({
                "model": name, "file": local_name, "phase": "already_present",
                "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
            }),
        );
    } else {
        download_to_file_async(
            app,
            &format!("{}:{}", name, local_name),
            &local_name,
            &quant.url,
            &dest,
        )
        .await?;
    }

    let total_bytes = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    Ok(ModelDownloadResult {
        model_name: name.to_string(),
        installed: true,
        total_bytes,
        files: vec![local_name],
        path: dest.to_string_lossy().to_string(),
    })
}

async fn download_zonos3(name: &str, app: &AppHandle) -> Result<ModelDownloadResult, String> {
    let dir = zonos3_dir(app);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create dest dir: {e}"))?;

    // Voices live in their own tree (voices/<language>/<file>) because the
    // engine lists that folder itself as its default voices directory.
    if name == ZONOS3_VOICES_ROW {
        let voices_dir = zonos3_voices_dir(app);
        std::fs::create_dir_all(&voices_dir).map_err(|e| format!("create dest dir: {e}"))?;
        let mut total_bytes = 0u64;
        let mut files: Vec<String> = Vec::new();
        for file in zonos3_voice_files()? {
            let dest = voices_dir.join(&file.language).join(&file.filename);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("create dest dir: {e}"))?;
            }
            if dest.exists() {
                let _ = app.emit(
                    "model-progress",
                    serde_json::json!({
                        "model": name, "file": file.filename, "phase": "already_present",
                        "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
                    }),
                );
            } else {
                download_to_file_async(
                    app,
                    &format!("{}:{}", name, file.filename),
                    &file.filename,
                    &file.url,
                    &dest,
                )
                .await?;
            }
            total_bytes += std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            files.push(file.filename);
        }
        return Ok(ModelDownloadResult {
            model_name: name.to_string(),
            installed: zonos3_voices_installed(app),
            total_bytes,
            files,
            path: voices_dir.to_string_lossy().to_string(),
        });
    }

    // Core row (backbone + decoder + speaker encoder) or the steer bundle.
    let targets: Vec<ZonosRemoteFile> = if name == ZONOS3_STEER_ROW {
        vec![zonos3_steer_file()?]
    } else {
        zonos3_core_files()?
    };

    let mut total_bytes = 0u64;
    let mut files: Vec<String> = Vec::new();
    for file in targets {
        let dest = dir.join(&file.filename);
        if dest.exists() {
            let _ = app.emit(
                "model-progress",
                serde_json::json!({
                    "model": name, "file": file.filename, "phase": "already_present",
                    "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
                }),
            );
        } else {
            download_to_file_async(
                app,
                &format!("{}:{}", name, file.filename),
                &file.filename,
                &file.url,
                &dest,
            )
            .await?;
        }
        total_bytes += std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
        files.push(file.filename);
    }

    let installed = if name == ZONOS3_STEER_ROW {
        zonos3_steer_installed(app)
    } else {
        zonos3_core_installed(app)
    };
    let _ = app.emit("engine-status-changed", ());
    Ok(ModelDownloadResult {
        model_name: name.to_string(),
        installed,
        total_bytes,
        files,
        path: dir.to_string_lossy().to_string(),
    })
}

async fn download_voxcpm2_model(
    variant: &VoxVariantDef,
    quant_name: &str,
    vox: &VoxEngineDef,
    app: &AppHandle,
) -> Result<ModelDownloadResult, String> {
    let name = variant.name.as_str();
    let dest_root = vox_variant_dir(app, &variant.name);
    std::fs::create_dir_all(&dest_root)
        .map_err(|e| format!("create dest dir: {e}"))?;

    let mut total_bytes: u64 = 0;
    let mut files: Vec<String> = Vec::new();

    // Download BaseLM GGUF in the quantization chosen in the Models panel.
    if let Some(base_lm_file) = variant.files.first() {
        let quant = base_lm_file.quants.get(quant_name).ok_or_else(|| {
            format!("quant '{}' not found for voxcpm2 variant '{}'", quant_name, variant.name)
        })?;
        let local_name = base_lm_file.filename_template.replace("{quant}", quant_name);
        let dest = dest_root.join(&local_name);
        if dest.exists() {
            let _ = app.emit("model-progress", serde_json::json!({
                "model": name, "file": local_name, "phase": "already_present",
                "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
            }));
        } else {
            download_to_file_async(
                app,
                &format!("{}:{}", name, local_name),
                &local_name,
                &quant.url,
                &dest,
            )
            .await?;
        }
        let size = std::fs::metadata(&dest)
            .map(|m| m.len())
            .unwrap_or(0);
        total_bytes += size;
        files.push(local_name);
    }

    // Download shared Acoustic GGUF
    for shared in &vox.shared_files {
        let subdir = match shared.name.as_str() {
            "acoustic" => "acoustic",
            other => other,
        };
        let dest_dir = app_models_root(app).join("voxcpm2").join(subdir);
        std::fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("create {} dir: {e}", subdir))?;

        for file in &shared.files {
            let local_name = &file.filename;
            let dest = dest_dir.join(local_name);
            if dest.exists() {
                let _ = app.emit("model-progress", serde_json::json!({
                    "model": name, "file": local_name, "phase": "already_present",
                    "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
                }));
            } else {
                download_to_file_async(
                    app,
                    &format!("{}:{}", name, local_name),
                    local_name,
                    &file.url,
                    &dest,
                )
                .await?;
            }
            let size = std::fs::metadata(&dest)
                .map(|m| m.len())
                .unwrap_or(0);
            total_bytes += size;
            files.push(local_name.clone());
        }
    }

    let _ = app.emit("engine-status-changed", ());

    Ok(ModelDownloadResult {
        model_name: name.to_string(),
        installed: true,
        total_bytes,
        files,
        path: dest_root.to_string_lossy().to_string(),
    })
}

/// Download backbone GGUF + DAC ONNX for an OuteTTS variant.
async fn download_outetts_model(
    name: &str,
    oute: &OuteEngineDef,
    app: &AppHandle,
) -> Result<ModelDownloadResult, String> {
    let variant = oute
        .variants
        .iter()
        .find(|v| v.name == name)
        .ok_or_else(|| format!("variant '{}' not found in outetts registry", name))?;

    let dest_root = oute_variant_dir(app, &variant.name);
    std::fs::create_dir_all(&dest_root)
        .map_err(|e| format!("create dest dir: {e}"))?;

    let mut total_bytes: u64 = 0;
    let mut files: Vec<String> = Vec::new();

    if let Some(backbone_file) = variant.files.first() {
        if let Some(quant) = backbone_file.quants.get(DEFAULT_QUANT) {
            let local_name = format!("backbone-{}.gguf", DEFAULT_QUANT);
            let dest = dest_root.join(&local_name);
            if dest.exists() {
                let _ = app.emit("model-progress", serde_json::json!({
                    "model": name, "file": local_name, "phase": "already_present",
                    "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
                }));
            } else {
                download_to_file_async(
                    app,
                    &format!("{}:{}", name, local_name),
                    &local_name,
                    &quant.url,
                    &dest,
                )
                .await?;
            }
            let size = std::fs::metadata(&dest)
                .map(|m| m.len())
                .unwrap_or(0);
            total_bytes += size;
            files.push(local_name);
        }
    }

    for shared in &oute.shared_files {
        let subdir = match shared.name.as_str() {
            "dac_codec" => "dac",
            "default_speaker" => "speakers",
            other => other,
        };
        let dest_dir = app_models_root(app).join("outetts").join(subdir);
        std::fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("create {} dir: {e}", subdir))?;

        for file in &shared.files {
            let local_name = &file.filename;
            let dest = dest_dir.join(local_name);
            if dest.exists() {
                let _ = app.emit("model-progress", serde_json::json!({
                    "model": name, "file": local_name, "phase": "already_present",
                    "bytes": 0, "total": 0, "speed_bps": 0, "eta_seconds": null
                }));
            } else {
                download_to_file_async(
                    app,
                    &format!("{}:{}", name, local_name),
                    local_name,
                    &file.url,
                    &dest,
                )
                .await?;
            }
            let size = std::fs::metadata(&dest)
                .map(|m| m.len())
                .unwrap_or(0);
            total_bytes += size;
            files.push(local_name.clone());
        }
    }

    // Write the bundled Italian speaker profile (no download needed).
    const IT_SPEAKER_JSON: &str = include_str!("../assets/speakers/it-male-narrator.json");
    let speakers_dir = app_models_root(app).join("outetts").join("speakers");
    let it_speaker_path = speakers_dir.join("it-male-narrator.json");
    if !it_speaker_path.exists() {
        std::fs::create_dir_all(&speakers_dir)
            .map_err(|e| format!("create speakers dir: {e}"))?;
        std::fs::write(&it_speaker_path, IT_SPEAKER_JSON)
            .map_err(|e| format!("write it-male-narrator.json: {e}"))?;
    }

    let _ = app.emit("engine-status-changed", ());

    Ok(ModelDownloadResult {
        model_name: name.to_string(),
        installed: true,
        total_bytes,
        files,
        path: dest_root.to_string_lossy().to_string(),
    })
}


fn app_models_root(_app: &AppHandle) -> PathBuf {
    crate::config::paths::models_dir()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vox_row_quant_maps_per_quant_rows() {
        let vox = parse_voxcpm2_engine().expect("voxcpm2 engine in registry");

        let (variant, quant) = vox_row_quant("VoxCPM2 Q8_0", &vox).expect("Q8_0 row");
        assert_eq!(variant.name, "VoxCPM2");
        assert_eq!(quant, "Q8_0");
        assert_eq!(
            vox_base_lm_filename(variant, &quant).as_deref(),
            Some("VoxCPM2-BaseLM-Q8_0.gguf")
        );

        let (variant, quant) = vox_row_quant("VoxCPM2 F16", &vox).expect("F16 row");
        assert_eq!(variant.name, "VoxCPM2");
        assert_eq!(quant, "F16");
        assert_eq!(
            vox_base_lm_filename(variant, &quant).as_deref(),
            Some("VoxCPM2-BaseLM-F16.gguf")
        );
    }

    #[test]
    fn vox_row_quant_bare_name_falls_back_to_default_quant() {
        let vox = parse_voxcpm2_engine().expect("voxcpm2 engine in registry");
        let (_, quant) = vox_row_quant("VoxCPM2", &vox).expect("legacy bare row");
        assert_eq!(quant, VOX_DEFAULT_QUANT);
    }

    #[test]
    fn vox_row_quant_rejects_unknown_names() {
        let vox = parse_voxcpm2_engine().expect("voxcpm2 engine in registry");
        assert!(vox_row_quant("VoxCPM2 Q4_K_M", &vox).is_none());
        assert!(vox_row_quant("Qwen3-TTS 1.7B", &vox).is_none());
    }
}

#[cfg(test)]
mod zonos3_registry_tests {
    use super::*;

    #[test]
    fn core_files_are_the_backbone_the_decoder_and_the_speaker_encoder() {
        let files = zonos3_core_files().expect("zonos3 in registry");
        let names: Vec<&str> = files.iter().map(|f| f.filename.as_str()).collect();
        assert_eq!(names, vec!["backbone-ptq.gguf", "zac-keep2.gguf", "spk-encoder.gguf"]);
        assert!(files.iter().all(|f| f.url.starts_with("https://huggingface.co/Zyphra/ZONOS3-Mini/")));
    }

    #[test]
    fn voice_files_are_clip_plus_embedding_for_all_27_official_voices() {
        let files = zonos3_voice_files().expect("voices in registry");
        // 27 voices x (clip + embedding)
        assert_eq!(files.len(), 54);
        assert!(files
            .iter()
            .any(|f| f.language == "Italian" && f.filename == "Ginevra_it_F_1.mp3"));
        // The Mandarin folder contains a space: the stored URL must be encoded.
        assert!(files.iter().all(|f| !f.url.contains(' ')));
    }

    #[test]
    fn the_optional_voice_design_bundle_is_the_small_steer_file() {
        let steer = zonos3_steer_file().expect("steer in registry");
        assert_eq!(steer.filename, "steer.gguf");
        assert!(steer.url.ends_with("/steer.gguf"));
    }

    #[test]
    fn the_three_panel_rows_have_distinct_names() {
        assert_ne!(ZONOS3_ROW, ZONOS3_VOICES_ROW);
        assert_ne!(ZONOS3_ROW, ZONOS3_STEER_ROW);
        assert_ne!(ZONOS3_VOICES_ROW, ZONOS3_STEER_ROW);
    }
}

#[cfg(test)]
mod download_claim_tests {
    use super::*;

    #[test]
    fn a_second_download_of_the_same_row_is_refused_until_the_first_ends() {
        // Phase 1: claim, second attempt fails.
        {
            let _first = claim_download("ZONOS3-Mini").expect("first claim");
            let second = claim_download("ZONOS3-Mini");
            assert!(second.is_err(), "a second claim must be refused");
            // Another row is still free.
            let other = claim_download("ZONOS3-Mini voices").expect("different row");
            drop(other);
        }
        // Phase 2: after the first claim is dropped the row can be claimed again.
        let again = claim_download("ZONOS3-Mini").expect("claim after release");
        drop(again);
    }

    #[test]
    fn the_refusal_explains_what_to_do() {
        let _first = claim_download("Qwen3-TTS-12Hz-0.6B-Base").expect("first claim");
        let err = claim_download("Qwen3-TTS-12Hz-0.6B-Base").unwrap_err();
        assert!(err.contains("already downloading"), "message: {err}");
    }
}
