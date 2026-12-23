//! The language rules of SenseVoice, apart from the native adapter so they are tested without it.

use dito_local::AsrOutput;

/// SenseVoice also knows ko, but on noise it tends to invent a short Korean word; text in an unexpected language is
/// dropped.
const EXPECTED: [&str; 4] = ["ja", "en", "zh", "yue"];

/// The recognizer key for a language hint: only ja, en and zh are forced; anything else is auto-detected.
pub(crate) fn key_for(language: Option<&str>) -> &'static str {
    match language {
        Some("ja") => "ja",
        Some("en") => "en",
        Some("zh") => "zh",
        _ => "auto",
    }
}

pub(crate) fn clean(text: String, lang: Option<String>, forced: bool) -> AsrOutput {
    let unexpected = !forced && lang.as_deref().is_some_and(|l| !EXPECTED.contains(&l));
    let text = if unexpected && text.trim().chars().count() <= 3 { String::new() } else { text };
    AsrOutput { text, language: lang }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_map_to_recognizers_and_noise_in_an_unexpected_language_is_dropped() {
        assert_eq!(key_for(Some("ja")), "ja");
        assert_eq!(key_for(Some("ko")), "auto");
        assert_eq!(key_for(None), "auto");
        assert_eq!(clean("그.".into(), Some("ko".into()), false).text, "");
        assert_eq!(clean("안녕하세요 여러분".into(), Some("ko".into()), false).text, "안녕하세요 여러분");
        assert_eq!(clean("はい".into(), Some("ja".into()), false).text, "はい");
        assert_eq!(clean("그.".into(), Some("ko".into()), true).text, "그.", "a forced language is trusted");
    }
}
