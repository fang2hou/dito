use serde::Deserialize;
use serde_json::json;

use super::access::shown_text;
use super::unreadable;
use crate::store::Store;
use crate::unix_seconds;

const MAX_WORDS: usize = 20;
const MAX_CHARS: usize = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Words {
    words: Vec<String>,
}

/// The new words, and those the wordbook had. All are added or none. Words steer every later dictation, so they are
/// few and short, and hold nothing the user does not see.
pub(super) fn add(store: &Store, Words { words }: &Words) -> Result<(Vec<String>, Vec<String>), String> {
    if words.is_empty() || words.len() > MAX_WORDS {
        return Err(format!("One request adds 1 to {MAX_WORDS} words. Nothing was added."));
    }
    let words: Vec<_> = words.iter().map(|word| shown_text(word)).collect();
    if words.iter().any(|word| word.chars().all(is_variation_selector) || word.chars().count() > MAX_CHARS) {
        return Err(format!("A word has 1 to {MAX_CHARS} characters. Nothing was added."));
    }
    let added = store.add_words(&words, unix_seconds()).map_err(unreadable)?;
    let known = words.into_iter().filter(|word| !added.contains(word)).collect();
    Ok((added, known))
}

/// It chooses the form of the character before it, so it stays in a word but does not make one.
fn is_variation_selector(c: char) -> bool {
    matches!(c, '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
}

pub(super) fn answer(added: &[String], known: &[String]) -> serde_json::Value {
    json!({ "added": added, "already_known": known })
}
