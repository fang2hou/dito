//! Whether a polished text copied from the context it was given as reference, the text around the cursor of a dictation
//! or the earlier paragraphs of a meeting (ADR-0012: detect the known failure shape, then run again without the trigger).
//!
//! The texts are compared as units: one per Chinese, Japanese or Korean character, one per Latin word or number, case
//! folded, with spaces and punctuation dropped. A pair of neighboring units of the polished text is copied when it
//! occurs in the context and not in the transcript. A run of copied pairs that spans enough units is an echo: a
//! clause, not a name. Pairs rather than whole spans let a span the transcript mostly explains pass, such as a kana
//! phrase the model wrote in kanji, or `it's` written as `it is`.
//!
//! Where the polished text joins the cursor, a shorter run is already an echo: text that ends `before` and opens the
//! polished text, or starts `after` and closes it, repeats what the field holds right there, as when a model rewrites
//! the start of the sentence it was asked to continue.

use std::collections::HashSet;

use crate::surrounding::Surrounding;

/// How much one unit of each kind weighs toward [`ECHO_WEIGHT`]: eight wide characters or five words are an echo.
const WIDE_UNIT_WEIGHT: usize = 5;
const WORD_UNIT_WEIGHT: usize = 8;
const ECHO_WEIGHT: usize = 40;
/// Four wide characters or three words copied across the cursor are an echo.
const BOUNDARY_ECHO_WEIGHT: usize = 20;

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
    let copied = |key: &(&Unit, &Unit)| context_pairs.contains(key) && !spoken_pairs.contains(key);
    if copied_run_reaches(&written, copied, ECHO_WEIGHT) {
        return true;
    }
    let [before, after] = side_units.as_slice() else {
        return false;
    };
    let unspoken = |key: &(&Unit, &Unit)| !spoken_pairs.contains(key);
    (1..=before.len().min(written.len())).any(|len| {
        let opening = &written[..len];
        before.ends_with(opening) && copied_run_reaches(opening, unspoken, BOUNDARY_ECHO_WEIGHT)
    }) || (1..=after.len().min(written.len())).any(|len| {
        let closing = &written[written.len() - len..];
        after.starts_with(closing) && copied_run_reaches(closing, unspoken, BOUNDARY_ECHO_WEIGHT)
    })
}

/// Whether `written` holds a run of neighboring pairs, each `copied`, that weighs `threshold` or more, counting each
/// unit once. A slice the transcript holds whole has every pair spoken, so it never reaches one.
fn copied_run_reaches(written: &[Unit], copied: impl Fn(&(&Unit, &Unit)) -> bool, threshold: usize) -> bool {
    let mut run = 0;
    for pair in written.windows(2) {
        if copied(&(&pair[0], &pair[1])) {
            let first = if run == 0 { pair[0].weight() } else { 0 };
            run += first + pair[1].weight();
            if run >= threshold {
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

    #[test]
    fn a_short_context_phrase_repeated_across_the_cursor_is_an_echo() {
        assert!(detect_context_echo(
            "えーと 新しい料金プランについて話します",
            "明日の会議では、新しい料金プランについて話します。",
            &around("明日の会議では、", "")
        ));
        assert!(detect_context_echo(
            "嗯 把登录页面的 bug 都修完",
            "这周的目标是把登录页面的 bug 都修完。",
            &around("这周的目标是", "")
        ));
        assert!(detect_context_echo(
            "あの 見積もりは金曜までに送ります",
            "見積もりは金曜までに送ります。\n以上、よろしくお願いいたします。",
            &around("お疲れ様です。\n", "\n以上、よろしくお願いいたします。")
        ));
        assert!(detect_context_echo(
            "i'll push the fix tonight",
            "I'll push the fix tonight.\nBest regards,\nDana",
            &around("", "\nBest regards,\nDana")
        ));
    }

    #[test]
    fn a_name_or_spoken_phrase_at_the_cursor_is_not_an_echo() {
        let context = around("王芷若负责这次发布。\n", "");
        assert!(!detect_context_echo("呃 王子若 下午三点开会", "王芷若下午三点开会。", &context));
        let context = around("Thanks, Siobhan. ", "");
        assert!(!detect_context_echo(
            "um shivon can you send me the deck by friday",
            "Siobhan, can you send me the deck?",
            &context
        ));
        let context = around("林宇航已经说了，", "");
        assert!(!detect_context_echo("嗯 你也可以和林雨航说一下", "你也可以和林宇航说一下。", &context));
        let context = around("明日の会議では、", "");
        assert!(!detect_context_echo(
            "明日の会議では新しい案を話します",
            "明日の会議では新しい案を話します。",
            &context
        ));
        // A name the context spells in kanji is spoken in kana, so most of its pairs come from the transcript.
        let context = around("髙橋さん、", "");
        assert!(!detect_context_echo(
            "たかはしさん 資料ありがとうございます",
            "髙橋さん、資料ありがとうございます。",
            &context
        ));
        // Without a cursor position there is no boundary to repeat across.
        let context = Surrounding::Whole("明日の会議では、".into());
        assert!(!detect_context_echo(
            "えーと 新しい料金プランについて話します",
            "明日の会議では、新しい料金プランについて話します。",
            &context
        ));
    }
}
