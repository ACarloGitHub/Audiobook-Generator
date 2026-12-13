//! Per-language rules for cutting text into blocks.
//!
//! The splitter must break a long passage where a reader would pause, and where
//! that is depends on the language: "und", "mais" and "però" open a clause just
//! like "and", "but" and "e"; Chinese and Japanese close a sentence at "。" with
//! no space after it; Thai does not separate words with spaces at all.
//!
//! The rules live in one JSON file per language under `languages/`, next to this
//! module, so a list can grow without touching a line of Rust. They are compiled
//! into the binary with `include_str!` (nothing to install, nothing to find at
//! runtime) and parsed once, on first use.
//!
//! Two invariants matter more than the contents:
//!
//! - an unknown language never fails: it falls back to [`neutral`] (punctuation
//!   only, no connectors) and leaves a warning in the log, because guessing
//!   silently is worse than doing less;
//! - a word in a list is a *marker*. If it is wrong or missing, the text is
//!   simply not split there: no output is corrupted, which is why the lists are
//!   kept short and honest instead of exhaustive.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use serde::Deserialize;

/// Rules for one language, ready to use: characters, not strings.
#[derive(Debug, Clone)]
pub struct LanguageRules {
    /// Short code, also the file name (`it`, `en`, `zh`).
    pub code: &'static str,
    /// Display name, as the engines spell it ("Italian").
    pub name: String,
    /// Whether the script separates words with spaces. When it does not, a
    /// sentence also ends without a space after its punctuation, and the
    /// emergency cut lands on a character boundary.
    pub word_spaces: bool,
    /// Punctuation that can end a sentence.
    pub sentence_end: Vec<char>,
    /// Punctuation that can end a clause (a comma-level pause).
    pub clause_end: Vec<char>,
    /// Words that open a new clause, lowercased.
    pub connectors: Vec<String>,
    /// Abbreviations that end with a dot without ending the sentence,
    /// lowercased, without the dot.
    pub abbreviations: Vec<String>,
    /// Every name the engines and the app use for this language, lowercased:
    /// "italian", "it", "us english", "en-gb"…
    pub aliases: Vec<String>,
}

impl LanguageRules {
    /// True when this word opens a clause in this language.
    pub fn starts_clause(&self, word: &str) -> bool {
        if self.connectors.is_empty() {
            return false;
        }
        self.connectors.iter().any(|c| c == word)
    }

    /// True when this token (without its trailing dot) is an abbreviation.
    pub fn is_abbreviation(&self, token: &str) -> bool {
        self.abbreviations.iter().any(|a| a == token)
    }
}

#[derive(Debug, Deserialize)]
struct RawRules {
    language: String,
    #[serde(default)]
    codes: Vec<String>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default = "default_word_spaces")]
    word_spaces: bool,
    #[serde(default)]
    sentence_end: Vec<String>,
    #[serde(default)]
    clause_end: Vec<String>,
    #[serde(default)]
    connectors: Vec<String>,
    #[serde(default)]
    abbreviations: Vec<String>,
}

fn default_word_spaces() -> bool {
    true
}

