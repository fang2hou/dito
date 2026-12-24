use std::cell::RefCell;
use std::rc::{Rc, Weak};

use super::super::{AutoOverrides, Capture, InputDevice};
use super::*;
use crate::stream::StreamThread;

const AIRPODS: &str = "AirPods";
const BUILT_IN: &str = "MacBook Pro Microphone";
const NOISE: f32 = 0.5;

#[derive(Clone, Copy, PartialEq)]
enum Does {
    /// Delivers the words, and its own noise in a pause.
    Works,
    /// Delivers the words, and exact zeros in a pause.
    Gated,
    Zeros,
    /// Makes one noise when it opens, then only zeros.
    Clicks,
    MutedZeros,
    /// Stays open without callbacks.
    Stalls,
    /// Core Audio stopped it, and it does not open again.
    Refuses,
}

struct Device {
    name: &'static str,
    auto: bool,
    does: Does,
    /// How many blocks it is behind.
    delay: usize,
    opens_in: Duration,
}

struct Stream {
    name: &'static str,
    feed: Arc<Feed>,
    ended: Ended,
    opened: Instant,
    open: Weak<()>,
}

/// Microphones that all hear the same numbered words, one in each block of 100 ms, and a recording on one of them.
struct Room {
    capture: Capture,
    devices: Rc<RefCell<Vec<Device>>>,
    streams: Rc<RefCell<Vec<Stream>>>,
    announced: Rc<RefCell<Vec<String>>>,
    buffer: Buffer,
    keeper: Keeper<Rc<()>>,
    now: Instant,
    due: Instant,
    /// The word spoken in each block, or 0 in a pause.
    spoken: Vec<f32>,
}

impl Room {
    /// Records with the first of `devices`, which is chosen in Settings.
    fn new(devices: Vec<Device>) -> Self {
        let chosen = devices[0].name.to_string();
        Self::with(Capture::new(move || (chosen.clone(), AutoOverrides::new())), devices, true)
    }

    fn with(capture: Capture, devices: Vec<Device>, opens: bool) -> Self {
        let now = Instant::now();
        let first = devices[0].name.to_string();
        let (devices, streams) = (Rc::new(RefCell::new(devices)), Rc::default());
        let microphone = opens.then(|| open(&capture, &devices, &streams, now)(&[], OPENING).ok().unwrap());
        let buffer = Buffer::default();
        let keeper = Keeper::new(first, microphone, buffer.clone(), Arc::default(), now);
        Self {
            capture,
            devices,
            streams,
            announced: Rc::default(),
            buffer,
            keeper,
            now,
            due: now + if opens { LOOK } else { Duration::ZERO },
            spoken: Vec::new(),
        }
    }

    fn set(&mut self, name: &str, does: Does) {
        self.devices.borrow_mut().iter_mut().find(|device| device.name == name).unwrap().does = does;
        if does == Does::Refuses {
            self.disconnect(name);
        }
    }

    /// Core Audio stops the open streams of `name`.
    fn disconnect(&self, name: &str) {
        for stream in self.streams.borrow().iter().filter(|stream| stream.name == name) {
            stream.ended.lock().unwrap().get_or_insert_with(|| "gone".into());
        }
    }

    fn speak(&mut self, ms: usize) {
        for _ in 0..ms / 100 {
            let word = self.spoken.iter().copied().fold(0.0, f32::max) + 1.0;
            self.block(word);
        }
    }

    fn pause(&mut self, ms: usize) {
        for _ in 0..ms / 100 {
            self.block(0.0);
        }
    }

    fn block(&mut self, word: f32) {
        self.spoken.push(word);
        for stream in self.streams.borrow().iter() {
            let is_open = stream.opened <= self.now && stream.open.upgrade().is_some();
            if !is_open || stream.ended.lock().unwrap().is_some() {
                continue;
            }
            let devices = self.devices.borrow();
            let device = devices.iter().find(|device| device.name == stream.name).unwrap();
            let word = self.spoken.len().checked_sub(1 + device.delay).map_or(0.0, |heard| self.spoken[heard]);
            let sample = match device.does {
                Does::Works if word == 0.0 => NOISE,
                Does::Clicks if stream.feed.blocks().sounding == 0 => NOISE,
                Does::Works | Does::Gated => word,
                Does::Zeros | Does::Clicks | Does::MutedZeros => 0.0,
                Does::Stalls | Does::Refuses => continue,
            };
            stream.feed.push(&[sample], sample, sample != 0.0, &self.buffer);
        }
        self.now += LOOK;
        while self.now >= self.due {
            let mut open = open(&self.capture, &self.devices, &self.streams, self.now);
            let announce = |name: &str| self.announced.borrow_mut().push(name.to_string());
            let wait = self.keeper.step(self.now, &mut open, &announce);
            let returned = self.streams.borrow().last().map_or(self.due, |stream| stream.opened.max(self.due));
            self.due = returned + wait;
        }
    }

