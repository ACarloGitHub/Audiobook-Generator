//! Text chunking for TTS.
//!
//! The strategy mirrors the legacy Python `chunk_chapter_text`: split on
//! sentence boundaries, greedily group sentences into chunks of at most
//! `max_words` words, and hard-split anything that is still over the
//! character budget on word boundaries.
//!
//! The language decides *where* those boundaries are: sentence and clause
//! punctuation, the words that open a new clause, the abbreviations that end
//! with a dot, and whether the script puts spaces between words at all. Those
//! rules live in `chunker::languages` (one JSON file per language), never in
//! this file. The character budget is engine-specific and the caller passes it
//! (`tts_model_config()[engine].char_limits_by_lang[lang]`); the old fixed
//! constant `MAX_CHARS_PER_CHUNK` is only a fallback.

use regex::Regex;
use std::sync::OnceLock;

pub mod languages;

use languages::LanguageRules;

/// Kokoro-82M accepts at most 510 input tokens per synthesis call.
pub const MAX_TOKENS: usize = 510;
/// ~3 characters per token is a safe upper bound for English /
/// Italian / French text after the Kokoro tokenizer encodes it.
pub const CHARS_PER_TOKEN: usize = 3;
/// Fallback character budget (510 tokens × 3 chars/token). Callers should
/// pass the engine-specific limit from `tts_model_config()` instead.
pub const MAX_CHARS_PER_CHUNK: usize = MAX_TOKENS * CHARS_PER_TOKEN;

/// Split a chapter into chunks suitable for TTS.
///
/// `max_words` is the word-count budget (used for the "Word Count Approx"
/// chunking strategy). `max_chars` is the character budget (used as the hard
/// limit for every chunk; for Kokoro this is resolved per-language from
/// `char_limits_by_lang`, e.g. 2300 for Italian, 1100 for Japanese).
/// Join consecutive paragraphs while they still fit the budget.
///
/// The default rule ("never merge two paragraphs into one chunk": a paragraph
/// break is where a narrator pauses) stays the rule for every engine. Zonos can
/// afford longer requests — the ceiling is 2000 frames, about 133 s — and every
/// block boundary is a fresh prosody decision, which is audible as the voice
/// changing. This helper is opt-in and additive: without it nothing changes.
pub fn merge_paragraphs(text: &str, max_chars: usize, language: Option<&str>) -> String {
    let budget = if max_chars == 0 { MAX_CHARS_PER_CHUNK } else { max_chars };
    let mut out = String::new();
    let mut current = String::new();
    for paragraph in split_paragraphs(text, languages::resolve(language)) {
        let paragraph = paragraph.trim();
        if paragraph.is_empty() {
            continue;
        }
        let joined_len = if current.is_empty() {
            paragraph.chars().count()
        } else {
            current.chars().count() + 1 + paragraph.chars().count()
        };
        if joined_len <= budget {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(paragraph);
        } else {
            if !current.is_empty() {
                out.push_str(&current);
                out.push('\n');
            }
            current = paragraph.to_string();
        }
    }
    if !current.is_empty() {
        out.push_str(&current);
    }
    out
}

pub fn chunk_text(
    text: &str,
    max_words: usize,
    max_chars: usize,
    language: Option<&str>,
) -> Vec<String> {
    let rules = languages::resolve(language);
    let effective_max_chars = if max_chars == 0 { MAX_CHARS_PER_CHUNK } else { max_chars };
    let mut final_chunks: Vec<String> = Vec::new();

    // Never merge two paragraphs into one chunk: the model reads each chunk
    // as a self-contained utterance, and a paragraph break is where a
    // narrator would pause. `split_paragraphs` also re-joins hard-wrapped
    // lines (TXT files) that do not end a sentence.
    for paragraph in split_paragraphs(text, rules) {
        let sentences = split_sentences(&paragraph, rules);
        let mut current: Vec<String> = Vec::new();
        let mut current_words: usize = 0;
        let mut current_chars: usize = 0;

        for sentence in sentences {
            let trimmed = sentence.trim().to_string();
            if trimmed.is_empty() {
                continue;
            }
            let words = trimmed.split_whitespace().count();
            let chars = trimmed.chars().count();

            // A single sentence that cannot fit the budget even alone: split
            // it at the most natural boundary instead of letting the chunk
            // overflow the engine limit.
            if current.is_empty() && chars > effective_max_chars {
                final_chunks.extend(hard_split(&trimmed, effective_max_chars, rules));
                continue;
            }

            let would_exceed_words = current_words + words > max_words && !current.is_empty();
            let would_exceed_chars =
                current_chars + chars + 1 > effective_max_chars && !current.is_empty();

            if would_exceed_words || would_exceed_chars {
                final_chunks.push(current.join(" "));
                current.clear();
                current_words = 0;
                current_chars = 0;
            }
            current.push(trimmed);
            current_words += words;
            current_chars += chars + 1;
        }

        if !current.is_empty() {
            final_chunks.push(current.join(" "));
        }
    }

    if final_chunks.is_empty() {
        final_chunks.push(text.trim().to_string());
    }

    final_chunks
}

