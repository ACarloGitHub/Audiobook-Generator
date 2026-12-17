//! Storage of the Assistant chat: sessions, the agent's book register and the
//! debug trace. Everything lives in the app data folder, hidden from the user:
//! the register is a working note for agents, not a document for people.

use std::path::{Path, PathBuf};

use anyhow::Context;
use sha2::{Digest, Sha256};

/// Stable folder name for a book: readable prefix plus a short hash so two
/// books with similar titles never collide.
pub fn book_key(book_dir: &str) -> String {
    let norm = book_dir.replace('\\', "/").to_lowercase();
    let safe: String = norm
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let prefix: String = safe.chars().take(40).collect();
    let mut hasher = Sha256::new();
    hasher.update(norm.as_bytes());
    let hash = format!("{:x}", hasher.finalize());
    format!("{prefix}-{}", &hash[..8])
}

fn assistant_root() -> PathBuf {
    crate::config::paths::app_data_dir().join("assistant")
}

pub fn sessions_dir(key: &str) -> PathBuf {
    assistant_root().join("sessions").join(key)
}

pub fn session_path(key: &str, id: &str) -> PathBuf {
    sessions_dir(key).join(format!("{id}.json"))
}

pub fn debug_path(key: &str, id: &str) -> PathBuf {
    sessions_dir(key).join(format!("{id}.jsonl"))
}

pub fn register_path(key: &str) -> PathBuf {
    assistant_root().join("books").join(key).join("register.md")
}

fn register_state_path(key: &str) -> PathBuf {
    assistant_root().join("books").join(key).join("register.state.json")
}

/// All sessions of a book, newest first: id, title, dates, closed flag.
pub fn list_sessions(key: &str) -> Vec<serde_json::Value> {
    let mut out: Vec<serde_json::Value> = Vec::new();
    let Ok(entries) = std::fs::read_dir(sessions_dir(key)) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let parsed: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        // Never list an empty shell: a conversation exists from the first message.
        let count = parsed
            .get("messages")
            .and_then(|m| m.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if count == 0 {
            continue;
        }
        out.push(serde_json::json!({
            "id": id,
            "title": parsed.get("title").and_then(|v| v.as_str()).unwrap_or("New chat"),
            "created_at": parsed.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0),
            "updated_at": parsed.get("updated_at").and_then(|v| v.as_i64()).unwrap_or(0),
            "closed": parsed.get("closed").and_then(|v| v.as_bool()).unwrap_or(false),
        }));
    }
    out.sort_by(|a, b| {
        let ua = a.get("updated_at").and_then(|v| v.as_i64()).unwrap_or(0);
        let ub = b.get("updated_at").and_then(|v| v.as_i64()).unwrap_or(0);
        ub.cmp(&ua)
    });
    out
}

fn file_hash(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            format!("{:x}", hasher.finalize())
        }
        Err(_) => "missing".to_string(),
    }
}

/// Fingerprint of the facts the register relies on: the cast file and the
/// voice archive. When this changes, the register is stale and the agent must
/// refresh it before trusting it.
pub fn facts_fingerprint(book_dir: &Path) -> String {
    let cast = file_hash(&book_dir.join("cast").join("cast.json"));
    let voices = file_hash(&crate::config::paths::reference_voices_dir().join("voices.json"));
    format!("{cast}:{voices}")
}

/// The agent's register for a book and whether facts changed since it was last
/// written.
pub fn register_load(book_dir: &Path, key: &str) -> (String, bool) {
    let text = std::fs::read_to_string(register_path(key)).unwrap_or_default();
    let stored = std::fs::read_to_string(register_state_path(key))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("fingerprint").and_then(|f| f.as_str()).map(str::to_string));
    let current = facts_fingerprint(book_dir);
    let stale = match stored {
        Some(fp) => fp != current,
        None => !text.trim().is_empty() || book_dir.join("cast").join("cast.json").exists(),
    };
    (text, stale)
}

/// Save the register and record the facts it was written against.
pub fn register_save(book_dir: &Path, key: &str, text: &str) -> anyhow::Result<()> {
    let path = register_path(key);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    std::fs::write(&path, text).with_context(|| "cannot write the register")?;
    let state = serde_json::json!({ "fingerprint": facts_fingerprint(book_dir) });
    std::fs::write(register_state_path(key), state.to_string())
        .with_context(|| "cannot write the register state")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_book_key_is_stable_and_safe() {
        let a = book_key("W:\\Documenti\\Audiobook Generator\\Il Signore degli Anelli");
        let b = book_key("w:/documenti/audiobook generator/il signore degli anelli");
        assert_eq!(a, b, "path separators and case do not change the key");
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert_ne!(a, book_key("W:\\Documenti\\altri\\libro"));
    }

    #[test]
    fn the_register_goes_stale_when_the_cast_changes() {
        let key = format!("test-register-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("abg-register-book-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cast")).unwrap();
        std::fs::write(dir.join("cast").join("cast.json"), "{}").unwrap();

        let (text, stale) = register_load(&dir, &key);
        assert!(text.is_empty());
        assert!(stale, "a book with a cast and no register is stale");

        register_save(&dir, &key, "Decisions so far").unwrap();
        let (text, stale) = register_load(&dir, &key);
        assert_eq!(text, "Decisions so far");
        assert!(!stale, "freshly written register is not stale");

        std::fs::write(dir.join("cast").join("cast.json"), r#"{"changed": true}"#).unwrap();
        let (_, stale) = register_load(&dir, &key);
        assert!(stale, "changed cast makes the register stale");

        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(sessions_dir(&key).parent().unwrap().parent().unwrap().join("books").join(&key));
    }
}
