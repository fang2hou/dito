//! Recognizes a dictation span by span while the user still speaks, so only the tail after the last pause waits for
//! the recording to end. A voice detector only says where the speech pauses: every span recognized is the raw
//! recording between two cuts, never the detector's own copy of the speech, which leaves out quiet words. The spans
//! run back to back from the first sample, so together with the tail they hold every sample (ADR-0003).

use std::collections::VecDeque;
use std::ops::Range;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{Instrument, Span};

use super::env::SampleTap;
use super::progress::Models;
use crate::audio::{AudioClip, SAMPLE_RATE};
use crate::config::{Config, Source};
use crate::error::ProviderResult;
use crate::factory::Engines;
use crate::health::EngineStatus;
use crate::pipeline::{PreSegment, PreTranscript};
use crate::provider::{AsrRequest, Transcript};
use crate::store::{Store, WordbookEntry, wordbook_terms};
use crate::trace_log;
use crate::transcription::{SessionState, TranscriptionStatus, VoiceDetector, VoiceDetectors};

const RATE: usize = SAMPLE_RATE as usize;
/// How often the recording is read and fed to the detector.
const POLL: Duration = Duration::from_millis(100);
/// A span shorter than this waits to grow: a request for a few words costs more than it saves.
const MIN_SPAN: usize = 4 * RATE;
/// A pause at least this long ends a span.
const MIN_PAUSE: usize = RATE / 2;
/// How far into a pause a cut lies at most; the rest of a long pause starts the next span.
const MAX_CUT_PAD: usize = RATE;
/// Speech going on this long without a pause is cut at its quietest moment anyway.
const MAX_SPAN: usize = 20 * RATE;
/// A forced cut is looked for in this stretch before the newest audio, leaving its newest half second alone so the
/// tail is never too short to hold a word.
const FORCED_WINDOW: usize = 2 * RATE;
const FORCED_GUARD: usize = RATE / 2;
/// 30 ms: the level of each frame is kept to find the quietest moment for a forced cut.
const FRAME: usize = 480;

/// What the recognition needs besides the recording.
pub(super) struct StreamDeps {
    pub engines: Arc<dyn Engines>,
    pub cfg: Arc<Config>,
    pub store: Arc<Store>,
    pub detectors: Option<Arc<dyn VoiceDetectors>>,
    pub meeting: Option<watch::Receiver<TranscriptionStatus>>,
}

/// What a recording hands its processing: the spans recognized so far and the wordbook they were recognized with,
/// which the rest of the run uses too.
pub(super) struct Streamed {
    pub pre: PreTranscript,
    pub wordbook: Vec<WordbookEntry>,
    asr: u64,
    language: Option<String>,
}

impl Streamed {
    /// Whether the spans came from the speech engine and language `cfg` selects, which the user may have changed
    /// while speaking.
    pub fn recognized_as(&self, cfg: &Config) -> bool {
        self.asr == Models::new(&cfg.asr, &cfg.text_model).asr
            && self.language.as_deref() == cfg.general.preferred_language.code()
    }
}

#[derive(Default)]
struct Shared {
    /// Set once the recording ended: a span recognized after that is not kept.
    closed: bool,
    /// Set once recognition started.
    started: Option<Started>,
    segments: Vec<PreSegment>,
    /// A span was not recognized: the dictation is recognized whole after all.
    failed: bool,
}

struct Started {
    wordbook: Vec<WordbookEntry>,
    asr: u64,
    language: Option<String>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Belongs to one dictation's recording; dropping it stops the recognition and drops a span in progress.
pub(super) struct PreTranscriber {
    shared: Arc<Mutex<Shared>>,
    _stop: DropGuard,
}

impl PreTranscriber {
    /// Starts after `delay`, so a press that turns out to be typing or the command shortcut never reaches the engine.
    /// `None` when the recording has no live buffer, no detector is wired, or the speech engine is not local: a cloud
    /// engine is never sent the dictation in pieces.
    pub fn start(deps: StreamDeps, tap: Option<SampleTap>, delay: Duration, span: Span) -> Option<Self> {
        let tap = tap?;
        let detectors = deps.detectors.clone()?;
        if deps.cfg.asr.source != Source::Local {
            return None;
        }
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = CancellationToken::new();
        let (task_shared, stopped) = (shared.clone(), stop.clone());
        let recognize = async move {
            tokio::time::sleep(delay).await;
            run(deps, detectors, tap, &task_shared).await;
        };
        tokio::spawn(async move { stopped.run_until_cancelled(recognize).await }.instrument(span));
        Some(Self { shared, _stop: stop.drop_guard() })
    }

