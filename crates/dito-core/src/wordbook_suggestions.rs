//! The words waiting in the list of `design:settings/wordbook/suggestions`, in memory only (ADR-0008). The dictation
//! records what the user corrected, the wordbook page shows it, and switching the suggestions off empties the list.

use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::watch;

use crate::config::ConfigStore;
use crate::store::{Store, StoreError, WordbookEntry};
use crate::wordbook_learn::{CandidateQueue, LearnedCandidate};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Suggestions {
    /// The most often corrected first, then the newest.
    pub words: Vec<LearnedCandidate>,
    /// Whether a word came in that the user has not had on screen.
    pub unseen: bool,
}

pub struct WordbookSuggestions {
    config: Arc<ConfigStore>,
    queue: Mutex<CandidateQueue>,
    shown: watch::Sender<Suggestions>,
}

impl WordbookSuggestions {
    pub fn new(config: Arc<ConfigStore>) -> Self {
        Self { config, queue: Mutex::default(), shown: watch::Sender::default() }
    }

    pub fn subscribe(&self) -> watch::Receiver<Suggestions> {
        self.shown.subscribe()
    }

    /// Adds what a dictation taught, unless the suggestions were switched off meanwhile: [`Self::clear`] waits for the
    /// same lock, so nothing comes in behind it.
    pub fn record(&self, found: Vec<LearnedCandidate>) {
        let mut queue = self.queue();
        if !self.config.get().wordbook_suggestions {
            return;
        }
        let mut has_new = false;
        for candidate in found {
            let is_new = !queue.contains(&candidate.term);
            has_new |= queue.record(candidate) && is_new;
        }
        self.publish(&queue, has_new);
    }

    /// Drops the word and keeps it from being suggested until Dito quits.
    pub fn remove(&self, term: &str) {
        let mut queue = self.queue();
        queue.dismiss(term);
        self.publish(&queue, false);
    }

    /// Writes the word to the wordbook and takes it off the list, where it stays when the write fails. A word the
    /// wordbook already has gains the spoken form and keeps its language. Blocking.
    pub fn add(&self, store: &Store, word: &LearnedCandidate, now: i64) -> Result<(), StoreError> {
        write(store, word, &store.wordbook_entries(None)?, now)?;
        let mut queue = self.queue();
        queue.take(&word.term);
        self.publish(&queue, false);
        Ok(())
    }

    /// Empties the list. Removed words stay away.
    pub fn clear(&self) {
        let mut queue = self.queue();
        queue.clear();
        self.publish(&queue, false);
    }

    pub fn mark_seen(&self) {
        self.shown.send_if_modified(|shown| std::mem::take(&mut shown.unseen));
    }

    fn queue(&self) -> MutexGuard<'_, CandidateQueue> {
        self.queue.lock().expect("suggestions lock")
    }

    fn publish(&self, queue: &CandidateQueue, has_new: bool) {
        self.shown.send_if_modified(|shown| {
            let words = queue.list();
            let unseen = !words.is_empty() && (shown.unseen || has_new);
            let next = Suggestions { words, unseen };
            let changed = *shown != next;
            *shown = next;
            changed
        });
    }
}

