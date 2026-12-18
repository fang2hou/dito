//! Decision logic for text insertion, kept apart from the macOS FFI in `dito_platform::insert` so it is testable
//! without a GUI.

use crate::config::InsertMethod;

/// Keep each synthesized key event small: some apps drop long unicode payloads.
pub const TYPE_CHUNK_UNITS: usize = 16;

/// Gap between chunks. 2 ms beat a 60 Hz main thread (one frame is 16.7 ms), letting event
/// coalescing in Chromium/Electron and Java apps drop whole chunks; 10 ms stays well under a
/// frame while giving slow consumers time to drain the event queue.
pub const TYPE_CHUNK_GAP_MS: u64 = 10;

/// Never splits a surrogate pair, unless `max == 1`, where splitting is unavoidable: the pair still round-trips
/// through apps that buffer, and the alternative would be dropping units.
#[derive(Debug, Clone)]
pub struct Utf16Chunks<'a> {
    units: &'a [u16],
    start: usize,
    max: usize,
}

impl<'a> Utf16Chunks<'a> {
    pub fn new(units: &'a [u16], max: usize) -> Self {
        Self { units, start: 0, max: max.max(1) }
    }
}

impl<'a> Iterator for Utf16Chunks<'a> {
    type Item = &'a [u16];

    fn next(&mut self) -> Option<Self::Item> {
        if self.start >= self.units.len() {
            return None;
        }
        let mut end = (self.start + self.max).min(self.units.len());
        // Don't leave a high surrogate at the chunk end when its low half follows: back the
        // boundary off so the pair travels in one event (only possible when max >= 2).
        if end < self.units.len() && end - self.start > 1 && (0xDC00..0xE000).contains(&self.units[end]) {
            end -= 1;
        }
        let start = self.start;
        self.start = end;
        Some(&self.units[start..end])
    }
}

/// `Refuted.inserted` is the number of UTF-16 units observed landing during this attempt (0 = nothing landed, partial
/// = some chunks dropped).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Confirmed,
    /// The AX cursor could not be read before or after: retrying would risk duplicating text
    /// that may have landed, so the attempt is accepted.
    Unknown,
    Refuted {
        inserted: usize,
    },
}

/// `expected` is the UTF-16 length of the attempted text.
pub fn outcome(expected: usize, before: Option<usize>, after: Option<usize>) -> Outcome {
    match (before, after) {
        (Some(before), Some(after)) => {
            let inserted = after.saturating_sub(before);
            if inserted >= expected { Outcome::Confirmed } else { Outcome::Refuted { inserted } }
        }
        _ => Outcome::Unknown,
    }
}

/// Gap between caret reads while verifying an insert.
pub const VERIFY_POLL_MS: u64 = 40;
/// A look never settles before this many reads, so even an app that never moves its caret gets 320 ms.
const MIN_POLLS: usize = 8;
/// Consecutive equal reads that count as a settled caret.
const STABLE_POLLS: usize = 4;
/// Reads allowed beyond the minimum while the caret keeps moving: one second plus one read per chunk.
const EXTRA_POLLS: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watch {
    Keep,
    Confirmed,
    Settled,
}

/// Watches the caret after an insert until it reaches the end of the text or stops moving.
///
/// Chromium and Electron answer accessibility queries from a cache the renderer updates later, so the caret can
/// trail text that has already landed. A caret that is still moving is never read as a partial insert: the
/// continuation would type text that is still on its way.
#[derive(Debug, Clone)]
pub struct CaretWatch {
    base: usize,
    expected: usize,
    max_polls: usize,
    polls: usize,
    last: Option<usize>,
    stable: usize,
}

impl CaretWatch {
    /// `expected` is the UTF-16 length of the attempted text; the poll budget grows with its chunk count.
    pub fn new(base: usize, expected: usize) -> Self {
        let max_polls = MIN_POLLS + EXTRA_POLLS + expected.div_ceil(TYPE_CHUNK_UNITS);
        Self { base, expected, max_polls, polls: 0, last: None, stable: 0 }
    }

