//! Text of one recording that was recognized in pieces: the engines that cut a long clip at its pauses, and any caller
//! that transcribes parts of a recording on their own, join the pieces' text back into one transcript here.

/// Joins the text of consecutive pieces of one recording. Each piece is trimmed and an empty one is skipped. CJK seams
/// carry their own punctuation and take no separator; a seam between two ASCII letters or digits gets a space, so words
/// from neighboring pieces cannot merge.
pub fn join_chunks<S: AsRef<str>>(texts: impl IntoIterator<Item = S>) -> String {
    let mut out = String::new();
    for text in texts {
        let text = text.as_ref().trim();
        if text.is_empty() {
            continue;
        }
        if !out.is_empty()
            && out.ends_with(|c: char| c.is_ascii_alphanumeric())
            && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        {
            out.push(' ');
        }
        out.push_str(text);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::join_chunks;

    #[test]
    fn cjk_seams_take_no_separator() {
        assert_eq!(join_chunks(["第一段。", "第二段。"]), "第一段。第二段。");
        assert_eq!(join_chunks(["今日は", "晴れです"]), "今日は晴れです");
    }

    #[test]
    fn latin_seams_get_one_space() {
        assert_eq!(join_chunks(["first part", "second part"]), "first part second part");
        assert_eq!(join_chunks(["build 42", "passed"]), "build 42 passed");
    }

    #[test]
    fn mixed_script_seams_take_no_separator() {
        assert_eq!(join_chunks(["value is 300", "毫秒左右"]), "value is 300毫秒左右");
        assert_eq!(join_chunks(["请打开", "Settings"]), "请打开Settings");
    }

    #[test]
    fn punctuation_at_a_seam_is_kept_as_it_was_recognized() {
        assert_eq!(join_chunks(["好的，", "我们开始。"]), "好的，我们开始。");
        assert_eq!(join_chunks(["Done", "(again)"]), "Done(again)");
    }

    #[test]
    fn pieces_are_trimmed_and_empty_ones_are_skipped() {
        assert_eq!(join_chunks(["", "  "]), "");
        assert_eq!(join_chunks(Vec::<String>::new()), "");
        assert_eq!(join_chunks([" one ", "", "\n", " two"]), "one two");
        assert_eq!(join_chunks(vec!["only".to_string()]), "only");
    }
}
