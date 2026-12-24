//! What an open microphone delivers, and where it goes. Whether it delivers at all is judged from the raw samples and
//! never from how loud they are: even a quiet room is not a run of exact zeros.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dito_core::audio::SAMPLE_RATE;

/// Hard cap so a forgotten recording cannot eat memory (10 minutes).
const MAX_SAMPLES: usize = SAMPLE_RATE as usize * 60 * 10;

/// How long a microphone may take to deliver its first sound. A Bluetooth link opens with exact zeros, for which the
/// recorder trims up to 1.5 s, so this is longer.
pub(crate) const OPENING: Duration = Duration::from_secs(2);
/// How long the callbacks of one that has delivered sound may stop. They come at least every few hundred milliseconds,
/// whatever the buffer size.
const NO_CALLBACKS: Duration = Duration::from_secs(1);
/// How long one that has delivered sound may deliver exact zeros. A headset that cleans its sound might send them in a
/// pause, so a short pause must stay below this.
const EXACT_ZEROS: Duration = Duration::from_secs(2);

/// What a recording has so far, and the level the waveform shows.
#[derive(Clone, Default)]
pub(crate) struct Buffer {
    pub(crate) samples: Arc<Mutex<Vec<f32>>>,
    pub(crate) level: Arc<AtomicU32>,
}

impl Buffer {
    fn append(&self, audio: &[f32]) {
        let mut samples = self.samples.lock().expect("audio state lock");
        if samples.len() < MAX_SAMPLES {
            samples.extend_from_slice(audio);
        }
    }

    fn show(&self, rms: f32) {
        let prev = f32::from_bits(self.level.load(Ordering::Relaxed));
        // Fast attack, slow release reads well as a waveform height.
        let next = if rms > prev { rms } else { prev * 0.85 + rms * 0.15 };
        self.level.store(next.to_bits(), Ordering::Relaxed);
    }
}

/// How many blocks of audio a stream has delivered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Blocks {
    pub(crate) all: u32,
    /// Those with any sample that is not exactly zero.
    pub(crate) sounding: u32,
}

enum Output {
    /// Kept from the first sound on, until it is decided whether this stream records.
    Held(Vec<f32>),
    Recorded,
    Dropped,
}

/// The way from the audio callback of one stream into the buffer of the recording. Of all streams of a recording at
/// most one is `Recorded` at any time. The count and the audio of a block change under one lock, so
/// [`Feed::take_over`] sees either both or neither.
pub(crate) struct Feed(Mutex<(Output, Blocks)>);

impl Default for Feed {
    fn default() -> Self {
        Self(Mutex::new((Output::Held(Vec::new()), Blocks::default())))
    }
}

