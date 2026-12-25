//! Wordbook suggestions learned from the corrections a user makes to an inserted dictation: a katakana reading fixed
//! to `Dito`, `one on one` to `1on1`, one Han character of a name changed. The platform reads back the inserted
//! span once the user had a moment to fix it; this module compares the two texts and keeps only small, term-shaped
//! replacements, together with the phrase speech recognition heard when the raw transcript holds it, so an approved
//! suggestion becomes a wordbook entry with that phrase as its spoken form.
//!
//! Everything here lives in memory: nothing is stored, logged or sent. A suggestion reaches the wordbook only when
//! the user adds it in the list of `design:settings/wordbook/suggestions` (ADR-0008).
//!
//! An edit is not learned from when it looks like rewriting rather than fixing a word: more than two separate
//! regions changed, or more than 40% of the tokens of either text, unless the whole dictation was one or two words
//! fixed as a whole. Text written before or after the dictation is not part of the edit. A replacement must be one to
//! three tokens on each side, its term two to forty characters with a letter in it, and a spoken form two characters
//! or more, and it must sound or be spelled like what it replaces ([`likeness`]). Han characters in place of others
//! are learned only as the whole name of a person, as most such edits pick another word that sounds the same.
//!
//! A spoken form is replaced by its term wherever a later dictation holds it, so a form that could be an ordinary word
//! is left out: the term alone is only a hint to speech recognition and rewrites nothing. Anything shaped like a link, an
//! address, a path, a number or a secret is dropped, judged on the whole run of Latin text around it.

use std::collections::{HashSet, VecDeque};
use std::ops::Range;

use crate::i18n::Lang;
use crate::spoken_forms;
use crate::store::WordbookEntry;

mod likeness;

use likeness::{Replacement, Scripts};

/// What the system knows about Japanese, Chinese and English text. The methods may block.
pub trait Linguist {
    /// How Japanese, Chinese or Korean text sounds, in lowercase Latin letters.
    fn reading(&self, text: &str, lang: Option<Lang>) -> Option<String>;
    /// The whole name of a person that the Han characters at `changed` are part of. `None` unless it is certainly a
    /// name with these ends.
    fn person_name(&self, text: &str, changed: &Range<usize>, lang: Option<Lang>) -> Option<Range<usize>>;
    /// Whether English or Chinese text consists of ordinary words. `false` for text it cannot judge.
    fn is_ordinary(&self, text: &str, lang: Option<Lang>) -> bool;
    /// Whether a lowercase English word is in the dictionary other than as a name. `true` without a dictionary.
    fn is_dictionary_word(&self, word: &str) -> bool;
}

/// The share of tokens an edit may change before it counts as rewriting rather than a fix.
const MAX_CHANGED_SHARE: f64 = 0.4;
const MAX_EDIT_REGIONS: usize = 2;
/// A dictation this short (tokens and characters) fixed as a whole is learned without the share rule, as a single
/// word said and corrected is the plainest fix there is.
const SHORT_CLIP_TOKENS: usize = 2;
const SHORT_CLIP_CHARS: usize = 16;
const SHORT_FIX_CHARS: usize = 24;
/// Tokens on either side of one replacement; a run of Han characters counts as one.
const MAX_SPAN_UNITS: usize = 3;
const MIN_TERM_CHARS: usize = 2;
const MAX_TERM_CHARS: usize = 40;
const MAX_TERM_WORDS: usize = 4;
/// A run this long of letters and digits with a digit in it reads as a key, a hash or a token.
const SECRET_RUN_CHARS: usize = 20;
/// The diff table is skipped beyond this, as only a rewrite changes that much.
const MAX_DIFF_CELLS: usize = 250_000;
const SECRET_PREFIXES: &[&str] = &[
    "sk-",
    "sk_",
    "pk_",
    "rk_",
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "github_pat_",
    "glpat-",
    "xox",
    "AKIA",
    "ASIA",
    "AIza",
];

/// A term the user wrote in place of what Dito inserted, waiting for the user to add it to the wordbook or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedCandidate {
    /// How the user writes it, as `WordbookEntry::term`.
    pub term: String,
    /// What speech recognition wrote for it, when the raw transcript holds that phrase: a spoken form for the entry.
    pub spoken_form: Option<String>,
    /// The language of the dictation the spoken form came from (`WordbookEntry::lang`); `None` without one.
    pub lang: Option<Lang>,
    pub seen_count: u32,
}

impl LearnedCandidate {
    fn new(term: String, spoken_form: Option<String>, lang: Option<Lang>) -> Self {
        let lang = spoken_form.as_ref().and(lang);
        Self { term, spoken_form, lang, seen_count: 1 }
    }

    /// The entry that already has this term.
    pub fn entry_in<'a>(&self, wordbook: &'a [WordbookEntry]) -> Option<&'a WordbookEntry> {
        wordbook.iter().find(|entry| same_term(&entry.term, &self.term))
    }

    /// The spoken form, when `entry` does not have it and its language lets it count in a dictation like this one.
    pub fn new_form_for(&self, entry: &WordbookEntry) -> Option<&str> {
        let counts = entry.lang.is_none() || entry.lang == self.lang;
        self.spoken_form.as_deref().filter(|form| counts && !entry.spoken.iter().any(|known| same_term(known, form)))
    }
}

