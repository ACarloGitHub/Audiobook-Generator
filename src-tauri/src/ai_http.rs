// ai_http.rs — the HTTP client for AI servers that live next to the user.
//
// tauri-plugin-http stamps the WebView origin on every request it sends
// (`Origin: http://tauri.localhost` on Windows). Local AI servers — llama.cpp
// and the other frameworks — refuse an origin they do not know, so the requests
// of a local profile never reached the model. A desktop client has no origin to
// declare: requests to local addresses travel through this command, which sends
// the headers it is given and nothing else. Remote providers keep using the
// plugin.
//
// The command does one thing: one HTTP request to the address the user typed.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::task::AbortHandle;

/// Running requests, by the id the caller chose: a cancel request finds them here.
static RUNNING: LazyLock<Mutex<HashMap<String, AbortHandle>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const DEFAULT_TIMEOUT_MS: u64 = 180_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

#[derive(Debug, Serialize)]
pub struct AiHttpResponse {
    pub status: u16,
    pub status_text: String,
    pub body: String,
}

#[tauri::command]
pub async fn ai_http_request(
    request_id: String,
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
    timeout_ms: Option<u64>,
) -> Result<AiHttpResponse, String> {
    let parsed = reqwest::Url::parse(&url).map_err(|e| format!("Invalid address \"{url}\": {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "Address \"{url}\" uses \"{other}\": only http and https are allowed."
            ))
        }
    }
    let method = reqwest::Method::from_bytes(method.as_bytes())
        .map_err(|_| format!("Invalid method \"{method}\""))?;
    let timeout =
        Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).min(MAX_TIMEOUT_MS));

    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("HTTP client: {e}"))?;

    let mut request = client.request(method, parsed);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request.body(body);
    }

    let task = tokio::spawn(async move {
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let status_text = status.canonical_reason().unwrap_or("").to_string();
        let body = response.text().await.map_err(|e| e.to_string())?;
        Ok(AiHttpResponse {
            status: status.as_u16(),
            status_text,
            body,
        })
    });

    if let Ok(mut running) = RUNNING.lock() {
        running.insert(request_id.clone(), task.abort_handle());
    }

    let result = task.await.map_err(|e| {
        if e.is_cancelled() {
            "Request cancelled".to_string()
        } else {
            format!("Request failed: {e}")
        }
    });

    if let Ok(mut running) = RUNNING.lock() {
        running.remove(&request_id);
    }

    result?
}

#[tauri::command]
pub fn ai_http_cancel(request_id: String) {
    if let Ok(mut running) = RUNNING.lock() {
        if let Some(handle) = running.remove(&request_id) {
            handle.abort();
        }
    }
}