    /// Stops recognizing and hands over what was recognized, without waiting: a span still being recognized is
    /// dropped and its audio stays in the tail. `None` when recognition never started.
    pub fn finish(self) -> Option<Streamed> {
        let mut shared = lock(&self.shared);
        shared.closed = true;
        let started = shared.started.take()?;
        let failed = shared.failed;
        let segments = if failed { Vec::new() } else { std::mem::take(&mut shared.segments) };
        let pre = PreTranscript { segments };
        trace_log!(segments = pre.segments.len(), pre_samples = pre.cut(), failed, "recognition while recording ended");
        Some(Streamed { pre, wordbook: started.wordbook, asr: started.asr, language: started.language })
    }
}

/// Why recognition cannot start now: it never loads a model, and never competes with a meeting for the engine.
fn unavailable(deps: &StreamDeps) -> Option<&'static str> {
    if deps.engines.transcriber_status(&deps.cfg) != Some(EngineStatus::Running) {
        return Some("the local speech model is not running");
    }
    if deps.meeting.as_ref().is_some_and(|meeting| meeting.borrow().state != SessionState::Idle) {
        return Some("a meeting transcription is using the speech engine");
    }
    None
}

type Recognizing = Pin<Box<dyn Future<Output = (Range<usize>, ProviderResult<Transcript>)> + Send>>;

/// The detector and where it is in the recording; moved to the blocking pool for every block it is fed.
struct Listener {
    tracker: CutTracker,
    detector: Box<dyn VoiceDetector>,
}

