//! Whether an open microphone delivers audio at all, judged from the raw samples and never from how loud they are: the
//! converter of a live microphone always adds noise, so even a quiet room is not a run of exact zeros.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// How long a microphone may take to deliver its first sound. A Bluetooth link opens with exact zeros, for which the
/// recorder trims up to 1.5 s, so this is longer.
pub(crate) const OPENING: Duration = Duration::from_secs(2);
/// How long one that has delivered sound may stop. Callbacks come at least every few hundred milliseconds, whatever
/// the buffer size, and a short dropout of a wireless link is not a loss.
const STALLED: Duration = Duration::from_secs(1);

/// Counts what the audio callback received. Written on the audio thread, so it takes no lock.
#[derive(Default)]
pub(crate) struct Blocks {
    all: AtomicU32,
    sounding: AtomicU32,
}

impl Blocks {
    pub(crate) fn count(&self, sounding: bool) {
        self.all.fetch_add(1, Ordering::Relaxed);
        if sounding {
            self.sounding.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// No sound yet, and no reason to give up on it.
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
    seen: u32,
    seen_sounding: u32,
    last_block: Instant,
    last_sound: Instant,
    heard: bool,
    /// It was muted at the last look, so every look asks again: the unmuting must not find an old silence.
    muted: bool,
}

impl Watch {
    pub(crate) fn new(opened: Instant, opening: Duration) -> Self {
        Self { opening, seen: 0, seen_sounding: 0, last_block: opened, last_sound: opened, heard: false, muted: false }
    }

    /// `zeros_mean_dead`: this device cannot be muted in a way that Core Audio does not report. `muted` is asked only
    /// about a silent microphone; one that was muted on purpose is left alone, and has its time again once unmuted.
    pub(crate) fn look(
        &mut self,
        now: Instant,
        blocks: &Blocks,
        zeros_mean_dead: bool,
        muted: impl FnOnce() -> bool,
    ) -> Delivery {
        let (all, sounding) = (blocks.all.load(Ordering::Relaxed), blocks.sounding.load(Ordering::Relaxed));
        if all != self.seen {
            (self.seen, self.last_block) = (all, now);
        }
        if sounding != self.seen_sounding {
            (self.seen_sounding, self.last_sound, self.heard) = (sounding, now, true);
        }
        let limit = if self.heard { STALLED } else { self.opening };
        let silence = if now - self.last_block >= limit {
            Some(Silence::NoCallbacks)
        } else if zeros_mean_dead && now - self.last_sound >= limit {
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
                match audio {
                    Nothing => {}
                    Zeros => self.blocks.count(false),
                    Sound => self.blocks.count(true),
                }
                self.now += LOOK;
                last = self.watch.look(self.now, &self.blocks, self.zeros_mean_dead, || self.muted);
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
    fn exact_zeros_in_the_middle_are_dead_after_a_second() {
        let mut airpods = Microphone::new(true);
        airpods.deliver(Sound, 5_000);
        assert_eq!(airpods.deliver(Zeros, 900).0, Delivery::Sounding, "a dropout");
        assert_eq!(airpods.deliver(Sound, 100).0, Delivery::Sounding);
        assert_eq!(airpods.deliver(Zeros, 9_000), (Delivery::Dead(Silence::ExactZeros), 1_000));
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
        microphone.deliver(Zeros, 950);
        microphone.muted = false;
        assert!(!matches!(microphone.deliver(Zeros, 100).0, Delivery::Dead(_)), "its sound is still on the way");
        assert_eq!(microphone.deliver(Sound, 100).0, Delivery::Sounding);
    }
}
