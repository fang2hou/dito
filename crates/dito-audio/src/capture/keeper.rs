//! Keeps a recording on a microphone that delivers sound.
//!
//! Exactly one stream feeds the buffer at each moment, or none while no microphone is open:
//! - A microphone feeds it from its opening until it is lost or another one takes over.
//! - One that is lost (Core Audio stopped it, or its callbacks stopped) is closed at once, and the next one opened feeds.
//! - One that still calls back but delivers only exact zeros goes on feeding while the next one is opened beside it. The
//!   audio of that one is held back from its first sound on. If the first sounds again before `TAKE_OVER` has passed,
//!   the held audio is thrown away: the first has it all. Otherwise it is added in one piece, and from then on only the
//!   new one feeds; the first had delivered nothing but zeros since.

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

/// A microphone opened beside the current one.
struct Beside<S> {
    microphone: OpenMicrophone<S>,
    opened: Instant,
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

    /// Runs until `stop` disconnects. `open` gets the names to skip and how long the new one may take to deliver sound.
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
    fn step(
        &mut self,
        now: Instant,
        open: &mut impl FnMut(&[String], Duration) -> Result<OpenMicrophone<S>, NotOpened>,
        announce: &impl Fn(&str),
    ) -> Duration {
        if let Some(current) = &mut self.current {
            let (blocks, before) = (current.feed.blocks(), current.watch.seen());
            let ended = current.ended.lock().map_or(true, |ended| ended.is_some());
            match current.watch.look(now, blocks, current.zeros_mean_dead, &current.is_muted) {
                _ if ended => self.lose(now, before),
                Delivery::Dead(Silence::NoCallbacks) => {
                    tracing::warn!("{} is open but its audio stopped", self.name);
                    self.dead.push(self.name.clone());
                    self.lose(now, before);
                }
                Delivery::Dead(Silence::ExactZeros) => {
                    self.look_beside(now, blocks, open, announce);
                    return LOOK;
                }
                Delivery::Pending => {
                    self.beside = None;
                    return LOOK;
                }
                Delivery::Sounding => {
                    self.beside = None;
                    self.sounds(now, announce);
                    return LOOK;
                }
            }
        }
        if self.current.is_none() {
            self.replace(now, open);
        }
        if self.current.is_some() { LOOK } else { RETRY }
    }

    /// The recording ends: what a new microphone has heard since the current one went quiet belongs to it.
    fn finish(mut self) {
        if let (Some(current), Some(beside)) = (&mut self.current, &self.beside) {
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

    /// Closes the current microphone, which had delivered `before` at the last look. One that is open beside it goes on.
    fn lose(&mut self, now: Instant, before: Blocks) {
        let Some(lost) = self.current.take() else { return };
        self.buffer.level.store(0, Ordering::Relaxed);
        self.bluetooth.store(false, Ordering::Relaxed);
        self.lost_at = now;
        if let Some(beside) = self.beside.take() {
            beside.microphone.feed.take_over(&lost.feed, before, &self.buffer);
            self.go_on_with(beside.microphone);
        }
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
    fn replace(
        &mut self,
        now: Instant,
        open: &mut impl FnMut(&[String], Duration) -> Result<OpenMicrophone<S>, NotOpened>,
    ) {
        let error = match open(&self.dead, self.opening) {
            Ok(microphone) => return self.go_on_with(microphone),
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
    }

    /// Each one left has had its turn: they all get another, with more time for a slow link.
    fn start_over(&mut self) {
        if !self.dead.is_empty() {
            self.dead.clear();
            self.opening = OPEN_TIMEOUT;
        }
    }

    /// The current microphone delivers only zeros. It stays, unless another one sounds while it does not.
    fn look_beside(
        &mut self,
        now: Instant,
        quiet: Blocks,
        open: &mut impl FnMut(&[String], Duration) -> Result<OpenMicrophone<S>, NotOpened>,
        announce: &impl Fn(&str),
    ) {
        let Some(mut beside) = self.beside.take() else {
            if now >= self.next_try {
                self.open_beside(now, open);
            }
            return;
        };
        if beside.sounding_since.is_none() && beside.microphone.feed.blocks().sounding > 0 {
            beside.sounding_since = Some(now);
        }
        match beside.sounding_since {
            Some(since) if now - since >= TAKE_OVER => {
                let Some(current) = &self.current else { return };
                if beside.microphone.feed.take_over(&current.feed, quiet, &self.buffer) {
                    self.go_on_with(beside.microphone);
                    self.sounds(now, announce);
                }
            }
            None if now - beside.opened >= self.opening => self.dead.push(beside.microphone.name),
            _ => self.beside = Some(beside),
        }
    }

    fn open_beside(
        &mut self,
        now: Instant,
        open: &mut impl FnMut(&[String], Duration) -> Result<OpenMicrophone<S>, NotOpened>,
    ) {
        let skip: Vec<String> = self.dead.iter().chain([&self.name]).cloned().collect();
        match open(&skip, self.opening) {
            Ok(microphone) => {
                tracing::info!("{} delivers only zeros, {} is opened beside it", self.name, microphone.name);
                self.beside = Some(Beside { microphone, opened: now, sounding_since: None });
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