    /// Records one read; `None` is a read that saw no caret and leaves the stability count alone.
    pub fn observe(&mut self, caret: Option<usize>) -> Watch {
        self.polls += 1;
        if let Some(caret) = caret {
            self.stable = if self.last == Some(caret) { self.stable + 1 } else { 1 };
            self.last = Some(caret);
            if caret >= self.base && caret - self.base >= self.expected {
                return Watch::Confirmed;
            }
        }
        let settled = self.last.is_none() || self.stable >= STABLE_POLLS;
        if self.polls >= self.max_polls || (self.polls >= MIN_POLLS && settled) { Watch::Settled } else { Watch::Keep }
    }

    pub fn last(&self) -> Option<usize> {
        self.last
    }

    pub fn polls(&self) -> usize {
        self.polls
    }

    pub fn outcome(&self) -> Outcome {
        outcome(self.expected, Some(self.base), self.last)
    }
}

/// `Type { from }` starts at the UTF-16 offset `from`; `from > 0` continues after a partial insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Type { from: usize },
    Paste,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Type,
    Paste,
}

impl Step {
    pub fn kind(self) -> StepKind {
        match self {
            Step::Type { .. } => StepKind::Type,
            Step::Paste => StepKind::Paste,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Done,
    Attempt(Step),
    CopyToClipboard,
}

/// At most one attempt with the other method and one continuation after a partial insert. Once anything has landed,
/// the whole text is never retried (that would duplicate the prefix).
#[derive(Debug, Clone)]
pub struct Flow {
    typing_used: bool,
    paste_used: bool,
}

impl Flow {
    pub fn new(configured: InsertMethod) -> Self {
        let mut flow = Self { typing_used: false, paste_used: false };
        flow.mark_used(Flow::first(configured).kind());
        flow
    }

    pub fn first(configured: InsertMethod) -> Step {
        match configured {
            InsertMethod::KeyInput => Step::Type { from: 0 },
            InsertMethod::Paste => Step::Paste,
        }
    }

    fn mark_used(&mut self, kind: StepKind) {
        match kind {
            StepKind::Type => self.typing_used = true,
            StepKind::Paste => self.paste_used = true,
        }
    }

    fn other_unused(&self, kind: StepKind) -> Option<Step> {
        match kind {
            StepKind::Type if !self.paste_used => Some(Step::Paste),
            StepKind::Paste if !self.typing_used => Some(Step::Type { from: 0 }),
            _ => None,
        }
    }

    /// `Refuted.inserted` is always below the attempted length, so a continuation offset is always within the text.
    pub fn advance(&mut self, attempted: Step, result: Outcome) -> Next {
        let inserted = match result {
            Outcome::Confirmed | Outcome::Unknown => return Next::Done,
            Outcome::Refuted { inserted } => inserted,
        };
        let next = match attempted {
            // Fresh typing landed nothing: one attempt with the other mechanism.
            Step::Type { from: 0 } if inserted == 0 => self.other_unused(StepKind::Type).map(Next::Attempt),
            // Fresh typing landed part of it: continue with the missing suffix.
            Step::Type { from: 0 } => Some(Next::Attempt(Step::Type { from: inserted })),
            // A continuation never gets the whole text again, whatever it landed.
            Step::Type { .. } => None,
            // Paste landed nothing: one typing attempt. A partial paste cannot be continued
            // (no offset to resume from), and retyping would duplicate the pasted prefix.
            Step::Paste if inserted == 0 => self.other_unused(StepKind::Paste).map(Next::Attempt),
            Step::Paste => None,
        };
        match next {
            Some(Next::Attempt(step)) => {
                self.mark_used(step.kind());
                Next::Attempt(step)
            }
            _ => Next::CopyToClipboard,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(units: &[u16], max: usize) -> Vec<Vec<u16>> {
        Utf16Chunks::new(units, max).map(|c| c.to_vec()).collect()
    }

    #[test]
    fn chunks_respect_the_maximum_and_cover_everything() {
        let units: Vec<u16> = (0..40).map(|i| 0x41 + i as u16).collect();
        let cs = chunks(&units, 16);
        let sizes: Vec<usize> = cs.iter().map(|c| c.len()).collect();
        assert_eq!(sizes, [16, 16, 8]);
        assert!(cs.iter().flatten().eq(units.iter()));
    }

    #[test]
    fn a_surrogate_pair_straddling_the_boundary_stays_together() {
        // 15 BMP units, then 🙂 (D83D DE00), then three more.
        let mut units: Vec<u16> = vec![0x61; 15];
        units.extend([0xD83D, 0xDE00]);
        units.extend([0x62; 3]);
        let cs = chunks(&units, 16);
        assert_eq!(cs[0].len(), 15, "the high surrogate must not end a chunk");
        assert_eq!(cs[1], [0xD83D, 0xDE00, 0x62, 0x62, 0x62]);
    }

    fn watch(base: usize, expected: usize, reads: &[Option<usize>]) -> (Vec<Watch>, CaretWatch) {
        let mut w = CaretWatch::new(base, expected);
        let verdicts = reads.iter().map(|&read| w.observe(read)).collect();
        (verdicts, w)
    }

    #[test]
    fn newlines_are_chunked_like_any_other_unit() {
        let text = "同时还有一个问题：\n目前图标一直固定在最亮状态。\n1. APP 和 Updater";
        let units: Vec<u16> = text.encode_utf16().collect();
        let cs = chunks(&units, TYPE_CHUNK_UNITS);
        assert!(cs.iter().all(|c| c.len() <= TYPE_CHUNK_UNITS));
        assert_eq!(String::from_utf16(&cs.concat()).unwrap(), text);
    }

    #[test]
    fn a_caret_reaching_the_end_confirms_at_once() {
        let (verdicts, w) = watch(10, 5, &[Some(12), Some(15)]);
        assert_eq!(verdicts, [Watch::Keep, Watch::Confirmed]);
        assert_eq!(w.outcome(), Outcome::Confirmed);
    }

    #[test]
    fn a_caret_that_never_moves_settles_after_the_minimum_window() {
        let (verdicts, w) = watch(10, 5, &[Some(10); MIN_POLLS]);
        assert_eq!(verdicts.last(), Some(&Watch::Settled));
        assert!(verdicts[..MIN_POLLS - 1].iter().all(|&v| v == Watch::Keep));
        assert_eq!(w.outcome(), Outcome::Refuted { inserted: 0 });
    }

    #[test]
    fn a_caret_still_moving_after_the_minimum_window_is_not_a_partial_insert() {
        // A slow accessibility cache: the caret creeps forward one unit per read.
        let reads: Vec<Option<usize>> = (0..MIN_POLLS + 3).map(|i| Some(100 + i)).collect();
        let (verdicts, _) = watch(100, 190, &reads);
        assert!(verdicts.iter().all(|&v| v == Watch::Keep));
    }

    #[test]
    fn a_caret_that_stops_short_settles_with_the_observed_delta() {
        let mut reads: Vec<Option<usize>> = (1..=MIN_POLLS).map(|i| Some(i * 10)).collect();
        reads.extend([Some(80); STABLE_POLLS - 1]);
        let (verdicts, w) = watch(0, 190, &reads);
        assert_eq!(verdicts.last(), Some(&Watch::Settled));
        assert_eq!(verdicts.iter().filter(|&&v| v == Watch::Settled).count(), 1);
        assert_eq!(w.outcome(), Outcome::Refuted { inserted: 80 });
    }

    #[test]
    fn a_caret_that_keeps_moving_settles_at_the_budget_scaled_by_length() {
        let expected: usize = 190;
        let budget = MIN_POLLS + EXTRA_POLLS + expected.div_ceil(TYPE_CHUNK_UNITS);
        let mut w = CaretWatch::new(0, expected);
        let verdicts: Vec<Watch> = (0..budget).map(|i| w.observe(Some(i))).collect();
        assert_eq!(verdicts.last(), Some(&Watch::Settled));
        assert!(verdicts[..budget - 1].iter().all(|&v| v == Watch::Keep));
        assert!(CaretWatch::new(0, 1600).max_polls > w.max_polls);
    }

    #[test]
    fn unreadable_carets_settle_after_the_minimum_window_as_unknown() {
        let (verdicts, w) = watch(10, 5, &[None; MIN_POLLS]);
        assert_eq!(verdicts.last(), Some(&Watch::Settled));
        assert_eq!(w.outcome(), Outcome::Unknown);
    }

    #[test]
    fn outcome_confirms_when_the_selection_moved_enough() {
        assert_eq!(outcome(7, Some(5), Some(12)), Outcome::Confirmed);
        assert_eq!(outcome(0, Some(5), Some(5)), Outcome::Confirmed);
    }

    #[test]
    fn outcome_refutes_with_the_observed_delta() {
        assert_eq!(outcome(10, Some(5), Some(8)), Outcome::Refuted { inserted: 3 });
        assert_eq!(outcome(4, Some(9), Some(5)), Outcome::Refuted { inserted: 0 });
    }

    #[test]
    fn unreadable_selections_are_unknown_never_refuted() {
        assert_eq!(outcome(4, None, Some(9)), Outcome::Unknown);
        assert_eq!(outcome(4, Some(9), None), Outcome::Unknown);
        assert_eq!(outcome(4, None, None), Outcome::Unknown);
    }

    #[test]
    fn typed_input_falls_through_to_paste_then_clipboard_when_nothing_lands() {
        let mut flow = Flow::new(InsertMethod::KeyInput);
        assert_eq!(Flow::first(InsertMethod::KeyInput), Step::Type { from: 0 });
        assert_eq!(flow.advance(Step::Type { from: 0 }, Outcome::Refuted { inserted: 0 }), Next::Attempt(Step::Paste));
        assert_eq!(flow.advance(Step::Paste, Outcome::Refuted { inserted: 0 }), Next::CopyToClipboard);
    }

    #[test]
    fn paste_first_falls_through_to_typing_then_clipboard() {
        let mut flow = Flow::new(InsertMethod::Paste);
        assert_eq!(Flow::first(InsertMethod::Paste), Step::Paste);
        assert_eq!(flow.advance(Step::Paste, Outcome::Refuted { inserted: 0 }), Next::Attempt(Step::Type { from: 0 }));
        assert_eq!(flow.advance(Step::Type { from: 0 }, Outcome::Refuted { inserted: 0 }), Next::CopyToClipboard);
    }

    #[test]
    fn a_partial_typing_continues_with_only_the_missing_suffix() {
        let mut flow = Flow::new(InsertMethod::KeyInput);
        assert_eq!(
            flow.advance(Step::Type { from: 0 }, Outcome::Refuted { inserted: 3 }),
            Next::Attempt(Step::Type { from: 3 })
        );
        // The continuation drops its own chunks: no more retries, the prefix must not be duplicated.
        assert_eq!(flow.advance(Step::Type { from: 3 }, Outcome::Refuted { inserted: 2 }), Next::CopyToClipboard);
    }

    #[test]
    fn a_stalled_continuation_never_restarts_the_whole_text() {
        let mut flow = Flow::new(InsertMethod::KeyInput);
        flow.advance(Step::Type { from: 0 }, Outcome::Refuted { inserted: 3 });
        assert_eq!(flow.advance(Step::Type { from: 3 }, Outcome::Refuted { inserted: 0 }), Next::CopyToClipboard);
    }

    #[test]
    fn a_partial_paste_goes_straight_to_clipboard() {
        let mut flow = Flow::new(InsertMethod::Paste);
        assert_eq!(flow.advance(Step::Paste, Outcome::Refuted { inserted: 4 }), Next::CopyToClipboard);
    }

    #[test]
    fn confirmed_or_unknown_attempts_end_the_flow() {
        let mut flow = Flow::new(InsertMethod::KeyInput);
        assert_eq!(flow.advance(Step::Type { from: 0 }, Outcome::Confirmed), Next::Done);
        assert_eq!(flow.advance(Step::Type { from: 0 }, Outcome::Unknown), Next::Done);
    }
}
