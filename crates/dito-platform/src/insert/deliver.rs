use std::time::{Duration, Instant};

use dito_core::config::InsertMethod;
use dito_core::controller::{Delivery, Sink};
use dito_core::insert::{Flow, Next, Outcome, Step, reconcile};
use dito_core::trace_log;

use super::focus::{FocusTarget, own_pid, wait_for_stable_focus};
use super::keyboard::post_type;
use super::pasteboard::{PasteGuard, begin_paste, copy_to_clipboard};
use super::verify::{ContentMark, Look, verify};
use crate::with_autorelease_pool;

/// The user's clipboard goes back no sooner than this after a paste, and only once the insert
/// has been confirmed (apps read the pasteboard asynchronously, when they get to the Cmd+V).
const RESTORE_FLOOR: Duration = Duration::from_millis(500);
/// When verification cannot confirm the insert (e.g. secure fields), give slow apps longer.
const RESTORE_FLOOR_UNVERIFIED: Duration = Duration::from_millis(1000);

pub struct MacSink;

impl Sink for MacSink {
    fn deliver(&self, text: &str, method: InsertMethod) -> Delivery {
        with_autorelease_pool(|| deliver_text(text, method))
    }

    fn copy(&self, text: &str) -> Delivery {
        with_autorelease_pool(|| terminal_clipboard(text))
    }
}

pub(super) fn terminal_clipboard(text: &str) -> Delivery {
    match copy_to_clipboard(text) {
        Ok(()) => Delivery::Copied,
        Err(e) => {
            tracing::warn!("insert: clipboard copy failed: {e}");
            Delivery::Failed(e.to_string())
        }
    }
}

/// `None` (after logging why) when the text should stay on the clipboard instead.
fn deliverable_target() -> Option<FocusTarget> {
    let Some(target) = wait_for_stable_focus() else {
        tracing::warn!("insert: no readable focused element (Accessibility permission?); text left on clipboard");
        return None;
    };
    if target.pid == own_pid() {
        tracing::warn!(
            "insert: keyboard focus is on dito itself (role {:?}); a HUD/settings click moved it; \
             text left on the clipboard",
            target.role
        );
        return None;
    }
    if target.editable {
        return Some(target);
    }
    if !target.foreign_key_window() {
        tracing::warn!(
            "insert: focused element (pid {}, role {:?}) takes no text; text left on clipboard",
            target.pid,
            target.role
        );
        return None;
    }
    tracing::info!(
        "insert: focus is the app's key window (pid {}, {:?}) with no AX text tree; inserting without verification",
        target.pid,
        target.title
    );
    Some(target)
}

/// Resolves the insertion target and logs how long the focus took to settle.
fn timed_target() -> Option<FocusTarget> {
    let started = Instant::now();
    let target = deliverable_target();
    trace_log!(
        focus_ms = elapsed_ms(started),
        deliverable = target.is_some(),
        editable = target.as_ref().is_some_and(|target| target.editable),
        verifiable = target.as_ref().is_some_and(|target| target.cursor.is_some()),
        "insert: focus resolved"
    );
    target
}

fn elapsed_ms(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

enum Restore {
    InBackground(Duration),
    Now(Duration),
}

impl Restore {
    fn apply(self, guard: Option<PasteGuard>) {
        let Some(guard) = guard else { return };
        match self {
            Self::InBackground(floor) => {
                trace_log!(
                    floor_ms = floor.as_millis() as u64,
                    "insert: clipboard restore scheduled in the background"
                );
                guard.restore_after(floor)
            }
            Self::Now(floor) => {
                let started = Instant::now();
                guard.restore_blocking(floor);
                trace_log!(
                    floor_ms = floor.as_millis() as u64,
                    waited_ms = elapsed_ms(started),
                    "insert: clipboard restored before the fallback copy"
                );
            }
        }
    }
}

struct Attempts<'a> {
    text: &'a str,
    target: &'a FocusTarget,
    units: Vec<u16>,
    baseline: Option<usize>,
    guard: Option<PasteGuard>,
}

