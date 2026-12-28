use std::io::{self, ErrorKind, Write};

use serde_json::Value;

/// Escape sequences and marks that reorder text. Dito's answers hold text from other people, and a terminal would
/// obey it.
fn steers_a_terminal(c: char) -> bool {
    c != '\n'
        && (c.is_control()
            || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

/// The same value for every JSON reader: what `serde_json` leaves as it is, is written as an escape.
pub fn json(value: &Value) -> String {
    let mut text = String::new();
    for c in format!("{value:#}\n").chars() {
        if steers_a_terminal(c) {
            text.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            text.push(c);
        }
    }
    text
}

pub fn plain(text: &str) -> String {
    text.chars().map(|c| if steers_a_terminal(c) { ' ' } else { c }).collect()
}

/// A reader that has seen enough, such as `head`, is no failure.
pub fn print(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush()) {
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
        written => written,
    }
}

pub fn complain(problem: &str) {
    let _ = writeln!(io::stderr(), "dito: {}", plain(problem));
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn nothing_that_steers_a_terminal_is_printed() {
        let hostile = "a\u{1b}[2J\u{9b}31m\u{7f}\u{202e}b\nc";
        let printed = json(&json!({ "text": hostile }));
        assert!(!printed.chars().any(steers_a_terminal), "{printed:?}");
        assert_eq!(serde_json::from_str::<Value>(&printed).unwrap()["text"], hostile, "a JSON reader gets it all");
        assert_eq!(plain(hostile), "a [2J 31m  b\nc");
    }
}