/// The terms learned from what the user fixed in `inserted` to make it `edited`, the text in the field afterwards.
/// `raw_transcript` is what speech recognition wrote before polish and the wordbook: a replaced phrase found in it
/// becomes the spoken form, or what polish made that phrase from. A term already in `existing` comes back only with a
/// spoken form its entry lacks.
pub fn extract_candidates(
    raw_transcript: &str,
    inserted: &str,
    edited: &str,
    existing: &[WordbookEntry],
    lang: Option<Lang>,
    linguist: &dyn Linguist,
) -> Vec<LearnedCandidate> {
    if inserted == edited {
        return Vec::new();
    }
    let before = tokenize(inserted);
    let after = tokenize(edited);
    let Some(mut hunks) = diff(&before, &after) else { return Vec::new() };
    let added = drop_text_added_around(&before, &after, &mut hunks);
    if hunks.is_empty() || hunks.len() > MAX_EDIT_REGIONS {
        return Vec::new();
    }
    let short_fix =
        hunks.len() == 1 && is_short(&before, inserted, SHORT_CLIP_CHARS) && is_short(&after, edited, SHORT_FIX_CHARS);
    if !short_fix && changed_too_much(&before, &after, &hunks, added) {
        return Vec::new();
    }
    let edit = Edit { raw: raw_transcript, inserted, edited, before: &before, after: &after, lang, linguist };
    let mut found: Vec<LearnedCandidate> = Vec::new();
    for hunk in hunks {
        let Some(candidate) = edit.candidate(hunk, existing) else { continue };
        if !found.iter().any(|known| same_term(&known.term, &candidate.term)) {
            found.push(candidate);
        }
    }
    found
}

struct Edit<'a> {
    raw: &'a str,
    inserted: &'a str,
    edited: &'a str,
    before: &'a [Token<'a>],
    after: &'a [Token<'a>],
    lang: Option<Lang>,
    linguist: &'a dyn Linguist,
}

impl Edit<'_> {
    fn candidate(&self, hunk: Hunk, existing: &[WordbookEntry]) -> Option<LearnedCandidate> {
        let (before, after) = (self.before, self.after);
        let name = self.whole_name(&hunk);
        let is_name = name.is_some();
        let has_han = |tokens: &[Token<'_>]| tokens.iter().any(|token| token.script == Script::Han);
        if !is_name && has_han(&before[hunk.before.clone()]) && has_han(&after[hunk.after.clone()]) {
            return None;
        }
        let hunk = name.unwrap_or(hunk);
        let (old_units, new_units) = (units(&before[hunk.before.clone()]), units(&after[hunk.after.clone()]));
        if old_units == 0 || new_units == 0 || old_units > MAX_SPAN_UNITS || new_units > MAX_SPAN_UNITS {
            return None;
        }
        let old_bytes = byte_range(before, &hunk.before, self.inserted.len());
        let new_bytes = byte_range(after, &hunk.after, self.edited.len());
        let (old_text, new_text) = (&self.inserted[old_bytes.clone()], &self.edited[new_bytes.clone()]);
        if looks_sensitive(old_text)
            || looks_sensitive(new_text)
            || looks_sensitive(latin_run(self.inserted, old_bytes.clone()))
            || looks_sensitive(latin_run(self.edited, new_bytes.clone()))
        {
            return None;
        }
        let spoken = trim_edges(old_text);
        let term = trim_edges(new_text);
        let rewrites_a_known_term = !same_term(spoken, term) && existing.iter().any(|e| same_term(&e.term, spoken));
        if spoken.is_empty()
            || spoken == term
            || !is_term_shaped(term)
            || rewrites_a_known_term
            || self.is_everyday_english(term)
            || !self.is_same_word(spoken, term, new_bytes.start)
        {
            return None;
        }
        let heard = self.heard_as(spoken).filter(|form| {
            form.chars().count() >= MIN_TERM_CHARS
                && !same_letters(form, term)
                && (*form == spoken || self.is_same_word(form, term, new_bytes.start))
                && !self.could_be_another_word(form, term, is_name)
                && !self.sounds_like_a_dictionary_word(form, term, new_bytes.start)
        });
        let found = LearnedCandidate::new(term.to_owned(), heard.map(str::to_owned), self.lang);
        match found.entry_in(existing) {
            None => Some(found),
            Some(entry) => {
                found.new_form_for(entry)?;
                Some(LearnedCandidate { term: entry.term.clone(), ..found })
            }
        }
    }

    /// The changed Han characters with the rest of the name they are part of, which the edit left alone.
    fn whole_name(&self, hunk: &Hunk) -> Option<Hunk> {
        let changed = &self.after[hunk.after.clone()];
        if hunk.before.is_empty() || changed.is_empty() || changed.iter().any(|token| token.script != Script::Han) {
            return None;
        }
        let changed = byte_range(self.after, &hunk.after, self.edited.len());
        let name = self.linguist.person_name(self.edited, &changed, self.lang)?;
        let starts_in = |range: Range<usize>| self.after.iter().filter(|token| range.contains(&token.start)).count();
        let (left, right) = (starts_in(name.start..changed.start), starts_in(changed.end..name.end));
        let whole = Hunk {
            before: hunk.before.start.checked_sub(left)?..hunk.before.end + right,
            after: hunk.after.start - left..hunk.after.end + right,
        };
        let kept = |before: Range<usize>, after: Range<usize>| match (self.before.get(before), self.after.get(after)) {
            (Some(before), Some(after)) => before.iter().map(|t| t.text).eq(after.iter().map(|t| t.text)),
            _ => false,
        };
        let same = kept(whole.before.start..hunk.before.start, whole.after.start..hunk.after.start)
            && kept(hunk.before.end..whole.before.end, hunk.after.end..whole.after.end);
        same.then_some(whole)
    }

    /// A lowercase word of the dictionary names nothing, in any language.
    fn is_everyday_english(&self, term: &str) -> bool {
        term.chars().all(|c| c.is_ascii_lowercase() || c == ' ') && self.linguist.is_ordinary(term, self.lang)
    }

    /// Whether writing `term` wherever `form` was heard could change another word: a form in Han characters or
    /// hiragana, which match inside other words, an ordinary English or Chinese word, and katakana for a word that is
    /// not a name.
    fn could_be_another_word(&self, form: &str, term: &str, is_name: bool) -> bool {
        let (heard, written) = (Scripts::of(form), Scripts::of(term));
        // The Edit word dialog separates forms at commas.
        if form.contains([',', '\u{3001}', '\u{FF0C}'])
            || heard.hiragana
            || (heard.han && (written.han || self.lang != Some(Lang::Zh)))
            || (written.han && !is_name)
        {
            return true;
        }
        let restored_anyway = spoken_forms::normalize(form, &[term.to_owned()]) == term;
        !restored_anyway && self.linguist.is_ordinary(form, self.lang)
    }

    /// Whether a katakana form is how an ordinary English word in `term`, or several in a row, would be said. The
    /// system knows no katakana loanwords, but it knows the word they come from.
    fn sounds_like_a_dictionary_word(&self, form: &str, term: &str, term_start: usize) -> bool {
        if !Scripts::of(form).katakana {
            return false;
        }
        let words = latin_words(term);
        let is_ordinary: Vec<bool> =
            words.iter().map(|word| self.linguist.is_dictionary_word(&term[word.clone()].to_lowercase())).collect();
        (0..words.len()).any(|first| {
            (first..words.len())
                .take_while(|&last| is_ordinary[last])
                .any(|last| self.is_same_word(form, &term[words[first].start..words[last].end], term_start))
        })
    }

    fn is_same_word(&self, old: &str, term: &str, term_start: usize) -> bool {
        Replacement {
            old,
            new: term,
            opens_sentence: opens_sentence(&self.edited[..term_start]),
            in_cjk_text: self.after.iter().any(|token| token.script.is_cjk()),
        }
        .is_same_word(&|text| self.linguist.reading(text, self.lang))
    }

    /// What speech recognition wrote where the inserted text says `spoken`: the same phrase, or the one polish turned
    /// into it.
    fn heard_as<'s>(&'s self, spoken: &'s str) -> Option<&'s str> {
        if self.raw.to_lowercase().contains(&spoken.to_lowercase()) {
            return Some(spoken);
        }
        let heard = tokenize(self.raw);
        diff(&heard, self.before)?.into_iter().find_map(|hunk| {
            let polished = &self.inserted[byte_range(self.before, &hunk.after, self.inserted.len())];
            let form = trim_edges(&self.raw[byte_range(&heard, &hunk.before, self.raw.len())]);
            let is_word = (1..=MAX_SPAN_UNITS).contains(&units(&heard[hunk.before]));
            (is_word && trim_edges(polished) == spoken && !looks_sensitive(form)).then_some(form)
        })
    }
}