    /// The names of all streams opened so far, in order.
    fn opened(&self) -> Vec<&'static str> {
        self.streams.borrow().iter().map(|stream| stream.name).collect()
    }

    /// Those that are open now.
    fn open_now(&self) -> Vec<&'static str> {
        self.streams.borrow().iter().filter(|s| s.open.upgrade().is_some()).map(|s| s.name).collect()
    }

    fn announced(&self) -> Vec<String> {
        self.announced.borrow().clone()
    }

    /// Ends the recording; returns the words it has and the number that was spoken.
    fn finish(self) -> (Vec<f32>, usize) {
        self.keeper.finish();
        let words = self.buffer.samples.lock().unwrap().iter().copied().filter(|sample| *sample >= 1.0).collect();
        (words, self.spoken.iter().copied().fold(0.0, f32::max) as usize)
    }
}

fn open<'a>(
    capture: &'a Capture,
    devices: &'a Rc<RefCell<Vec<Device>>>,
    streams: &'a RefCell<Vec<Stream>>,
    now: Instant,
) -> impl FnMut(&[String], Duration) -> Result<OpenMicrophone<Rc<()>>, NotOpened> + 'a {
    move |skip, opening| {
        assert!(streams.borrow().len() < 40, "it goes round in circles");
        let listed = devices.borrow().iter().map(|device| (device.auto, device.name.to_string())).collect();
        let describe = |auto: &bool, name: &str| InputDevice { name: name.to_string(), auto_default: *auto };
        let name = capture.0.pick_among(listed, describe, None, skip).map_err(NotOpened::NoneLeft)?.name;
        let list = devices.borrow();
        let device = list.iter().find(|device| device.name == name).unwrap();
        if device.does == Does::Refuses {
            return Err(NotOpened::Refused(name, RecorderError::NoInputDevice));
        }
        let (stream, feed, ended) = (Rc::new(()), Arc::<Feed>::default(), Ended::default());
        let (open, name_of, opened) = (Rc::downgrade(&stream), device.name, now + device.opens_in);
        streams.borrow_mut().push(Stream { name: name_of, feed: feed.clone(), ended: ended.clone(), opened, open });
        let all = devices.clone();
        Ok(OpenMicrophone {
            name,
            bluetooth: name_of == AIRPODS,
            feed,
            ended,
            watch: Watch::new(opened, opening),
            zeros_mean_dead: name_of != "Yeti",
            is_muted: Box::new(move || {
                all.borrow().iter().any(|device| device.name == name_of && device.does == Does::MutedZeros)
            }),
            _stream: stream,
        })
    }
}

fn airpods(does: Does) -> Device {
    Device { name: AIRPODS, auto: false, does, delay: 2, opens_in: Duration::ZERO }
}

fn wired(name: &'static str, does: Does) -> Device {
    Device { name, auto: true, does, delay: 0, opens_in: Duration::ZERO }
}

/// Every word once and in order, except the last ones, which the headset had not delivered yet.
fn assert_all_words((words, spoken): (Vec<f32>, usize), delay: usize, case: &str) {
    let expected: Vec<f32> = (1..=spoken - delay).map(|word| word as f32).collect();
    let recorded = &words[..words.len().min(expected.len())];
    assert_eq!(recorded, expected, "{case}");
    assert!(words.windows(2).all(|pair| pair[1] == pair[0] + 1.0), "{case}: {words:?}");
}