/// Every data file, compiled into the binary. One line per language: the data
/// itself stays in its own file.
const FILES: &[(&str, &str)] = &[
    ("ar", include_str!("languages/ar.json")),
    ("bg", include_str!("languages/bg.json")),
    ("bn", include_str!("languages/bn.json")),
    ("cs", include_str!("languages/cs.json")),
    ("da", include_str!("languages/da.json")),
    ("de", include_str!("languages/de.json")),
    ("el", include_str!("languages/el.json")),
    ("en", include_str!("languages/en.json")),
    ("es", include_str!("languages/es.json")),
    ("fi", include_str!("languages/fi.json")),
    ("fr", include_str!("languages/fr.json")),
    ("gu", include_str!("languages/gu.json")),
    ("he", include_str!("languages/he.json")),
    ("hi", include_str!("languages/hi.json")),
    ("hu", include_str!("languages/hu.json")),
    ("id", include_str!("languages/id.json")),
    ("it", include_str!("languages/it.json")),
    ("ja", include_str!("languages/ja.json")),
    ("ka", include_str!("languages/ka.json")),
    ("km", include_str!("languages/km.json")),
    ("kn", include_str!("languages/kn.json")),
    ("ko", include_str!("languages/ko.json")),
    ("lo", include_str!("languages/lo.json")),
    ("lv", include_str!("languages/lv.json")),
    ("ml", include_str!("languages/ml.json")),
    ("mr", include_str!("languages/mr.json")),
    ("ms", include_str!("languages/ms.json")),
    ("my", include_str!("languages/my.json")),
    ("nl", include_str!("languages/nl.json")),
    ("no", include_str!("languages/no.json")),
    ("or", include_str!("languages/or.json")),
    ("pa", include_str!("languages/pa.json")),
    ("pl", include_str!("languages/pl.json")),
    ("pt", include_str!("languages/pt.json")),
    ("ro", include_str!("languages/ro.json")),
    ("ru", include_str!("languages/ru.json")),
    ("sk", include_str!("languages/sk.json")),
    ("sv", include_str!("languages/sv.json")),
    ("sw", include_str!("languages/sw.json")),
    ("ta", include_str!("languages/ta.json")),
    ("te", include_str!("languages/te.json")),
    ("th", include_str!("languages/th.json")),
    ("tl", include_str!("languages/tl.json")),
    ("tr", include_str!("languages/tr.json")),
    ("uk", include_str!("languages/uk.json")),
    ("ur", include_str!("languages/ur.json")),
    ("vi", include_str!("languages/vi.json")),
    ("zh", include_str!("languages/zh.json")),
];

static PARSED: OnceLock<Vec<LanguageRules>> = OnceLock::new();
static NEUTRAL: OnceLock<LanguageRules> = OnceLock::new();
static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn parse_all() -> Vec<LanguageRules> {
    let mut out = Vec::with_capacity(FILES.len());
    for (code, body) in FILES {
        match serde_json::from_str::<RawRules>(body) {
            Ok(raw) => out.push(LanguageRules {
                code,
                name: raw.language,
                word_spaces: raw.word_spaces,
                sentence_end: raw
                    .sentence_end
                    .iter()
                    .filter_map(|s| s.chars().next())
                    .collect(),
                clause_end: raw
                    .clause_end
                    .iter()
                    .filter_map(|s| s.chars().next())
                    .collect(),
                connectors: raw.connectors.iter().map(|c| c.to_lowercase()).collect(),
                abbreviations: raw
                    .abbreviations
                    .iter()
                    .map(|a| a.to_lowercase())
                    .collect(),
                aliases: raw
                    .codes
                    .iter()
                    .chain(raw.aliases.iter())
                    .map(|a| a.to_lowercase())
                    .collect(),
            }),
            Err(e) => {
                // A broken data file must not take the whole app down: say so and
                // carry on with the languages that did parse.
                tracing::error!("language rules '{code}' cannot be read: {e}");
                continue;
            }
        }
    }
    out
}

/// All loaded languages, in file order.
pub fn all() -> &'static [LanguageRules] {
    PARSED.get_or_init(parse_all)
}

/// Rules used when the language is unknown: sentence punctuation only, no
/// connectors, nothing invented.
pub fn neutral() -> &'static LanguageRules {
    NEUTRAL.get_or_init(|| LanguageRules {
        code: "und",
        name: "Undetermined".to_string(),
        word_spaces: true,
        sentence_end: vec!['.', '!', '?', '…'],
        clause_end: vec![',', ';', ':'],
        connectors: Vec::new(),
        abbreviations: Vec::new(),
        aliases: Vec::new(),
    })
}

/// Find the rules for a language label, code or alias ("Italian", "it",
/// "US English", "Mandarin"). Unknown input returns [`neutral`] and leaves one
/// warning in the log per distinct value, so a gap is visible without flooding.
pub fn resolve(language: Option<&str>) -> &'static LanguageRules {
    let Some(raw) = language.map(str::trim).filter(|l| !l.is_empty()) else {
        return neutral_loudly("(none)");
    };
    let wanted = raw.to_lowercase();
    if let Some(found) = all().iter().find(|r| matches(r, &wanted)) {
        return found;
    }
    neutral_loudly(raw)
}

