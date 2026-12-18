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

/// Gap between caret reads while verifying an insert.
pub const VERIFY_POLL_MS: u64 = 40;
/// A look never settles before this many reads, so even an app that never moves its caret gets 320 ms.
const MIN_POLLS: usize = 8;
/// Consecutive equal reads that count as a settled caret.
const STABLE_POLLS: usize = 4;
/// Reads allowed beyond the minimum while the caret keeps moving: one second, plus one read per chunk when typing.
const EXTRA_POLLS: usize = 25;
/// No look lasts longer than three seconds, however long the text.
const MAX_POLLS: usize = 75;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watch {
    Keep,
    Confirmed,
    Settled,
}

/// What a finished [`CaretWatch`] saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Confirmed,
    /// The caret settled short of the end: `inserted` units landed.
    Short {
        inserted: usize,
    },
    /// The budget ran out while the caret was still moving: text is still arriving, so nothing is retried.
    Moving,
    /// The last reads saw no caret: no evidence either way.
    Unreadable,
}

impl Verdict {
    pub fn outcome(self) -> Outcome {
        match self {
            Self::Confirmed => Outcome::Confirmed,
            Self::Short { inserted } => Outcome::Refuted { inserted },
            Self::Moving | Self::Unreadable => Outcome::Unknown,
        }
    }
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
    /// Consecutive readable reads equal to `last`; an unreadable read resets it.
    stable: usize,
    /// Two readable reads disagreed at some point: only then can a short look be blamed on a moving caret.
    moved: bool,
    confirmed: bool,
}

impl CaretWatch {
    /// `expected` is the UTF-16 length of the attempted text. Typing lands chunk by chunk, so its budget grows with
    /// the chunk count; a paste lands at once.
    pub fn new(base: usize, expected: usize, kind: StepKind) -> Self {
        let chunks = match kind {
            StepKind::Type => expected.div_ceil(TYPE_CHUNK_UNITS),
            StepKind::Paste => 0,
        };
        let max_polls = (MIN_POLLS + EXTRA_POLLS + chunks).min(MAX_POLLS);
        Self { base, expected, max_polls, polls: 0, last: None, stable: 0, moved: false, confirmed: false }
    }

    /// The wall-clock limit matching the poll budget: slow accessibility reads must not stretch a look.
    pub fn deadline(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.max_polls as u64 * VERIFY_POLL_MS)
    }

    pub fn observe(&mut self, caret: Option<usize>) -> Watch {
        self.polls += 1;
        match caret {
            Some(caret) => {
                self.moved |= self.last.is_some_and(|last| last != caret);
                self.stable = if self.last == Some(caret) { self.stable + 1 } else { 1 };
                self.last = Some(caret);
                if caret >= self.base && caret - self.base >= self.expected {
                    self.confirmed = true;
                    return Watch::Confirmed;
                }
            }
            None => self.stable = 0,
        }
        let settled = self.last.is_none() || self.stable >= STABLE_POLLS;
        if self.polls >= self.max_polls || (self.polls >= MIN_POLLS && settled) { Watch::Settled } else { Watch::Keep }
    }

    /// Ends the look early because its wall-clock deadline passed.
    pub fn expire(&mut self) -> Watch {
        self.polls = self.polls.max(self.max_polls);
        Watch::Settled
    }

    pub fn last(&self) -> Option<usize> {
        self.last
    }

    pub fn verdict(&self) -> Verdict {
        match self.last {
            _ if self.confirmed => Verdict::Confirmed,
            None => Verdict::Unreadable,
            Some(caret) if self.stable >= STABLE_POLLS => Verdict::Short { inserted: caret.saturating_sub(self.base) },
            Some(_) if self.stable > 0 && self.moved => Verdict::Moving,
            // Cut short by unreadable reads or the deadline before the caret could show it settled or moved.
            Some(_) => Verdict::Unreadable,
        }
    }
}

