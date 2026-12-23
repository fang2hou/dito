//! The one task that runs speech recognition for a session. Finished utterances come first and in order; the
//! utterance still going on is recognized only while nothing finished waits, newest audio only, and a partial in
//! progress is cancelled the moment a finished utterance arrives, so the partial text never delays the final one.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::Speaker;
use super::engines::CurrentEngines;
use super::wordbook::SessionWordbook;
use crate::audio::AudioClip;
use crate::config::Config;
use crate::error::{ErrorKind, ProviderResult};
use crate::i18n::Lang;
use crate::provider::{AsrRequest, Transcriber};

pub(super) struct Utterance {
    pub speaker: Speaker,
    pub seq: u64,
    pub start_ms: u64,
    pub end_ms: u64,
    pub samples: Vec<f32>,
}

pub(super) enum Job {
    Final(Utterance),
    /// The utterance `seq` so far.
    Partial {
        speaker: Speaker,
        seq: u64,
        start_ms: u64,
        samples: Vec<f32>,
    },
}

pub(super) enum Recognized {
    /// `text` is `None` for an utterance with nothing recognizable or a failed recognition. `lang` is the language
    /// the engine reported, which the paragraph's spoken forms are matched in.
    Final {
        speaker: Speaker,
        seq: u64,
        start_ms: u64,
        end_ms: u64,
        text: Option<String>,
        lang: Option<Lang>,
    },
    Partial {
        speaker: Speaker,
        seq: u64,
        start_ms: u64,
        text: String,
    },
    /// Recognition of a finished utterance failed; the session goes on.
    Failed(String),
}

pub(super) struct Recognizer {
    pub engines: Arc<CurrentEngines>,
    /// Its terms are passed to ASR as hotwords, and its spoken forms written as the terms.
    pub wordbook: Arc<SessionWordbook>,
}

/// The longest a second recognition holds up the speech after it. The load of its model does not count, because that
/// speech waits for the same load.
const RETRY_LIMIT: Duration = Duration::from_secs(60);

type Heard = Option<(String, Option<Lang>)>;

struct Partial {
    speaker: Speaker,
    seq: u64,
    start_ms: u64,
    samples: Vec<f32>,
}

impl Recognizer {
    /// Runs until `jobs` closes and every finished utterance has been recognized. Partial audio left at that point is
    /// dropped: the session is finishing and only final text counts.
    pub async fn run(self, mut jobs: mpsc::UnboundedReceiver<Job>, out: mpsc::UnboundedSender<Recognized>) {
        let mut finals: VecDeque<Utterance> = VecDeque::new();
        // The newest audio per speaker, oldest request first so neither speaker starves.
        let mut partials: VecDeque<Partial> = VecDeque::new();
        let mut open = true;
        // Off from a failed utterance to the next good one, so an outage holds up what follows it by one retry.
        let mut retry = true;
        loop {
            while open {
                match jobs.try_recv() {
                    Ok(job) => queue(job, &mut finals, &mut partials),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => open = false,
                }
            }
            if let Some(u) = finals.pop_front() {
                let started = Instant::now();
                let (speaker, seq, start_ms, end_ms) = (u.speaker, u.seq, u.start_ms, u.end_ms);
                let secs = u.samples.len() as f32 / crate::audio::SAMPLE_RATE as f32;
                let heard = self.recognize(&AudioClip::new(u.samples), retry).await;
                retry = heard.is_ok();
                let (text, lang) = match heard {
                    Ok(Some((text, lang))) => (Some(text), lang),
                    Ok(None) => (None, None),
                    Err(e) => {
                        tracing::warn!("transcription of an utterance failed: {e}");
                        let _ = out.send(Recognized::Failed(e.to_string()));
                        (None, None)
                    }
                };
                tracing::debug!("final {speaker:?}#{seq} ({secs:.1} s of audio) in {:?}", started.elapsed());
                let _ = out.send(Recognized::Final { speaker, seq, start_ms, end_ms, text, lang });
                continue;
            }
            if !open {
                return;
            }
            let Some(p) = partials.pop_front() else {
                match jobs.recv().await {
                    Some(job) => queue(job, &mut finals, &mut partials),
                    None => open = false,
                }
                continue;
            };
            let (speaker, seq, start_ms) = (p.speaker, p.seq, p.start_ms);
            let started = Instant::now();
            let clip = AudioClip::new(p.samples);
            let work = self.recognize_partial(&clip);
            tokio::pin!(work);
            // Dropping `work` cancels the recognition at its next token.
            let text = loop {
                tokio::select! {
                    text = &mut work => break text,
                    job = jobs.recv() => match job {
                        Some(Job::Final(u)) => {
                            queue(Job::Final(u), &mut finals, &mut partials);
                            tracing::debug!("partial {speaker:?}#{seq} cancelled for a final");
                            break None;
                        }
                        Some(job) => queue(job, &mut finals, &mut partials),
                        None => {
                            open = false;
                            break None;
                        }
                    },
                }
            };
            if let Some(text) = text {
                tracing::debug!("partial {speaker:?}#{seq} in {:?}", started.elapsed());
                let _ = out.send(Recognized::Partial { speaker, seq, start_ms, text });
            }
        }
    }