fn matches(rules: &LanguageRules, wanted: &str) -> bool {
    if rules.code.eq_ignore_ascii_case(wanted) || rules.name.to_lowercase() == wanted {
        return true;
    }
    rules.aliases.iter().any(|a| a == wanted)
}

fn neutral_loudly(language: &str) -> &'static LanguageRules {
    let seen = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = match seen.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.insert(language.to_string()) {
        tracing::warn!(
            "no splitting rules for language '{language}': falling back to punctuation only"
        );
    }
    neutral()
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The registry is the authority on which languages must be supported: a
    /// label declared by an engine and unknown to the splitter would mean blocks
    /// cut with the wrong punctuation. Read straight from the file, so a new
    /// engine language cannot be added without paying this test.
    const REGISTRY: &str = include_str!("../../engine_registry.json");

    fn declared_languages() -> Vec<String> {
        let registry: serde_json::Value = serde_json::from_str(REGISTRY).expect("registry JSON");
        let mut out: Vec<String> = Vec::new();
        for engine in registry["engines"].as_object().expect("engines").values() {
            if let Some(list) = engine["languages"].as_array() {
                for language in list {
                    if let Some(label) = language.as_str() {
                        if !out.iter().any(|l| l == label) {
                            out.push(label.to_string());
                        }
                    }
                }
            }
        }
        out
    }

    #[test]
    fn every_language_the_engines_declare_has_its_own_rules() {
        let neutral = neutral();
        let mut missing: Vec<String> = Vec::new();
        for label in declared_languages() {
            let rules = resolve(Some(&label));
            if std::ptr::eq(rules, neutral) {
                missing.push(label);
            }
        }
        assert!(
            missing.is_empty(),
            "no splitting rules for: {}",
            missing.join(", ")
        );
    }

    #[test]
    fn every_file_is_usable() {
        assert!(all().len() >= 40, "only {} languages loaded", all().len());
        for rules in all() {
            assert!(
                !rules.sentence_end.is_empty(),
                "{}: no sentence punctuation",
                rules.code
            );
            assert!(!rules.name.is_empty(), "{}: no name", rules.code);
            if rules.word_spaces {
                assert!(
                    rules.connectors.len() >= 5,
                    "{}: only {} connectors",
                    rules.code,
                    rules.connectors.len()
                );
            } else {
                assert!(
                    rules.connectors.is_empty(),
                    "{}: a script without spaces cannot use connectors",
                    rules.code
                );
            }
        }
    }

    #[test]
    fn labels_codes_and_aliases_all_reach_the_same_rules() {
        for (label, code) in [
            ("Italian", "it"),
            ("it", "it"),
            ("US English", "en"),
            ("UK English", "en"),
            ("Mandarin", "zh"),
            ("Cantonese", "zh"),
            ("Chinese", "zh"),
            ("  German  ", "de"),
        ] {
            assert_eq!(resolve(Some(label)).code, code, "label '{label}'");
        }
    }

    #[test]
    fn an_unknown_or_empty_language_is_neutral() {
        assert_eq!(resolve(Some("Klingon")).code, "und");
        assert_eq!(resolve(None).code, "und");
        assert_eq!(resolve(Some("   ")).code, "und");
        // Neutral rules carry punctuation but no connectors: they do less,
        // never something invented.
        assert!(!neutral().sentence_end.is_empty());
        assert!(neutral().connectors.is_empty());
    }

    #[test]
    fn the_italian_rules_are_the_ones_the_splitter_had_before() {
        let it = resolve(Some("Italian"));
        for word in ["e", "o", "ma", "però", "quindi", "dunque", "allora", "infatti", "mentre", "poiché"] {
            assert!(it.starts_clause(word), "missing Italian connector '{word}'");
        }
        assert!(it.is_abbreviation("dott"));
        assert!(it.is_abbreviation("s.r.l"));
        assert!(it.clause_end.contains(&','));
    }
}