async fn run(deps: StreamDeps, detectors: Arc<dyn VoiceDetectors>, tap: SampleTap, shared: &Mutex<Shared>) {
    let blocked = |deps: &StreamDeps| {
        let reason = unavailable(deps);
        if let Some(reason) = reason {
            trace_log!(reason, "spans are not recognized while recording");
        }
        reason.is_some()
    };
    // Checked before the wordbook is read, so a dictation that cannot use it costs no read, and again right before
    // the engine is asked for, with nothing awaited in between: asking for a local engine that is not running loads
    // its model.
    if blocked(&deps) {
        return;
    }
    let wordbook = super::actor::load_wordbook(deps.store.clone()).await;
    let terms = Arc::new(wordbook_terms(&wordbook));
    if blocked(&deps) {
        return;
    }
    let asr = match deps.engines.transcriber(&deps.cfg).await {
        Ok(asr) => asr,
        Err(error) => {
            trace_log!(kind = ?error.kind, "spans are not recognized while recording, no speech engine");
            return;
        }
    };
    let detector = match tokio::task::spawn_blocking(move || detectors.create()).await {
        Ok(Ok(detector)) => detector,
        Ok(Err(error)) => {
            trace_log!(%error, "spans are not recognized while recording, no voice detector");
            return;
        }
        Err(_) => return,
    };
    let language = deps.cfg.general.preferred_language.code().map(str::to_owned);
    {
        let mut shared = lock(shared);
        if shared.closed {
            return;
        }
        let asr = Models::new(&deps.cfg.asr, &deps.cfg.text_model).asr;
        shared.started = Some(Started { wordbook, asr, language: language.clone() });
    }
    trace_log!(hotwords = terms.len(), "spans are recognized while recording");

    let mut listener = Some(Listener { tracker: CutTracker::default(), detector });
    let mut spans: VecDeque<Range<usize>> = VecDeque::new();
    let mut recognizing: Option<Recognizing> = None;
    let mut poll = tokio::time::interval(POLL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        // One span at a time, in order, so each one starts where the last one kept ended.
        if recognizing.is_none()
            && let Some(span) = spans.pop_front()
        {
            let Some(samples) = tap.read(span.clone()) else { return };
            let (asr, terms, language) = (asr.clone(), terms.clone(), language.clone());
            recognizing = Some(Box::pin(async move {
                let clip = AudioClip::new(samples);
                let request = AsrRequest { clip: &clip, language: language.as_deref(), hotwords: &terms };
                let result = asr.transcribe(&request).await;
                (span, result)
            }));
        }
        let pending = async {
            match recognizing.as_mut() {
                Some(recognition) => recognition.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = poll.tick() => {
                let Some(mut fed) = listener.take() else { return };
                let block = tap.read_from(fed.tracker.fed);
                let detected = tokio::task::spawn_blocking(move || {
                    let span = fed.tracker.feed(&block, fed.detector.as_mut());
                    (fed, span)
                });
                let Ok((fed, span)) = detected.await else { return };
                listener = Some(fed);
                spans.extend(span);
            }
            (span, result) = pending => {
                recognizing = None;
                if !commit(shared, span, result) {
                    return;
                }
            }
        }
    }
}

/// Keeps a recognized span; `false` stops the recognition. A span the engine heard nothing in holds speech the
/// detector found, so it counts as a failure and the dictation is recognized whole.
fn commit(shared: &Mutex<Shared>, span: Range<usize>, result: ProviderResult<Transcript>) -> bool {
    let mut shared = lock(shared);
    if shared.closed {
        return false;
    }
    debug_assert_eq!(span.start, shared.segments.last().map_or(0, |segment| segment.end));
    match result {
        Ok(transcript) if !transcript.text.trim().is_empty() => {
            trace_log!(span_samples = span.len(), "span recognized while recording");
            let text = transcript.text.trim().to_owned();
            shared.segments.push(PreSegment { end: span.end, text, language: transcript.language });
            true
        }
        result => {
            let kind = result.err().map(|error| error.kind);
            trace_log!(span_samples = span.len(), kind = ?kind, "span not recognized, the dictation is recognized whole");
            shared.failed = true;
            false
        }
    }
}

/// Decides where a recording can be cut, from the detector's view of where speech ended and the level of the audio.
#[derive(Default)]
struct CutTracker {
    /// Samples fed so far.
    fed: usize,
    /// Where the next span starts.
    cut: usize,
    /// Where the latest utterance ended, while no speech has started since.
    pause_from: Option<usize>,
    /// Whether the detector heard speech since the last cut: a stretch without it is never forced into a span.
    heard: bool,
    /// The mean square of every whole frame fed.
    frames: Vec<f32>,
    partial: Vec<f32>,
}

impl CutTracker {
    /// Feeds the next samples of the recording; returns the span a new cut ends.
    fn feed(&mut self, samples: &[f32], detector: &mut dyn VoiceDetector) -> Option<Range<usize>> {
        detector.accept(samples);
        self.fed += samples.len();
        self.measure(samples);
        // Only where an utterance ended is used; its samples are not.
        while let Some(speech) = detector.pop() {
            self.pause_from = Some(speech.start_sample as usize + speech.samples.len());
            self.heard = true;
        }
        if detector.speaking() {
            self.pause_from = None;
            self.heard = true;
        }
        let cut = self.pause_cut().or_else(|| self.forced_cut())?;
        let span = self.cut..cut;
        self.cut = cut;
        self.pause_from = None;
        self.heard = false;
        Some(span)
    }

    fn measure(&mut self, samples: &[f32]) {
        self.partial.extend_from_slice(samples);
        let whole = self.partial.len() / FRAME * FRAME;
        let levels = self.partial[..whole].chunks(FRAME).map(|frame| frame.iter().map(|s| s * s).sum::<f32>());
        self.frames.extend(levels.map(|energy| energy / FRAME as f32));
        self.partial.drain(..whole);
    }

    /// Inside a pause of at least [`MIN_PAUSE`]: half way into what has been heard of it, at most [`MAX_CUT_PAD`].
    fn pause_cut(&self) -> Option<usize> {
        let end = self.pause_from?.max(self.cut);
        let pause = self.fed.checked_sub(end)?;
        let cut = end + (pause / 2).min(MAX_CUT_PAD);
        (pause >= MIN_PAUSE && cut - self.cut >= MIN_SPAN).then_some(cut)
    }

    /// Speech without a pause for [`MAX_SPAN`]: in the middle of the quietest frame shortly before the newest audio,
    /// where a word boundary is likeliest.
    fn forced_cut(&self) -> Option<usize> {
        if !self.heard || self.fed - self.cut < MAX_SPAN {
            return None;
        }
        let from = (self.fed - FORCED_WINDOW).max(self.cut + MIN_SPAN);
        let to = (self.fed - FORCED_GUARD).min(self.frames.len() * FRAME);
        let quietest = (from.div_ceil(FRAME)..to / FRAME).min_by(|a, b| self.frames[*a].total_cmp(&self.frames[*b]))?;
        Some(quietest * FRAME + FRAME / 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcription::EnergyDetectors;

    fn speech(secs: f32) -> Vec<f32> {
        (0..(secs * RATE as f32) as usize).map(|i| (i as f32 * 0.05).sin() * 0.3).collect()
    }

    fn silence(secs: f32) -> Vec<f32> {
        vec![0.0; (secs * RATE as f32) as usize]
    }

    /// Feeds `audio` in 100 ms blocks, as the recognition polls it, and returns every span cut.
    fn cuts(audio: &[f32]) -> Vec<Range<usize>> {
        let mut detector = EnergyDetectors.create().unwrap();
        let mut tracker = CutTracker::default();
        audio.chunks(RATE / 10).filter_map(|block| tracker.feed(block, detector.as_mut())).collect()
    }

    #[test]
    fn a_pause_after_four_seconds_of_speech_cuts_inside_the_pause() {
        let audio = [speech(5.0), silence(1.5), speech(5.0), silence(1.5), speech(1.0)].concat();
        let spans = cuts(&audio);
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert_eq!(spans[0].start, 0);
        assert_eq!(spans[0].end, spans[1].start, "spans run back to back");
        for (span, speech_end) in spans.iter().zip([5 * RATE, 23 * RATE / 2]) {
            let into_pause = span.end - speech_end;
            assert!((MIN_PAUSE / 2..=MAX_CUT_PAD).contains(&into_pause), "cut {into_pause} samples into the pause");
        }
    }

    #[test]
    fn short_speech_and_short_pauses_are_not_cut() {
        let short = [speech(2.0), silence(1.0), speech(0.5), silence(0.6)].concat();
        assert!(cuts(&short).is_empty(), "under four seconds up to the last pause");
        let breaths = (0..4).flat_map(|_| [speech(3.0), silence(0.2)].concat()).collect::<Vec<_>>();
        assert!(cuts(&breaths).is_empty(), "pauses shorter than half a second");
    }

    #[test]
    fn a_short_span_waits_for_a_later_pause() {
        let audio = [speech(2.0), silence(0.8), speech(3.0), silence(1.0)].concat();
        let spans = cuts(&audio);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].start, 0);
        assert!(spans[0].end > 5 * RATE + RATE * 8 / 10, "the first pause is inside the span");
    }

    #[test]
    fn speech_without_a_pause_is_cut_at_its_quietest_moment() {
        // Loud speech with one quieter dip, inside the window a forced cut looks in.
        let mut audio = speech(19.0);
        audio.extend(speech(0.4).iter().map(|s| s * 0.1));
        audio.extend(speech(1.5));
        let spans = cuts(&audio);
        assert_eq!(spans.len(), 1, "{spans:?}");
        let dip = 19 * RATE..19 * RATE + 4 * RATE / 10;
        assert!(dip.contains(&spans[0].end), "cut at {}, the dip is {dip:?}", spans[0].end);
    }

    #[test]
    fn a_long_silence_is_never_forced_into_a_span() {
        assert!(cuts(&silence(30.0)).is_empty());
        let spans = cuts(&[speech(5.0), silence(30.0)].concat());
        assert_eq!(spans.len(), 1, "only the speech before the silence: {spans:?}");
    }
}
