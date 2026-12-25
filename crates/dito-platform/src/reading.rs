//! How Japanese, Chinese and Korean text sounds, as macOS transcribes it into Latin letters. Works offline.

use std::ops::Range;

use dito_core::i18n::Lang;
use objc2_core_foundation::{
    CFIndex, CFLocale, CFMutableString, CFRange, CFRetained, CFString, CFStringTokenizer, CFStringTokenizerTokenType,
    kCFStringTokenizerAttributeLatinTranscription, kCFStringTokenizerUnitWord, kCFStringTransformStripCombiningMarks,
};

/// How the transcription writes the small kana that doubles the next consonant.
const DOUBLED_CONSONANT: &str = "~tsu";

/// The reading of `text` in lowercase letters without tone marks. Han characters are read in Chinese for a Chinese
/// dictation and in Japanese otherwise.
pub(crate) fn latin_reading(text: &str, lang: Option<Lang>) -> Option<String> {
    let tokenizer = word_tokenizer(text, lang)?;
    let mut reading = String::new();
    while tokenizer.advance_to_next_token() != CFStringTokenizerTokenType::None {
        let word = tokenizer
            .current_token_attribute(kCFStringTokenizerAttributeLatinTranscription)
            .and_then(|word| word.downcast::<CFString>().ok());
        match word {
            Some(word) => reading.push_str(&word.to_string()),
            // A Latin word is its own reading.
            None => reading.push_str(&text[token_bytes(text, tokenizer.current_token_range())?]),
        }
    }
    let reading = without_marks(&reading)?.to_lowercase().replace(DOUBLED_CONSONANT, "");
    (!reading.is_empty()).then_some(reading)
}

/// The words of `text` as byte ranges, without the spaces and punctuation between them.
pub(crate) fn words(text: &str, lang: Option<Lang>) -> Vec<Range<usize>> {
    let mut words = Vec::new();
    let Some(tokenizer) = word_tokenizer(text, lang) else { return words };
    while tokenizer.advance_to_next_token() != CFStringTokenizerTokenType::None {
        words.extend(token_bytes(text, tokenizer.current_token_range()));
    }
    words
}

fn word_tokenizer(text: &str, lang: Option<Lang>) -> Option<CFRetained<CFStringTokenizer>> {
    let locale = CFString::from_str(if lang == Some(Lang::Zh) { "zh-Hans" } else { "ja" });
    let locale = CFLocale::new(None, Some(&locale))?;
    let source = CFString::from_str(text);
    let whole = CFRange { location: 0, length: CFIndex::try_from(text.encode_utf16().count()).ok()? };
    // SAFETY: the string and the locale are live, and the range covers exactly the string's UTF-16 units.
    unsafe { CFStringTokenizer::new(None, Some(&source), whole, kCFStringTokenizerUnitWord, Some(&locale)) }
}

fn token_bytes(text: &str, range: CFRange) -> Option<Range<usize>> {
    utf16_to_bytes(text, range.location.try_into().ok()?, range.length.try_into().ok()?)
}

/// The byte range of `length` UTF-16 units from `start`; `None` past the end or inside a character.
pub(crate) fn utf16_to_bytes(text: &str, start: usize, length: usize) -> Option<Range<usize>> {
    let mut units = 0;
    let mut first = None;
    for (at, c) in text.char_indices().map(|(at, c)| (at, c.len_utf16())).chain([(text.len(), 0)]) {
        first = first.or((units == start).then_some(at));
        if units == start + length {
            return first.map(|first| first..at);
        }
        units += c;
    }
    None
}

fn without_marks(text: &str) -> Option<String> {
    let marked: CFRetained<CFMutableString> = CFMutableString::new_copy(None, 0, Some(&CFString::from_str(text)))?;
    // SAFETY: the string is live and mutable, a null range means all of it, and the transform is a system constant.
    let stripped = unsafe {
        CFMutableString::transform(Some(&marked), std::ptr::null_mut(), kCFStringTransformStripCombiningMarks, false)
    };
    stripped.then(|| marked.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_that_sound_the_same_read_the_same() {
        let ja = |text| latin_reading(text, Some(Lang::Ja));
        assert_eq!(ja("笹木").as_deref(), Some("sasaki"));
        assert_eq!(ja("ササキ"), ja("笹木"));
        assert_eq!(ja("田仲"), ja("田中"));
        assert_eq!(ja("ギットハブ").as_deref(), Some("gitohabu"));
        assert_eq!(ja("クロード").as_deref(), Some("kurodo"));
        let zh = |text| latin_reading(text, Some(Lang::Zh));
        assert_eq!(zh("奎文").as_deref(), Some("kuiwen"));
        assert_eq!(zh("章伟"), zh("张伟"));
        assert_eq!(ja("クエン3").as_deref(), Some("kuen3"));
        assert_eq!(ja(""), None);
    }
}
