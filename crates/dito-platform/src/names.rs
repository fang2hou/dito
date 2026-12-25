//! Which part of a text is a person's name, and which words are ordinary ones, as macOS tells them apart. Works
//! offline and prefers no answer to a wrong one: a name counts only when both of its ends are certain.

use std::cell::RefCell;
use std::ops::Range;
use std::ptr::NonNull;

use block2::RcBlock;
use dito_core::i18n::Lang;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSRange, NSString};

use crate::reading::{utf16_to_bytes, words};

#[link(name = "NaturalLanguage", kind = "framework")]
unsafe extern "C" {
    static NLTagSchemeNameType: &'static NSString;
    static NLTagSchemeLexicalClass: &'static NSString;
    static NLTagSchemeLemma: &'static NSString;
}

pub(crate) const ENGLISH: &str = "en";
const UNIT_WORD: isize = 0;
const OMIT_PUNCTUATION: usize = 1 << 1;
const OMIT_WHITESPACE: usize = 1 << 2;
const JOIN_NAMES: usize = 1 << 4;

/// What follows a name in Japanese.
const JAPANESE_TITLES: &[&str] = &[
    "さん",
    "さま",
    "様",
    "氏",
    "くん",
    "君",
    "ちゃん",
    "殿",
    "部長",
    "課長",
    "係長",
    "次長",
    "室長",
    "店長",
    "社長",
    "会長",
    "専務",
    "常務",
    "主任",
    "先生",
    "教授",
    "博士",
    "先輩",
];
/// Ordinary words that stand in front of a title as a name does.
const JAPANESE_ROLES: &[&str] = &[
    "患者",
    "業者",
    "店員",
    "社員",
    "会員",
    "職人",
    "医者",
    "役者",
    "学者",
    "記者",
    "息子",
    "大家",
    "家主",
    "主人",
    "友人",
    "旦那",
    "担当",
    "会社",
    "学校",
    "本屋",
    "花屋",
    "看護師",
    "営業",
    "人事",
    "経理",
    "総務",
    "法務",
    "財務",
    "広報",
    "企画",
    "開発",
    "技術",
    "製造",
    "生産",
    "購買",
    "品質",
    "情報",
    "販売",
    "管理",
    "事業",
    "統括",
    "国語",
    "数学",
    "英語",
];
/// Titles the tagger takes for the end of a Chinese name, a longer one before the one it ends with.
const CHINESE_TITLES: &[&str] = &[
    "总经理",
    "董事长",
    "经理",
    "老师",
    "主任",
    "医生",
    "教授",
    "先生",
    "女士",
    "小姐",
    "部长",
    "处长",
    "局长",
    "院长",
    "校长",
    "总监",
    "主管",
    "律师",
    "博士",
    "同学",
    "老板",
    "书记",
    "总",
    "工",
    "哥",
    "姐",
];

/// The whole name of a person that `changed` is part of, as byte ranges of `text`.
pub(crate) fn person_name(text: &str, changed: &Range<usize>, lang: Option<Lang>) -> Option<Range<usize>> {
    match lang {
        Some(Lang::Zh) => chinese_name(text, changed),
        _ => japanese_name(text, changed),
    }
}

/// macOS tags no names in Japanese, so a name is the one word between other text and a title. Behind another Han word
/// it may be the second half of a full name, or that word none of it, so it does not count.
fn japanese_name(text: &str, changed: &Range<usize>) -> Option<Range<usize>> {
    let words = words(text, Some(Lang::Ja));
    let name = words.iter().find(|word| covers(word, changed))?.clone();
    let has_title = JAPANESE_TITLES.iter().any(|title| {
        text[name.end..].starts_with(title) && words.iter().any(|word| word.end == name.end + title.len())
    });
    let stands_alone = !text[..name.start].ends_with(is_han) && text[name.clone()].chars().all(is_han);
    (has_title && stands_alone && !JAPANESE_ROLES.contains(&&text[name.clone()])).then_some(name)
}

/// The tagger alone also takes ordinary words for names and joins a verb to one. A name is no word of the dictionary,
/// so the tokenizer splits it, and it does not end in a verb.
fn chinese_name(text: &str, changed: &Range<usize>) -> Option<Range<usize>> {
    let tagged = tags(text, Scheme::NameType, "zh-Hans");
    let (mut name, _) = tagged.into_iter().find(|(range, tag)| tag == "PersonalName" && covers(range, changed))?;
    let title = CHINESE_TITLES.iter().find(|title| text[name.clone()].ends_with(*title));
    name.end -= title.map_or(0, |title| title.len());
    let words = words(text, Some(Lang::Zh));
    let whole_words =
        words.iter().any(|word| word.start == name.start) && words.iter().any(|word| word.end == name.end);
    let ends_in_verb = || {
        let classes = tags(text, Scheme::LexicalClass, "zh-Hans");
        classes.iter().rfind(|(word, _)| overlap(word, &name)).is_some_and(|(_, class)| class == "Verb")
    };
    (covers(&name, changed) && whole_words && !words.contains(&name) && !ends_in_verb()).then_some(name)
}