fn opens_sentence(text_before: &str) -> bool {
    let sentence = text_before.trim_end_matches([' ', '"', '\'', '(', '\u{201c}', '\u{2018}']);
    match sentence.chars().next_back() {
        None | Some('\n') => true,
        Some('.' | '!' | '?' | ':') => sentence.len() < text_before.len(),
        Some(_) => false,
    }
}

/// The words of a Latin term, also those joined with a capital: `Git` and `Hub`, `VS` and `Code`.
fn latin_words(term: &str) -> Vec<Range<usize>> {
    let chars: Vec<(usize, char)> = term.char_indices().collect();
    let mut words: Vec<Range<usize>> = Vec::new();
    for (i, &(at, c)) in chars.iter().enumerate() {
        if !c.is_ascii_alphabetic() {
            continue;
        }
        let end = at + c.len_utf8();
        let is_lowercase = |i: usize| chars.get(i).is_some_and(|(_, c)| c.is_ascii_lowercase());
        let opens = c.is_ascii_uppercase() && (i.checked_sub(1).is_some_and(is_lowercase) || is_lowercase(i + 1));
        match words.last_mut() {
            Some(word) if word.end == at && !opens => word.end = end,
            _ => words.push(at..end),
        }
    }
    words
}

fn letters(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|c| c.is_alphanumeric())
}

fn same_letters(a: &str, b: &str) -> bool {
    letters(a).flat_map(char::to_lowercase).eq(letters(b).flat_map(char::to_lowercase))
}

fn same_term(a: &str, b: &str) -> bool {
    normalized(a) == normalized(b)
}

fn normalized(term: &str) -> String {
    term.trim().to_lowercase()
}

fn is_term_shaped(term: &str) -> bool {
    let chars = term.chars().count();
    (MIN_TERM_CHARS..=MAX_TERM_CHARS).contains(&chars)
        && term.split_whitespace().count() <= MAX_TERM_WORDS
        && term.chars().any(char::is_alphabetic)
        && !term.chars().filter(|c| !c.is_whitespace()).all(|c| script_of(c) == Script::Hiragana)
}

/// Spaces and punctuation at either end, except the `+` and `#` that end `C++` and `C#` and the `.` that starts
/// `.NET` (not the last dot of an ellipsis).
fn trim_edges(text: &str) -> &str {
    let mut rest = text;
    let mut previous = None;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        let starts_term = c == '.'
            && previous.is_none_or(char::is_whitespace)
            && after.starts_with(|next: char| next.is_ascii_alphanumeric());
        if starts_term || !(c.is_whitespace() || (!c.is_alphanumeric() && c != '_')) {
            break;
        }
        previous = Some(c);
        rest = after;
    }
    rest.trim_end_matches(|c: char| c.is_whitespace() || (!c.is_alphanumeric() && !matches!(c, '_' | '+' | '#')))
}

/// The span widened to the Latin text and punctuation joined to it without a space: a word fixed inside a link, an
/// address or a path is judged with all of it.
fn latin_run(text: &str, span: Range<usize>) -> &str {
    let joined = |c: char| !c.is_whitespace() && matches!(script_of(c), Script::Latin | Script::Punct);
    let start =
        text[..span.start].char_indices().rev().take_while(|&(_, c)| joined(c)).last().map_or(span.start, |(i, _)| i);
    let end = text[span.end..].char_indices().find(|&(_, c)| !joined(c)).map_or(text.len(), |(i, _)| span.end + i);
    &text[start..end]
}

