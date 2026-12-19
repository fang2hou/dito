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

/// What one insert attempt came to. Once anything was dispatched the flow never dispatches the text again: a
/// verification that cannot confirm the insert leaves the field as it is and puts the text on the clipboard, because
/// accessibility reads from Chromium and Electron trail what has landed and a retry would type it twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The caret reached the end of the text, or the field shows the whole text before the caret.
    Confirmed,
    /// The target can never be verified (no caret, a terminal's input proxy, a caret that stays put while the field
    /// changes): the insert is accepted.
    Unverifiable,
    /// Something was dispatched but the insert could not be confirmed: lost focus or caret, a caret short of the end
    /// or behind the start, a field that does not show the text, a timeout, or a dispatch that failed partway.
    NotConfirmed,
    /// Nothing reached the target: the attempt failed before its first event was posted.
    NotDispatched,
}

/// Gap between caret reads while verifying an insert.
pub const VERIFY_POLL_MS: u64 = 40;
/// In a terminal, a caret still at the start after this many reads ends the look early: terminals never move it.
const MIN_POLLS: usize = 8;
/// Reads allowed beyond the minimum for the caret to reach the end: one second, plus one read per chunk when typing.
const EXTRA_POLLS: usize = 25;
/// No look lasts longer than three seconds, however long the text.
const MAX_POLLS: usize = 75;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watch {
    Keep,
    Confirmed,
    Ended,
}

/// Watches the caret after an insert until it reaches the end of the text. Chromium and Electron serve the caret from
/// a cache that trails the renderer, so a caret short of the end is only ever "not confirmed", never a measure of
/// what landed.
#[derive(Debug, Clone)]
pub struct CaretWatch {
    base: usize,
    expected: usize,
    max_polls: usize,
    polls: usize,
    last: Option<usize>,
    left_base: bool,
    fixed_caret: bool,
}

impl CaretWatch {
    /// `expected` is the UTF-16 length of the text. Typing lands chunk by chunk, so its budget grows with the chunk
    /// count; a paste lands at once. `fixed_caret` is for targets known to keep their caret in place (terminals),
    /// whose look may end early.
    pub fn new(base: usize, expected: usize, step: Step, fixed_caret: bool) -> Self {
        let chunks = match step {
            Step::Type => expected.div_ceil(TYPE_CHUNK_UNITS),
            Step::Paste => 0,
        };
        let max_polls = (MIN_POLLS + EXTRA_POLLS + chunks).min(MAX_POLLS);
        Self { base, expected, max_polls, polls: 0, last: None, left_base: false, fixed_caret }
    }

    /// The wall-clock limit matching the poll budget: slow accessibility reads must not stretch a look.
    pub fn deadline(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.max_polls as u64 * VERIFY_POLL_MS)
    }

    pub fn observe(&mut self, caret: Option<usize>) -> Watch {
        self.polls += 1;
        if let Some(caret) = caret {
            self.last = Some(caret);
            self.left_base |= caret != self.base;
            if caret >= self.base && caret - self.base >= self.expected {
                return Watch::Confirmed;
            }
        }
        let parked = self.fixed_caret && self.never_moved();
        if self.polls >= self.max_polls || (self.polls >= MIN_POLLS && parked) { Watch::Ended } else { Watch::Keep }
    }

    /// The last caret read, if any.
    pub fn last(&self) -> Option<usize> {
        self.last
    }

    /// Every readable read so far was at the start: the caret never moved.
    pub fn never_moved(&self) -> bool {
        !self.left_base && self.last == Some(self.base)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Type,
    Paste,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Done,
    Attempt(Step),
    CopyToClipboard,
}

/// The configured method first; the other method only when nothing was dispatched; the clipboard when nothing could
/// be dispatched or a dispatched insert was not confirmed.
#[derive(Debug, Clone)]
pub struct Flow {
    tried_other: bool,
}

impl Flow {
    pub fn new() -> Self {
        Self { tried_other: false }
    }

    pub fn first(configured: InsertMethod) -> Step {
        match configured {
            InsertMethod::KeyInput => Step::Type,
            InsertMethod::Paste => Step::Paste,
        }
    }

    pub fn advance(&mut self, attempted: Step, result: Outcome) -> Next {
        match result {
            Outcome::Confirmed | Outcome::Unverifiable => Next::Done,
            Outcome::NotConfirmed => Next::CopyToClipboard,
            Outcome::NotDispatched if !self.tried_other => {
                self.tried_other = true;
                Next::Attempt(match attempted {
                    Step::Type => Step::Paste,
                    Step::Paste => Step::Type,
                })
            }
            Outcome::NotDispatched => Next::CopyToClipboard,
        }
    }
}

