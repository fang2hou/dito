use std::time::{Duration, Instant};

use dito_core::config::InsertMethod;
use dito_core::controller::{Delivery, Sink};
use dito_core::insert::{Flow, Next, Outcome, Step};
use dito_core::trace_log;

use super::focus::{FocusTarget, frontmost_foreign_pid, own_pid, wait_for_stable_focus};
use super::keyboard::{Posted, post_type};
use super::pasteboard::{PasteGuard, begin_paste, copy_to_clipboard};
use super::verify::{ContentMark, verify};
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

struct Attempts<'a> {
    text: &'a str,
    target: &'a FocusTarget,
    /// The app in front before the target was looked for. Finding the focused field and reading it can take long enough
    /// for the user to switch apps, which would pair the old field with the new front app.
    front: Option<i32>,
    guard: Option<PasteGuard>,
}

impl Attempts<'_> {
    fn run(&mut self, step: Step) -> Outcome {
        let started = Instant::now();
        let content = self.content_mark();
        let posted = match step {
            Step::Type => self.post_type(),
            Step::Paste => self.post_paste(),
        };
        if posted == Posted::Partly {
            tracing::warn!("insert: {step:?} dispatch failed partway; not confirmed");
        }
        let result = posted
            .outcome()
            .unwrap_or_else(|| verify(self.target, step, self.target.cursor, content.as_ref(), self.text));
        trace_log!(?step, attempt_ms = elapsed_ms(started), outcome = ?result, "insert: attempt finished");
        result
    }

    fn post_type(&mut self) -> Posted {
        let units: Vec<u16> = self.text.encode_utf16().collect();
        let started = Instant::now();
        let posted = post_type(&units, self.front);
        trace_log!(units = units.len(), dispatch_ms = elapsed_ms(started), ?posted, "insert: key events posted");
        if posted == Posted::Nothing {
            tracing::warn!("insert: could not post key events; nothing typed");
        }
        posted
    }

    fn post_paste(&mut self) -> Posted {
        let started = Instant::now();
        let pasted = begin_paste(self.text);
        trace_log!(dispatch_ms = elapsed_ms(started), posted = pasted.is_ok(), "insert: paste posted");
        match pasted {
            Ok((guard, posted)) => {
                self.guard = Some(guard);
                posted
            }
            Err(e) => {
                tracing::warn!("insert: paste setup failed: {e}");
                Posted::Nothing
            }
        }
    }

    /// Read before every attempt, and only where a cursor can be compared against it.
    fn content_mark(&self) -> Option<ContentMark> {
        self.target.cursor.and_then(|_| ContentMark::read(&self.target.element))
    }

    fn restore_after(&mut self, floor: Duration) {
        let Some(guard) = self.guard.take() else { return };
        trace_log!(floor_ms = floor.as_millis() as u64, "insert: clipboard restore scheduled in the background");
        guard.restore_after(floor);
    }

    /// Leaves the full text on the clipboard. After a paste, its own write stays (a Cmd+V already sent may still read
    /// it) and its restore is dropped.
    fn fall_back(&mut self) -> Delivery {
        let Some(guard) = self.guard.take() else { return terminal_clipboard(self.text) };
        match guard.keep(self.text) {
            Ok(()) => Delivery::Copied,
            Err(e) => {
                tracing::warn!("insert: clipboard copy failed: {e}");
                Delivery::Failed(e.to_string())
            }
        }
    }
}

fn deliver_text(text: &str, method: InsertMethod) -> Delivery {
    let front = frontmost_foreign_pid();
    let Some(target) = timed_target() else { return terminal_clipboard(text) };
    deliver_to(&target, front, text, method)
}

/// Types or pastes over text that is still selected in the app `pid`; the focused field of any other app gets nothing.
pub(super) fn deliver_over_selection(pid: i32, text: &str, method: InsertMethod) -> Delivery {
    let front = frontmost_foreign_pid();
    let Some(target) = timed_target() else { return terminal_clipboard(text) };
    if target.pid != pid {
        tracing::warn!(
            "insert: focus is in pid {} instead of the selection's app (pid {pid}); text left on clipboard",
            target.pid
        );
        return terminal_clipboard(text);
    }
    deliver_to(&target, front, text, method)
}

fn deliver_to(target: &FocusTarget, front: Option<i32>, text: &str, method: InsertMethod) -> Delivery {
    let started = Instant::now();
    let (delivery, attempts) = attempt_delivery(target, front, text, method);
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

/// The delivery and the number of attempts it took. Only a failure before anything was dispatched leads to a second
/// attempt; a dispatched insert that is not confirmed stays as it is in the field and the text goes to the clipboard.
fn attempt_delivery(target: &FocusTarget, front: Option<i32>, text: &str, method: InsertMethod) -> (Delivery, usize) {
    let mut attempts = Attempts { text, target, front, guard: None };
    let mut count = 0;
    let mut flow = Flow::new();
    let mut step = Flow::first(method);
    loop {
        count += 1;
        let result = attempts.run(step);
        match flow.advance(step, result) {
            Next::Done => {
                if result == Outcome::Unverifiable {
                    tracing::info!("insert: accepted without verification");
                }
                let floor = if result == Outcome::Confirmed { RESTORE_FLOOR } else { RESTORE_FLOOR_UNVERIFIED };
                attempts.restore_after(floor);
                return (Delivery::Inserted, count);
            }
            Next::Attempt(next) => {
                if !super::focus::read_focus().is_some_and(|current| target.same_identity(&current)) {
                    tracing::warn!("insert: focus changed before the other method; text left on clipboard");
                    return (terminal_clipboard(text), count);
                }
                tracing::warn!("insert: nothing was dispatched; trying {next:?}");
                step = next;
            }
            Next::CopyToClipboard => {
                tracing::warn!("insert: {result:?}; the field keeps what landed and the text is left on the clipboard");
                return (attempts.fall_back(), count);
            }
        }
    }
}
