//! Reads of local data that views need.

use std::sync::Arc;

use anyhow::Result;
use dito_core::store::{HistoryEntry, HistoryFilter, Period, Stats, Store, WordbookEntry, shown_days};
use dito_core::wordbook_learn::LearnedCandidate;

use crate::state::AppState;
use crate::timefmt::day_start;

/// Errors propagate instead of degrading to an empty list.
pub async fn history_list(st: Arc<AppState>, filter: HistoryFilter) -> Result<Vec<HistoryEntry>> {
    let store = st.store.clone();
    st.rt
        .spawn_blocking(move || store.list_history(&filter))
        .await
        .map_err(|e| anyhow::anyhow!("history list task failed: {e}"))?
        .map_err(Into::into)
}

/// Everything the Stats page draws for one period.
#[derive(Debug, Clone, PartialEq)]
pub struct StatsSnapshot {
    pub period: Period,
    pub today: i64,
    pub stats: Stats,
    /// The local day of `days[0]`.
    pub first_day: i64,
    /// Characters on each day the daily view draws.
    pub days: Vec<u64>,
}

impl StatsSnapshot {
    pub fn empty(period: Period, today: i64) -> Self {
        let (first_day, last_day) = shown_days(period, today, None);
        Self { period, today, stats: Stats::default(), first_day, days: vec![0; (last_day - first_day + 1) as usize] }
    }
}

/// The totals cover the same days as the daily view, except for all time, where the heatmap stops at one year.
pub async fn stats_snapshot(
    st: Arc<AppState>,
    period: Period,
    today: i64,
    tz_offset_secs: i32,
) -> Result<StatsSnapshot> {
    let store = st.store.clone();
    st.rt
        .spawn_blocking(move || -> Result<StatsSnapshot> {
            let (first_day, last_day) = shown_days(period, today, store.first_day()?);
            let since = (period != Period::All).then(|| day_start(first_day, tz_offset_secs));
            Ok(StatsSnapshot {
                period,
                today,
                stats: store.stats(since)?,
                first_day,
                days: store.chars_per_day(first_day, last_day)?,
            })
        })
        .await
        .map_err(|e| anyhow::anyhow!("stats task failed: {e}"))?
}

/// Characters dictated since `since_ts`.
pub async fn chars_since(st: Arc<AppState>, since_ts: i64) -> Result<u64> {
    let store = st.store.clone();
    st.rt
        .spawn_blocking(move || store.chars_since(since_ts))
        .await
        .map_err(|e| anyhow::anyhow!("character count task failed: {e}"))?
        .map_err(Into::into)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct WordbookWords {
    /// The entries whose term or one of its spoken forms matches the search.
    pub matching: Vec<WordbookEntry>,
    pub total: usize,
    /// What the user corrected in past dictations and the wordbook does not hold yet.
    pub suggested: Vec<SuggestedWord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestedWord {
    pub word: LearnedCandidate,
    /// Whether the wordbook has the word already, without the heard form.
    pub known: bool,
}

pub async fn wordbook_words(st: Arc<AppState>, query: String) -> Result<WordbookWords> {
    let store = st.store.clone();
    let corrected = st.dictation.suggestions().subscribe().borrow().words.clone();
    st.rt
        .spawn_blocking(move || wordbook_snapshot(&store, &query, corrected))
        .await
        .map_err(|e| anyhow::anyhow!("wordbook query task failed: {e}"))?
}

fn wordbook_snapshot(store: &Store, query: &str, corrected: Vec<LearnedCandidate>) -> Result<WordbookWords> {
    let suggested = if corrected.is_empty() {
        Vec::new()
    } else {
        let wordbook = store.wordbook_entries(None)?;
        corrected
            .into_iter()
            .filter_map(|word| {
                let entry = word.entry_in(&wordbook);
                let adds_something = entry.is_none_or(|entry| word.new_form_for(entry).is_some());
                adds_something.then_some(SuggestedWord { known: entry.is_some(), word })
            })
            .collect()
    };
    Ok(WordbookWords { matching: store.wordbook_entries(Some(query))?, total: store.word_count()?, suggested })
}

pub fn aws_profiles() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else { return Vec::new() };
    profiles_in(&std::path::PathBuf::from(home).join(".aws"))
}

/// `config` sections carry a `profile ` prefix, `credentials` sections do not. Order is preserved and duplicates
/// across both files are dropped.
fn profiles_in(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    for (file, prefix) in [("config", "profile "), ("credentials", "")] {
        let Ok(text) = std::fs::read_to_string(dir.join(file)) else { continue };
        push_profile_names(&text, prefix, &mut out);
    }
    out
}

/// `default` keeps its name; empty names and repeats are skipped.
fn push_profile_names(text: &str, prefix: &str, out: &mut Vec<String>) {
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = name.trim();
            let name = if name == "default" { name } else { name.strip_prefix(prefix).unwrap_or(name) };
            if !name.is_empty() && !out.iter().any(|n| n == name) {
                out.push(name.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordbook_snapshot_filters_matches_by_term_or_spoken_form_but_counts_every_word() {
        let store = Store::open_in_memory().unwrap();
        for word in ["alpha", "beta", "alphabet"] {
            store.add_word(word, 1).unwrap();
        }
        store.add_word_entry("MTG", &["meeting".to_string()], None, 1).unwrap();
        let snapshot = wordbook_snapshot(&store, "alpha", Vec::new()).unwrap();
        assert_eq!(snapshot.total, 4);
        assert_eq!(
            snapshot.matching.iter().map(|entry| entry.term.as_str()).collect::<Vec<_>>(),
            ["alpha", "alphabet"]
        );
        let snapshot = wordbook_snapshot(&store, "meeting", Vec::new()).unwrap();
        assert_eq!((snapshot.total, snapshot.matching.len()), (4, 1));
    }

    #[test]
    fn a_suggestion_shows_only_while_the_wordbook_lacks_it() {
        let corrected = |term: &str| LearnedCandidate {
            term: term.into(),
            spoken_form: Some("heard".into()),
            lang: None,
            seen_count: 1,
        };
        let store = Store::open_in_memory().unwrap();
        store.add_word("Known", 1).unwrap();
        store.add_word_entry("Covered", &["heard".to_string()], None, 1).unwrap();
        let words = ["New", "Known", "Covered"].map(corrected).to_vec();
        let suggested = wordbook_snapshot(&store, "", words).unwrap().suggested;
        let shown: Vec<_> = suggested.iter().map(|s| (s.word.term.as_str(), s.known)).collect();
        assert_eq!(shown, [("New", false), ("Known", true)]);
    }

    #[test]
    fn profiles_are_parsed_from_both_aws_files_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let aws = dir.path().join(".aws");
        std::fs::create_dir_all(&aws).unwrap();
        std::fs::write(aws.join("config"), "[default]\nregion=x\n[profile dev-sso]\n[profile prod]\n").unwrap();
        std::fs::write(aws.join("credentials"), "[default]\nkey=1\n[extra]\n").unwrap();
        assert_eq!(profiles_in(&aws), ["default", "dev-sso", "prod", "extra"]);
    }

    #[test]
    fn text_parser_strips_prefix_keeps_default_and_skips_repeats() {
        let mut out = Vec::new();
        push_profile_names("[default]\n[profile dev]\n[dev]\n[profile dev]\n[]", "profile ", &mut out);
        assert_eq!(out, ["default", "dev"]);
    }
}
