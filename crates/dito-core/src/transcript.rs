//! Text of one recording that was recognized in pieces: the engines that cut a long clip at its pauses, the pipeline
//! that joins the spans recognized while recording with the tail, a meeting whose utterances form a paragraph, and any
//! other caller that transcribes parts of a recording on their own, join the pieces' text back into one transcript here.

/// Joins the text of consecutive pieces of one recording with [`push_chunk`].
pub fn join_chunks<S: AsRef<str>>(texts: impl IntoIterator<Item = S>) -> String {
    let mut out = String::new();
    for text in texts {
        push_chunk(&mut out, text.as_ref());
    }
    out
}

/// Appends the text of the next piece. The piece is trimmed and an empty one is skipped. A seam gets one space where
/// the script spaces its words: between two words, after sentence or closing punctuation (`Hello.` and `World` read
/// `Hello. World`) and before an opening bracket or quote (`Done (again)`). Japanese, Chinese and the other scripts
/// written without spaces join directly, also across a seam with a spaced script, so a seam adds nothing the speaker
/// did not say.
pub(crate) fn push_chunk(out: &mut String, next: &str) {
    let next = next.trim();
    let spaced = out
        .chars()
        .next_back()
        .is_some_and(|last| (is_spaced_word_char(last) || SPACED_AFTER.contains(&last)) && starts_spaced_word(next));
    if spaced {
        out.push(' ');
    }
    out.push_str(next);
}

/// Whether `text` starts with a word of a spaced script, or with an opening bracket or quote before one.
fn starts_spaced_word(text: &str) -> bool {
    text.strip_prefix(OPENING).unwrap_or(text).chars().next().is_some_and(is_spaced_word_char)
}

/// Opening brackets and quotes that a word in a spaced script may start with.
const OPENING: &[char] = &['(', '[', '{', '"', '\'', '\u{201c}', '\u{2018}'];

/// Punctuation that a following word in a spaced script is separated from.
const SPACED_AFTER: &[char] = &['.', ',', '!', '?', ';', ':', '%', ')', ']', '}', '"', '\'', '\u{201d}', '\u{2019}'];

/// A letter or digit of a script that separates its words with spaces.
fn is_spaced_word_char(c: char) -> bool {
    c.is_alphanumeric() && !is_unspaced_script(c)
}

/// Japanese, Chinese and the other scripts written without spaces between words.
fn is_unspaced_script(c: char) -> bool {
    matches!(
        c,
        '\u{0e00}'..='\u{0eff}'
            | '\u{1000}'..='\u{109f}'
            | '\u{1780}'..='\u{17ff}'
            | '\u{2e80}'..='\u{2fdf}'
            | '\u{3000}'..='\u{30ff}'
            | '\u{3100}'..='\u{31ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{ff00}'..='\u{ffef}'
            | '\u{20000}'..='\u{3134f}'
    )
}

#[cfg(test)]
mod tests {
    use super::join_chunks;

    #[test]
    fn words_of_a_spaced_script_get_one_space() {
        assert_eq!(join_chunks(["first part", "second part"]), "first part second part");
        assert_eq!(join_chunks(["build 42", "passed"]), "build 42 passed");
        assert_eq!(join_chunks(["Hello", "world"]), "Hello world");
        assert_eq!(join_chunks(["l'été", "à Paris"]), "l'été à Paris");
        assert_eq!(join_chunks(["Сайн", "байна"]), "Сайн байна");
        assert_eq!(join_chunks([" Привет", "мир "]), "Привет мир");
        assert_eq!(join_chunks(["Καλημέρα", "κόσμε"]), "Καλημέρα κόσμε");
    }

    #[test]
    fn sentence_and_closing_punctuation_is_followed_by_a_space() {
        assert_eq!(join_chunks(["Hello.", "World"]), "Hello. World");
        for mark in ["!", "?", ",", ";", ":", "%", ")", "\""] {
            assert_eq!(join_chunks([format!("Yes{mark}"), "2 more".to_string()]), format!("Yes{mark} 2 more"));
        }
        assert_eq!(join_chunks(["Bonjour.", "Été"]), "Bonjour. Été");
    }

    #[test]
    fn an_opening_bracket_or_quote_before_a_word_gets_a_space() {
        assert_eq!(join_chunks(["Done", "(again)"]), "Done (again)");
        assert_eq!(join_chunks(["say", "\"hi\""]), "say \"hi\"");
        assert_eq!(join_chunks(["See", "[1]"]), "See [1]");
        assert_eq!(join_chunks(["Done.", "\"Next,\" he said"]), "Done. \"Next,\" he said");
        assert_eq!(join_chunks(["say", "\u{201c}hi\u{201d}"]), "say \u{201c}hi\u{201d}");
    }

    #[test]
    fn cjk_seams_take_no_separator() {
        assert_eq!(join_chunks(["第一段。", "第二段。"]), "第一段。第二段。");
        assert_eq!(join_chunks(["今日は", "晴れです"]), "今日は晴れです");
        assert_eq!(join_chunks(["東京", "タワー"]), "東京タワー");
        assert_eq!(join_chunks(["你好", "世界"]), "你好世界");
        assert_eq!(join_chunks(["テスト。", "次"]), "テスト。次");
        assert_eq!(join_chunks(["テスト", "（補足）"]), "テスト（補足）");
        assert_eq!(join_chunks(["こんにちは。", "世界"]), "こんにちは。世界");
        assert_eq!(join_chunks(["好的，", "我们开始。"]), "好的，我们开始。");
        assert_eq!(join_chunks(["会議", "(資料)"]), "会議(資料)");
    }

    #[test]
    fn mixed_script_seams_take_no_separator() {
        assert_eq!(join_chunks(["value is 300", "毫秒左右"]), "value is 300毫秒左右");
        assert_eq!(join_chunks(["请打开", "Settings"]), "请打开Settings");
        assert_eq!(join_chunks(["会議は", "Slackで"]), "会議はSlackで");
        assert_eq!(join_chunks(["use Slack", "で連絡"]), "use Slackで連絡");
        assert_eq!(join_chunks(["OK,", "次へ"]), "OK,次へ");
        assert_eq!(join_chunks(["Hi", "(会議)"]), "Hi(会議)", "a bracket before Japanese is joined as Japanese is");
    }

    #[test]
    fn pieces_are_trimmed_and_empty_ones_are_skipped() {
        assert_eq!(join_chunks(["", "  "]), "");
        assert_eq!(join_chunks(Vec::<String>::new()), "");
        assert_eq!(join_chunks([" one ", "", "\n", " two"]), "one two");
        assert_eq!(join_chunks(["", " ", "one", "", "two"]), "one two");
        assert_eq!(join_chunks(vec!["only".to_string()]), "only");
    }
}
