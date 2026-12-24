//! Keeps a recording on a microphone that delivers sound.
//!
//! Exactly one stream feeds the buffer at each moment, or none while no microphone is open:
//! - A microphone feeds it from its opening until it is lost or another one takes over.
//! - One that is lost (Core Audio stopped it, or its callbacks stopped) is closed at once, and the next one opened feeds.
//! - One that still calls back but delivers only exact zeros goes on feeding while the next one is opened beside it. The
//!   audio of that one is held back from its first sound on. If the first sounds again, the held audio is thrown away:
//!   the first has it all. If the new one still sounds after `TAKE_OVER`, the held audio is added in one piece, and from
//!   then on only the new one feeds; the first had delivered nothing but zeros since.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use dito_core::controller::RecorderError;

use crate::delivery::{Blocks, Buffer, Delivery, Feed, OPENING, Silence, Watch};
use crate::stream::{Ended, OPEN_TIMEOUT};

/// Between two looks at the open microphones.
const LOOK: Duration = Duration::from_millis(100);
/// Between two tries to open one: a lost device may still be listed for a moment, or not be ready again.
const RETRY: Duration = Duration::from_millis(250);
/// How long a microphone that was just lost may refuse to open before another one is tried, so that a change of its
/// sample rate does not change the microphone.
const REFUSING: Duration = Duration::from_secs(1);
/// How long a new microphone sounds before it takes over from one that delivers zeros. A Bluetooth headset is up to
/// 200 ms behind, so a word it heard before the new one was open arrives within this time.
const TAKE_OVER: Duration = Duration::from_millis(300);

pub(super) struct OpenMicrophone<S> {
    pub(super) name: String,
    pub(super) bluetooth: bool,
    pub(super) feed: Arc<Feed>,
    pub(super) ended: Ended,
    pub(super) watch: Watch,
    pub(super) zeros_mean_dead: bool,
    pub(super) is_muted: Box<dyn Fn() -> bool>,
    pub(super) _stream: S,
}

/// Why no microphone was opened.
pub(super) enum NotOpened {
    /// None that may be used is left.
    NoneLeft(RecorderError),
    Refused(String, RecorderError),
}

/// Opens a microphone that is not among the names given and may take the time given to deliver sound.
type Open<'a, S> = dyn FnMut(&[String], Duration) -> Result<OpenMicrophone<S>, NotOpened> + 'a;

struct Beside<S> {
    microphone: OpenMicrophone<S>,
    sounding_since: Option<Instant>,
}

pub(super) struct Keeper<S> {
    buffer: Buffer,
    /// Whether the current microphone is a Bluetooth device.
    bluetooth: Arc<AtomicBool>,
    current: Option<OpenMicrophone<S>>,
    beside: Option<Beside<S>>,
    /// The current microphone, or the last one.
    name: String,
    lost_at: Instant,
    /// The ones that were silent or refused to open since a microphone last delivered sound. They are skipped until
    /// none is left.
    dead: Vec<String>,
    /// How long the next one may take to deliver sound.
    opening: Duration,
    next_try: Instant,
    /// None opened at the last try.
    waiting: bool,
    /// The user has not been told about `name` yet. That waits for its sound, so a row of dead ones shows nothing.
    unannounced: bool,
}

impl<S> Keeper<S> {
    /// Without a `microphone` it looks for one at once; `name` is the one the recording had before.
    pub(super) fn new(
        name: String,
        microphone: Option<OpenMicrophone<S>>,
        buffer: Buffer,
        bluetooth: Arc<AtomicBool>,
        now: Instant,
    ) -> Self {
        if let Some(microphone) = &microphone {
            microphone.feed.record(&buffer);
        }
        Self {
            buffer,
            bluetooth,
            current: microphone,
            beside: None,
            name,
            lost_at: now,
            dead: Vec::new(),
            opening: OPENING,
            next_try: now,
            waiting: false,
            unannounced: false,
        }
    }

    /// Runs until `stop` disconnects.
    pub(super) fn run(
        mut self,
        stop: &mpsc::Receiver<()>,
        mut open: impl FnMut(&[String], Duration) -> Result<OpenMicrophone<S>, NotOpened>,
        announce: impl Fn(&str),
    ) {
        let mut wait = if self.current.is_some() { LOOK } else { Duration::ZERO };
        while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(wait) {
            wait = self.step(Instant::now(), &mut open, &announce);
        }
        self.finish();
    }

    /// Returns how long to wait for the next step.
    fn step(&mut self, now: Instant, open: &mut Open<S>, announce: &impl Fn(&str)) -> Duration {
        let Some(mut current) = self.current.take() else { return self.replace(now, open) };
        let (blocks, before) = (current.feed.blocks(), current.watch.seen());
        let ended = current.ended.lock().map_or(true, |ended| ended.is_some());
        match current.watch.look(now, blocks, current.zeros_mean_dead, &current.is_muted) {
            _ if ended => return self.lose(now, &current.feed, before, open),
            Delivery::Dead(Silence::NoCallbacks) => {
                tracing::warn!("{} is open but its audio stopped", self.name);
                self.dead.push(self.name.clone());
                return self.lose(now, &current.feed, before, open);
            }
            Delivery::Dead(Silence::ExactZeros) => {
                if let Some(next) = self.look_beside(now, &current.feed, blocks, open) {
                    self.go_on_with(next);
                    self.sounds(now, announce);
                    return LOOK;
                }
            }
            Delivery::Pending => self.beside = None,
            Delivery::Sounding => {
                self.beside = None;
                self.sounds(now, announce);
            }
        }
        self.current = Some(current);
        LOOK
    }