#[test]
fn no_word_is_lost_or_doubled_around_a_pause_that_a_headset_fills_with_zeros() {
    for delay in 0..=2 {
        for pause in (0..=4_000).step_by(100) {
            let case = format!("{delay} blocks behind, a pause of {pause} ms");
            let mut room = Room::new(vec![Device { delay, ..airpods(Does::Gated) }, wired(BUILT_IN, Does::Works)]);
            room.pause(500);
            room.speak(1_000);
            room.pause(pause);
            room.speak(1_500);
            if pause <= 1_800 {
                assert_eq!(room.opened(), [AIRPODS], "{case}: a short pause does nothing");
            }
            assert_eq!(room.open_now().len(), 1, "{case}");
            assert!(room.announced().len() <= 1, "{case}");
            assert_all_words(room.finish(), delay, &case);
        }
    }
}

#[test]
fn a_headset_that_sends_zeros_in_a_pause_is_never_closed_when_no_other_microphone_sounds() {
    let others = [Does::Zeros, Does::Clicks, Does::Refuses].map(|does| vec![wired(BUILT_IN, does)]);
    for others in others.into_iter().chain([vec![]]) {
        let mut room = Room::new(std::iter::once(airpods(Does::Gated)).chain(others).collect());
        for _ in 0..3 {
            room.speak(1_000);
            room.pause(12_000);
        }
        room.speak(1_000);
        assert_eq!(room.opened().iter().filter(|name| **name == AIRPODS).count(), 1);
        assert_eq!(room.open_now(), [AIRPODS]);
        assert!(room.announced().is_empty());
        assert_all_words(room.finish(), 2, "the words after each pause");
    }
}

#[test]
fn a_dead_microphone_that_is_still_listed_gives_way_to_another_allowed_one() {
    // Two of the words were still on their way from the headset.
    for (dead, missing) in [(Does::Zeros, 24), (Does::Stalls, 12)] {
        let iphone = Device { auto: false, ..wired("iPhone", Does::Works) };
        let mut room = Room::new(vec![airpods(Does::Works), iphone, wired(BUILT_IN, Does::Works)]);
        room.speak(3_000);
        room.set(AIRPODS, dead);
        room.speak(6_000);
        assert_eq!(room.opened(), [AIRPODS, BUILT_IN], "neither the dead one again nor the iPhone");
        assert_eq!(room.open_now(), [BUILT_IN]);
        assert_eq!(room.announced(), [BUILT_IN]);
        assert!(!room.keeper.bluetooth.load(Ordering::Relaxed));
        let (words, spoken) = room.finish();
        assert_eq!(words[..28], (1..=28).map(|word| word as f32).collect::<Vec<_>>());
        assert_eq!(*words.last().unwrap(), spoken as f32);
        assert!(words.windows(2).all(|pair| pair[0] < pair[1]), "in order, none twice");
        assert!(spoken - words.len() <= missing, "{} words are missing", spoken - words.len());
    }
}

#[test]
fn a_recording_that_ends_during_the_change_keeps_what_the_new_microphone_heard() {
    let mut room = Room::new(vec![airpods(Does::Works), wired(BUILT_IN, Does::Works)]);
    room.speak(1_000);
    room.set(AIRPODS, Does::Zeros);
    room.pause(2_200);
    assert_eq!(room.open_now(), [AIRPODS, BUILT_IN], "both are open and nothing is decided");
    room.speak(100);
    let (words, spoken) = room.finish();
    assert_eq!(*words.last().unwrap(), spoken as f32);
}

#[test]
fn a_microphone_that_is_lost_during_the_change_leaves_it_to_the_new_one() {
    let mut room = Room::new(vec![airpods(Does::Gated), wired(BUILT_IN, Does::Works)]);
    room.speak(1_000);
    room.pause(2_200);
    assert_eq!(room.open_now(), [AIRPODS, BUILT_IN]);
    room.disconnect(AIRPODS);
    room.speak(1_000);
    assert_eq!(room.open_now(), [BUILT_IN]);
    assert_eq!(room.announced(), [BUILT_IN]);
    assert_all_words(room.finish(), 0, "the built-in one heard them all");
}

#[test]
fn a_word_that_the_old_microphone_delivers_right_before_it_is_lost_is_not_doubled() {
    let gated = Device { delay: 0, ..airpods(Does::Gated) };
    let mut room = Room::new(vec![gated, wired(BUILT_IN, Does::Works)]);
    room.speak(1_000);
    room.pause(2_200);
    assert_eq!(room.open_now(), [AIRPODS, BUILT_IN]);
    room.due += LOOK;
    room.speak(100);
    room.disconnect(AIRPODS);
    room.speak(1_000);
    assert_eq!(room.open_now(), [BUILT_IN]);
    let (words, _) = room.finish();
    assert!(words.windows(2).all(|pair| pair[0] < pair[1]), "{words:?}");
}