impl Attempts<'_> {
    /// Returns the verdict and the last selection location seen.
    fn run(&mut self, step: Step) -> (Outcome, Option<usize>) {
        let started = Instant::now();
        let expected = self.expected_units(step);
        let content = self.content_mark();
        let posted = match step {
            Step::Type { from } => self.post_suffix(from),
            Step::Paste => self.post_paste(),
        };
        let result = if posted {
            let text = self.attempted_text(step);
            let first = verify(self.target, step.kind(), expected, self.baseline, content.as_ref(), &text);
            self.second_look(step, first, content.as_ref(), &text)
        } else {
            (Outcome::Refuted { inserted: 0 }, self.baseline)
        };
        trace_log!(
            ?step,
            units = expected,
            attempt_ms = elapsed_ms(started),
            outcome = ?result.0,
            "insert: attempt finished"
        );
        if let Outcome::Refuted { inserted } = result.0 {
            tracing::warn!("insert: {step:?} attempt refuted; {inserted}/{expected} units landed");
        }
        result
    }

    /// Every retry, whether a continuation or the other method, types or pastes on top of what is there. A slow
    /// target can still be applying the first attempt after its caret looked settled, so a refute gets one more
    /// full look before the flow acts on it; [`reconcile`] decides which look wins.
    fn second_look(
        &self,
        step: Step,
        first: Look,
        content: Option<&ContentMark>,
        text: &str,
    ) -> (Outcome, Option<usize>) {
        if !matches!(first.outcome, Outcome::Refuted { .. }) {
            return (first.outcome, first.last);
        }
        let second = verify(self.target, step.kind(), self.expected_units(step), self.baseline, content, text);
        // A lost look still read the caret before it lost it: that progress landed and must not be typed again.
        let second_outcome = match (second.lost, second.last, self.baseline) {
            (true, Some(caret), Some(base)) => Outcome::Refuted { inserted: caret.saturating_sub(base) },
            _ => second.outcome,
        };
        let outcome = reconcile(first.outcome, second_outcome, second.lost);
        if outcome != first.outcome {
            tracing::warn!(
                "insert: {step:?} second look changed the verdict from {:?} (caret {:?}) to {outcome:?} (caret {:?})",
                first.outcome,
                first.last,
                second.last
            );
        }
        let last = if outcome == first.outcome { first.last.or(second.last) } else { second.last.or(first.last) };
        (outcome, last)
    }

    fn post_suffix(&mut self, from: usize) -> bool {
        let suffix = &self.units[from.min(self.units.len())..];
        tracing::debug!("insert: typing {} units from offset {from}", suffix.len());
        let started = Instant::now();
        let posted = post_type(suffix);
        trace_log!(units = suffix.len(), dispatch_ms = elapsed_ms(started), posted, "insert: key events posted");
        if !posted {
            tracing::warn!("insert: could not post key events; nothing typed");
        }
        posted
    }

    fn post_paste(&mut self) -> bool {
        let started = Instant::now();
        let pasted = begin_paste(self.text);
        trace_log!(
            units = self.units.len(),
            dispatch_ms = elapsed_ms(started),
            posted = pasted.is_ok(),
            "insert: paste posted"
        );
        match pasted {
            Ok(guard) => {
                self.guard = Some(guard);
                true
            }
            Err(e) => {
                tracing::warn!("insert: paste setup failed: {e}");
                false
            }
        }
    }

    fn attempted_text(&self, step: Step) -> String {
        match step {
            Step::Type { from } => String::from_utf16_lossy(&self.units[from.min(self.units.len())..]),
            Step::Paste => self.text.to_owned(),
        }
    }

    /// Read before every attempt, and only where a cursor can be compared against it.
    fn content_mark(&self) -> Option<ContentMark> {
        self.baseline.and_then(|_| ContentMark::read(&self.target.element))
    }

    fn expected_units(&self, step: Step) -> usize {
        match step {
            Step::Type { from } => self.units.len().saturating_sub(from.min(self.units.len())),
            Step::Paste => self.units.len(),
        }
    }

    fn restore(&mut self, how: Restore) {
        how.apply(self.guard.take());
    }
}

fn deliver_text(text: &str, method: InsertMethod) -> Delivery {
    let Some(target) = timed_target() else { return terminal_clipboard(text) };
    deliver_to(&target, text, method)
}

/// Types or pastes over text that is still selected in the app `pid`; the focused field of any other app gets nothing.
pub(super) fn deliver_over_selection(pid: i32, text: &str, method: InsertMethod) -> Delivery {
    let Some(target) = timed_target() else { return terminal_clipboard(text) };
    if target.pid != pid {
        tracing::warn!(
            "insert: focus is in pid {} instead of the selection's app (pid {pid}); text left on clipboard",
            target.pid
        );
        return terminal_clipboard(text);
    }
    deliver_to(&target, text, method)
}

fn deliver_to(target: &FocusTarget, text: &str, method: InsertMethod) -> Delivery {
    let started = Instant::now();
    let (delivery, attempts) = attempt_delivery(target, text, method);
    trace_log!(
        ?method,
        chars = text.chars().count(),
        units = text.encode_utf16().count(),
        attempts,
        delivery = ?delivery,
        total_ms = elapsed_ms(started),
        "insert: delivery finished"
    );
    delivery
}

/// The delivery and the number of attempts it took.
fn attempt_delivery(target: &FocusTarget, text: &str, method: InsertMethod) -> (Delivery, usize) {
    let mut count = 0;
    let mut attempts =
        Attempts { text, target, units: text.encode_utf16().collect(), baseline: target.cursor, guard: None };
    let mut flow = Flow::new(method);
    let mut step = Flow::first(method);
    loop {
        count += 1;
        let (result, last) = attempts.run(step);
        match flow.advance(step, result) {
            Next::Done => {
                if matches!(result, Outcome::Unknown) {
                    tracing::info!("insert: accepted without verification");
                }
                let floor = if matches!(result, Outcome::Confirmed) { RESTORE_FLOOR } else { RESTORE_FLOOR_UNVERIFIED };
                attempts.restore(Restore::InBackground(floor));
                return (Delivery::Inserted, count);
            }
            Next::Attempt(next) => {
                if !super::focus::read_focus().is_some_and(|current| target.same_identity(&current)) {
                    tracing::warn!("insert: focus changed before retry; text left on clipboard");
                    attempts.restore(Restore::Now(RESTORE_FLOOR));
                    return (terminal_clipboard(text), count);
                }
                tracing::warn!("insert: retrying with {next:?}");
                attempts.restore(Restore::InBackground(RESTORE_FLOOR));
                attempts.baseline = last.or(attempts.baseline);
                step = next;
            }
            Next::CopyToClipboard => {
                tracing::warn!("insert: live insertion failed after retries; text left on clipboard");
                attempts.restore(Restore::Now(RESTORE_FLOOR));
                return (terminal_clipboard(text), count);
            }
        }
    }
}
