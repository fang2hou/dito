//! No CJK string literal may live outside `messages.toml` or the exemption list below. The compiler already rejects
//! unknown message IDs, missing languages and placeholder drift, so only text that never went through `Tr` is left to
//! catch. Exemptions name the exact file, relative to `src`.
//!
//! Inside `messages.toml`, no string may hold a letter of a script its language is not written in, such as a Hangul
//! syllable that looks like a Cyrillic letter.

use std::path::PathBuf;

use dito_core::i18n::{Lang, Tr};

const EXEMPT: &[(&str, &str)] = &[
    // Demo/seed history entries in full (user content, not UI copy).
    ("dev/seed.rs", "*"),
    // The mock selection (sample user content) and the keywords the mock router listens for in a spoken or typed
    // instruction; neither is UI copy.
    ("dev/mock_selection.rs", "*"),
    ("dev/mock_router.rs", "*"),
    // The text the command HUD shots show in the answer, confirm and typing windows (user content).
    ("dev/shots/hud.rs", "*"),
    // Prompts as the user and an agent write them.
    ("dev/shots/agent_confirm.rs", "*"),
    // The sample sentences of the README animations (user content, not UI copy).
    ("dev/shots/readme_film.rs", "*"),
    // The dictations the History shots seed (user content, not UI copy).
    ("dev/shots/history.rs", "*"),
    // The conversations the chat shots seed (user content, not UI copy).
    ("dev/shots/chat.rs", "*"),
    // The questions the live meeting notes shots type (user content, not UI copy).
    ("dev/shots/live_notes.rs", "*"),
    // Configuration names the polish form shots type into the form (user content, not UI copy).
    ("dev/shots/text_model_form.rs", "*"),
    // The words with spoken forms the wordbook shots import (user content, not UI copy).
    ("dev/shots/wordbook.rs", "*"),
    // The transcripts the model comparison shots show as stand-in results (user content).
    ("dev/shots/compare.rs", "*"),
    // List separator chosen per language in code (the ideographic comma, for Japanese and Chinese).
    ("ui/format.rs", "、"),
    // The sign of an added line, as wide as the minus sign beside it.
    ("hud/view/agent_card.rs", "＋"),
];

fn src_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files() -> Vec<PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let mut v = Vec::new();
    walk(&src_dir(), &mut v);
    v
}

fn workspace_rust_files() -> Vec<PathBuf> {
    let crates_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let mut v = Vec::new();
    walk(&crates_dir, &mut v);
    v
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{0400}'..='\u{052f}').contains(&c)
            || ('\u{1100}'..='\u{11ff}').contains(&c)
            || ('\u{3000}'..='\u{30ff}').contains(&c)
            || ('\u{4e00}'..='\u{9fff}').contains(&c)
            || ('\u{ac00}'..='\u{d7af}').contains(&c)
            || ('\u{ff00}'..='\u{ffef}').contains(&c)
    })
}

#[test]
fn no_cjk_in_rust_comments() {
    let crates_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let mut violations = Vec::new();
    for f in workspace_rust_files() {
        let rel = f.strip_prefix(&crates_dir).unwrap().to_str().unwrap().to_string();
        for (line_no, line) in std::fs::read_to_string(&f).unwrap().lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") && has_cjk(trimmed) {
                violations.push(format!("crates/{rel}:{}: comment contains CJK: {trimmed}", line_no + 1));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "comments must use standard English without CJK literals (reference Tr variants or design:<id> instead):\n{}",
        violations.join("\n")
    );
}

#[test]
fn no_hard_coded_cjk_outside_messages_toml() {
    let src = src_dir();
    let mut stray = Vec::new();
    for f in rust_files() {
        let text = std::fs::read_to_string(&f)
            .unwrap()
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let text = &text;
        let rel = f.strip_prefix(&src).unwrap().to_str().unwrap().to_string();
        let b = text.as_bytes();
        let mut from = 0;
        while let Some(p) = text[from..].find('"') {
            let at = from + p + 1;
            let mut end = at;
            let mut probe = at;
            while let Some(n) = text[probe..].find('"').map(|i| probe + i) {
                if b[n - 1] == b'\\' {
                    probe = n + 1;
                    continue;
                }
                end = n;
                break;
            }
            let lit = &text[at..end];
            from = end + 1;
            let exempt = EXEMPT.iter().any(|(file, s)| *file == rel && (*s == lit || *s == "*"));
            if has_cjk(lit) && !exempt {
                stray.push(format!("{rel}: {lit:?} is CJK copy outside messages.toml"));
            }
        }
    }
    assert!(
        stray.is_empty(),
        "hard-coded CJK copy (add it to crates/dito-core/src/i18n/messages.toml and use its Tr variant):\n{}",
        stray.join("\n")
    );
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Script {
    Cyrillic,
    Hangul,
    Kana,
    Han,
}

impl Script {
    fn of(letter: char) -> Option<Self> {
        match letter {
            '\u{0400}'..='\u{052f}' | '\u{1c80}'..='\u{1c8f}' | '\u{2de0}'..='\u{2dff}' | '\u{a640}'..='\u{a69f}' => {
                Some(Self::Cyrillic)
            }
            '\u{1100}'..='\u{11ff}' | '\u{3131}'..='\u{318e}' | '\u{a960}'..='\u{a97f}' | '\u{ac00}'..='\u{d7ff}' => {
                Some(Self::Hangul)
            }
            '\u{3041}'..='\u{309f}' | '\u{30a1}'..='\u{30fa}' | '\u{30fc}'..='\u{30ff}' | '\u{ff66}'..='\u{ff9f}' => {
                Some(Self::Kana)
            }
            '\u{3005}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' => Some(Self::Han),
            _ => None,
        }
    }

    fn belongs_to(self, lang: Lang) -> bool {
        match self {
            Self::Cyrillic => lang == Lang::Mn,
            Self::Hangul => lang == Lang::Ko,
            Self::Kana => lang == Lang::Ja,
            Self::Han => matches!(lang, Lang::Ja | Lang::Zh | Lang::ZhHant),
        }
    }
}

/// Strings that name a language with a letter of its own script, whatever the display language is.
const NAMES_A_LANGUAGE: &[(Tr, Script)] =
    &[(Tr::HudLanguageJaShort, Script::Han), (Tr::HudLanguageZhShort, Script::Han)];

#[test]
fn every_string_is_written_in_the_script_of_its_language() {
    let mut stray = Vec::new();
    for tr in Tr::ALL {
        for lang in Lang::ALL {
            for letter in lang.tr(tr).chars() {
                if let Some(script) = Script::of(letter)
                    && !script.belongs_to(lang)
                    && !NAMES_A_LANGUAGE.contains(&(tr, script))
                {
                    let (id, code) = (tr.id(), lang.code());
                    stray.push(format!("{id} ({code}): {letter:?} (U+{:04X}) is {script:?}", letter as u32));
                }
            }
        }
    }
    assert!(stray.is_empty(), "letters of a script the language is not written in:\n{}", stray.join("\n"));
}