#[test]
fn a_mute_is_respected_and_ends_a_change_that_has_begun() {
    let mut room = Room::new(vec![airpods(Does::Works), wired(BUILT_IN, Does::Works)]);
    room.speak(1_000);
    room.set(AIRPODS, Does::MutedZeros);
    room.speak(20_000);
    assert_eq!(room.opened(), [AIRPODS]);

    room.set(AIRPODS, Does::Zeros);
    room.speak(2_200);
    assert_eq!(room.open_now(), [AIRPODS, BUILT_IN]);
    room.set(AIRPODS, Does::MutedZeros);
    room.speak(5_000);
    assert_eq!(room.open_now(), [AIRPODS]);
    assert_eq!(room.finish().0.len(), 8, "nothing that was said while muted, and 2 words were on their way");
}

#[test]
fn what_is_said_after_a_mute_right_before_the_end_is_not_recorded() {
    let mut room = Room::new(vec![airpods(Does::Works), wired(BUILT_IN, Does::Works)]);
    room.speak(1_000);
    room.set(AIRPODS, Does::Zeros);
    room.pause(2_200);
    assert_eq!(room.open_now(), [AIRPODS, BUILT_IN]);
    room.due += LOOK;
    room.set(AIRPODS, Does::MutedZeros);
    room.speak(100);
    assert_eq!(room.finish().0.len(), 8, "2 words were on their way");
}

#[test]
fn a_lost_microphone_that_stays_listed_but_refuses_to_open_gives_way_after_a_second() {
    let mut room = Room::new(vec![airpods(Does::Works), wired(BUILT_IN, Does::Works)]);
    room.speak(1_000);
    room.set(AIRPODS, Does::Refuses);
    room.speak(3_000);
    assert_eq!(room.opened(), [AIRPODS, BUILT_IN]);
    assert_eq!(room.announced(), [BUILT_IN]);
    let (words, spoken) = room.finish();
    assert!(spoken - words.len() <= 17, "{} words are missing", spoken - words.len());
}

#[test]
fn a_microphone_that_refuses_to_open_does_not_hide_the_next_one() {
    for lost in [Does::Zeros, Does::Stalls, Does::Refuses] {
        let refuses = wired(BUILT_IN, Does::Refuses);
        let mut room = Room::new(vec![airpods(Does::Works), refuses, wired("C922", Does::Works)]);
        room.speak(1_000);
        room.set(AIRPODS, lost);
        room.speak(5_000);
        assert_eq!(room.opened(), [AIRPODS, "C922"]);
        assert_eq!(room.announced(), ["C922"]);
    }
}

#[test]
fn a_silent_microphone_beside_the_current_one_does_not_hide_the_next_one() {
    for silent in [Does::Zeros, Does::Clicks] {
        let mut room = Room::new(vec![airpods(Does::Works), wired(BUILT_IN, silent), wired("C922", Does::Works)]);
        room.speak(1_000);
        room.set(AIRPODS, Does::Zeros);
        room.speak(6_000);
        assert_eq!(room.opened(), [AIRPODS, BUILT_IN, "C922"]);
        assert_eq!(room.open_now(), ["C922"]);
        assert_eq!(room.announced(), ["C922"]);
    }
}

#[test]
fn the_time_a_microphone_takes_to_open_does_not_shorten_its_time_to_sound() {
    let slow = Device { opens_in: Duration::from_millis(1_500), ..wired(BUILT_IN, Does::Zeros) };
    let mut room = Room::new(vec![airpods(Does::Works), slow]);
    room.speak(1_000);
    room.set(AIRPODS, Does::Zeros);
    room.speak(2_000);
    assert_eq!(room.opened(), [AIRPODS, BUILT_IN], "it is opening");
    room.speak(1_500 + 600);
    room.set(BUILT_IN, Does::Works);
    room.speak(1_000);
    assert_eq!(room.opened(), [AIRPODS, BUILT_IN], "opened once");
    assert_eq!(room.open_now(), [BUILT_IN]);
}