/// Combines a refuted look with the second look taken before any retry. Only evidence overrides the refute: a caret
/// that reached the end, a field that changed or a caret still moving. A look that lost the focus or the caret keeps
/// the refute, raised to any progress it saw first (pass that as `Refuted`), and a caret that moved back (a click
/// elsewhere) never undoes what the first look saw land.
pub fn reconcile(first: Outcome, second: Outcome, second_lost: bool) -> Outcome {
    match (first, second) {
        (Outcome::Refuted { inserted: a }, Outcome::Refuted { inserted: b }) if second_lost => {
            Outcome::Refuted { inserted: a.max(b) }
        }
        (Outcome::Refuted { .. }, _) if second_lost => first,
        (Outcome::Refuted { inserted: a }, Outcome::Refuted { inserted: b }) => Outcome::Refuted { inserted: a.max(b) },
        (Outcome::Refuted { .. }, _) => second,
        _ => first,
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
        let mut w = CaretWatch::new(base, expected, StepKind::Type);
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
        assert_eq!(w.verdict().outcome(), Outcome::Confirmed);
    }

    #[test]
    fn a_caret_that_never_moves_settles_after_the_minimum_window() {
        let (verdicts, w) = watch(10, 5, &[Some(10); MIN_POLLS]);
        assert_eq!(verdicts.last(), Some(&Watch::Settled));
        assert!(verdicts[..MIN_POLLS - 1].iter().all(|&v| v == Watch::Keep));
        assert_eq!(w.verdict().outcome(), Outcome::Refuted { inserted: 0 });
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
        assert_eq!(w.verdict().outcome(), Outcome::Refuted { inserted: 80 });
    }

    #[test]
    fn a_caret_that_keeps_moving_settles_at_the_budget_scaled_by_length() {
        let expected: usize = 190;
        let budget = (MIN_POLLS + EXTRA_POLLS + expected.div_ceil(TYPE_CHUNK_UNITS)).min(MAX_POLLS);
        let mut w = CaretWatch::new(0, expected, StepKind::Type);
        let verdicts: Vec<Watch> = (0..budget).map(|i| w.observe(Some(i))).collect();
        assert_eq!(verdicts.last(), Some(&Watch::Settled));
        assert!(verdicts[..budget - 1].iter().all(|&v| v == Watch::Keep));
        assert!(CaretWatch::new(0, 600, StepKind::Type).max_polls > w.max_polls);
    }

    #[test]
    fn unreadable_carets_settle_after_the_minimum_window_as_unknown() {
        let (verdicts, w) = watch(10, 5, &[None; MIN_POLLS]);
        assert_eq!(verdicts.last(), Some(&Watch::Settled));
        assert_eq!(w.verdict().outcome(), Outcome::Unknown);
    }

    fn typed(base: usize, expected: usize) -> CaretWatch {
        CaretWatch::new(base, expected, StepKind::Type)
    }

    fn run(w: &mut CaretWatch, reads: &[Option<usize>]) -> Vec<Watch> {
        reads.iter().map(|&read| w.observe(read)).collect()
    }

    #[test]
    fn a_caret_still_moving_when_the_budget_runs_out_is_unverifiable_not_short() {
        let mut w = typed(0, 190);
        let verdicts: Vec<Watch> = (0..w.max_polls).map(|i| w.observe(Some(i * 3))).collect();
        assert_eq!(verdicts.last(), Some(&Watch::Settled));
        assert_eq!(w.verdict(), Verdict::Moving);
        assert_eq!(w.verdict().outcome(), Outcome::Unknown);
    }

    #[test]
    fn the_budget_is_capped_and_paste_does_not_scale_with_chunks() {
        assert_eq!(typed(0, 100_000).max_polls, MAX_POLLS);
        assert_eq!(CaretWatch::new(0, 100_000, StepKind::Paste).max_polls, MIN_POLLS + EXTRA_POLLS);
        assert!(typed(0, 190).max_polls > CaretWatch::new(0, 190, StepKind::Paste).max_polls);
    }

    #[test]
    fn an_expired_wall_clock_deadline_settles_like_a_spent_budget() {
        let mut w = typed(0, 190);
        run(&mut w, &[Some(10), Some(20)]);
        assert_eq!(w.expire(), Watch::Settled);
        assert_eq!(w.verdict(), Verdict::Moving);
    }

    #[test]
    fn an_unreadable_gap_resets_the_stability_count() {
        let mut w = typed(0, 190);
        let verdicts = run(&mut w, &[Some(50), Some(50), Some(50), Some(50), None, None, None, None]);
        assert!(verdicts.iter().all(|&v| v == Watch::Keep), "{verdicts:?}");
        let mut w = typed(0, 190);
        let verdicts = run(&mut w, &[Some(50), Some(50), None, None, None, None, Some(50), Some(50)]);
        assert!(verdicts.iter().all(|&v| v == Watch::Keep), "{verdicts:?}");
    }

    #[test]
    fn a_caret_unreadable_at_the_end_is_lost() {
        let mut w = typed(0, 190);
        let mut reads = vec![Some(50)];
        reads.resize(w.max_polls, None);
        assert_eq!(run(&mut w, &reads).last(), Some(&Watch::Settled));
        assert_eq!(w.verdict(), Verdict::Unreadable);
    }

    #[test]
    fn a_pause_shorter_than_the_stability_window_keeps_watching() {
        let mut w = typed(0, 190);
        let mut reads: Vec<Option<usize>> = (1..=MIN_POLLS).map(|i| Some(i * 10)).collect();
        reads.extend([Some(80); STABLE_POLLS - 2]);
        reads.extend([Some(90), Some(100)]);
        assert!(run(&mut w, &reads).iter().all(|&v| v == Watch::Keep));
    }

    #[test]
    fn a_caret_that_moved_back_before_the_base_is_short_by_everything() {
        let mut w = typed(50, 10);
        run(&mut w, &[Some(0); MIN_POLLS]);
        assert_eq!(w.verdict(), Verdict::Short { inserted: 0 });
    }

    #[test]
    fn a_stationary_caret_cut_short_by_the_deadline_is_unreadable_not_moving() {
        let mut w = typed(10, 190);
        run(&mut w, &[Some(10), Some(10)]);
        w.expire();
        assert_eq!(w.verdict(), Verdict::Unreadable);
    }

    #[test]
    fn a_caret_recovering_unmoved_after_an_unreadable_gap_is_unreadable_not_moving() {
        let mut w = typed(0, 190);
        let mut reads = vec![None; w.max_polls - 2];
        reads.extend([Some(50), Some(50)]);
        assert_eq!(run(&mut w, &reads).last(), Some(&Watch::Settled));
        assert_eq!(w.verdict(), Verdict::Unreadable);
    }

    #[test]
    fn a_change_across_an_unreadable_gap_still_counts_as_movement() {
        let mut w = typed(0, 190);
        let mut reads = vec![Some(40)];
        reads.resize(w.max_polls - 1, None);
        reads.push(Some(60));
        run(&mut w, &reads);
        assert_eq!(w.verdict(), Verdict::Moving);
    }

    #[test]
    fn a_second_look_only_overrides_a_refute_with_evidence() {
        let short = |inserted| Outcome::Refuted { inserted };
        assert_eq!(reconcile(Outcome::Confirmed, short(0), false), Outcome::Confirmed);
        assert_eq!(reconcile(short(50), Outcome::Unknown, true), short(50), "lost focus or caret keeps the refute");
        assert_eq!(reconcile(short(50), Outcome::Unknown, false), Outcome::Unknown);
        assert_eq!(reconcile(short(50), Outcome::Confirmed, false), Outcome::Confirmed);
        assert_eq!(reconcile(short(50), short(120), false), short(120));
        assert_eq!(reconcile(short(80), short(0), false), short(80), "a caret moved back never undoes what landed");
        assert_eq!(reconcile(short(0), short(50), true), short(50), "progress seen before the look was lost counts");
        assert_eq!(reconcile(short(80), short(30), true), short(80));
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