/// Characters that may close a sentence (quotation marks, brackets) before
/// the whitespace that starts the next one.
const SENTENCE_CLOSERS: [char; 9] = ['»', '"', '\'', ')', ']', '”', '’', '›', '’'];

/// Split the text into paragraphs. A newline ends a paragraph when the line
/// ends with sentence punctuation, a closing quote or a colon; otherwise the
/// line is treated as hard-wrapped prose and re-joined with the next one.
/// Blank lines always break.
fn split_paragraphs(text: &str, rules: &LanguageRules) -> Vec<String> {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !current.trim().is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(trimmed);
        if ends_sentence(trimmed, rules) {
            paragraphs.push(std::mem::take(&mut current));
        }
    }
    if !current.trim().is_empty() {
        paragraphs.push(current);
    }
    paragraphs
}

fn ends_sentence(line: &str, rules: &LanguageRules) -> bool {
    line.trim_end()
        .chars()
        .last()
        .map(|c| {
            rules.sentence_end.contains(&c)
                || matches!(c, ':' | ';' | '»' | '"' | '”' | '’' | ')' | ']')
        })
        .unwrap_or(false)
}

/// True when the period at `dot` closes an abbreviation or an initial rather
/// than a sentence ("Dott.", "Sig.ra", "J. R. R.", "S. Maria").
fn closes_abbreviation(chars: &[char], dot: usize, rules: &LanguageRules) -> bool {
    let mut start = dot;
    while start > 0 {
        let c = chars[start - 1];
        if c.is_alphanumeric() || c == '.' || c == '\'' {
            start -= 1;
        } else {
            break;
        }
    }
    let token: String = chars[start..dot].iter().collect::<String>().to_lowercase();
    let token = token.trim_matches('.').to_string();
    if token.is_empty() {
        return false;
    }
    // Single initial: "J.", "R.", "S.".
    if token.chars().count() == 1 && token.chars().all(|c| c.is_alphabetic()) {
        return true;
    }
    if rules.is_abbreviation(&token) {
        return true;
    }
    // Already-dotted abbreviations keep their internal dots: "s.r.l.".
    let collapsed: String = token.chars().filter(|c| *c != '.').collect();
    rules.is_abbreviation(&collapsed)
}

/// Break an over-long fragment at the most natural boundary available.
///
/// Mirrors the legacy `split_long_sentence` cascade: first after a comma,
/// semicolon or colon, then before a conjunction, and only as a last resort
/// between words. Every returned part is at most `max_chars` characters.
fn hard_split(text: &str, max_chars: usize, rules: &LanguageRules) -> Vec<String> {
    let mut out = Vec::new();
    for phrase in pack_units(&split_after_punctuation(text, rules), max_chars) {
        if phrase.chars().count() <= max_chars {
            out.push(phrase);
            continue;
        }
        for clause in pack_units(&split_before_conjunction(&phrase, rules), max_chars) {
            if clause.chars().count() <= max_chars {
                out.push(clause);
            } else {
                out.extend(split_words(&clause, max_chars));
            }
        }
    }
    out
}