fn looks_sensitive(run: &str) -> bool {
    let lower = run.to_lowercase();
    lower.contains("://")
        || lower.starts_with("www.")
        || lower.contains("mailto:")
        || run.contains('@')
        || run.starts_with(['/', '~', '\\'])
        || (run.starts_with('.') && run.contains('/'))
        || run.contains("/Users/")
        || run.contains('\\')
        || run.matches('/').count() >= 2
        || run
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .any(|word| SECRET_PREFIXES.iter().any(|prefix| word.starts_with(prefix) && word.len() > prefix.len() + 3))
        || run
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '=')))
            .any(|word| word.len() >= SECRET_RUN_CHARS && word.chars().any(|c| c.is_ascii_digit()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    Latin,
    Katakana,
    Hiragana,
    Han,
    Hangul,
    Space,
    Punct,
}

impl Script {
    fn is_cjk(self) -> bool {
        matches!(self, Self::Katakana | Self::Hiragana | Self::Han | Self::Hangul)
    }
}

fn script_of(c: char) -> Script {
    match c {
        c if c.is_whitespace() => Script::Space,
        '\u{30FB}' | '\u{30A0}' => Script::Punct,
        '\u{3041}'..='\u{309F}' => Script::Hiragana,
        '\u{30A1}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF66}'..='\u{FF9F}' => Script::Katakana,
        '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{3005}' => Script::Han,
        '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7AF}' => Script::Hangul,
        c if c.is_alphanumeric() || c == '_' => Script::Latin,
        _ => Script::Punct,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Token<'a> {
    text: &'a str,
    start: usize,
    script: Script,
}

/// Latin words (with `-`, `.`, `'`, `&`, `+` and `/` between letters, a trailing `++` or `#`, and a leading `.` at
/// the start, after a space or after Japanese, Chinese or Korean text), katakana and hangul runs and runs of space are
/// one token each. Han and hiragana, written without spaces, are one token per character, so a fix inside a Japanese
/// or Chinese sentence lines up with the characters around it.
fn tokenize(text: &str) -> Vec<Token<'_>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let script_at = |i: usize| chars.get(i).map(|&(_, c)| script_of(c));
    let mut tokens = Vec::new();
    let mut i = 0;
    while let Some(&(start, c)) = chars.get(i) {
        let leading_dot = c == '.'
            && script_at(i + 1) == Some(Script::Latin)
            && i.checked_sub(1)
                .and_then(script_at)
                .is_none_or(|previous| previous == Script::Space || previous.is_cjk());
        let script = if leading_dot { Script::Latin } else { script_of(c) };
        let mut j = i + 1;
        match script {
            Script::Latin => loop {
                if script_at(j) == Some(Script::Latin) {
                    j += 1;
                } else if chars.get(j).is_some_and(|&(_, c)| matches!(c, '-' | '.' | '\'' | '&' | '+' | '/'))
                    && script_at(j + 1) == Some(Script::Latin)
                {
                    j += 2;
                } else {
                    while chars.get(j).is_some_and(|&(_, c)| matches!(c, '+' | '#')) {
                        j += 1;
                    }
                    break;
                }
            },
            Script::Katakana | Script::Hangul | Script::Space => {
                while script_at(j) == Some(script) {
                    j += 1;
                }
            }
            Script::Hiragana | Script::Han | Script::Punct => {}
        }
        let end = chars.get(j).map_or(text.len(), |&(byte, _)| byte);
        tokens.push(Token { text: &text[start..end], start, script });
        i = j;
    }
    tokens
}

/// Token indices of one changed region in each text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hunk {
    before: Range<usize>,
    after: Range<usize>,
}

/// The changed regions, from a longest common subsequence of tokens. Regions apart only by spaces are one region,
/// as `one on one` to `1on1` would otherwise split around a kept space. `None` when the texts differ too widely to
/// compare.
fn diff(a: &[Token<'_>], b: &[Token<'_>]) -> Option<Vec<Hunk>> {
    let same = |x: &Token<'_>, y: &Token<'_>| x.text == y.text;
    let prefix = a.iter().zip(b).take_while(|(x, y)| same(x, y)).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| same(x, y)).count();
    let (a_mid, b_mid) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let (n, m) = (a_mid.len(), b_mid.len());
    if (n + 1).saturating_mul(m + 1) > MAX_DIFF_CELLS {
        return None;
    }
    let width = m + 1;
    let mut lcs = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * width + j] = if same(&a_mid[i], &b_mid[j]) {
                lcs[(i + 1) * width + j + 1] + 1
            } else {
                lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
            };
        }
    }
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut open: Option<Hunk> = None;
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && same(&a_mid[i], &b_mid[j]) {
            if let Some(hunk) = open.take() {
                hunks.push(hunk);
            }
            i += 1;
            j += 1;
            continue;
        }
        let hunk = open.get_or_insert(Hunk { before: prefix + i..prefix + i, after: prefix + j..prefix + j });
        if j < m && (i == n || lcs[i * width + j + 1] >= lcs[(i + 1) * width + j]) {
            j += 1;
            hunk.after.end = prefix + j;
        } else {
            i += 1;
            hunk.before.end = prefix + i;
        }
    }
    hunks.extend(open);
    Some(merge_across_spaces(a, hunks))
}