/// `wordbook` was read a moment ago: an entry deleted since then is written as a new one.
fn write(store: &Store, word: &LearnedCandidate, wordbook: &[WordbookEntry], now: i64) -> Result<(), StoreError> {
    let is_kept = match word.entry_in(wordbook) {
        Some(entry) => match word.new_form_for(entry) {
            Some(form) => {
                let spoken = [entry.spoken.as_slice(), &[form.to_owned()]].concat();
                store.update_word_entry(&entry.term, &entry.term, &spoken, entry.lang, now)?
            }
            None => true,
        },
        None => false,
    };
    if !is_kept {
        store.add_word_entry(&word.term, word.spoken_form.as_slice(), word.lang, now)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    fn candidate(term: &str) -> LearnedCandidate {
        LearnedCandidate { term: term.into(), spoken_form: None, lang: None, seen_count: 1 }
    }

    fn suggestions() -> (WordbookSuggestions, Arc<ConfigStore>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(ConfigStore::open(dir.path().join("c.toml")).unwrap());
        (WordbookSuggestions::new(config.clone()), config, dir)
    }

    fn terms(shown: &watch::Receiver<Suggestions>) -> Vec<String> {
        shown.borrow().words.iter().map(|word| word.term.clone()).collect()
    }

    #[test]
    fn only_a_new_word_is_unseen_and_seeing_the_page_or_an_empty_list_ends_it() {
        let (suggestions, _config, _dir) = suggestions();
        let shown = suggestions.subscribe();
        suggestions.record(vec![candidate("Dito")]);
        assert!(shown.borrow().unseen);
        suggestions.mark_seen();
        assert!(!shown.borrow().unseen);
        suggestions.record(vec![candidate("Dito")]);
        assert!(!shown.borrow().unseen, "a word already on the list is no news");
        suggestions.record(vec![candidate("Qwen")]);
        assert!(shown.borrow().unseen);
        suggestions.remove("Qwen");
        suggestions.add(&Store::open_in_memory().unwrap(), &candidate("Dito"), 1).unwrap();
        assert_eq!(*shown.borrow(), Suggestions::default());
    }

    #[test]
    fn a_known_word_gains_the_heard_form_and_keeps_its_language() {
        let (suggestions, _config, _dir) = suggestions();
        let store = Store::open_in_memory().unwrap();
        store.add_word_entry("MTG", &["meeting".into()], Some(Lang::Ja), 1).unwrap();
        let heard =
            LearnedCandidate {
                spoken_form: Some("ミーティング".into()), lang: Some(Lang::Ja), ..candidate("mtg")
            };
        suggestions.record(vec![heard.clone()]);
        suggestions.add(&store, &heard, 2).unwrap();
        let expected = WordbookEntry {
            term: "MTG".into(),
            spoken: vec!["meeting".into(), "ミーティング".into()],
            lang: Some(Lang::Ja),
        };
        assert_eq!(store.wordbook_entries(None).unwrap(), [expected]);
        assert!(suggestions.subscribe().borrow().words.is_empty());
    }

    #[test]
    fn a_known_word_deleted_meanwhile_is_added_again() {
        let store = Store::open_in_memory().unwrap();
        let heard =
            LearnedCandidate {
                spoken_form: Some("ミーティング".into()), lang: Some(Lang::Ja), ..candidate("MTG")
            };
        let read_before = [WordbookEntry::plain("MTG")];
        write(&store, &heard, &read_before, 1).unwrap();
        let expected =
            WordbookEntry { term: "MTG".into(), spoken: vec!["ミーティング".into()], lang: Some(Lang::Ja) };
        assert_eq!(store.wordbook_entries(None).unwrap(), [expected]);
    }

    #[test]
    fn a_word_that_was_not_written_stays_on_the_list() {
        let (suggestions, _config, _dir) = suggestions();
        let store = Store::open_in_memory().unwrap();
        suggestions.record(vec![candidate("Dito")]);
        store.execute_for_test("CREATE TRIGGER full BEFORE INSERT ON wordbook BEGIN SELECT RAISE(FAIL, 'full'); END");
        assert!(suggestions.add(&store, &candidate("Dito"), 1).is_err());
        assert_eq!(terms(&suggestions.subscribe()), ["Dito"]);
    }

    #[test]
    fn a_removed_word_stays_away_after_switching_off_and_on() {
        let (suggestions, config, _dir) = suggestions();
        let shown = suggestions.subscribe();
        suggestions.record(vec![candidate("Dito"), candidate("Qwen")]);
        suggestions.remove("Dito");
        config.update(|c| c.wordbook_suggestions = false).unwrap();
        suggestions.clear();
        suggestions.record(vec![candidate("MTG")]);
        assert!(terms(&shown).is_empty(), "a read that ends after the switch went off adds nothing");
        config.update(|c| c.wordbook_suggestions = true).unwrap();
        suggestions.record(vec![candidate("Dito"), candidate("Qwen")]);
        assert_eq!(terms(&shown), ["Qwen"]);
    }
}