/// Split after a clause-level pause, keeping the punctuation attached to the
/// piece it closes. A comma between digits is a decimal separator ("3,14",
/// "3,14" in most of Europe) and is never a break point.
fn split_after_punctuation(text: &str, rules: &LanguageRules) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    for (i, c) in chars.iter().enumerate() {
        current.push(*c);
        let decimal_comma = *c == ','
            && i > 0
            && chars[i - 1].is_ascii_digit()
            && chars.get(i + 1).map(|n| n.is_ascii_digit()).unwrap_or(false);
        if rules.clause_end.contains(c) && !decimal_comma {
            let trimmed = current.trim().to_string();
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
            current.clear();
        }
    }
    let trimmed = current.trim().to_string();
    if !trimmed.is_empty() {
        out.push(trimmed);
    }
    if out.is_empty() {
        out.push(text.trim().to_string());
    }
    out
}

/// Split before a clause-opening word, so the connector opens the next fragment.
/// The list comes from the language: "but" in English, "mais" in French, "ma"
/// in Italian, nothing at all in a script without word boundaries.
fn split_before_conjunction(text: &str, rules: &LanguageRules) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for word in text.split_whitespace() {
        let bare = word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        let starts_clause = rules.starts_clause(&bare);
        if starts_clause && !current.is_empty() {
            out.push(current.join(" "));
            current.clear();
        }
        current.push(word);
    }
    if !current.is_empty() {
        out.push(current.join(" "));
    }
    if out.is_empty() {
        out.push(text.trim().to_string());
    }
    out
}

