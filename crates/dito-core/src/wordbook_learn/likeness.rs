//! Whether a replacement reads as the same word written right, rather than another word: an ordinary rewrite changes
//! the meaning and with it the sound, a misheard name keeps its sound. The checks prefer missing a correction to
//! suggesting a word the user only reworded.

use super::{Script, letters, same_letters, script_of};

/// How alike two readings must be, as the share of letters kept.
const SAME_SOUND: f64 = 0.8;
/// Enough when one reading holds the whole other one, as a name heard with one syllable too many does.
const CONTAINED_SOUND: f64 = 0.75;
/// Consonants kept between a reading and the Latin spelling it stands for (`kubanetisu`, `Kubernetes`).
const SAME_CONSONANTS: f64 = 0.7;
const LATIN_SPELLING: f64 = 0.6;
/// A case change to capitals throughout is a term up to this length and shouting past it.
const MAX_ACRONYM_LETTERS: usize = 6;

/// Han characters that swap for one another when the meaning changes, not the hearing: days, order, numbers, sides,
/// and in Chinese pronouns and particles, many of which sound the same.
const INTERCHANGEABLE: &str = "今来先昨明翌前次毎每去后後午上中下月火水木金土日年週周天\
    一二三四五六七八九十百千万两何几内外有無无大小男女\
    他她它你您们的地得了着过過吗嘛吧啊呢呀啦那哪在再做作买卖買賣";
const CALENDAR: &[&str] = &[
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
/// Words written in capitals for emphasis.
const EMPHASIZED: &[&str] = &[
    "all", "always", "any", "are", "do", "every", "is", "must", "never", "no", "not", "now", "only", "please",
    "really", "so", "stop", "this", "very", "yes",
];
const CONTRACTIONS: &[&str] = &["m", "s", "t", "re", "ve", "ll", "d"];
const INFLECTIONS: &[&str] = &["s", "es", "ed", "d", "ing", "er", "ly", "y", "n", "an", "ian", "ese", "ish"];

/// One replacement, with what the checks need to know about the text around it.
pub(super) struct Replacement<'a> {
    pub old: &'a str,
    pub new: &'a str,
    /// Whether the new text opens a sentence, where a capital says nothing.
    pub opens_sentence: bool,
    /// Whether the text is Japanese, Chinese or Korean, in which a Latin word is a name or a term even in lowercase.
    pub in_cjk_text: bool,
}

impl Replacement<'_> {
    /// `reading` gives the Latin transcription of Japanese, Chinese or Korean text.
    pub fn is_same_word(&self, reading: &dyn Fn(&str) -> Option<String>) -> bool {
        let (old, new) = (Scripts::of(self.old), Scripts::of(self.new));
        if new.hiragana || self.new.chars().any(is_full_width_latin) || self.changes_only_numbers() {
            return false;
        }
        match (old.is_latin(), new.is_latin()) {
            (true, true) => self.is_latin_fix(),
            (true, false) => false,
            // Lowercase Latin in place of Chinese is pinyin on its way to a character.
            (false, true) if old.han && !self.new.chars().any(char::is_uppercase) => false,
            (false, true) => reading(self.old).is_some_and(|heard| stands_for(&phonetic(&heard), self.new)),
            (false, false) => {
                // Katakana in place of katakana is another spelling, or another loanword that sounds the same.
                !old.hiragana
                    && new.han
                    && !old.hangul
                    && !new.hangul
                    && !swaps_interchangeable(self.old, self.new)
                    && reading(self.old)
                        .zip(reading(self.new))
                        .is_some_and(|(a, b)| sounds_alike(&phonetic(&a), &phonetic(&b)))
            }
        }
    }

    fn changes_only_numbers(&self) -> bool {
        let without_digits = |text: &str| letters(&text.to_lowercase()).filter(|c| !c.is_numeric()).collect::<String>();
        !same_letters(self.old, self.new) && without_digits(self.old) == without_digits(self.new)
    }

    fn is_latin_fix(&self) -> bool {
        if same_letters(self.old, self.new) {
            return self.new.split_whitespace().any(has_inner_capital) && !is_shouted(self.new);
        }
        if self.new.split_whitespace().any(|word| word == "I" || is_contraction(word))
            || is_calendar_word(self.old)
            || is_calendar_word(self.new)
            || is_inflected(self.old, self.new)
        {
            return false;
        }
        let looks_like_a_term = self.in_cjk_text
            || self.new.split_whitespace().any(has_inner_capital)
            || self.new.chars().any(|c| c.is_ascii_digit() || matches!(c, '+' | '#'))
            || (!self.opens_sentence && self.new.chars().any(char::is_uppercase));
        looks_like_a_term && resembles_spelling(self.old, self.new)
    }
}

#[derive(Default)]
pub(super) struct Scripts {
    pub han: bool,
    pub hiragana: bool,
    pub katakana: bool,
    hangul: bool,
}

impl Scripts {
    pub fn of(text: &str) -> Self {
        let mut found = Self::default();
        for c in text.chars() {
            match script_of(c) {
                Script::Han => found.han = true,
                Script::Hiragana => found.hiragana = true,
                Script::Katakana => found.katakana = true,
                Script::Hangul => found.hangul = true,
                Script::Latin | Script::Space | Script::Punct => {}
            }
        }
        found
    }

    fn is_latin(&self) -> bool {
        !(self.han || self.hiragana || self.katakana || self.hangul)
    }
}

fn is_full_width_latin(c: char) -> bool {
    ('\u{FF01}'..='\u{FF5E}').contains(&c)
}