#[test]
fn a_change_of_the_sample_rate_keeps_the_microphone_and_says_nothing() {
    let mut room = Room::new(vec![airpods(Does::Works), wired(BUILT_IN, Does::Works)]);
    room.speak(1_000);
    room.disconnect(AIRPODS);
    room.speak(2_000);
    assert_eq!(room.opened(), [AIRPODS, AIRPODS]);
    assert!(room.keeper.bluetooth.load(Ordering::Relaxed));
    assert!(room.announced().is_empty());

    room.set(AIRPODS, Does::Refuses);
    room.speak(600);
    room.set(AIRPODS, Does::Works);
    room.speak(1_000);
    assert_eq!(room.opened(), [AIRPODS; 3], "it was not ready again at once");
    assert_eq!(room.announced(), [AIRPODS]);
}

#[test]
fn two_dead_microphones_take_turns_unannounced_until_one_comes_back() {
    let mut room = Room::new(vec![airpods(Does::Stalls), wired(BUILT_IN, Does::Stalls)]);
    room.speak(20_000);
    let opened = room.opened();
    assert!(opened.len() >= 4 && opened.windows(2).all(|pair| pair[0] != pair[1]), "{opened:?}");
    assert!(room.announced().is_empty());
    room.set(AIRPODS, Does::Works);
    room.speak(11_000);
    assert_eq!(room.open_now(), [AIRPODS]);
    assert_eq!(room.announced(), [AIRPODS]);
}

#[test]
fn a_microphone_that_comes_back_after_a_long_time_is_recorded_again() {
    let mut room = Room::new(vec![wired("C922", Does::Works)]);
    room.speak(1_000);
    room.set("C922", Does::Refuses);
    room.speak(60_000);
    assert_eq!(f32::from_bits(room.buffer.level.load(Ordering::Relaxed)), 0.0, "the waveform is flat");
    room.set("C922", Does::Works);
    room.speak(1_000);
    assert_eq!(room.announced(), ["C922"]);
    let (words, spoken) = room.finish();
    assert_eq!((words[9], *words.last().unwrap()), (10.0, spoken as f32));
}

#[test]
fn a_microphone_that_may_be_muted_by_its_own_switch_keeps_the_dictation() {
    let mut room = Room::new(vec![wired("Yeti", Does::Works), wired(BUILT_IN, Does::Works)]);
    room.speak(1_000);
    room.set("Yeti", Does::Zeros);
    room.speak(60_000);
    assert_eq!(room.opened(), ["Yeti"]);
}

#[test]
fn an_earlier_automatic_pick_that_is_dead_is_forgotten() {
    let capture = Capture::new(Default::default);
    *capture.0.sticky.lock().unwrap() = Some("C922".into());
    let mut room = Room::with(capture, vec![wired("C922", Does::Zeros), wired(BUILT_IN, Does::Works)], true);
    room.speak(4_000);
    assert_eq!(room.opened(), ["C922", BUILT_IN]);
    assert_eq!(*room.capture.0.sticky.lock().unwrap(), None);
}

#[test]
fn a_recording_left_without_a_microphone_looks_for_one_at_once() {
    let capture = Capture::new(Default::default);
    let mut room = Room::with(capture, vec![wired(BUILT_IN, Does::Works)], false);
    room.speak(1_000);
    assert_eq!(room.opened(), [BUILT_IN]);
    assert!(room.announced().is_empty(), "it is the one it had before");
    assert_eq!(room.finish().0.len(), 9);
}

#[test]
fn ending_a_recording_while_no_microphone_opens_does_not_wait_for_one() {
    let (tried, is_trying) = mpsc::channel();
    let keep = move |(), stop: &mpsc::Receiver<()>| {
        let open = |_: &[String], _| {
            let _ = tried.send(());
            Err(NotOpened::NoneLeft(RecorderError::NoInputDevice))
        };
        let keeper = Keeper::<()>::new("C922".into(), None, Buffer::default(), Arc::default(), Instant::now());
        keeper.run(stop, open, |_| panic!("nothing opened"));
    };
    let thread = StreamThread::open("test", OPEN_TIMEOUT, || Ok(()), keep).unwrap();
    is_trying.recv().unwrap();
    let asked = Instant::now();
    thread.close();
    assert!(asked.elapsed() < OPEN_TIMEOUT / 2);
}