/// Greedily join units with a single space while the budget allows.
fn pack_units(units: &[String], max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for unit in units {
        let unit_len = unit.chars().count();
        if !current.is_empty() && current.chars().count() + unit_len + 1 > max_chars {
            out.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(unit);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Last-resort split between words.
fn split_words(text: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.chars().count() + word.chars().count() + 1 > max_chars && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        out.push(current);
    }
    // A script without spaces between words gives one enormous "word": cut it
    // on a character boundary rather than hand the engine a block over its cap.
    out.into_iter()
        .flat_map(|piece| cut_by_chars(piece, max_chars))
        .collect()
}

/// Cut a piece that has no usable break point anywhere at the character budget.
/// This is the last resort, and it exists so that an unbreakable run of text
/// (Chinese, Japanese, Thai, or one absurdly long token) can never produce a
/// block bigger than the engine accepts.
fn cut_by_chars(piece: String, max_chars: usize) -> Vec<String> {
    if max_chars == 0 || piece.chars().count() <= max_chars {
        return vec![piece];
    }
    piece
        .chars()
        .collect::<Vec<char>>()
        .chunks(max_chars)
        .map(|chunk| chunk.iter().collect::<String>().trim().to_string())
        .filter(|chunk| !chunk.is_empty())
        .collect()
}

/// Split `text` into `n_parts` parts of similar character length, breaking
/// on sentence boundaries whenever possible. Used by the recovery
/// "split & retry" flow when a single chunk keeps failing.
///
/// Strategy: split into sentences, then greedily assign each sentence to the
/// currently shortest part (keeps parts balanced by characters). If there
/// are fewer sentences than requested parts, fall back to a word-level
/// balanced split. `n_parts` is clamped to at least 2 and at most the number
/// of available units.
pub fn split_text_balanced(text: &str, n_parts: usize, language: Option<&str>) -> Vec<String> {
    let n = n_parts.max(2);
    let rules = languages::resolve(language);
    let sentences = split_sentences(text, rules);
    if sentences.len() >= n {
        return distribute_balanced(sentences, n);
    }
    // Not enough sentence boundaries: split on words instead.
    let words: Vec<String> = text.split_whitespace().map(|w| w.to_string()).collect();
    if words.len() >= n {
        return distribute_balanced(words, n);
    }
    // Degenerate case (very few words): return what we have, one unit per part.
    words.into_iter().filter(|w| !w.is_empty()).collect()
}

/// Assign units (sentences or words) to `n` groups, always appending the
/// next unit to the currently shortest group. Units stay in order within
/// each group; because units are assigned round-robin by size, groups may
/// interleave. To keep the spoken text in reading order we instead pack
/// consecutive units: compute the target size and fill groups sequentially.
fn distribute_balanced(units: Vec<String>, n: usize) -> Vec<String> {
    let total: usize = units.iter().map(|u| u.chars().count() + 1).sum();
    let target = total.div_ceil(n);
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_len = 0usize;
    let mut remaining_units = units.len();

    for unit in units {
        remaining_units -= 1;
        let unit_len = unit.chars().count() + 1;
        let parts_left = n - parts.len();
        // Start a new part when the current one reached the target size, as
        // long as enough units remain to fill the parts left.
        if !current.is_empty() && current_len >= target && remaining_units >= parts_left - 1 {
            parts.push(current.join(" "));
            current = Vec::new();
            current_len = 0;
        }
        current.push(unit);
        current_len += unit_len;
    }
    if !current.is_empty() {
        parts.push(current.join(" "));
    }
    parts
}

/// Sentence splitter that mirrors the legacy Python `split_into_sentences`.
/// Splits on sentence-ending punctuation (`.`, `!`, `?`, `…`), keeping the
/// punctuation attached to the preceding sentence.
///
/// Guards that keep a chunk boundary away from a mid-sentence point:
/// - decimal points (`3.14`) are not sentence ends;
/// - Italian abbreviations and initials (`Dott.`, `Sig.ra`, `J. R. R.`) are
///   not sentence ends;
/// - a period followed by a lowercase word is treated as a continuation,
///   which catches abbreviations we do not list;
/// - ellipses (`...`, `…`) do end a sentence, after the whole run.
pub fn split_sentences(text: &str, rules: &LanguageRules) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut start = 0usize;

    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if !rules.sentence_end.contains(&c) {
            i += 1;
            continue;
        }

        // Consume a run of repeated punctuation: "...", "!!", "?!", "……".
        let mut end = i;
        while end + 1 < chars.len() && rules.sentence_end.contains(&chars[end + 1]) {
            end += 1;
        }

        // A period between digits is a decimal separator, not a full stop.
        if c == '.' {
            let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
            let next_digit = chars.get(end + 1).map(|n| n.is_ascii_digit()).unwrap_or(false);
            if prev_digit && next_digit {
                i = end + 1;
                continue;
            }
        }

        // Abbreviations and initials only apply to a single period, not to a
        // run like "...".
        if c == '.' && end == i && closes_abbreviation(&chars, i, rules) {
            i += 1;
            continue;
        }

        // A sentence may close with a quotation mark or a bracket right after
        // the punctuation («Non lo so.» / "Basta." / (davvero.)).
        while end + 1 < chars.len() && SENTENCE_CLOSERS.contains(&chars[end + 1]) {
            end += 1;
        }
        // A script that does not separate words with spaces (Chinese, Japanese,
        // Thai…) also does not put a space after its full stop: requiring one
        // there would leave the whole paragraph as a single sentence.
        let next_is_ws = rules.word_spaces
            && (end + 1 >= chars.len() || chars[end + 1].is_whitespace());
        if !next_is_ws && rules.word_spaces {
            i = end + 1;
            continue;
        }

        // "Basta. poi" is far more often an abbreviation or a numbering
        // artifact than a real sentence break: keep it together. Not for a
        // script without spaces, where there is no case to look at.
        if c == '.' && rules.word_spaces {
            let next_word = chars[end + 1..].iter().find(|ch| !ch.is_whitespace());
            if let Some(nc) = next_word {
                if nc.is_lowercase() {
                    i = end + 1;
                    continue;
                }
            }
        }

        let sentence: String = chars[start..=end].iter().collect();
        let trimmed = sentence.trim().to_string();
        if !trimmed.is_empty() {
            out.push(trimmed);
        }
        let mut j = end + 1;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        start = j;
        i = j;
    }

    let tail: String = chars[start..].iter().collect();
    let trimmed = tail.trim().to_string();
    if !trimmed.is_empty() {
        out.push(trimmed);
    }
    if out.is_empty() {
        out.push(text.to_string());
    }
    out
}

/// Compiled regex placeholder, retained for future use when a more advanced
/// regex engine (e.g. `fancy-regex`) is adopted. Not used by `split_sentences`.
#[allow(dead_code)]
fn regex_marker() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[.!?]\s+").unwrap())
}

#[cfg(all(test, feature = "local-tests"))]
#[path = "../../AudiobookGenerator-Tests/rust/chunker_tests.rs"]
mod tests;
