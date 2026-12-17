//! Web search and page fetch for the in-app agent: DuckDuckGo HTML (no key,
//! no account) and a URL read as plain text. Adapted from AuraWrite's
//! web_tools.rs (read-only reference); only the two actions the Assistant chat
//! exposes are kept. Nothing leaves the computer unless the caller turns the
//! internet search switch on: the search phrase and the address read.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

const MAX_FETCH_BYTES: usize = 200 * 1024;
const MAX_FETCH_CHARS: usize = 30_000;
const MAX_SNIPPET_LEN: usize = 300;
const MAX_RESULT_CHARS: usize = 6_000;

static LINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<a[^>]*class=['"]result-link['"][^>]*href=['"]([^'"]*)['"][^>]*>([\s\S]*?)</a>"#).unwrap()
});
static LINK_RE_ALT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<a[^>]*href=['"]([^'"]*)['"][^>]*class=['"]result-link['"][^>]*>([\s\S]*?)</a>"#).unwrap()
});
static SNIPPET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<td[^>]*class=['"]result-snippet['"][^>]*>([\s\S]*?)</td>"#).unwrap()
});
static SCRIPT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?si)<script[^>]*>.*?</script>").unwrap());
static STYLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?si)<style[^>]*>.*?</style>").unwrap());
static BLOCK_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)</(p|div|br|h[1-6]|li|tr|section|article)>").unwrap()
});
static BR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").unwrap());
static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+").unwrap());
static NL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

/// Percent-encode a query for `application/x-www-form-urlencoded`.
pub fn encode_query(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn html_unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&#x27;", "'")
        .replace("&hellip;", "…")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
}