    /// A failed recognition runs once more with the same samples when `retry` is set. An engine that cannot be had is
    /// not asked for again: the user may just have stopped its load.
    async fn recognize(&self, clip: &AudioClip, retry: bool) -> ProviderResult<Heard> {
        let (cfg, asr) = self.engines.transcriber().await;
        let error = match self.transcribe(asr?.as_ref(), &cfg, clip).await {
            Err(error) if retry => error,
            result => return result,
        };
        tracing::warn!("recognizing an utterance again after: {error}");
        let (cfg, asr) = self.engines.transcriber().await;
        let asr = asr?;
        let again = self.transcribe(asr.as_ref(), &cfg, clip);
        tokio::time::timeout(RETRY_LIMIT, again).await.unwrap_or(Err(error))
    }

    /// Nothing while the engine is not ready: words that are only shown never load a model, which would bring back
    /// one the user just stopped every second.
    async fn recognize_partial(&self, clip: &AudioClip) -> Option<String> {
        let (cfg, asr) = self.engines.ready_transcriber().await?;
        let (text, _) = self.transcribe(asr.as_ref(), &cfg, clip).await.ok()??;
        Some(text)
    }

    /// The text of the utterance with each spoken form written as its term, and the language it was matched in.
    async fn transcribe(&self, asr: &dyn Transcriber, cfg: &Config, clip: &AudioClip) -> ProviderResult<Heard> {
        let wordbook = self.wordbook.current();
        let language = cfg.general.preferred_language.code();
        match asr.transcribe(&AsrRequest { clip, language, hotwords: &wordbook.hotwords }).await {
            Ok(t) => {
                let raw = t.text.trim();
                let lang = crate::pipeline::spoken_forms_lang(t.language.as_deref(), raw);
                let text = wordbook.forms.apply_for_lang(raw, lang).into_owned();
                Ok(Some((text, lang)).filter(|(text, _)| !text.is_empty()))
            }
            Err(e) if e.kind == ErrorKind::NoSpeech => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// A finished utterance makes its speaker's waiting partial audio stale; newer partial audio replaces older.
fn queue(job: Job, finals: &mut VecDeque<Utterance>, partials: &mut VecDeque<Partial>) {
    match job {
        Job::Final(u) => {
            partials.retain(|p| !(p.speaker == u.speaker && p.seq <= u.seq));
            finals.push_back(u);
        }
        Job::Partial { speaker, seq, start_ms, samples } => {
            if finals.iter().any(|u| u.speaker == speaker && u.seq >= seq) {
                return;
            }
            match partials.iter_mut().find(|p| p.speaker == speaker) {
                Some(p) => *p = Partial { speaker, seq, start_ms, samples },
                None => partials.push_back(Partial { speaker, seq, start_ms, samples }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use super::super::engines::tests::{StubModels, current};
    use super::*;
    use crate::error::ProviderError;
    use crate::health::EngineStatus;
    use crate::provider::Transcript;
    use crate::store::Store;

    /// What one call does: names the clip by its length, fails, or never answers.
    #[derive(Clone, Copy)]
    enum Answer {
        Hears,
        Fails,
        Hangs,
    }

    struct Scripted {
        answers: Mutex<VecDeque<Answer>>,
        lengths: Mutex<Vec<usize>>,
    }

    #[async_trait::async_trait]
    impl Transcriber for Scripted {
        async fn transcribe(&self, request: &AsrRequest<'_>) -> ProviderResult<Transcript> {
            let length = request.clip.samples.len();
            self.lengths.lock().unwrap().push(length);
            let answer = self.answers.lock().unwrap().pop_front().unwrap_or(Answer::Hears);
            match answer {
                Answer::Hears => Ok(Transcript { text: length.to_string(), language: None }),
                Answer::Fails => Err(ProviderError::new(ErrorKind::Timeout, "no answer")),
                Answer::Hangs => std::future::pending().await,
            }
        }
    }

    fn scripted(answers: &[Answer]) -> Arc<Scripted> {
        Arc::new(Scripted { answers: Mutex::new(answers.iter().copied().collect()), lengths: Mutex::default() })
    }

    fn wordbook() -> Arc<SessionWordbook> {
        Arc::new(SessionWordbook::load(Arc::new(Store::open_in_memory().unwrap()), false))
    }

    /// Utterance `seq`, which is as many samples long as its number.
    fn utterance(seq: u64) -> Job {
        Job::Final(Utterance { speaker: Speaker::Me, seq, start_ms: 0, end_ms: 1, samples: vec![0.1; seq as usize] })
    }

    /// Recognizes utterances `1..=count` and returns the text of each in the order they came out, and the failures.
    async fn recognize(asr: Arc<Scripted>, count: u64) -> (Vec<(u64, Option<String>)>, usize) {
        recognize_with(Arc::new(StubModels { asr, ..StubModels::default() }), count).await
    }

    async fn recognize_with(models: Arc<StubModels>, count: u64) -> (Vec<(u64, Option<String>)>, usize) {
        let (engines, _dir) = current(models);
        let (jobs, job_rx) = mpsc::unbounded_channel();
        let (out, mut texts) = mpsc::unbounded_channel();
        for seq in 1..=count {
            jobs.send(utterance(seq)).ok().unwrap();
        }
        drop(jobs);
        Recognizer { engines, wordbook: wordbook() }.run(job_rx, out).await;
        let (mut finals, mut failures) = (Vec::new(), 0);
        while let Some(text) = texts.recv().await {
            match text {
                Recognized::Final { seq, text, .. } => finals.push((seq, text)),
                Recognized::Failed(_) => failures += 1,
                Recognized::Partial { .. } => unreachable!("no partial audio was sent"),
            }
        }
        (finals, failures)
    }

    #[tokio::test]
    async fn a_failed_utterance_runs_once_more_in_its_place_and_an_outage_costs_one_retry() {
        use Answer::{Fails, Hears};
        let asr = scripted(&[Fails, Hears, Fails, Fails, Fails, Hears, Fails, Hears]);
        let (finals, failures) = recognize(asr.clone(), 5).await;
        let text = |seq: u64| (seq, Some(seq.to_string()));
        assert_eq!(finals, [text(1), (2, None), (3, None), text(4), text(5)]);
        assert_eq!(failures, 2);
        assert_eq!(*asr.lengths.lock().unwrap(), [1, 1, 2, 2, 3, 4, 5, 5], "each retry hears the same samples");
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_that_never_answers_lets_the_next_utterance_through() {
        let started = tokio::time::Instant::now();
        let (finals, failures) = recognize(scripted(&[Answer::Fails, Answer::Hangs]), 2).await;
        assert_eq!((finals, failures), (vec![(1, None), (2, Some("2".into()))], 1));
        assert_eq!(started.elapsed().as_secs(), RETRY_LIMIT.as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_limit_of_a_retry_starts_after_its_model_was_loaded() {
        struct Crashing(std::sync::Weak<StubModels>, Arc<Scripted>);
        #[async_trait::async_trait]
        impl Transcriber for Crashing {
            async fn transcribe(&self, request: &AsrRequest<'_>) -> ProviderResult<Transcript> {
                let heard = self.1.transcribe(request).await;
                if heard.is_err() {
                    self.0.upgrade().unwrap().set("speech-a", EngineStatus::Failed("worker exited".into()));
                }
                heard
            }
        }
        let asr = scripted(&[Answer::Fails]);
        let models = Arc::new_cyclic(|models| StubModels {
            asr: Arc::new(Crashing(models.clone(), asr.clone())),
            load_time: RETRY_LIMIT * 2,
            ..StubModels::default()
        });
        models.set("speech-a", EngineStatus::Running);
        let (finals, _) = recognize_with(models.clone(), 2).await;
        assert_eq!(finals, [(1, Some("1".into())), (2, Some("2".into()))]);
        assert_eq!(models.loads().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stopped_model_is_loaded_by_finished_speech_only_and_once_for_each_stop() {
        let models = Arc::new(StubModels { asr: scripted(&[]), ..StubModels::default() });
        models.refuse.store(1, Ordering::SeqCst);
        let (engines, _dir) = current(models.clone());
        let (jobs, job_rx) = mpsc::unbounded_channel();
        let (out, mut texts) = mpsc::unbounded_channel();
        tokio::spawn(Recognizer { engines, wordbook: wordbook() }.run(job_rx, out));
        let partial = |seq| Job::Partial { speaker: Speaker::Me, seq, start_ms: 0, samples: vec![0.1; 9] };

        jobs.send(partial(1)).ok().unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(models.loads().is_empty(), "words that are only shown load nothing");

        jobs.send(utterance(1)).ok().unwrap();
        assert!(matches!(texts.recv().await, Some(Recognized::Failed(_))));
        assert!(matches!(texts.recv().await, Some(Recognized::Final { seq: 1, text: None, .. })));
        jobs.send(utterance(2)).ok().unwrap();
        assert!(matches!(texts.recv().await, Some(Recognized::Failed(_))));
        assert!(matches!(texts.recv().await, Some(Recognized::Final { seq: 2, text: None, .. })));
        assert_eq!(models.loads().len(), 1, "a load that failed is not repeated for every utterance");
        models.set("speech-a", EngineStatus::Running);
        jobs.send(partial(3)).ok().unwrap();
        assert!(matches!(texts.recv().await, Some(Recognized::Partial { seq: 3, .. })), "shown while it runs");
        jobs.send(utterance(3)).ok().unwrap();
        assert!(matches!(texts.recv().await, Some(Recognized::Final { seq: 3, text: Some(_), .. })));

        models.set("speech-a", EngineStatus::Stopped);
        jobs.send(utterance(4)).ok().unwrap();
        assert!(matches!(texts.recv().await, Some(Recognized::Final { seq: 4, text: Some(_), .. })));
        assert_eq!(models.loads().len(), 2, "one Stop is answered by one load");
    }
}
