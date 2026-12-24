//! What a server says about a request it refused, without the parts of the request it repeats.

use std::time::Duration;

/// The status already says that the request failed, so its reason is not worth the rest of the request's limit.
const TIMEOUT: Duration = Duration::from_secs(3);
/// No word, URL or request id is this long, and every piece of a clip that is worth hiding is.
const LONGEST_WORD: usize = 100;
/// How every WAV file starts in Base64.
const WAV_HEAD: &str = "UklGR";

/// A server can quote a whole recording. Only the start of its answer is looked at, and less of it is shown.
const SEARCHED: usize = 32 * 1024;
/// How many bytes one byte of the key takes at most, as JSON inside JSON inside JSON.
const LONGEST_ESCAPE: usize = 16;

/// The body of a refused request, or nothing when it does not arrive in time.
pub(super) async fn read(response: reqwest::Response) -> String {
    tokio::time::timeout(TIMEOUT, response.text()).await.ok().and_then(Result::ok).unwrap_or_default()
}

/// The reason with the key and the audio replaced by the placeholders the request has for them. A body that quotes
/// the WAV file as it is gives none.
pub(super) fn without_key_and_audio(body: &str, key: &str) -> String {
    if ["\0", "\\u0000", "\\x00"].iter().any(|zero| body.contains(zero)) {
        return String::new();
    }
    without_audio(&without_key(body, key))
}

/// The text with the key replaced by its placeholder. Shorten it only afterwards: a key cut in half is not found.
pub(super) fn without_key(text: &str, key: &str) -> String {
    let key = key.trim();
    let searched = &text[..text.floor_char_boundary(SEARCHED)];
    if key.is_empty() {
        return searched.to_owned();
    }
    let mut plain: Vec<char> = key.chars().collect();
    plain.dedup_by(|a, b| *a == '\\' && *b == '\\');
    let quoted = |text| {
        // A `%` of the key also starts its own URL form, so that form has a try of its own.
        plain
            .iter()
            .try_fold(text, |rest, c| after(rest, *c))
            .or_else(|| key.chars().try_fold(text, after_url_escape_first))
    };
    let (mut kept, mut rest, mut previous) = (String::new(), searched, None);
    while let Some(next) = rest.chars().next() {
        // Only the first of several backslashes can start the key, or a long row of them would be read over and over.
        let behind = if previous == Some('\\') { None } else { quoted(rest) };
        if let Some(behind) = behind {
            kept.push_str("{{api_key}}");
            (rest, previous) = (behind, None);
        } else {
            kept.push(next);
            (rest, previous) = (&rest[next.len_utf8()..], Some(next));
        }
    }
    if searched.len() < text.len() {
        // The end may be the start of a key that the cut went through.
        let whole = kept.len().saturating_sub(key.len() * LONGEST_ESCAPE);
        kept.truncate(kept.floor_char_boundary(whole));
    }
    kept
}

/// What follows `c` at the start of `text`, where `c` stands as it is or as JSON or a URL may write it. JSON may escape
/// any character, and JSON quoted inside JSON doubles the backslashes.
fn after(text: &str, c: char) -> Option<&str> {
    let bare = text.trim_start_matches('\\');
    after_json_escape(text, c)
        .or_else(|| (c == '\\' && bare.len() < text.len()).then_some(bare))
        .or_else(|| bare.strip_prefix(c))
        .or_else(|| after_url_escape(bare, c))
}

fn after_url_escape_first(text: &str, c: char) -> Option<&str> {
    let bare = text.trim_start_matches('\\');
    after_url_escape(bare, c).or_else(|| bare.strip_prefix(c))
}

fn after_json_escape(text: &str, c: char) -> Option<&str> {
    c.encode_utf16(&mut [0; 2]).iter().try_fold(text, |text, unit| {
        let digits = text.strip_prefix('\\')?.trim_start_matches('\\').strip_prefix('u')?;
        let (hex, rest) = digits.split_at_checked(4)?;
        (u16::from_str_radix(hex, 16) == Ok(*unit)).then_some(rest)
    })
}

fn after_url_escape(text: &str, c: char) -> Option<&str> {
    if c == ' ' && text.starts_with('+') {
        return Some(&text[1..]);
    }
    c.encode_utf8(&mut [0; 4]).bytes().try_fold(text, |text, byte| {
        let (hex, rest) = text.strip_prefix('%')?.split_at_checked(2)?;
        (u8::from_str_radix(hex, 16) == Ok(byte)).then_some(rest)
    })
}