impl Default for Flow {
    fn default() -> Self {
        Self::new()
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

    #[test]
    fn newlines_are_chunked_like_any_other_unit() {
        let text = "同时还有一个问题：\n目前图标一直固定在最亮状态。\n1. APP 和 Updater";
        let units: Vec<u16> = text.encode_utf16().collect();
        let cs = chunks(&units, TYPE_CHUNK_UNITS);
        assert!(cs.iter().all(|c| c.len() <= TYPE_CHUNK_UNITS));
        assert_eq!(String::from_utf16(&cs.concat()).unwrap(), text);
    }

    fn watch(expected: usize, step: Step, reads: &[Option<usize>]) -> (Vec<Watch>, CaretWatch) {
        let mut w = CaretWatch::new(10, expected, step, true);
        let verdicts = reads.iter().map(|&read| w.observe(read)).collect();
        (verdicts, w)
    }

    #[test]
    fn a_caret_reaching_the_end_confirms_at_once() {
        let (verdicts, _) = watch(5, Step::Type, &[Some(12), Some(15)]);
        assert_eq!(verdicts, [Watch::Keep, Watch::Confirmed]);
    }

    #[test]
    fn in_a_terminal_a_caret_parked_at_the_start_ends_the_look_after_the_minimum() {
        let (verdicts, w) = watch(5, Step::Type, &[Some(10); MIN_POLLS]);
        assert_eq!(verdicts.last(), Some(&Watch::Ended));
        assert!(verdicts[..MIN_POLLS - 1].iter().all(|&v| v == Watch::Keep));
        assert!(w.never_moved());
    }

    #[test]
    fn outside_a_terminal_a_parked_caret_keeps_watching_until_the_budget() {
        let mut w = CaretWatch::new(10, 5, Step::Type, false);
        let budget = w.max_polls;
        let verdicts: Vec<Watch> = (0..budget).map(|_| w.observe(Some(10))).collect();
        assert!(verdicts[..budget - 1].iter().all(|&v| v == Watch::Keep));
        assert_eq!(verdicts.last(), Some(&Watch::Ended));
    }

    #[test]
    fn a_caret_short_of_the_end_keeps_watching_until_the_budget() {
        let mut w = CaretWatch::new(10, 190, Step::Type, false);
        let budget = w.max_polls;
        let verdicts: Vec<Watch> = (0..budget).map(|_| w.observe(Some(60))).collect();
        assert!(verdicts[..budget - 1].iter().all(|&v| v == Watch::Keep));
        assert_eq!(verdicts.last(), Some(&Watch::Ended));
        assert!(!w.never_moved());
    }

    #[test]
    fn the_budget_is_capped_and_paste_does_not_scale_with_chunks() {
        assert_eq!(CaretWatch::new(0, 100_000, Step::Type, false).max_polls, MAX_POLLS);
        assert_eq!(CaretWatch::new(0, 100_000, Step::Paste, false).max_polls, MIN_POLLS + EXTRA_POLLS);
        assert!(
            CaretWatch::new(0, 190, Step::Type, false).max_polls
                > CaretWatch::new(0, 190, Step::Paste, false).max_polls
        );
    }

    /// Drives the flow the way delivery does: `results` answers each attempt in turn, and an attempt counts as a
    /// dispatch unless it reports `NotDispatched`.
    fn deliver(configured: InsertMethod, results: &[Outcome]) -> (Next, Vec<Step>, usize) {
        let mut flow = Flow::new();
        let mut step = Flow::first(configured);
        let mut steps = Vec::new();
        let mut dispatches = 0;
        for &result in results {
            steps.push(step);
            if result != Outcome::NotDispatched {
                dispatches += 1;
            }
            match flow.advance(step, result) {
                Next::Attempt(next) => step = next,
                end => return (end, steps, dispatches),
            }
        }
        panic!("the flow asked for more attempts than {results:?}");
    }

    #[test]
    fn a_dispatched_insert_is_never_dispatched_again() {
        let after_dispatch = [
            (Outcome::Confirmed, Next::Done),
            (Outcome::Unverifiable, Next::Done),
            (Outcome::NotConfirmed, Next::CopyToClipboard),
        ];
        for configured in [InsertMethod::KeyInput, InsertMethod::Paste] {
            for (result, expected) in after_dispatch {
                for pre_dispatch_failure in [false, true] {
                    let script: Vec<Outcome> =
                        if pre_dispatch_failure { vec![Outcome::NotDispatched, result] } else { vec![result] };
                    let (end, steps, dispatches) = deliver(configured, &script);
                    assert_eq!(dispatches, 1, "{configured:?} {script:?}");
                    assert_eq!(end, expected, "{configured:?} {script:?}");
                    assert_eq!(steps.len(), script.len(), "{configured:?} {script:?}");
                }
            }
        }
    }

    #[test]
    fn a_failure_before_dispatch_switches_method_once_then_falls_back_to_the_clipboard() {
        let (end, steps, dispatches) = deliver(InsertMethod::KeyInput, &[Outcome::NotDispatched, Outcome::Confirmed]);
        assert_eq!((end, steps, dispatches), (Next::Done, vec![Step::Type, Step::Paste], 1));
        let (end, steps, dispatches) = deliver(InsertMethod::Paste, &[Outcome::NotDispatched, Outcome::NotDispatched]);
        assert_eq!((end, steps, dispatches), (Next::CopyToClipboard, vec![Step::Paste, Step::Type], 0));
    }
}