/// Lowercase letters and digits alone, long vowels and doubled letters written once.
fn phonetic(text: &str) -> String {
    let mut out = String::new();
    for c in letters(text).flat_map(char::to_lowercase) {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

fn sounds_alike(a: &str, b: &str) -> bool {
    let alike = similarity(a, b);
    alike >= SAME_SOUND || (alike >= CONTAINED_SOUND && (a.contains(b) || b.contains(a)))
}

/// Whether the Latin `term` is what the reading `heard` stands for: the same consonants, or an acronym of it.
fn stands_for(heard: &str, term: &str) -> bool {
    let written = phonetic(term);
    let (heard_consonants, written_consonants) = (consonants(heard), consonants(&written));
    let same_consonants = match heard_consonants.len().min(written_consonants.len()) {
        0 | 1 => false,
        2 => heard_consonants == written_consonants && similarity(heard, &written) >= 0.3,
        _ => similarity(&heard_consonants, &written_consonants) >= SAME_CONSONANTS,
    };
    same_consonants || similarity(heard, &written) >= LATIN_SPELLING || is_acronym_of(term, heard)
}

fn resembles_spelling(old: &str, new: &str) -> bool {
    let (heard, written) = (phonetic(old), phonetic(new));
    let (heard_consonants, written_consonants) = (consonants(&heard), consonants(&written));
    similarity(&heard, &written) >= LATIN_SPELLING
        || similarity(&heard, &phonetic(&spelled_out(new))) >= LATIN_SPELLING
        || (heard_consonants.len().min(written_consonants.len()) > 2
            && similarity(&heard_consonants, &written_consonants) >= SAME_CONSONANTS)
        || is_acronym_of(new, &heard)
}

/// `1on1` and `C++` as they are said.
fn spelled_out(term: &str) -> String {
    let mut out = String::new();
    for c in term.chars() {
        match c {
            '+' => out.push_str("plus"),
            '#' => out.push_str("sharp"),
            '&' => out.push_str("and"),
            '0' => out.push_str("zero"),
            '1' => out.push_str("one"),
            '2' => out.push_str("two"),
            '3' => out.push_str("three"),
            '4' => out.push_str("four"),
            '5' => out.push_str("five"),
            '6' => out.push_str("six"),
            '7' => out.push_str("seven"),
            '8' => out.push_str("eight"),
            '9' => out.push_str("nine"),
            c => out.push(c),
        }
    }
    out
}

fn is_acronym_of(term: &str, heard: &str) -> bool {
    let initials: Vec<char> = letters(term).map(|c| c.to_ascii_lowercase()).collect();
    let mut rest = heard.chars();
    (2..=MAX_ACRONYM_LETTERS).contains(&initials.len())
        && heard.chars().count() >= initials.len() * 2
        && letters(term).all(char::is_uppercase)
        && heard.starts_with(initials[0])
        && initials.iter().all(|initial| rest.any(|c| c == *initial))
}

/// The consonants of a Latin spelling or a reading, with those Japanese does not tell apart written alike.
fn consonants(phonetic: &str) -> String {
    let chars: Vec<char> = phonetic.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let next = chars.get(i + 1).copied().unwrap_or(' ');
        let (sound, used) = match (chars[i], next) {
            ('p', 'h') => ("f", 2),
            ('t', 'h') => ("s", 2),
            ('c', 'h') | ('t', 's') => ("t", 2),
            ('c', 'k') => ("k", 2),
            ('c', 'e' | 'i' | 'y') | ('s' | 'z' | 'j', _) => ("s", 1),
            ('c' | 'q' | 'k', _) => ("k", 1),
            ('x', _) => ("ks", 1),
            ('l' | 'r', _) => ("r", 1),
            ('v' | 'b', _) => ("b", 1),
            ('a' | 'i' | 'u' | 'e' | 'o' | 'h' | 'w' | 'y', _) => ("", 1),
            (c, _) => {
                out.push(c);
                ("", 1)
            }
        };
        out.push_str(sound);
        i += used;
    }
    out
}

/// The share of characters kept between two strings, 1 for equal ones.
fn similarity(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 0.0;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let substituted = diagonal + usize::from(x != y);
            diagonal = row[j + 1];
            row[j + 1] = substituted.min(diagonal + 1).min(row[j] + 1);
        }
    }
    1.0 - row[b.len()] as f64 / longest as f64
}

fn swaps_interchangeable(old: &str, new: &str) -> bool {
    let (old, new): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    old.len() == new.len()
        && old
            .iter()
            .zip(&new)
            .filter(|(a, b)| a != b)
            .all(|(&a, &b)| INTERCHANGEABLE.contains(a) && INTERCHANGEABLE.contains(b))
}

fn has_inner_capital(word: &str) -> bool {
    letters(word).skip(1).any(char::is_uppercase)
}

fn is_shouted(term: &str) -> bool {
    letters(term).filter(|c| c.is_alphabetic()).all(char::is_uppercase)
        && (letters(term).count() > MAX_ACRONYM_LETTERS || EMPHASIZED.contains(&term.to_lowercase().as_str()))
}

fn is_contraction(word: &str) -> bool {
    word.rsplit_once(['\'', '\u{2019}']).is_some_and(|(_, end)| CONTRACTIONS.contains(&end.to_lowercase().as_str()))
}

fn is_calendar_word(text: &str) -> bool {
    CALENDAR.contains(&text.to_lowercase().as_str())
}

/// Whether one word is a form of the other (`Germany`, `German`; `making`, `make`).
fn is_inflected(old: &str, new: &str) -> bool {
    let (old, new) = (old.to_lowercase(), new.to_lowercase());
    let (short, long) = if old.len() <= new.len() { (&old, &new) } else { (&new, &old) };
    let stem = short.strip_suffix('e').unwrap_or(short);
    [short.as_str(), stem].iter().any(|base| long.strip_prefix(base).is_some_and(|end| INFLECTIONS.contains(&end)))
}