/// Whether text that is replaced wherever it stands would also be replaced in ordinary sentences: an English phrase of
/// dictionary words, or Chinese that is a word or an ordinary phrase and not a foreign name spelled by sound, which the
/// tokenizer splits. Japanese has no such answer. English counts as ordinary on a Mac without its word data.
pub(crate) fn is_ordinary(text: &str, lang: Option<Lang>) -> bool {
    if text.contains(is_han) {
        return lang == Some(Lang::Zh) && is_ordinary_chinese(text);
    }
    is_ordinary_latin(text, ENGLISH)
}

fn is_ordinary_latin(text: &str, language: &str) -> bool {
    text.is_ascii()
        && lemmas(text, language).is_none_or(|known| {
            !known.is_empty() && known.iter().map(|(word, _)| word.len()).sum::<usize>() == letters(text)
        })
}

/// Whether a lowercase word is one of `language` and not a name. True on a Mac without its word data. The lemma of a name such as `claude` starts with a capital.
pub(crate) fn is_dictionary_word(word: &str, language: &str) -> bool {
    lemmas(word, language)
        .is_none_or(|known| known.iter().any(|(_, lemma)| lemma.starts_with(|c: char| c.is_ascii_lowercase())))
}

/// The dictionary forms of the words of `text`, `None` when the system lacks them for the language.
fn lemmas(text: &str, language: &str) -> Option<Vec<(Range<usize>, String)>> {
    (!tags("the", Scheme::Lemma, language).is_empty()).then(|| tags(text, Scheme::Lemma, language))
}

fn is_ordinary_chinese(text: &str) -> bool {
    let classes = tags(text, Scheme::LexicalClass, "zh-Hans");
    let is_grammar = |class: &str| matches!(class, "Particle" | "Pronoun" | "Adverb" | "Preposition" | "Conjunction");
    words(text, Some(Lang::Zh)).len() < 2
        || classes.iter().any(|(_, class)| is_grammar(class))
        || classes.iter().all(|(_, class)| matches!(class.as_str(), "Verb" | "Adjective"))
}

fn letters(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

fn covers(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

fn overlap(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

fn is_han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{3005}')
}

#[derive(Clone, Copy)]
enum Scheme {
    NameType,
    LexicalClass,
    Lemma,
}

/// What `NLTagger` says about the words of `text`, for those it knows something about.
fn tags(text: &str, scheme: Scheme, language: &str) -> Vec<(Range<usize>, String)> {
    // SAFETY: the statics are constant strings of the linked framework.
    let scheme = unsafe {
        match scheme {
            Scheme::NameType => NLTagSchemeNameType,
            Scheme::LexicalClass => NLTagSchemeLexicalClass,
            Scheme::Lemma => NLTagSchemeLemma,
        }
    };
    let found = RefCell::new(Vec::new());
    let collect = RcBlock::new(|tag: *mut NSString, range: NSRange, _stop: NonNull<Bool>| {
        // SAFETY: the tagger passes a live string or nil.
        let tag = unsafe { tag.as_ref() }.map(NSString::to_string).filter(|tag| !tag.is_empty());
        found.borrow_mut().extend(utf16_to_bytes(text, range.location, range.length).zip(tag));
    });
    let source = NSString::from_str(text);
    let whole = NSRange::new(0, source.length());
    let options = OMIT_PUNCTUATION | OMIT_WHITESPACE | JOIN_NAMES;
    // SAFETY: the selectors and argument types are those of `NLTagger` in the macOS SDK, the range covers the string
    // that was set, and the block is only called before the enumeration returns.
    unsafe {
        let tagger: Retained<AnyObject> = msg_send![
            msg_send![class!(NLTagger), alloc],
            initWithTagSchemes: &*NSArray::from_slice(&[scheme])
        ];
        let _: () = msg_send![&tagger, setString: &*source];
        let _: () = msg_send![&tagger, setLanguage: &*NSString::from_str(language), range: whole];
        let _: () = msg_send![
            &tagger,
            enumerateTagsInRange: whole,
            unit: UNIT_WORD,
            scheme: scheme,
            options: options,
            usingBlock: &*collect
        ];
    }
    drop(collect);
    found.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_ordinary_when_the_system_has_no_word_data() {
        // macOS has none for Japanese, so it stands in for a Mac without the English data.
        for (language, is_unknown_word_ordinary) in [(ENGLISH, false), ("ja", true)] {
            assert_eq!(is_dictionary_word("figma", language), is_unknown_word_ordinary, "{language}");
            assert_eq!(is_ordinary_latin("versel", language), is_unknown_word_ordinary, "{language}");
        }
        assert!(is_dictionary_word("rust", ENGLISH));
        assert!(!is_dictionary_word("claude", ENGLISH), "the lemma is a name");
    }
}