impl Feed {
    fn lock(&self) -> MutexGuard<'_, (Output, Blocks)> {
        self.0.lock().expect("audio state lock")
    }

    /// `sounding`: the raw block had a sample that was not exactly zero.
    pub(crate) fn push(&self, audio: &[f32], rms: f32, sounding: bool, buffer: &Buffer) {
        let mut feed = self.lock();
        feed.1.all = feed.1.all.wrapping_add(1);
        feed.1.sounding = feed.1.sounding.wrapping_add(u32::from(sounding));
        match &mut feed.0 {
            Output::Recorded => {
                buffer.append(audio);
                buffer.show(rms);
            }
            Output::Held(held) if sounding || !held.is_empty() => held.extend_from_slice(audio),
            Output::Held(_) | Output::Dropped => {}
        }
    }

    pub(crate) fn blocks(&self) -> Blocks {
        self.lock().1
    }

    /// Records what was held and everything after it.
    pub(crate) fn record(&self, buffer: &Buffer) {
        if let Output::Held(held) = std::mem::replace(&mut self.lock().0, Output::Recorded) {
            buffer.append(&held);
        }
    }

    /// Records this stream from its first sound on instead of `current`, which has delivered only zeros in that time.
    /// `false` when `current` has sounded since it had delivered `quiet`: it has that sound, so what this stream held is
    /// thrown away.
    pub(crate) fn take_over(&self, current: &Feed, quiet: Blocks, buffer: &Buffer) -> bool {
        let mut current = current.lock();
        if current.1.sounding != quiet.sounding {
            self.lock().0 = Output::Held(Vec::new());
            return false;
        }
        current.0 = Output::Dropped;
        self.record(buffer);
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// No sound yet, or muted: no reason to give up on it.
    Pending,
    Sounding,
    Dead(Silence),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Silence {
    NoCallbacks,
    ExactZeros,
}

/// Follows the [`Blocks`] of one stream.
pub(crate) struct Watch {
    /// How long the first sound may take.
    opening: Duration,
    seen: Blocks,
    last_block: Instant,
    last_sound: Instant,
    heard: bool,
    /// It was muted at the last look, so every look asks again: the unmuting must not find an old silence.
    muted: bool,
}

impl Watch {
    pub(crate) fn new(opened: Instant, opening: Duration) -> Self {
        Self { opening, seen: Blocks::default(), last_block: opened, last_sound: opened, heard: false, muted: false }
    }

    /// What the stream had delivered at the last look.
    pub(crate) fn seen(&self) -> Blocks {
        self.seen
    }

    /// `zeros_mean_dead`: this device cannot be muted in a way that Core Audio does not report. `muted` is asked only
    /// about a silent microphone; one that was muted on purpose is left alone, and has its time again once unmuted.
    pub(crate) fn look(
        &mut self,
        now: Instant,
        blocks: Blocks,
        zeros_mean_dead: bool,
        muted: impl FnOnce() -> bool,
    ) -> Delivery {
        if blocks.all != self.seen.all {
            self.last_block = now;
        }
        if blocks.sounding != self.seen.sounding {
            (self.last_sound, self.heard) = (now, true);
        }
        self.seen = blocks;
        let (no_callbacks, zeros) = if self.heard { (NO_CALLBACKS, EXACT_ZEROS) } else { (self.opening, self.opening) };
        let silence = if now - self.last_block >= no_callbacks {
            Some(Silence::NoCallbacks)
        } else if zeros_mean_dead && now - self.last_sound >= zeros {
            Some(Silence::ExactZeros)
        } else {
            None
        };
        if silence.is_some() || self.muted {
            self.muted = muted();
            if self.muted {
                (self.last_block, self.last_sound) = (now, now);
                return Delivery::Pending;
            }
        }
        match silence {
            Some(silence) => Delivery::Dead(silence),
            None if self.heard => Delivery::Sounding,
            None => Delivery::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOK: Duration = Duration::from_millis(100);

    /// What a microphone delivers between two looks.
    #[derive(Clone, Copy)]
    enum Audio {
        Nothing,
        Zeros,
        Sound,
    }
    use Audio::{Nothing, Sound, Zeros};

    struct Microphone {
        zeros_mean_dead: bool,
        muted: bool,
        blocks: Blocks,
        watch: Watch,
        now: Instant,
    }

    impl Microphone {
        fn new(zeros_mean_dead: bool) -> Self {
            let now = Instant::now();
            Self { zeros_mean_dead, muted: false, blocks: Blocks::default(), watch: Watch::new(now, OPENING), now }
        }

        /// Delivers `audio` for `ms`; returns the last verdict, or the first that found it dead with its time.
        fn deliver(&mut self, audio: Audio, ms: u64) -> (Delivery, u64) {
            let mut last = Delivery::Pending;
            for elapsed in (100..=ms).step_by(100) {
                self.blocks.all += u32::from(!matches!(audio, Nothing));
                self.blocks.sounding += u32::from(matches!(audio, Sound));
                self.now += LOOK;
                last = self.watch.look(self.now, self.blocks, self.zeros_mean_dead, || self.muted);
                if matches!(last, Delivery::Dead(_)) {
                    return (last, elapsed);
                }
            }
            (last, ms)
        }
    }

    #[test]
    fn exact_zeros_from_the_start_are_dead_after_the_opening_time() {
        assert_eq!(Microphone::new(true).deliver(Zeros, 9_000), (Delivery::Dead(Silence::ExactZeros), 2_000));
    }

    #[test]
    fn a_bluetooth_link_that_opens_with_zeros_is_waited_for() {
        let mut airpods = Microphone::new(true);
        assert_eq!(airpods.deliver(Zeros, 1_500).0, Delivery::Pending);
        assert_eq!(airpods.deliver(Sound, 100).0, Delivery::Sounding);
    }

    #[test]
    fn exact_zeros_in_the_middle_are_dead_only_when_they_last_longer_than_a_short_pause() {
        let mut airpods = Microphone::new(true);
        airpods.deliver(Sound, 5_000);
        assert_eq!(airpods.deliver(Zeros, 1_900).0, Delivery::Sounding);
        assert_eq!(airpods.deliver(Sound, 100).0, Delivery::Sounding);
        assert_eq!(airpods.deliver(Zeros, 9_000), (Delivery::Dead(Silence::ExactZeros), 2_000));
    }

    #[test]
    fn missing_callbacks_are_dead_on_every_device() {
        for zeros_mean_dead in [true, false] {
            let mut microphone = Microphone::new(zeros_mean_dead);
            assert_eq!(microphone.deliver(Nothing, 9_000), (Delivery::Dead(Silence::NoCallbacks), 2_000));
            let mut microphone = Microphone::new(zeros_mean_dead);
            microphone.deliver(Sound, 3_000);
            assert_eq!(microphone.deliver(Nothing, 9_000), (Delivery::Dead(Silence::NoCallbacks), 1_000));
        }
    }

    #[test]
    fn zeros_that_may_be_a_mute_switch_or_an_idle_virtual_device_are_not_dead() {
        let mut device = Microphone::new(false);
        assert_eq!(device.deliver(Zeros, 60_000).0, Delivery::Pending);
        device.deliver(Sound, 1_000);
        assert_eq!(device.deliver(Zeros, 60_000).0, Delivery::Sounding);
    }

    #[test]
    fn a_microphone_muted_on_purpose_is_left_alone_and_not_given_up_the_moment_it_is_unmuted() {
        let mut microphone = Microphone::new(true);
        microphone.deliver(Sound, 1_000);
        microphone.muted = true;
        assert!(!matches!(microphone.deliver(Zeros, 60_000).0, Delivery::Dead(_)));
        assert!(!matches!(microphone.deliver(Nothing, 60_000).0, Delivery::Dead(_)));
        microphone.deliver(Zeros, 1_900);
        microphone.muted = false;
        assert!(!matches!(microphone.deliver(Zeros, 100).0, Delivery::Dead(_)), "its sound is still on the way");
        assert_eq!(microphone.deliver(Sound, 100).0, Delivery::Sounding);
    }

    #[test]
    fn a_stream_takes_over_with_what_it_held_only_while_the_current_one_stays_quiet() {
        let buffer = Buffer::default();
        let samples = || buffer.samples.lock().unwrap().clone();
        let (airpods, built_in) = (Feed::default(), Feed::default());
        airpods.record(&buffer);
        airpods.push(&[1.0], 1.0, true, &buffer);
        let quiet = airpods.blocks();
        built_in.push(&[0.0], 0.0, false, &buffer);
        built_in.push(&[2.0], 1.0, true, &buffer);
        airpods.push(&[0.0], 0.0, false, &buffer);
        assert_eq!(samples(), [1.0, 0.0], "only the current one is recorded");

        airpods.push(&[2.0], 1.0, true, &buffer);
        assert!(!built_in.take_over(&airpods, quiet, &buffer), "the current one has the word");
        assert_eq!(samples(), [1.0, 0.0, 2.0]);

        built_in.push(&[2.5], 1.0, true, &buffer);
        assert!(built_in.take_over(&airpods, airpods.blocks(), &buffer));
        airpods.push(&[3.0], 1.0, true, &buffer);
        built_in.push(&[3.0], 1.0, true, &buffer);
        assert_eq!(samples(), [1.0, 0.0, 2.0, 2.5, 3.0], "what it held since, then only the new one");
    }
}