fn without_audio(text: &str) -> String {
    // A backslash counts because JSON may escape the slashes of Base64.
    let is_base64 = |c: char| c.is_ascii_alphanumeric() || "+/=-_\\".contains(c);
    let mut kept = String::new();
    for piece in text.split_inclusive(|c| !is_base64(c)) {
        let run = piece.trim_end_matches(|c| !is_base64(c));
        if run.len() >= LONGEST_WORD || run.contains(WAV_HEAD) {
            kept.push_str("{{audio.base64}}");
            kept.push_str(&piece[run.len()..]);
        } else {
            kept.push_str(piece);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    use super::{SEARCHED, without_key_and_audio as reason};
    use crate::audio::AudioClip;

    #[test]
    fn a_reason_is_passed_on_as_the_server_wrote_it() {
        let body = r#"{"error":{"message":"Unknown field \"langauge\", see https://x.test/docs/asr#fields"}}"#;
        assert_eq!(reason(body, "secret"), body);
        assert_eq!(reason(body, ""), body);
    }

    #[test]
    fn the_key_is_replaced_in_every_form_a_request_gives_it() {
        assert_eq!(reason("key sk-1 is wrong: sk-1", " sk-1\n"), "key {{api_key}} is wrong: {{api_key}}");
        assert_eq!(reason("no route /asr?key=a%2Bb%2F%3D&x=1", "a+b/="), "no route /asr?key={{api_key}}&x=1");
        assert_eq!(reason(r#"{"got":"a\"b\\c"}"#, r#"a"b\c"#), r#"{"got":"{{api_key}}"}"#);
    }

    #[test]
    fn the_key_is_replaced_however_json_escapes_it() {
        let key = "sk/a+b=";
        for quoted in [
            r"sk/a+b=",
            r"sk\/a+b=",
            r"sk\u002Fa\u002Bb\u003D",
            r"sk\u002fa\u002bb\u003d",
            r"\u0073\u006b\u002f\u0061\u002b\u0062\u003d",
            r"sk\\\/a\\u002Bb=",
            r"sk%2Fa%2bb%3D",
        ] {
            let body = format!(r#"{{"error":"no \"model\"\nfor {quoted}\/v1"}}"#);
            assert_eq!(reason(&body, key), r#"{"error":"no \"model\"\nfor {{api_key}}\/v1"}"#, "{quoted}");
            let cut = format!(r#"{{"error":"no route for {quoted}"#);
            assert_eq!(reason(&cut, key), r#"{"error":"no route for {{api_key}}"#, "{quoted}");
        }
        assert_eq!(reason(r"sk\/a+c=", key), r"sk\/a+c=", "another value stays");
    }

    #[test]
    fn a_key_with_a_percent_sign_or_two_backslashes_is_replaced_in_a_url_too() {
        assert_eq!(reason("no route /asr?key=ab%25cd", "ab%cd"), "no route /asr?key={{api_key}}");
        assert_eq!(reason("bad key ab%cd", "ab%cd"), "bad key {{api_key}}");
        assert_eq!(reason("no route /asr?key=a%5C%5Cb", r"a\\b"), "no route /asr?key={{api_key}}");
    }

    #[test]
    fn a_key_at_the_end_of_what_is_searched_leaves_no_part_of_itself() {
        let key = "sk-1/2%3";
        for quoted in
            ["sk-1/2%3", r"sk-1\/2%3", "sk-1%2F2%253", r"\\u0073\\u006b\\u002d\\u0031\\u002f\\u0032\\u0025\\u0033"]
        {
            for before in 0..=quoted.len() + 3 {
                let filler = "\u{3042}".repeat(SEARCHED / 3);
                let filler = &filler[..filler.floor_char_boundary(SEARCHED - before)];
                let reason = reason(&format!("{filler}{quoted} and more"), key);
                assert!(reason.len() > SEARCHED / 2);
                assert_eq!(reason.replace("{{api_key}}", "").trim_matches('\u{3042}'), "", "{quoted}, {before}");
            }
        }
    }

    #[test]
    fn the_audio_is_replaced_whole_cut_or_escaped() {
        let clip = AudioClip::new((0..800).map(|i| (i as f32 / 9.).sin()).collect());
        let audio = STANDARD.encode(clip.to_wav());
        let whole = format!(r#"{{"loc":"audio","input":"data:audio/wav;base64,{audio}"}}"#);
        assert_eq!(reason(&whole, "k-1"), r#"{"loc":"audio","input":"data:audio/wav;base64,{{audio.base64}}"}"#);
        assert_eq!(reason(&format!("bad value {}...", &audio[..70]), "k-1"), "bad value {{audio.base64}}...");
        assert_eq!(reason(&format!("bad value ...{}", &audio[500..700]), "k-1"), "bad value ...{{audio.base64}}");
        assert_eq!(reason(&whole.replace('/', "\\/"), "k-1").matches("{{audio.base64}}").count(), 1);
    }

    #[test]
    fn a_quoted_wav_file_leaves_no_reason() {
        let wav = AudioClip::silence(0.1).to_wav();
        assert_eq!(reason(&String::from_utf8_lossy(&wav), "k-1"), "");
        assert_eq!(reason(&serde_json::Value::from(String::from_utf8_lossy(&wav)).to_string(), "k-1"), "");
    }
}
