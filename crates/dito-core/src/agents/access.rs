use std::time::SystemTime;

use tokio::sync::watch;

use super::settings::SettingChange;
use crate::prompts::PromptId;

const MAX_ENTRIES: usize = 50;
const MAX_NAME: usize = 32;

/// What one agent did or tried to do, as the user sees it (`design:tools/agents`). It never holds text that was read,
/// sent to a model or written by one.
#[derive(Debug, Clone, PartialEq)]
pub struct Access {
    pub at: SystemTime,
    /// A claim of the agent: one line, at most 32 characters.
    pub agent: String,
    pub action: Action,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    SearchHistory,
    ReadMeetings,
    GenerateText,
    AddWords(Vec<String>),
    ReadSettings,
    ReadPrompts,
    /// Empty when the request named a setting that agents cannot change.
    ChangeSettings(Vec<SettingChange>),
    /// `None` when the request named a prompt Dito does not have, or was turned away before Dito looked.
    ChangePrompt(Option<PromptName>),
    UndoPromptChange(Option<PromptName>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptName {
    pub id: PromptId,
    /// `None` for the common rules and for the rules of all other apps, which the app calls by their own names.
    pub app: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done {
        count: Option<usize>,
    },
    NoRight,
    /// By the user or by Dito.
    Refused,
    TimedOut,
    /// By the agent, or because the old value changed meanwhile.
    Cancelled,
    Busy,
}

/// The newest entries first. They live in memory only and end with the app.
pub(super) struct AccessList(watch::Sender<Vec<Access>>);

impl AccessList {
    pub(super) fn new() -> Self {
        Self(watch::Sender::new(Vec::new()))
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<Vec<Access>> {
        self.0.subscribe()
    }

    pub(super) fn add(&self, agent: String, action: Action, outcome: Outcome) {
        self.0.send_modify(|entries| {
            entries.truncate(MAX_ENTRIES - 1);
            entries.insert(0, Access { at: SystemTime::now(), agent, action, outcome });
        });
    }
}

/// A name is only looked at, so what shapes a letter without being seen goes as well. U+FE0F stays, because emoji need it.
pub(super) fn shown_name(claimed: &str) -> String {
    let unseen = |c| hides_text(c) || (shapes_letters(c) && c != '\u{fe0f}');
    one_line(&without(claimed, unseen)).chars().take(MAX_NAME).collect()
}

/// Text an agent chose, as one line that looks like what it is. Characters that hide or reorder text could make the
/// user agree to something else than they read, so each becomes a space.
pub fn shown_text(text: &str) -> String {
    one_line(&readable(text))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Keeps a character that shapes the one before it, but not a row of them, which could carry a text nobody sees. Only
/// an emoji that is joined to the next one has two.
pub(super) fn readable(text: &str) -> String {
    let mut last = None;
    let hidden = |c| {
        let after_another = last.replace(c).is_some_and(shapes_letters);
        hides_text(c) || (after_another && shapes_letters(c) && c != '\u{200d}')
    };
    without(text, hidden)
}

fn without(text: &str, mut hidden: impl FnMut(char) -> bool) -> String {
    text.chars().map(|c| if hidden(c) { ' ' } else { c }).collect()
}

/// Control characters, what Unicode calls format characters and default ignorable ones, where they are used outside
/// single scripts, and the letters and symbols that are drawn as nothing or as a gap.
fn hides_text(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e00ff}' | '\u{e01f0}'..='\u{e0fff}')
}

/// Nothing by itself, but a part of the word it is in: it chooses the form of a kanji, an emoji or a Mongolian letter,
/// or joins or parts its neighbors.
pub(super) fn shapes_letters(c: char) -> bool {
    matches!(c,
        '\u{180b}'..='\u{180f}' | '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_keeps_the_fifty_newest_entries_newest_first() {
        let list = AccessList::new();
        for n in 0..60 {
            list.add(n.to_string(), Action::ReadSettings, Outcome::NoRight);
        }
        let shown = list.subscribe().borrow().clone();
        assert_eq!(shown.len(), 50);
        assert_eq!((shown[0].agent.as_str(), shown[49].agent.as_str()), ("59", "10"));
    }

    #[test]
    fn a_name_is_one_short_line_without_characters_that_hide_or_reorder_text() {
        assert_eq!(shown_name("claude-code"), "claude-code");
        assert_eq!(shown_name("a\nb\u{202e}c\u{200b}d\u{2028}e\u{7}"), "a b c d e");
        assert_eq!(shown_name("\u{3164}\u{200b} \u{e0100}"), "", "a name nobody can see is no name");
        assert_eq!(shown_name("a\u{200d}b\u{fe00}c\u{180b}"), "a b c");
        assert_eq!(shown_name(&"名".repeat(40)).chars().count(), 32);
    }
}
