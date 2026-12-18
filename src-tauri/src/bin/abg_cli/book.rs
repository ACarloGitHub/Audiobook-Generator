//! book tools of abg-cli.
use super::*;

pub(crate) fn tool_book(args: &serde_json::Value) -> Result<String> {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("chapters");
    match action {
        "load" => {
            let path = args .get("path") .and_then(|v| v.as_str()) .context("missing 'path'")?;
            let p = PathBuf::from(path);
            let chapters = input::extract_chapters_from(&p)?;
            // Title: explicit argument, otherwise the file name (same
            // fallback the desktop app uses when metadata is missing).
            let title = args .get("title") .and_then(|v| v.as_str()) .map(String::from) .or_else(|| p.file_stem().map(|s| s.to_string_lossy().into_owned())) .unwrap_or_else(|| "Untitled".to_string());
            let mut s = session_load();
            s.book_path = Some(path.to_string());
            s.book_title = Some(title.clone());
            session_save(&s)?;
            Ok(format_book_listing(&title, &chapters))
        }
        "chapters" => {
            let s = session_load();
            let path = s .book_path .as_deref() .context("no book loaded; use book action=load first")?;
            let chapters = input::extract_chapters_from(Path::new(path))?;
            Ok(format_book_listing(
                s.book_title.as_deref().unwrap_or("book"),
                &chapters, ))
        }
        // Read the text the app is about to synthesize. Same extraction as
        // `generate`, so an agent works on exactly the words that will be read.
        "text" => {
            let s = session_load();
            let path = s .book_path .as_deref() .context("no book loaded; use book action=load first")?;
            let chapters = input::extract_chapters_from(Path::new(path))?;
            if chapters.is_empty() {
                bail!("the book produced no chapters: nothing to read");
            }
            // The splitting rules belong to the language being read: the
            // document's own when the file declares one, otherwise the session's.
            let document = input::parse_document(Path::new(path)).ok();
            let preview_language = document .as_ref() .and_then(|b| b.language.clone()) .or_else(|| s.language.clone());
            let preview_language = preview_language.as_deref();
            let title = s.book_title.clone().unwrap_or_else(|| "book".to_string());
            let chunk_budget = s .engine .as_deref() .map(|e| defaults_for(e).chunk_max_chars as usize) .filter(|n| *n > 0);
            let limit = args .get("limit") .and_then(|v| v.as_u64()) .unwrap_or(TEXT_DEFAULT_LIMIT as u64) as usize;
            let limit = limit.clamp(1, TEXT_MAX_LIMIT);
            let offset = args .get("offset") .and_then(|v| v.as_u64()) .unwrap_or(0) as usize;

            let Some(wanted) = args.get("chapter").and_then(|v| v.as_str()) else {
                // No chapter named: the catalogue, never the whole book.
                let listing: Vec<serde_json::Value> = chapters .iter() .map(|c| {
                        serde_json::json!({
                            "chapter": c.title,
                            "total_chars": c.text.chars().count(),
                            "title_only": chapter_is_title_only(&c.text),
                            "chunks": chunk_budget.map(|b| chunker::chunk_text(&c.text, 1000, b, preview_language).len()),
                        })
                    }) .collect();
                return Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "book": title,
                    "chapters": listing,
                    "hint": "pass chapter=<name> to read one; pages are bounded by limit, follow next_offset. title_only chapters are headings/front matter: skip them and start from the chapter with real text where the story begins",
                }))?);
            };

            let chapter = chapters .iter() .find(|c| &c.title == wanted) .with_context(|| {
                    let names: Vec<&str> = chapters.iter().map(|c| c.title.as_str()).collect();
                    format!(
                        "chapter '{wanted}' does not exist in this book; chapters: {}",
                        names.join(", ") )
                })?;
            let total_chars = chapter.text.chars().count();
            let (window, start, next) = text_window(&chapter.text, offset, limit);
            let mut out = serde_json::json!({
                "book": title,
                "chapter": chapter.title,
                "total_chars": total_chars,
                "offset": start,
                "limit": limit,
                "next_offset": next,
                "chunks": chunk_budget.map(|b| chunker::chunk_text(&chapter.text, 1000, b, preview_language).len()),
                "text": window,
            });
            if next.is_none() && start >= total_chars {
                out["note"] = serde_json::json!(
                    "this offset is past the end of the chapter: the text is complete above" );
            }
            Ok(serde_json::to_string_pretty(&out)?)
        }
        // Count the exact occurrences of a quotation. Marks are anchored to
        // quotes, so an agent must be able to check one before using it.
        "find" => {
            let quote = args .get("quote") .and_then(|v| v.as_str()) .map(str::trim) .filter(|q| !q.is_empty()) .context("missing 'quote': the exact text to look for")?;
            let s = session_load();
            let path = s .book_path .as_deref() .context("no book loaded; use book action=load first")?;
            let chapters = input::extract_chapters_from(Path::new(path))?;
            let only = args.get("chapter").and_then(|v| v.as_str());
            let mut found = Vec::new();
            let mut total = 0usize;
            for chapter in &chapters {
                if only.map(|w| w != chapter.title).unwrap_or(false) {
                    continue;
                }
                let occurrences = count_occurrences(&chapter.text, quote);
                if occurrences > 0 {
                    total += occurrences;
                    found.push(serde_json::json!({
                        "chapter": chapter.title,
                        "occurrences": occurrences,
                    }));
                }
            }
            let mut out = serde_json::json!({
                "book": s.book_title.clone().unwrap_or_else(|| "book".to_string()),
                "quote": quote,
                "total_occurrences": total,
                "chapters": found,
            });
            if total == 0 {
                out["note"] = serde_json::json!(
                    "this exact phrase is not in the extracted text: the match is literal, not fuzzy" );
            }
            Ok(serde_json::to_string_pretty(&out)?)
        }
        // The agent's own register for this book: short notes of decisions,
        // reasons and next steps. Not for users; lives in app data; the app
        // marks it stale when the cast or the voice archive changes.
        "register" => {
            let s = session_load();
            let dir = args .get("dir") .and_then(|v| v.as_str()) .map(PathBuf::from) .or_else(|| s.output_dir.as_ref().map(PathBuf::from)) .context("missing 'dir': the book folder")?;
            let key = audiobook_generator_lib::assistant_store::book_key(&dir.to_string_lossy());
            if let Some(content) = args.get("content").and_then(|v| v.as_str()) {
                audiobook_generator_lib::assistant_store::register_save(&dir, &key, content)?;
                return Ok(serde_json::to_string_pretty(&serde_json::json!({ "ok": true, "stale": false }))?);
            }
            let (text, stale) = audiobook_generator_lib::assistant_store::register_load(&dir, &key);
            // Live facts, so refreshing a stale register never relies on memory.
            let characters: Vec<serde_json::Value> = direction::load_cast(&dir)
                .map(|cast| {
                    cast.cast
                        .iter()
                        .map(|m| {
                            serde_json::json!({
                                "id": m.id,
                                "name": m.name,
                                "engine": m.engine,
                                "voice": m.voice,
                                "role": m.role,
                                "description": m.description,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let archive_voices: Vec<serde_json::Value> = voice_archive::load(&config::paths::reference_voices_dir())
                .map(|archive| {
                    archive
                        .voices
                        .iter()
                        .map(|v| {
                            serde_json::json!({
                                "id": v.id,
                                "name": v.name,
                                "engine": v.engine_id,
                                "description": v.description,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "register": text,
                "stale": stale,
                "characters": characters,
                "archive_voices": archive_voices,
            }))?)
        }
        other => bail!("unknown book action '{other}'"),
    }
}

/// One page of `text` starting at `offset`, measured in **characters** (the
/// same unit as `total_chars` and as the chunk budget, so an agent never has to
/// think in bytes). Returns the slice, the offset actually used and where the
/// next page starts (`None` at the end).
pub(crate) fn text_window(text: &str, offset: usize, limit: usize) -> (String, usize, Option<usize>) {
    let total = text.chars().count();
    let start = offset.min(total);
    let slice: String = text.chars().skip(start).take(limit).collect();
    let end = start + slice.chars().count();
    let next = if end < total { Some(end) } else { None };
    (slice, start, next)
}

/// Exact, non-overlapping occurrences of `needle`. An empty needle matches
/// nothing (never an infinite or meaningless count).
pub(crate) fn count_occurrences(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.match_indices(needle).count()
}

/// True when the chapter holds only a heading or a title page (front matter):
/// no sentence worth reading. Used to spare the agent pointless reads.
pub(crate) fn chapter_is_title_only(text: &str) -> bool {
    text.chars().filter(|c| c.is_alphabetic()).count() <= 80
}

pub(crate) fn format_book_listing(title: &str, chapters: &[input::Chapter]) -> String {
    let names: Vec<String> = chapters
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let chars = c.text.chars().count();
            let flag = if chapter_is_title_only(&c.text) {
                " — TITLE ONLY: skip"
            } else {
                ""
            };
            format!("{}. {} ({chars} chars{flag})", i + 1, c.title)
        })
        .collect();
    format!(
        "'{title}' ({} chapters):\n{}\nHint: read only chapters with real text. TITLE ONLY pieces are title pages, headings or front matter: skip them; start from the first chapter with real prose where the story begins, and ask the user when unsure.",
        chapters.len(),
        names.join("\n")
    )
}