    /// The recording ends: what a new microphone has heard since the current one went quiet belongs to it.
    fn finish(self) {
        if let (Some(current), Some(beside)) = (&self.current, &self.beside)
            && !(current.is_muted)()
        {
            beside.microphone.feed.take_over(&current.feed, current.watch.seen(), &self.buffer);
        }
    }

    fn sounds(&mut self, now: Instant, announce: &impl Fn(&str)) {
        if std::mem::take(&mut self.unannounced) {
            announce(&self.name);
        }
        self.dead.clear();
        self.opening = OPENING;
        self.next_try = now;
    }

    /// The current microphone is gone, which had delivered `before` at the last look. The one open beside it goes on,
    /// or else another one is opened.
    fn lose(&mut self, now: Instant, lost: &Feed, before: Blocks, open: &mut Open<S>) -> Duration {
        self.buffer.level.store(0, Ordering::Relaxed);
        self.bluetooth.store(false, Ordering::Relaxed);
        self.lost_at = now;
        let Some(Beside { microphone, .. }) = self.beside.take() else { return self.replace(now, open) };
        microphone.feed.take_over(lost, before, &self.buffer);
        self.go_on_with(microphone);
        LOOK
    }

    fn go_on_with(&mut self, microphone: OpenMicrophone<S>) {
        tracing::info!("the recording lost {} and goes on with {}", self.name, microphone.name);
        microphone.feed.record(&self.buffer);
        self.bluetooth.store(microphone.bluetooth, Ordering::Relaxed);
        // A device that only changed its sample rate comes back at once under its own name.
        self.unannounced |= std::mem::take(&mut self.waiting) || microphone.name != self.name;
        self.name.clone_from(&microphone.name);
        self.current = Some(microphone);
    }

    /// Opens another microphone while there is none.
    fn replace(&mut self, now: Instant, open: &mut Open<S>) -> Duration {
        let error = match open(&self.dead, self.opening) {
            Ok(microphone) => {
                self.go_on_with(microphone);
                return LOOK;
            }
            Err(NotOpened::Refused(name, error)) => {
                if name != self.name || now - self.lost_at >= REFUSING {
                    self.dead.push(name);
                }
                error
            }
            Err(NotOpened::NoneLeft(error)) => {
                self.start_over();
                error
            }
        };
        if !std::mem::replace(&mut self.waiting, true) {
            tracing::warn!("the recording lost {} and no microphone opens yet: {error}", self.name);
        }
        RETRY
    }

    /// Each one left has had its turn: they all get another, with more time for a slow link.
    fn start_over(&mut self) {
        if !self.dead.is_empty() {
            self.dead.clear();
            self.opening = OPEN_TIMEOUT;
        }
    }

    /// The current microphone delivers only zeros. Returns the one that has taken over from it.
    fn look_beside(
        &mut self,
        now: Instant,
        current: &Feed,
        quiet: Blocks,
        open: &mut Open<S>,
    ) -> Option<OpenMicrophone<S>> {
        let Some(mut beside) = self.beside.take() else {
            if now >= self.next_try {
                self.open_beside(now, open);
            }
            return None;
        };
        let (blocks, before) = (beside.microphone.feed.blocks(), beside.microphone.watch.seen());
        let sounds = blocks.sounding != before.sounding;
        if sounds {
            beside.sounding_since.get_or_insert(now);
        }
        let delivery = beside.microphone.watch.look(now, blocks, true, || false);
        match beside.sounding_since {
            Some(since) if sounds && now - since >= TAKE_OVER => {
                return beside.microphone.feed.take_over(current, quiet, &self.buffer).then_some(beside.microphone);
            }
            _ if matches!(delivery, Delivery::Dead(_)) => self.dead.push(beside.microphone.name),
            _ => self.beside = Some(beside),
        }
        None
    }

    fn open_beside(&mut self, now: Instant, open: &mut Open<S>) {
        let skip: Vec<String> = self.dead.iter().chain([&self.name]).cloned().collect();
        match open(&skip, self.opening) {
            Ok(microphone) => {
                tracing::info!("{} delivers only zeros, {} is opened beside it", self.name, microphone.name);
                self.beside = Some(Beside { microphone, sounding_since: None });
            }
            Err(NotOpened::Refused(name, _)) => {
                self.dead.push(name);
                self.next_try = now + RETRY;
            }
            Err(NotOpened::NoneLeft(_)) => {
                self.start_over();
                self.next_try = now + OPEN_TIMEOUT;
            }
        }
    }
}

#[cfg(test)]
mod tests;
