//! Encrypted credential storage for AI provider API keys (ported from AuraWrite).
//!
//! Keys are encrypted with AES-256-GCM using a machine-specific key derived
//! from hostname + username + OS name, and stored in `<app_data_dir>/secrets.enc`
//! as base64-encoded JSON.
//!
//! The store functions take an explicit path so tests work in a temporary
//! folder instead of touching the user's own secrets file.

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tauri::State;

const KEY_SALT: &[u8] = b"audiobook-generator-api-keys-v1-";

pub struct SecretsState {
    pub store: Mutex<HashMap<String, String>>,
}

#[derive(Serialize, Deserialize)]
struct SecretsFile {
    entries: String,
}

fn derive_key() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(KEY_SALT);
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "unknown".into());
    hasher.update(hostname.as_bytes());
    let username = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into());
    hasher.update(username.as_bytes());
    let os_name = sysinfo::System::name().unwrap_or_else(|| "unknown".into());
    hasher.update(os_name.as_bytes());
    let result = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&result);
    key
}

fn secrets_path() -> PathBuf {
    crate::config::paths::app_data_dir().join("secrets.enc")
}

fn encrypt(plaintext: &str, key: &[u8; 32]) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| e.to_string())?;
    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut combined = nonce_bytes.to_vec();
    combined.extend_from_slice(&ciphertext);
    Ok(BASE64.encode(&combined))
}

fn decrypt(encoded: &str, key: &[u8; 32]) -> Result<String, String> {
    let combined = BASE64.decode(encoded).map_err(|e| e.to_string())?;
    if combined.len() < 12 {
        return Err("encrypted data too short".into());
    }
    let (nonce_bytes, ciphertext) = combined.split_at(12);
    let nonce = Nonce::from_slice(nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| e.to_string())?;
    let plaintext = cipher
        .decrypt(nonce, ciphertext)
        .map_err(|e| e.to_string())?;
    String::from_utf8(plaintext).map_err(|e| e.to_string())
}

pub fn load_secrets_at(path: &Path) -> HashMap<String, String> {
    let key = derive_key();
    let Ok(contents) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(file) = serde_json::from_str::<SecretsFile>(&contents) else {
        return HashMap::new();
    };
    let Ok(decrypted) = decrypt(&file.entries, &key) else {
        return HashMap::new();
    };
    serde_json::from_str(&decrypted).unwrap_or_default()
}

pub fn save_secrets_at(path: &Path, data: &HashMap<String, String>) -> Result<(), String> {
    let key = derive_key();
    let json = serde_json::to_string(data).map_err(|e| e.to_string())?;
    let encrypted = encrypt(&json, &key)?;
    let file = SecretsFile { entries: encrypted };
    let file_json = serde_json::to_string(&file).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, file_json).map_err(|e| e.to_string())
}

pub fn load_secrets() -> HashMap<String, String> {
    load_secrets_at(&secrets_path())
}

#[tauri::command]
pub fn secrets_set(state: State<'_, SecretsState>, key: String, value: String) -> Result<(), String> {
    let mut data = state.store.lock().map_err(|e| e.to_string())?;
    data.insert(key, value);
    let result = save_secrets_at(&secrets_path(), &data);
    drop(data);
    result
}

#[tauri::command]
pub fn secrets_get(state: State<'_, SecretsState>, key: String) -> Result<Option<String>, String> {
    let data = state.store.lock().map_err(|e| e.to_string())?;
    Ok(data.get(&key).cloned())
}

#[tauri::command]
pub fn secrets_delete(state: State<'_, SecretsState>, key: String) -> Result<(), String> {
    let mut data = state.store.lock().map_err(|e| e.to_string())?;
    data.remove(&key);
    let result = save_secrets_at(&secrets_path(), &data);
    drop(data);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "abg_secrets_test_{}_{}.enc",
            tag,
            std::process::id()
        ))
    }

    #[test]
    fn encrypt_and_decrypt_round_trip() {
        let key = derive_key();
        let encrypted = encrypt("sk-test-secret-123", &key).expect("encrypt");
        assert!(
            !encrypted.contains("sk-test-secret-123"),
            "the ciphertext must not carry the plaintext: {encrypted}"
        );
        let decrypted = decrypt(&encrypted, &key).expect("decrypt");
        assert_eq!(decrypted, "sk-test-secret-123");
    }

    #[test]
    fn the_store_keeps_keys_encrypted_on_disk() {
        let path = temp_path("store");
        let _ = fs::remove_file(&path);

        let mut data = HashMap::new();
        data.insert("ai-api-key:openai".to_string(), "sk-secret-123".to_string());
        save_secrets_at(&path, &data).expect("save");

        let on_disk = fs::read_to_string(&path).expect("read file");
        assert!(
            !on_disk.contains("sk-secret-123"),
            "the file must not contain the key in clear: {on_disk}"
        );

        let loaded = load_secrets_at(&path);
        assert_eq!(
            loaded.get("ai-api-key:openai").map(String::as_str),
            Some("sk-secret-123")
        );

        // Removing a key leaves the rest in place.
        data.remove("ai-api-key:openai");
        data.insert("ai-api-key:anthropic".to_string(), "sk-ant-456".to_string());
        save_secrets_at(&path, &data).expect("save again");
        let loaded = load_secrets_at(&path);
        assert!(!loaded.contains_key("ai-api-key:openai"));
        assert_eq!(
            loaded.get("ai-api-key:anthropic").map(String::as_str),
            Some("sk-ant-456")
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_missing_or_unreadable_file_gives_an_empty_store() {
        let path = temp_path("missing");
        let _ = fs::remove_file(&path);
        assert!(load_secrets_at(&path).is_empty());

        let path = temp_path("garbage");
        fs::write(&path, "not json").expect("write");
        assert!(load_secrets_at(&path).is_empty());
        let _ = fs::remove_file(&path);
    }
}
