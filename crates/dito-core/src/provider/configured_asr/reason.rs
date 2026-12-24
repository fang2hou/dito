//! What a server says about a request it refused, without the parts of the request it repeats.

use reqwest::Url;

/// No word, URL or request id is this long, and every piece of a clip that is worth hiding is.
const LONGEST_WORD: usize = 100;
/// How every WAV file starts in Base64.
const WAV_HEAD: &str = "UklGR";

/// The reason with the key and the audio replaced by the placeholders the request has for them. A body that quotes
/// the WAV file as it is gives none.
pub(super) fn reason(body: &str, key: &str) -> String {
    if ["\0", "\\u0000", "\\x00"].iter().any(|zero| body.contains(zero)) {
        return String::new();
    }
    without_audio(&without_key(body, key.trim()))
}

fn without_key(text: &str, key: &str) -> String {
    if key.is_empty() {
        return text.to_owned();
    }
    let in_json = serde_json::Value::from(key).to_string();
    let in_url = Url::parse_with_params("x:", [("", key)]).ok();
    let in_url = in_url.as_ref().and_then(|url| url.query()).map_or("", |query| query.trim_start_matches('='));
    [in_json.trim_matches('"'), in_url, key]
        .iter()
        .filter(|form| !form.is_empty())
        .fold(text.to_owned(), |text, form| text.replace(form, "{{api_key}}"))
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

    use super::*;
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