fn merge_across_spaces(a: &[Token<'_>], hunks: Vec<Hunk>) -> Vec<Hunk> {
    let mut merged: Vec<Hunk> = Vec::new();
    for hunk in hunks {
        if let Some(last) = merged.last_mut()
            && a[last.before.end..hunk.before.start].iter().all(|token| token.script == Script::Space)
        {
            last.before.end = hunk.before.end;
            last.after.end = hunk.after.end;
            continue;
        }
        merged.push(hunk);
    }
    merged
}

fn words(tokens: &[Token<'_>]) -> usize {
    tokens.iter().filter(|token| token.script != Script::Space).count()
}

/// Removes the text written before or after the dictation from the changed regions, and returns how many tokens it is.
/// The comparison may place it inside the dictation, before an ending both texts share.
fn drop_text_added_around(a: &[Token<'_>], b: &[Token<'_>], hunks: &mut Vec<Hunk>) -> usize {
    let same = |x: &[Token<'_>], y: &[Token<'_>]| x.iter().map(|t| t.text).eq(y.iter().map(|t| t.text));
    let mut added = 0;
    hunks.retain(|Hunk { before, after }| {
        let (head, tail) = (&a[..before.start], &a[before.end..]);
        let written_after = b[after.start..].get(..tail.len()).is_some_and(|start| same(start, tail));
        let written_before = after.end.checked_sub(head.len()).is_some_and(|start| same(&b[start..after.end], head));
        let around = before.is_empty() && (written_after || written_before);
        if around {
            added += words(&b[after.clone()]);
        }
        !around
    });
    added
}

fn is_short(tokens: &[Token<'_>], text: &str, max_chars: usize) -> bool {
    words(tokens) <= SHORT_CLIP_TOKENS && text.trim().chars().count() <= max_chars
}

fn changed_too_much(a: &[Token<'_>], b: &[Token<'_>], hunks: &[Hunk], added: usize) -> bool {
    let share = |changed: usize, total: usize| if total == 0 { 1.0 } else { changed as f64 / total as f64 };
    let changed_a = hunks.iter().map(|hunk| words(&a[hunk.before.clone()])).sum();
    let changed_b = hunks.iter().map(|hunk| words(&b[hunk.after.clone()])).sum();
    share(changed_a, words(a)) > MAX_CHANGED_SHARE
        || share(changed_b, words(b).saturating_sub(added)) > MAX_CHANGED_SHARE
}

/// Tokens that carry a word: a run of Han characters counts as one, and spaces and punctuation count as none.
fn units(tokens: &[Token<'_>]) -> usize {
    let mut count = 0;
    let mut previous = None;
    for token in tokens {
        match token.script {
            Script::Space | Script::Punct => {}
            Script::Han | Script::Hiragana if previous == Some(token.script) => {}
            _ => count += 1,
        }
        previous = Some(token.script);
    }
    count
}

fn byte_range(tokens: &[Token<'_>], span: &Range<usize>, text_len: usize) -> Range<usize> {
    let start = tokens.get(span.start).map_or(text_len, |token| token.start);
    let end =
        span.end.checked_sub(1).and_then(|last| tokens.get(last)).map_or(start, |token| token.start + token.text.len());
    start..end.max(start)
}

/// Suggestions learned during the session, held in memory until the user adds or dismisses them. Bounded: past
/// `capacity`, the one seen longest ago goes. Terms are matched ignoring case and surrounding space, and a dismissed
/// term is not suggested again while the queue lives, however many there are and whether or not it was cleared.
#[derive(Debug, Clone)]
pub struct CandidateQueue {
    capacity: usize,
    /// Oldest first; a candidate seen again moves to the back.
    items: VecDeque<LearnedCandidate>,
    dismissed: HashSet<String>,
}

impl Default for CandidateQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl CandidateQueue {
    pub const DEFAULT_CAPACITY: usize = 32;

    pub fn new() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self { capacity, items: VecDeque::with_capacity(capacity), dismissed: HashSet::new() }
    }

    /// Adds the candidate, or counts it again when its term is already waiting, keeping the newer spoken form.
    /// Returns false when the term was dismissed.
    pub fn record(&mut self, candidate: LearnedCandidate) -> bool {
        let key = normalized(&candidate.term);
        if self.dismissed.contains(&key) {
            return false;
        }
        let entry = match self.position(&key).and_then(|index| self.items.remove(index)) {
            Some(mut known) => {
                known.seen_count = known.seen_count.saturating_add(candidate.seen_count.max(1));
                if candidate.spoken_form.is_some() {
                    known.spoken_form = candidate.spoken_form;
                    known.lang = candidate.lang;
                }
                known
            }
            None => LearnedCandidate { seen_count: candidate.seen_count.max(1), ..candidate },
        };
        if self.items.len() == self.capacity {
            self.items.pop_front();
        }
        self.items.push_back(entry);
        true
    }

    /// Waiting candidates, the most often seen first and, among equals, the most recent first.
    pub fn list(&self) -> Vec<LearnedCandidate> {
        let mut list: Vec<LearnedCandidate> = self.items.iter().rev().cloned().collect();
        list.sort_by_key(|candidate| std::cmp::Reverse(candidate.seen_count));
        list
    }

    /// Drops the candidate and keeps it from being suggested again. Returns whether it was waiting.
    pub fn dismiss(&mut self, term: &str) -> bool {
        let key = normalized(term);
        let removed = self.position(&key).and_then(|index| self.items.remove(index)).is_some();
        self.dismissed.insert(key);
        removed
    }

    /// Removes and returns the candidate, for the user to add it to the wordbook.
    pub fn take(&mut self, term: &str) -> Option<LearnedCandidate> {
        let index = self.position(&normalized(term))?;
        self.items.remove(index)
    }

    /// Forgets every candidate, but not what was dismissed.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn contains(&self, term: &str) -> bool {
        self.position(&normalized(term)).is_some()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.items.iter().position(|item| normalized(&item.term) == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stands in for the system, for the words below.
    struct FewWords;

    impl Linguist for FewWords {
        fn reading(&self, text: &str, _: Option<Lang>) -> Option<String> {
            let reading = match text {
                "ディト" => "dito",
                "クエン" => "kuen",
                "奎文" => "kuiwen",
                "可乐" => "kele",
                "ミーティング" => "mitingu",
                "ミーティングルーム" => "mitinguru-mu",
                "テスト" => "tesuto",
                "ササキ" | "笹木" | "佐々木" => "sasaki",
                "田中" | "田仲" => "tanaka",
                "意外" | "以外" => "igai",
                "データ" => "deta",
                "データー" => "deta",
                "李静" | "李婧" => "lijing",
                "事件" | "时间" => "shijian",
                _ => return None,
            };
            Some(reading.to_owned())
        }

        fn person_name(&self, text: &str, changed: &Range<usize>, _: Option<Lang>) -> Option<Range<usize>> {
            ["田仲さん", "笹木さん", "李婧说"].iter().find_map(|name| {
                let start = text.find(name)?;
                let whole = start..start + "李婧".len();
                (whole.start <= changed.start && changed.end <= whole.end).then_some(whole)
            })
        }

        fn is_ordinary(&self, text: &str, _: Option<Lang>) -> bool {
            ["cloud", "ditto", "可乐", "one on one", "meeting"].contains(&text)
        }

        fn is_dictionary_word(&self, word: &str) -> bool {
            ["test", "meeting", "room"].contains(&word)
        }
    }

    fn learn_in(lang: Lang, raw: &str, inserted: &str, edited: &str) -> Vec<LearnedCandidate> {
        extract_candidates(raw, inserted, edited, &[], Some(lang), &FewWords)
    }

    fn learn(raw: &str, inserted: &str, edited: &str) -> Vec<LearnedCandidate> {
        learn_in(Lang::Ja, raw, inserted, edited)
    }

    fn one(raw: &str, inserted: &str, edited: &str) -> (String, Option<String>) {
        let found = learn(raw, inserted, edited);
        assert_eq!(found.len(), 1, "{inserted} -> {edited}: {found:?}");
        (found[0].term.clone(), found[0].spoken_form.clone())
    }

    fn nothing(inserted: &str, edited: &str) {
        let found = learn(inserted, inserted, edited);
        assert!(found.is_empty(), "{inserted} -> {edited}: {found:?}");
    }

    fn candidate(term: &str) -> LearnedCandidate {
        LearnedCandidate { term: term.into(), spoken_form: None, lang: None, seen_count: 1 }
    }

    #[test]
    fn a_katakana_reading_fixed_to_a_latin_name_is_learned_with_its_reading() {
        let text = "ディトで入力すると速いです";
        let found = learn(text, text, "Ditoで入力すると速いです");
        assert_eq!(
            found,
            vec![LearnedCandidate {
                term: "Dito".into(),
                spoken_form: Some("ディト".into()),
                lang: Some(Lang::Ja),
                seen_count: 1,
            }]
        );
    }

    #[test]
    fn a_model_name_heard_as_katakana_is_learned() {
        let text = "クエンのモデルを試してみました";
        assert_eq!(one(text, text, "Qwenのモデルを試してみました"), ("Qwen".into(), Some("クエン".into())));
    }

    #[test]
    fn a_word_shortened_to_an_acronym_is_learned() {
        let text = "明日のミーティングに出ます";
        assert_eq!(one(text, text, "明日のMTGに出ます"), ("MTG".into(), Some("ミーティング".into())));
    }

    #[test]
    fn several_english_words_fixed_to_one_term_are_learned() {
        let raw = "let's have a one on one tomorrow morning after the standup";
        let inserted = "Let's have a one on one tomorrow morning after the standup.";
        let edited = "Let's have a 1on1 tomorrow morning after the standup.";
        assert_eq!(one(raw, inserted, edited), ("1on1".into(), Some("one on one".into())));
    }

    #[test]
    fn a_handle_with_a_digit_is_learned() {
        let text = "please ping fangzhou on the team channel about the build";
        let edited = "please ping fang2hou on the team channel about the build";
        assert_eq!(one(text, text, edited), ("fang2hou".into(), Some("fangzhou".into())));
    }

    #[test]
    fn a_chinese_transliteration_fixed_to_a_latin_name_is_learned() {
        let text = "我们用奎文模型做了测试";
        let found = learn_in(Lang::Zh, text, text, "我们用Qwen模型做了测试");
        assert_eq!((found[0].term.as_str(), found[0].spoken_form.as_deref()), ("Qwen", Some("奎文")));
    }

    #[test]
    fn a_name_in_other_han_characters_is_learned_whole_and_never_with_a_spoken_form() {
        let text = "明日は田中さんに確認します";
        assert_eq!(one(text, text, "明日は田仲さんに確認します"), ("田仲".into(), None));
        let text = "我记得李静说过这件事";
        assert_eq!(one(text, text, "我记得李婧说过这件事"), ("李婧".into(), None));
        assert_eq!(
            one("明日はササキさんに確認します", "明日は佐々木さんに確認します", "明日は笹木さんに確認します"),
            ("笹木".into(), Some("ササキ".into())),
            "what was heard is not the word polish wrote"
        );
        nothing("これは意外の方法です", "これは以外の方法です");
        nothing("请确认一下事件和地点", "请确认一下时间和地点");
        nothing("明日は田中が確認します", "明日は田仲が確認します");
    }

    #[test]
    fn katakana_is_a_spoken_form_of_a_name_and_not_of_an_ordinary_word() {
        let text = "明日はササキさんに確認します";
        assert_eq!(one(text, text, "明日は笹木さんに確認します"), ("笹木".into(), Some("ササキ".into())));
        let text = "明日はササキが確認します";
        assert_eq!(one(text, text, "明日は笹木が確認します"), ("笹木".into(), None));
        nothing("データを確認してから送ります", "データーを確認してから送ります");
    }

    #[test]
    fn an_ordinary_word_is_never_a_spoken_form() {
        let text = "I asked cloud to write the summary";
        assert_eq!(one(text, text, "I asked Claude to write the summary"), ("Claude".into(), None));
        let text = "我们用可乐写了一个总结";
        let found = learn_in(Lang::Zh, text, text, "我们用Kele写了一个总结");
        assert_eq!((found[0].term.as_str(), found[0].spoken_form.as_deref()), ("Kele", None));
        nothing("明日のミーティングに出ます", "明日のmeetingに出ます");
        let text = "let's have a one, on one tomorrow morning after the standup";
        assert_eq!(one(text, text, "let's have a 1on1 tomorrow morning after the standup"), ("1on1".into(), None));
    }

    #[test]
    fn katakana_that_says_a_dictionary_word_is_never_a_spoken_form() {
        let form = |heard: &str, term: &str| {
            one(&format!("今日は{heard}を見ます"), &format!("今日は{heard}を見ます"), &format!("今日は{term}を見ます"))
                .1
        };
        assert_eq!(form("テスト", "Test"), None);
        assert_eq!(form("ミーティングルーム", "MeetingRoom"), None);
        assert_eq!(form("ミーティングルーム", "Meeting Room"), None);
        assert_eq!(form("ミーティング", "Meeting.js"), None, "one word of the term is enough");
        assert_eq!(form("ディト", "Dito").as_deref(), Some("ディト"));
    }

    #[test]
    fn the_words_of_a_term_are_found_at_spaces_symbols_and_capitals() {
        let words = |term: &'static str| latin_words(term).into_iter().map(|word| &term[word]).collect::<Vec<_>>();
        assert_eq!(words("GitHub Actions"), ["Git", "Hub", "Actions"]);
        assert_eq!(words("VSCode"), ["VS", "Code"]);
        assert_eq!(words("Next.js 14"), ["Next", "js"]);
        assert_eq!(words("MTG"), ["MTG"]);
    }

    #[test]
    fn a_known_word_is_not_offered_when_nothing_would_change() {
        let text = "明日は田中さんに確認します";
        let edited = "明日は田仲さんに確認します";
        let known = [WordbookEntry::plain("田仲")];
        assert!(extract_candidates(text, text, edited, &known, Some(Lang::Ja), &FewWords).is_empty());

        let text = "明日のミーティングに出ます";
        let offered = |scope| {
            let known = [WordbookEntry { term: "MTG".into(), spoken: vec!["meeting".into()], lang: scope }];
            !extract_candidates(text, text, "明日のMTGに出ます", &known, Some(Lang::Ja), &FewWords).is_empty()
        };
        assert!(offered(None) && offered(Some(Lang::Ja)));
        assert!(!offered(Some(Lang::En)), "a form of an English entry does not count in Japanese");
    }

    #[test]
    fn a_han_character_added_beside_another_is_not_learned() {
        nothing("田さんに確認します", "田中さんに確認します");
    }

    #[test]
    fn a_single_word_dictation_fixed_whole_is_learned() {
        assert_eq!(one("ディト", "ディト", "Dito"), ("Dito".into(), Some("ディト".into())));
        assert_eq!(one("クエン", "クエン。", "Qwen。"), ("Qwen".into(), Some("クエン".into())));
        nothing("今日は晴れて暖かいです", "明日は雨で寒いでしょう");
        nothing("we should ship it on monday", "please delay it");
    }

    #[test]
    fn a_term_that_starts_with_a_dot_keeps_it() {
        assert_eq!(trim_edges(".NET"), ".NET");
        assert_eq!(trim_edges(", .NET."), ".NET");
        assert_eq!(trim_edges("... Dito"), "Dito");
        assert_eq!(trim_edges("...Dito"), "Dito");
        let text = "so...ditto is what the team calls it";
        assert_eq!(one(text, text, "so...Dito is what the team calls it").0, "Dito");
        let text = "we ported the whole service to .net core last month";
        assert_eq!(one(text, text, "we ported the whole service to .NET core last month"), (".NET".into(), None));
    }

    #[test]
    fn a_capital_inside_a_word_is_learned_without_a_spoken_form() {
        let text = "push the branch to github before lunch today";
        assert_eq!(one(text, text, "push the branch to GitHub before lunch today"), ("GitHub".into(), None));
        let text = "the api gateway is down again this morning";
        assert_eq!(one(text, text, "the API gateway is down again this morning"), ("API".into(), None));
    }

    #[test]
    fn a_technical_term_with_symbols_is_learned_whole() {
        let text = "we rewrote the parser in c plus plus last year";
        assert_eq!(
            one(text, text, "we rewrote the parser in C++ last year"),
            ("C++".into(), Some("c plus plus".into()))
        );
    }

    #[test]
    fn a_phrase_missing_from_the_raw_transcript_gives_no_spoken_form() {
        let found = extract_candidates(
            "",
            "ディトで入力すると速いです",
            "Ditoで入力すると速いです",
            &[],
            Some(Lang::Ja),
            &FewWords,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].spoken_form, None);
        assert_eq!(found[0].lang, None, "a language only scopes a spoken form");
    }

    #[test]
    fn sentence_case_spacing_and_punctuation_are_not_learned() {
        nothing("the plan is ready for review now", "The plan is ready for review now");
        nothing("Hello, world and everyone here", "Hello world and everyone here!");
        nothing("ready for the review now", "ready  for the review now");
        nothing("会議は、明日の十時からです", "会議は明日の十時からです。");
    }

    #[test]
    fn a_rewritten_sentence_is_not_learned() {
        nothing("今日は天気がいいので散歩します", "明日は雨なので家にいます");
        nothing("we should ship it on monday", "let us delay the release instead");
    }

    #[test]
    fn more_than_two_separate_fixes_are_not_learned() {
        nothing(
            "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron",
            "Alfa beta gamma Delt epsilon zeta Ета theta iota kappa lambda mu nu xi omicron",
        );
    }

    #[test]
    fn deletions_insertions_and_grammar_fixes_are_not_learned() {
        nothing("please ping the Dito team about it now", "please ping the team about it now");
        nothing("please ping the team about it now", "please ping the Dito team about it now");
        nothing("私わ明日の会議に行きます", "私は明日の会議に行きます");
    }

    #[test]
    fn links_addresses_and_paths_are_not_learned() {
        nothing("open https://exmaple.com/docs for the details", "open https://example.com/docs for the details");
        nothing("mail tanaka@exmaple.com about the budget today", "mail tanaka@example.com about the budget today");
        nothing("open /Users/me/projcet/notes in the editor now", "open /Users/me/project/notes in the editor now");
        nothing("check ~/projcet/config before you start", "check ~/project/config before you start");
        nothing(".ssh/id_rsa", ".ssh/id_ed25519");
        nothing("../etc", "../etx");
        nothing("../projcet", "../project");
        nothing(
            "copy the key from .ssh/id_rsa to the new server",
            "copy the key from .ssh/id_ed25519 to the new server",
        );
    }

    #[test]
    fn keys_and_tokens_are_not_learned() {
        nothing("the key is sk-abcdef123456 for staging only", "the key is sk-abcdef654321 for staging only");
        nothing("use ghp_abcdef123456 on the runner today", "use ghp_fedcba654321 on the runner today");
        nothing("the id is AKIAIOSFODNN7EXAMPLE for now", "the id is AKIAIOSFODNN8EXAMPLE for now");
        nothing("the commit is deadbeef00 in the main branch", "the commit is 3f2a9c1d8e7b6a5f4e3d in the main branch");
    }

    #[test]
    fn numbers_dates_and_phone_numbers_are_not_learned() {
        nothing("call me at 090 1234 5678 tomorrow morning please", "call me at 090-1234-5679 tomorrow morning please");
        nothing("the meeting is on 2026-12-01 in the big room", "the meeting is on 2026-12-02 in the big room");
    }

    #[test]
    fn terms_too_short_or_too_long_are_not_learned() {
        nothing("we will go with plan a for this sprint", "we will go with plan B for this sprint");
        nothing(
            "we will say dito in the next big sprint",
            "we will say Supercalifragilisticexpialidociousandmore in the next big sprint",
        );
    }

    #[test]
    fn a_known_term_is_learned_only_with_a_new_spoken_form() {
        let text = "ディトで入力すると速いです";
        let edited = "Ditoで入力すると速いです";
        let known = [WordbookEntry { term: "dito".into(), spoken: vec!["ディト".into()], lang: None }];
        assert!(extract_candidates(text, text, edited, &known, None, &FewWords).is_empty());
        assert!(extract_candidates("", text, edited, &[WordbookEntry::plain("Dito")], None, &FewWords).is_empty());
        let found = extract_candidates(text, text, edited, &[WordbookEntry::plain("Dito")], Some(Lang::Ja), &FewWords);
        assert_eq!(
            found,
            vec![LearnedCandidate {
                term: "Dito".into(),
                spoken_form: Some("ディト".into()),
                lang: Some(Lang::Ja),
                seen_count: 1,
            }]
        );
    }

    #[test]
    fn two_separate_fixes_give_two_candidates() {
        let text = "ディトとクエンを使って明日の会議の準備をします";
        let found = learn(text, text, "DitoとQwenを使って明日の会議の準備をします");
        let terms: Vec<&str> = found.iter().map(|c| c.term.as_str()).collect();
        assert_eq!(terms, ["Dito", "Qwen"]);
    }

    #[test]
    fn text_around_emoji_and_symbols_stays_aligned() {
        let text = "🎉ディトでの入力が楽しいです🎉";
        assert_eq!(one(text, text, "🎉Ditoでの入力が楽しいです🎉"), ("Dito".into(), Some("ディト".into())));
    }

    #[test]
    fn latin_words_keep_their_joining_symbols() {
        let tokens: Vec<&str> = tokenize("C++ and R&D, ci/cd. x").iter().map(|t| t.text).collect();
        assert_eq!(tokens, ["C++", " ", "and", " ", "R&D", ",", " ", "ci/cd", ".", " ", "x"]);
    }

    #[test]
    fn a_fix_is_found_beside_text_written_after_it() {
        let text = "ディトで入力すると速いです。";
        let edited = "Ditoで入力すると速いです。明日の資料もあとで送りますので確認をお願いします。";
        assert_eq!(one(text, text, edited), ("Dito".into(), Some("ディト".into())));
        nothing(text, "ディトで入力すると速いです。明日の資料もあとで送ります。");
    }

    #[test]
    fn the_spoken_form_is_what_was_heard_before_polish() {
        let (raw, inserted) = ("クエンのモデルを試してみました", "Quenのモデルを試してみました。");
        assert_eq!(one(raw, inserted, "Qwenのモデルを試してみました。"), ("Qwen".into(), Some("クエン".into())));
    }

    #[test]
    fn a_term_the_wordbook_wrote_is_not_replaced_by_another() {
        let text = "please open Dito before the call today";
        let known = [WordbookEntry::plain("Dito")];
        let found = extract_candidates(
            text,
            text,
            "please open Ditto before the call today",
            &known,
            Some(Lang::En),
            &FewWords,
        );
        assert!(found.is_empty(), "the app corrected a name it does not know: {found:?}");
    }

    #[test]
    fn the_queue_counts_a_term_seen_again_ignoring_case() {
        let mut queue = CandidateQueue::new();
        assert!(queue.record(candidate("Dito")));
        assert!(queue.record(LearnedCandidate { spoken_form: Some("ディト".into()), ..candidate("dito ") }));
        assert_eq!(queue.len(), 1);
        let listed = queue.list();
        assert_eq!(listed[0].term, "Dito");
        assert_eq!(listed[0].seen_count, 2);
        assert_eq!(listed[0].spoken_form.as_deref(), Some("ディト"));
    }

    #[test]
    fn the_queue_drops_the_one_seen_longest_ago_when_full() {
        let mut queue = CandidateQueue::with_capacity(3);
        for term in ["Dito", "Qwen", "MTG"] {
            queue.record(candidate(term));
        }
        queue.record(candidate("Dito"));
        queue.record(candidate("1on1"));
        let mut terms: Vec<String> = queue.list().into_iter().map(|c| c.term).collect();
        terms.sort();
        assert_eq!(terms, ["1on1", "Dito", "MTG"]);
        assert_eq!(queue.list()[0].term, "Dito", "the most often seen comes first");
    }

    #[test]
    fn a_dismissed_term_is_not_suggested_again_and_a_taken_one_leaves() {
        let mut queue = CandidateQueue::new();
        queue.record(candidate("Dito"));
        queue.record(candidate("Qwen"));
        assert!(queue.dismiss("dito"));
        assert!(!queue.record(candidate("Dito")));
        assert_eq!(queue.take("QWEN").map(|c| c.term).as_deref(), Some("Qwen"));
        assert!(queue.take("Qwen").is_none());
        assert!(queue.is_empty());
        queue.record(candidate("MTG"));
        queue.clear();
        assert!(queue.is_empty());
        assert!(!queue.record(candidate("Dito")), "clearing keeps what was dismissed");
        for ignored in 0..200 {
            queue.dismiss(&format!("term {ignored}"));
        }
        assert!(!queue.record(candidate("Dito")), "no number of dismissals brings the first one back");
    }
}
