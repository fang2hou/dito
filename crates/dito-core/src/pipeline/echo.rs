//! Whether a polished dictation copied text from the cursor context it was given as reference (ADR-0012: detect the
//! known failure shape, then run again without the trigger).
//!
//! The texts are compared as units: one per Chinese, Japanese or Korean character, one per Latin word or number, case
//! folded, with spaces and punctuation dropped. A pair of neighboring units of the polished text is copied when it
//! occurs in the context and not in the transcript. A run of copied pairs that spans enough units is an echo: a
//! clause, not a name. Pairs rather than whole spans let a span the transcript mostly explains pass, such as a kana
//! phrase the model wrote in kanji, or `it's` written as `it is`.

use std::collections::HashSet;

use crate::surrounding::Surrounding;

/// How much one unit of each kind weighs toward [`ECHO_WEIGHT`]: eight wide characters or five words are an echo.
const WIDE_UNIT_WEIGHT: usize = 5;
const WORD_UNIT_WEIGHT: usize = 8;
const ECHO_WEIGHT: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Unit {
    Wide(char),
    Word(String),
}

impl Unit {
    fn weight(&self) -> usize {
        match self {
            Self::Wide(_) => WIDE_UNIT_WEIGHT,
            Self::Word(_) => WORD_UNIT_WEIGHT,
        }
    }
}

fn is_wide(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{30ff}'
        | '\u{31f0}'..='\u{31ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ac00}'..='\u{d7af}'
        | '\u{ff66}'..='\u{ff9f}'
        | '\u{20000}'..='\u{2fa1f}')
}

fn units(text: &str) -> Vec<Unit> {
    let mut out = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut Vec<Unit>| {
        if !word.is_empty() {
            out.push(Unit::Word(std::mem::take(word)));
        }
    };
    for c in text.chars() {
        if is_wide(c) {
            flush(&mut word, &mut out);
            out.push(Unit::Wide(c));
        } else if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        } else {
            flush(&mut word, &mut out);
        }
    }
    flush(&mut word, &mut out);
    out
}

fn pairs(units: &[Unit]) -> HashSet<(&Unit, &Unit)> {
    units.windows(2).map(|pair| (&pair[0], &pair[1])).collect()
}

/// Whether `polished` holds a run of text that comes from `context` and not from `transcript`, the raw transcript the
/// polish was given.
pub(crate) fn detect_context_echo(transcript: &str, polished: &str, context: &Surrounding) -> bool {
    let sides: Vec<&str> = match context {
        Surrounding::Around { before, after } => vec![before, after],
        Surrounding::Whole(text) => vec![text],
    };
    let side_units: Vec<Vec<Unit>> = sides.into_iter().map(units).collect();
    let context_pairs: HashSet<(&Unit, &Unit)> = side_units.iter().flat_map(|side| pairs(side)).collect();
    if context_pairs.is_empty() {
        return false;
    }
    let spoken = units(transcript);
    let spoken_pairs = pairs(&spoken);
    let written = units(polished);
    // The weight of the current run of copied pairs, counting each unit once.
    let mut run = 0;
    for (index, pair) in written.windows(2).enumerate() {
        let key = (&pair[0], &pair[1]);
        if context_pairs.contains(&key) && !spoken_pairs.contains(&key) {
            let first = if run == 0 { written[index].weight() } else { 0 };
            run += first + pair[1].weight();
            if run >= ECHO_WEIGHT {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn around(before: &str, after: &str) -> Surrounding {
        Surrounding::Around { before: before.into(), after: after.into() }
    }

    #[test]
    fn a_copied_japanese_or_chinese_clause_is_an_echo() {
        let context = around("高橋さん、先日はありがとうございました。", "");
        assert!(detect_context_echo(
            "資料は明日送ります",
            "高橋さん、先日はありがとうございました。資料は明日送ります。",
            &context
        ));
        let context = around("", "关于明天的会议安排，请大家准时参加。");
        assert!(detect_context_echo(
            "我会提前十分钟到",
            "我会提前十分钟到。关于明天的会议安排，请大家准时参加。",
            &context
        ));
    }

    #[test]
    fn a_copied_or_completed_english_clause_is_an_echo() {
        let context = around("Dear Mr. Smith, thank you for the quick reply.\n", "");
        assert!(detect_context_echo(
            "i will send the report tomorrow",
            "Dear Mr. Smith, thank you for the quick reply. I will send the report tomorrow.",
            &context
        ));
        let context = around("The meeting is scheduled for ", "");
        assert!(detect_context_echo(
            "next tuesday at three",
            "The meeting is scheduled for next Tuesday at three.",
            &context
        ));
        // Only the copied part counts, even where the transcript shares words with it.
        let context = around("I will send the report to you tomorrow. ", "");
        assert!(detect_context_echo(
            "i will send the slides tomorrow",
            "I will send the report to you tomorrow. I will send the slides tomorrow.",
            &context
        ));
    }

    #[test]
    fn a_spoken_name_or_phrase_found_in_the_context_is_not_an_echo() {
        let context = around("Meeting notes: Tanaka-san will join at 3 pm and review the deck.", "");
        assert!(!detect_context_echo("tanaka san will join at 3 pm", "Tanaka-san will join at 3 pm.", &context));
        assert!(!detect_context_echo("please ask takahashi", "Please ask Takahashi.", &around("Takahashi", "")));
        // A name spelled from the context, and a kana phrase written in kanji, are a few characters at most.
        let context = around("髙橋さん、よろしくお願いします。", "");
        assert!(!detect_context_echo("たかはしさんに送ります", "髙橋さんに送ります。", &context));
        assert!(!detect_context_echo("よろしくおねがいします", "よろしくお願いします。", &context));
        assert!(!detect_context_echo("我会提前十分钟到", "我会提前十分钟到。", &around("请大家提前十分钟到", "")));
    }

    #[test]
    fn a_short_common_overlap_is_not_an_echo() {
        let context = around("Thank you so much for the help.", "");
        assert!(!detect_context_echo("thanks so much", "Thank you so much!", &context));
        let context = around("I think it is a good idea to wait.", "");
        assert!(!detect_context_echo("i think it's a good idea", "I think it is a good idea.", &context));
        assert!(!detect_context_echo("ok", "OK.", &around("ok ok ok ok ok ok", "")));
        assert!(!detect_context_echo("hello", "Hello.", &around("", "")));
    }
}