fn strip_html(text: &str) -> String {
    let no_tags = TAG_RE.replace_all(text, " ");
    html_unescape(&no_tags)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Parse DuckDuckGo Lite / HTML result rows: title, url, snippet.
pub fn parse_results(html: &str, max: usize) -> Vec<(String, String, String)> {
    let mut results: Vec<(String, String, String)> = Vec::new();
    // The link and its snippet are often in two consecutive table rows: a
    // pending result takes the snippet of the next row when it has none yet.
    let mut pending: Option<(String, String, String)> = None;
    for row in html.split("<tr") {
        if results.len() >= max {
            break;
        }
        let mut url = String::new();
        let mut title = String::new();
        for re in [&*LINK_RE, &*LINK_RE_ALT] {
            if let Some(cap) = re.captures(row) {
                let u = html_unescape(&cap[1]);
                if u.starts_with("http") || u.starts_with("//") {
                    url = if u.starts_with("//") {
                        format!("https:{u}")
                    } else {
                        u
                    };
                    title = strip_html(&cap[2]);
                    break;
                }
            }
        }
        if !url.is_empty() {
            if let Some(previous) = pending.take() {
                results.push(previous);
            }
            if results.len() >= max {
                break;
            }
            let snippet = SNIPPET_RE
                .captures(row)
                .map(|cap| strip_html(&cap[1]))
                .unwrap_or_default();
            pending = Some((title, url, truncate(&snippet, MAX_SNIPPET_LEN)));
        } else if let Some(cap) = SNIPPET_RE.captures(row) {
            if let Some(current) = pending.as_mut() {
                if current.2.is_empty() {
                    current.2 = truncate(&strip_html(&cap[1]), MAX_SNIPPET_LEN);
                }
            }
        }
    }
    if let Some(last) = pending.take() {
        if results.len() < max {
            results.push(last);
        }
    }
    results.truncate(max);
    results
}

/// Turn an HTML page into readable plain text.
pub fn html_to_text(html: &str) -> String {
    let text = SCRIPT_RE.replace_all(html, " ");
    let text = STYLE_RE.replace_all(&text, " ");
    let text = BLOCK_TAG_RE.replace_all(&text, "\n");
    let text = BR_RE.replace_all(&text, "\n");
    let text = TAG_RE.replace_all(&text, " ");
    let text = html_unescape(&text);
    let text = WS_RE.replace_all(&text, " ");
    let text = NL_RE.replace_all(&text, "\n\n");
    text.trim().to_string()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// DuckDuckGo search. Returns a readable list; the query is the only thing sent.
pub async fn search(query: &str, limit: Option<usize>) -> Result<String, String> {
    let max = limit.unwrap_or(8).clamp(1, 20);
    let body = format!("q={}&kl=wt-wt", encode_query(query));
    let response = client()
        .post("https://lite.duckduckgo.com/lite/")
        .header("Accept", "text/html")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Referer", "https://lite.duckduckgo.com/")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| format!("search request failed: {e}"))?;
    let html = response
        .text()
        .await
        .map_err(|e| format!("search body failed: {e}"))?;
    if html.contains("anomaly-modal") || html.contains("bots use DuckDuckGo") {
        return Err(
            "DuckDuckGo asked for anti-bot verification: try again in a few minutes".to_string(),
        );
    }
    let results = parse_results(&html, max);
    if results.is_empty() {
        return Ok(format!("No results found for \"{query}\"."));
    }
    let mut lines = vec![format!("Found {} results for \"{query}\":", results.len())];
    for (i, (title, url, snippet)) in results.iter().enumerate() {
        if snippet.is_empty() {
            lines.push(format!("{}. {title} — {url}", i + 1));
        } else {
            lines.push(format!("{}. {title} — {url} ({snippet})", i + 1));
        }
    }
    let mut out = lines.join("\n");
    if out.chars().count() > MAX_RESULT_CHARS {
        out = truncate(&out, MAX_RESULT_CHARS);
    }
    Ok(out)
}

/// Read one URL as plain text (30 s, 200 KB of HTML, text capped).
pub async fn fetch(url: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid address \"{url}\": {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("only http and https addresses can be read: {url}"));
    }
    let response = client()
        .get(parsed)
        .send()
        .await
        .map_err(|e| format!("fetch failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("the page answered {} ({url})", response.status()));
    }
    let bytes = response.bytes().await.map_err(|e| format!("read failed: {e}"))?;
    let slice = &bytes[..bytes.len().min(MAX_FETCH_BYTES)];
    let html = String::from_utf8_lossy(slice);
    let text = html_to_text(&html);
    if text.is_empty() {
        return Ok(format!("(the page at {url} has no readable text)"));
    }
    Ok(truncate(&text, MAX_FETCH_CHARS))
}

#[tauri::command]
pub async fn web_search(query: String, limit: Option<usize>) -> Result<String, String> {
    search(&query, limit).await
}

#[tauri::command]
pub async fn web_fetch(url: String) -> Result<String, String> {
    fetch(&url).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_query_is_percent_encoded() {
        assert_eq!(encode_query("Dante Alighieri"), "Dante+Alighieri");
        assert_eq!(encode_query("città & sé"), "citt%C3%A0+%26+s%C3%A9");
    }

    #[test]
    fn duckduckgo_rows_become_title_url_and_snippet() {
        let html = r#"<tr><td><a rel="nofollow" href="https://example.org/dante" class='result-link'>Dante <b>Alighieri</b></a></td></tr>
        <tr><td class='result-snippet'>Poeta fiorentino, autore della <b>Commedia</b>.</td></tr>"#;
        let rows = parse_results(html, 5);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "Dante Alighieri");
        assert_eq!(rows[0].1, "https://example.org/dante");
        assert!(rows[0].2.contains("Poeta fiorentino"));
    }

    #[test]
    fn a_page_loses_its_scripts_tags_and_entities() {
        let html = "<html><head><style>p{color:red}</style><script>alert(1)</script></head><body><h1>Titolo</h1><p>Un &amp; due</p></body></html>";
        let text = html_to_text(html);
        assert!(text.contains("Titolo"));
        assert!(text.contains("Un & due"));
        assert!(!text.contains("alert"));
        assert!(!text.contains("color:red"));
    }
}
