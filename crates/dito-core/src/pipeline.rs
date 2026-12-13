//! Transcribe, then polish, for one recorded clip; recording and delivery belong to the controller.

use std::borrow::Cow;
use std::time::Instant;

pub use tokio_util::sync::CancellationToken;

use crate::audio::{AudioClip, MIN_CLIP_MS};
use crate::config::{Config, EngineLabels, Source};
use crate::error::{ErrorKind, ProviderError, ProviderResult};
use crate::factory::Engines;
use crate::health::EngineStatus;
use crate::i18n::Lang;
use crate::polish_tier::{PolishTier, select_tier};
use crate::prompts::{
    AppTarget, FENCE, PolishPrompt, PromptInput, Prompts, SCAFFOLD_MARKERS, build_prompt, detect_lang,
};
use crate::provider::{AsrRequest, TextModel, TextRequest, Transcript};
use crate::spoken_forms;
use crate::store::{WordbookEntry, wordbook_terms};
use crate::surrounding::Surrounding;
use crate::trace_log;
use crate::transcript::join_chunks;

mod echo;

pub(crate) use echo::detect_context_echo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelinePhase {
    Transcribing,
    Polishing { input_chars: usize, started: Instant },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub raw: String,
    /// `None` when polishing is off or failed (the raw text is then what gets delivered).
    pub polished: Option<String>,
    pub polish_error: Option<ProviderError>,
    pub lang: Lang,
    pub asr_ms: u64,
    /// How much audio the recognition timed by `asr_ms` covered: the whole clip, or only its tail when the rest was
    /// recognized while it was recorded.
    pub asr_audio_ms: u64,
    /// The time of the model whose result counts: with tiered polish, the target's when it polished, else the text
    /// model's alone, so a target that failed first adds nothing to the text model's estimates.
    pub polish_ms: u64,
    /// The engine label of the tiered polish target when it wrote `polished`; `None` when the text model did, or
    /// nothing was polished.
    pub secondary_label: Option<String>,
}

impl Output {
    pub fn text(&self) -> &str {
        self.polished.as_deref().unwrap_or(&self.raw)
    }

    /// `configured`, the labels of the settings the run used, naming the engine that actually polished.
    pub fn engine_labels(&self, configured: EngineLabels) -> EngineLabels {
        match &self.secondary_label {
            Some(secondary) => EngineLabels { polish: Some(secondary.clone()), ..configured },
            None => configured,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("pipeline cancelled")]
    Cancelled,
    #[error(transparent)]
    Failed(ProviderError),
}

pub struct PipelineJob<'a> {
    pub clip: &'a AudioClip,
    pub target: AppTarget,
    /// The wordbook as stored: its terms go to ASR as hotwords and, when enabled, to polish, and every transcript
    /// has each spoken form written as its term.
    pub wordbook: &'a [WordbookEntry],
    /// Spans at the start of `clip` already recognized while it was recorded. `None` (a retry, a history entry, a
    /// dictation without them) recognizes the whole clip.
    pub pre: Option<&'a PreTranscript>,
    /// The text around the cursor when the dictation started, uncut. Polish gets it, within a budget, as reference
    /// only; a retry and a history entry polished again have none.
    pub context: Option<Surrounding>,
    /// The bundle id of the app the dictation is for, which tiered polish matches; empty when unknown.
    pub bundle_id: &'a str,
}

/// The text of contiguous spans at the start of a clip, recognized while the clip was still being recorded. The
/// spans run from the first sample without a gap: segment `i` covers the samples from the end of segment `i - 1` up
/// to its own `end`, so the clip from [`Self::cut`] on is all that is left to recognize.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PreTranscript {
    pub segments: Vec<PreSegment>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreSegment {
    /// The sample the span ends before.
    pub end: usize,
    pub text: String,
    /// The language the engine reported for the span.
    pub language: Option<String>,
}

impl PreTranscript {
    /// Where the recognized spans end.
    pub fn cut(&self) -> usize {
        self.segments.last().map_or(0, |segment| segment.end)
    }
}

pub(crate) async fn or_cancel<T>(cancel: &CancellationToken, fut: impl Future<Output = T>) -> Result<T, PipelineError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(PipelineError::Cancelled),
        v = fut => Ok(v),
    }
}

/// A polish failure never loses the transcript.
pub async fn run(
    engines: &dyn Engines,
    cfg: &Config,
    job: &PipelineJob<'_>,
    on_phase: &(dyn Fn(PipelinePhase) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<Output, PipelineError> {
    reject_silent(job.clip)?;
    on_phase(PipelinePhase::Transcribing);
    let (mut out, spoken_lang) = match job.pre.filter(|pre| !pre.segments.is_empty()) {
        // The spans were cut in the live buffer; a clip whose lead-in was trimmed (Bluetooth) starts later than it.
        Some(pre) => match job.clip.live_to_trimmed_offset(pre.cut()) {
            Some(cut) => transcribe_rest(engines, cfg, job.clip, job.wordbook, pre, cut, cancel).await?,
            None => {
                trace_log!(
                    pre_samples = pre.cut(),
                    lead_trimmed = job.clip.lead_trimmed(),
                    clip_samples = job.clip.samples.len(),
                    "the spans do not map onto the recording, the dictation is recognized whole"
                );
                transcribe(engines, cfg, job.clip, job.wordbook, cancel).await?
            }
        },
        None => transcribe(engines, cfg, job.clip, job.wordbook, cancel).await?,
    };
    polish(engines, cfg, job, spoken_lang, on_phase, cancel, &mut out).await?;
    Ok(out)
}

/// The ASR stage alone, with the same silence gate: command mode reads an instruction exactly as it was said.
pub async fn transcribe_clip(
    engines: &dyn Engines,
    cfg: &Config,
    clip: &AudioClip,
    wordbook: &[WordbookEntry],
    cancel: &CancellationToken,
) -> Result<Output, PipelineError> {
    reject_silent(clip)?;
    Ok(transcribe(engines, cfg, clip, wordbook, cancel).await?.0)
}

fn reject_silent(clip: &AudioClip) -> Result<(), PipelineError> {
    if !clip.is_effectively_silent() {
        return Ok(());
    }
    trace_log!(
        duration_ms = clip.duration_ms(),
        rms = %format!("{:.4}", clip.rms()),
        peak = %format!("{:.4}", clip.peak()),
        "clip rejected as silent"
    );
    Err(PipelineError::Failed(ProviderError::new(ErrorKind::NoSpeech, "silent or too short")))
}

/// One request to the configured speech engine. The outer error is a cancellation, the inner one the engine's.
async fn recognize(
    engines: &dyn Engines,
    cfg: &Config,
    clip: &AudioClip,
    wordbook: &[WordbookEntry],
    cancel: &CancellationToken,
) -> Result<ProviderResult<Transcript>, PipelineError> {
    let started = Instant::now();
    let asr = match or_cancel(cancel, engines.transcriber(cfg)).await? {
        Ok(asr) => asr,
        Err(error) => return Ok(Err(error)),
    };
    let language = cfg.general.preferred_language.code();
    let terms = wordbook_terms(wordbook);
    trace_log!(
        engine = %cfg.asr.label(),
        audio_ms = clip.duration_ms(),
        language = ?language,
        hotwords = terms.len(),
        "asr request"
    );
    let result = or_cancel(cancel, asr.transcribe(&AsrRequest { clip, language, hotwords: &terms })).await?;
    if let Err(error) = &result {
        trace_log!(elapsed_ms = started.elapsed().as_millis() as u64, %error, "asr failed");
    }
    Ok(result)
}

/// The ASR stage, returning its output with the language its spoken forms are matched in for the rest of the run
/// ([`spoken_forms_lang`]).
async fn transcribe(
    engines: &dyn Engines,
    cfg: &Config,
    clip: &AudioClip,
    wordbook: &[WordbookEntry],
    cancel: &CancellationToken,
) -> Result<(Output, Option<Lang>), PipelineError> {
    let started = Instant::now();
    let transcript = recognize(engines, cfg, clip, wordbook, cancel).await?.map_err(PipelineError::Failed)?;
    let asr_ms = started.elapsed().as_millis() as u64;
    trace_log!(asr_ms, detected = ?transcript.language, transcript = ?transcript.text, "asr transcript");
    finish_transcript(transcript.text, transcript.language.as_deref(), wordbook, asr_ms, clip.duration_ms())
}

/// The ASR stage for a clip whose first spans were recognized while it was recorded: only the tail after them is
/// recognized now, and the whole transcript is read as one. A tail the engine cannot recognize falls back to the
/// whole clip, so the spans recognized early never cost the user words (ADR-0003).
async fn transcribe_rest(
    engines: &dyn Engines,
    cfg: &Config,
    clip: &AudioClip,
    wordbook: &[WordbookEntry],
    pre: &PreTranscript,
    cut: usize,
    cancel: &CancellationToken,
) -> Result<(Output, Option<Lang>), PipelineError> {
    let started = Instant::now();
    let tail = AudioClip::new(clip.samples[cut..].to_vec());
    // Only a tail too short to hold a word is skipped. A quiet one is still sent: the whole clip would have reached
    // the engine with it, the louder spans before it keeping the clip above the silence gate (ADR-0003).
    let heard = if tail.duration_ms() < MIN_CLIP_MS {
        Ok(None)
    } else {
        match recognize(engines, cfg, &tail, wordbook, cancel).await? {
            Ok(transcript) => Ok(Some(transcript)),
            Err(error) if error.kind == ErrorKind::NoSpeech => Ok(None),
            Err(error) => Err(error),
        }
    };
    let tail_heard = match heard {
        Ok(heard) => heard,
        Err(error) => {
            trace_log!(
                segments = pre.segments.len(),
                pre_samples = cut,
                tail_samples = tail.samples.len(),
                kind = ?error.kind,
                fallback = true,
                "tail asr failed, the whole clip is recognized"
            );
            return transcribe(engines, cfg, clip, wordbook, cancel).await;
        }
    };
    let asr_ms = started.elapsed().as_millis() as u64;
    trace_log!(
        asr_ms,
        segments = pre.segments.len(),
        pre_samples = cut,
        tail_samples = tail.samples.len(),
        tail_recognized = tail_heard.is_some(),
        fallback = false,
        "asr joined the spans recognized while recording with the tail"
    );
    let mut parts: Vec<(&str, usize, Option<&str>)> = Vec::with_capacity(pre.segments.len() + 1);
    let mut start = 0;
    for segment in &pre.segments {
        parts.push((&segment.text, segment.end - start, segment.language.as_deref()));
        start = segment.end;
    }
    if let Some(transcript) = &tail_heard {
        parts.push((&transcript.text, tail.samples.len(), transcript.language.as_deref()));
    }
    let joined = join_chunks(parts.iter().map(|(text, ..)| *text));
    let reported = main_language(parts.iter().map(|&(_, samples, language)| (language, samples)));
    trace_log!(detected = ?reported, transcript = ?joined, "asr transcript");
    finish_transcript(joined, reported, wordbook, asr_ms, tail.duration_ms())
}

/// The polish rules follow the language ASR heard: a transcript of number words alone is English, and `24/7` is not.
/// A form scoped to a language needs the engine to have reported that language.
fn finish_transcript(
    raw: String,
    reported: Option<&str>,
    wordbook: &[WordbookEntry],
    asr_ms: u64,
    asr_audio_ms: u64,
) -> Result<(Output, Option<Lang>), PipelineError> {
    let lang = transcript_lang(reported, &raw);
    let spoken_lang = spoken_forms_lang(reported, &raw);
    let text = restore_written_forms(raw, wordbook, spoken_lang, "asr");
    if text.trim().is_empty() {
        return Err(PipelineError::Failed(ProviderError::new(ErrorKind::NoSpeech, "nothing was transcribed")));
    }
    let out = Output {
        raw: text,
        polished: None,
        polish_error: None,
        lang,
        asr_ms,
        asr_audio_ms,
        polish_ms: 0,
        secondary_label: None,
    };
    Ok((out, spoken_lang))
}

/// The language reported for the most audio, so a short span heard as another language does not decide for the
/// whole transcript. Spans without a reported language do not vote.
fn main_language<'a>(spans: impl Iterator<Item = (Option<&'a str>, usize)>) -> Option<&'a str> {
    let mut votes: Vec<(String, &str, usize)> = Vec::new();
    for (language, samples) in spans {
        let Some(language) = language.map(str::trim).filter(|code| !code.is_empty()) else { continue };
        let key = language.to_ascii_lowercase();
        match votes.iter_mut().find(|(seen, ..)| *seen == key) {
            Some((_, _, total)) => *total += samples,
            None => votes.push((key, language, samples)),
        }
    }
    // The earliest language wins a tie.
    votes.iter().rev().max_by_key(|(.., total)| *total).map(|(_, language, _)| *language)
}

/// Leaves `out` untouched when polishing is off. `spoken_lang` is the language the engine reported for the
/// transcript, which the polished text is restored in again.
async fn polish(
    engines: &dyn Engines,
    cfg: &Config,
    job: &PipelineJob<'_>,
    spoken_lang: Option<Lang>,
    on_phase: &(dyn Fn(PipelinePhase) + Send + Sync),
    cancel: &CancellationToken,
    out: &mut Output,
) -> Result<(), PipelineError> {
    if !cfg.polish.enabled {
        trace_log!("polish skipped, it is switched off");
        return Ok(());
    }

    let started = Instant::now();
    let input_chars = out.raw.chars().count();
    on_phase(PipelinePhase::Polishing { input_chars, started });
    let terms = wordbook_terms(job.wordbook);
    let context = job.context.as_ref().and_then(|context| context.fit_dictation(&out.raw));
    if let Some(read) = &job.context {
        trace_log!(read_chars = read.chars(), sent_chars = context.as_ref().map(Surrounding::chars), "cursor context");
    }
    let prompt_with = |context| {
        build_prompt(&PromptInput {
            prompts: &cfg.prompts,
            target: job.target.clone(),
            text: &out.raw,
            wordbook: polish_wordbook(cfg, &terms),
            lang: out.lang,
            context,
        })
    };
    let plain = prompt_with(None);
    let with_context = context.as_ref().map(|context| prompt_with(Some(context)));
    let plain_request = text_request(&plain);
    let first = match (&with_context, &context) {
        (Some(prompt), Some(context)) => {
            FirstAttempt { request: text_request(prompt), guard: Some(EchoGuard { transcript: &out.raw, context }) }
        }
        _ => FirstAttempt { request: text_request(&plain), guard: None },
    };
    let tier = select_tier(&cfg.polish.escalation, cfg.primary_text_model().as_ref(), input_chars, job.bundle_id);
    // The target gets the context and its guard like the text model would. An output it got wrong with the context
    // sends the text model the request without it, so an echo costs two calls at most.
    let first = match secondary_polish(engines, cfg, tier, cancel, &first).await? {
        Secondary::Polished { text, label } => {
            out.polished = Some(restore_written_forms(text, job.wordbook, spoken_lang, "polish"));
            out.secondary_label = Some(label);
            out.polish_ms = started.elapsed().as_millis() as u64;
            return Ok(());
        }
        Secondary::Declined => first,
        Secondary::RejectedWithContext => FirstAttempt { request: text_request(&plain), guard: None },
    };
    let primary_started = Instant::now();
    let resolved = resolve_polish_model(engines, cfg, cancel).await?;
    let result = attempt_polish(engines, cfg, cancel, resolved, &first, &plain_request, "polish").await?;
    match result {
        Ok(Some(text)) => out.polished = Some(restore_written_forms(text, job.wordbook, spoken_lang, "polish")),
        Ok(None) => {}
        Err(error) => out.polish_error = Some(error),
    }
    out.polish_ms = primary_started.elapsed().as_millis() as u64;
    Ok(())
}

fn text_request(prompt: &PolishPrompt) -> TextRequest<'_> {
    TextRequest { system: &prompt.system, examples: prompt.examples, text: &prompt.user }
}

/// How the one attempt with the tiered polish target went.
enum Secondary {
    /// The target's text, and its engine label.
    Polished { text: String, label: String },
    /// The text model polishes as it would without tiered polish.
    Declined,
    /// The target's output went wrong with the cursor context: the text model polishes without it.
    RejectedWithContext,
}

/// One attempt with the tiered polish target. Anything but [`Secondary::Polished`] hands the run to the text
/// model: the run stays on the primary tier, the target is gone, a local target is not running (loading a second
/// model mid-dictation is not for a run to decide, ADR-0002), or the target fails. Only cancellation ends the run
/// here. The trace names the tier, the reason and the error kind, never the text (ADR-0008).
async fn secondary_polish(
    engines: &dyn Engines,
    cfg: &Config,
    tier: PolishTier,
    cancel: &CancellationToken,
    first: &FirstAttempt<'_>,
) -> Result<Secondary, PipelineError> {
    let PolishTier::Secondary { reason } = tier else { return Ok(Secondary::Declined) };
    let Some(engine) = cfg.escalation_engine() else {
        trace_log!(?reason, "secondary polish skipped, its target no longer exists");
        return Ok(Secondary::Declined);
    };
    if engine.source == Source::Local {
        let status = engines.text_model_status_for(&engine);
        if status != Some(EngineStatus::Running) {
            trace_log!(?reason, engine_status = ?status, "secondary polish skipped, its local model is not running");
            return Ok(Secondary::Declined);
        }
    }
    let label = engine.label();
    trace_log!(?reason, engine = %label, "secondary polish started");
    let started = Instant::now();
    let elapsed_ms = || started.elapsed().as_millis() as u64;
    let model = match or_cancel(cancel, engines.escalation_text_model(&engine)).await? {
        Ok(model) => model,
        Err(error) => {
            trace_log!(
                ?reason,
                error = ?error.kind,
                elapsed_ms = elapsed_ms(),
                "secondary polish unavailable, the text model polishes"
            );
            return Ok(Secondary::Declined);
        }
    };
    match guarded_attempt(cancel, model.as_ref(), first, "secondary polish").await? {
        Ok(text) => {
            trace_log!(?reason, elapsed_ms = elapsed_ms(), "secondary polish finished");
            Ok(Secondary::Polished { text, label })
        }
        Err(error) if first.guard.is_some() && error.kind == ErrorKind::BadResponse => {
            trace_log!(
                ?reason,
                error = ?error.kind,
                elapsed_ms = elapsed_ms(),
                "secondary polish output rejected with cursor context, the text model polishes without it"
            );
            Ok(Secondary::RejectedWithContext)
        }
        Err(error) => {
            trace_log!(
                ?reason,
                error = ?error.kind,
                elapsed_ms = elapsed_ms(),
                "secondary polish failed, the text model polishes"
            );
            Ok(Secondary::Declined)
        }
    }
}

/// Writes each wordbook term as the term where the text spells it as it sounds or says one of its spoken forms. A
/// hotword is only a hint to ASR and a style rule may spell `1on1` out again, so the transcript and the polished text
/// both go through here, whether or not the wordbook is given to polish. A form scoped to a language is written only
/// when the engine reported the transcript in that language.
pub(crate) fn restore_written_forms(
    text: String,
    wordbook: &[WordbookEntry],
    lang: Option<Lang>,
    stage: &'static str,
) -> String {
    let restored = match spoken_forms::normalize_entries(&text, wordbook, lang) {
        Cow::Borrowed(_) => None,
        Cow::Owned(restored) => Some(restored),
    };
    match restored {
        None => text,
        Some(restored) => {
            trace_log!(stage, before = ?text, after = ?restored, "spoken forms restored");
            restored
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recovery {
    Reuse,
    Resolve,
    Preconnect,
    None,
}

impl Recovery {
    fn of(status: Option<&EngineStatus>) -> Self {
        match status {
            Some(EngineStatus::Running) => Self::Reuse,
            Some(EngineStatus::Loading | EngineStatus::Stopped | EngineStatus::Stopping | EngineStatus::Failed(_)) => {
                Self::Resolve
            }
            Some(EngineStatus::Remote) | None => Self::Preconnect,
            Some(EngineStatus::NotInstalled) => Self::None,
        }
    }

    fn initial_action(self) -> &'static str {
        match self {
            Self::Preconnect => "warm up and resolve",
            Self::Reuse | Self::Resolve => "resolve text model",
            Self::None => "do not retry",
        }
    }

    fn attempt_action(self) -> &'static str {
        match self {
            Self::Reuse => "reuse running model",
            Self::Resolve => "resolve text model",
            Self::Preconnect => "preconnect cached model",
            Self::None => "do not retry",
        }
    }
}

pub(crate) enum ResolvedModel {
    First(std::sync::Arc<dyn TextModel>),
    Recovered(std::sync::Arc<dyn TextModel>),
    Skipped,
    Failed(ProviderError),
}

pub(crate) async fn resolve_polish_model(
    engines: &dyn Engines,
    cfg: &Config,
    cancel: &CancellationToken,
) -> Result<ResolvedModel, PipelineError> {
    let first = or_cancel(cancel, engines.text_model(cfg)).await?;
    match first {
        Ok(Some(model)) => Ok(ResolvedModel::First(model)),
        Ok(None) => Ok(ResolvedModel::Skipped),
        Err(error) if !error.is_retryable() => {
            trace_log!(error = %error, "polish engine unavailable, the transcript is delivered");
            Ok(ResolvedModel::Failed(error))
        }
        Err(error) => {
            let status = engines.text_model_status(cfg);
            let recovery = Recovery::of(status.as_ref());
            if recovery == Recovery::None {
                return Ok(ResolvedModel::Failed(error));
            }
            trace_log!(error = ?error.kind, engine_status = ?status, action = recovery.initial_action(), "polish retry started");
            if recovery == Recovery::Preconnect
                && let Err(cancelled) = or_cancel(cancel, engines.warm_up_text(cfg)).await
            {
                trace_polish_retry(false, None);
                return Err(cancelled);
            }
            let resolved = match or_cancel(cancel, engines.text_model(cfg)).await {
                Ok(resolved) => resolved,
                Err(cancelled) => {
                    trace_polish_retry(false, None);
                    return Err(cancelled);
                }
            };
            match resolved {
                Ok(Some(model)) => Ok(ResolvedModel::Recovered(model)),
                Ok(None) => {
                    trace_polish_retry(false, Some(error.kind));
                    Ok(ResolvedModel::Failed(error))
                }
                Err(recovery_error) => {
                    trace_polish_retry(false, Some(recovery_error.kind));
                    Ok(ResolvedModel::Failed(recovery_error))
                }
            }
        }
    }
}

/// The first polish request of a dictation, with the cursor context when it has one.
pub(crate) struct FirstAttempt<'a> {
    pub(crate) request: TextRequest<'a>,
    /// Set when the request carries cursor context: an output that copies it is rejected like a leaked scaffold.
    pub(crate) guard: Option<EchoGuard<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) struct EchoGuard<'a> {
    transcript: &'a str,
    context: &'a Surrounding,
}

/// `retry` is what a second attempt sends: the request without cursor context, so an output that leaked the scaffold
/// or copied the context is polished once more without the context that may have caused it. `what` names the stage in
/// the debug log: `polish`, or another stage that shares the polish model and its retry.
pub(crate) async fn attempt_polish(
    engines: &dyn Engines,
    cfg: &Config,
    cancel: &CancellationToken,
    resolved: ResolvedModel,
    first: &FirstAttempt<'_>,
    retry: &TextRequest<'_>,
    what: &'static str,
) -> Result<ProviderResult<Option<String>>, PipelineError> {
    let (model, recovered) = match resolved {
        ResolvedModel::First(model) => (model, false),
        ResolvedModel::Recovered(model) => (model, true),
        ResolvedModel::Skipped => return Ok(Ok(None)),
        ResolvedModel::Failed(error) => return Ok(Err(error)),
    };
    let first_result = if recovered {
        match guarded_attempt(cancel, model.as_ref(), first, what).await {
            Err(cancelled) => {
                trace_polish_retry(false, None);
                return Err(cancelled);
            }
            Ok(first) => first,
        }
    } else {
        guarded_attempt(cancel, model.as_ref(), first, what).await?
    };
    if recovered {
        // The recovery was the retry, except for a context the output went wrong with: that is dropped once more.
        let result = match first_result {
            Err(error) if first.guard.is_some() && error.kind == ErrorKind::BadResponse => {
                trace_log!(%error, "polish output rejected with cursor context, polishing again without it");
                match checked_attempt(cancel, model.as_ref(), retry, what).await {
                    Ok(result) => result,
                    Err(cancelled) => {
                        trace_polish_retry(false, None);
                        return Err(cancelled);
                    }
                }
            }
            result => result,
        };
        trace_polish_retry(result.is_ok(), result.as_ref().err().map(|error| error.kind));
        return Ok(result.map(Some));
    }
    match first_result {
        Ok(text) => Ok(Ok(Some(text))),
        Err(error) if error.is_retryable() => {
            if first.guard.is_some() {
                if error.kind == ErrorKind::BadResponse {
                    trace_log!(%error, "polish output rejected with cursor context, polishing again without it");
                } else {
                    trace_log!(%error, "polish request with cursor context failed, retrying without it");
                }
            }
            retry_polish(engines, cfg, cancel, model, retry, error, what).await
        }
        Err(error) => Ok(Err(error)),
    }
}

async fn guarded_attempt(
    cancel: &CancellationToken,
    text_model: &dyn TextModel,
    first: &FirstAttempt<'_>,
    what: &'static str,
) -> Result<ProviderResult<String>, PipelineError> {
    let result = checked_attempt(cancel, text_model, &first.request, what).await?;
    Ok(match (result, first.guard) {
        (Ok(text), Some(guard)) if detect_context_echo(guard.transcript, &text, guard.context) => {
            trace_log!(output_chars = text.chars().count(), "polish output copied the cursor context");
            Err(ProviderError::retryable(ErrorKind::BadResponse, "polish output copied the cursor context"))
        }
        (result, _) => result,
    })
}

async fn retry_polish(
    engines: &dyn Engines,
    cfg: &Config,
    cancel: &CancellationToken,
    model: std::sync::Arc<dyn TextModel>,
    request: &TextRequest<'_>,
    error: ProviderError,
    what: &'static str,
) -> Result<ProviderResult<Option<String>>, PipelineError> {
    let status = engines.text_model_status(cfg);
    let recovery = Recovery::of(status.as_ref());
    if recovery == Recovery::None {
        return Ok(Err(error));
    }
    trace_log!(error = ?error.kind, engine_status = ?status, action = recovery.attempt_action(), "polish retry started");
    let operation = async {
        Ok(match recovery {
            Recovery::Reuse => checked_attempt(cancel, model.as_ref(), request, what).await?,
            Recovery::Preconnect => {
                or_cancel(cancel, model.preconnect()).await?;
                checked_attempt(cancel, model.as_ref(), request, what).await?
            }
            Recovery::Resolve => match or_cancel(cancel, engines.text_model(cfg)).await? {
                Ok(Some(model)) => checked_attempt(cancel, model.as_ref(), request, what).await?,
                Ok(None) => Err(error),
                Err(recovery_error) => Err(recovery_error),
            },
            Recovery::None => Err(error),
        })
    };
    let result = match operation.await {
        Ok(result) => result,
        Err(cancelled) => {
            trace_polish_retry(false, None);
            return Err(cancelled);
        }
    };
    trace_polish_retry(result.is_ok(), result.as_ref().err().map(|error| error.kind));
    Ok(result.map(Some))
}

fn trace_polish_retry(succeeded: bool, error: Option<ErrorKind>) {
    trace_log!(succeeded, error = ?error, "polish retry finished");
}

/// What the model wrote, trimmed. Empty, or still holding a piece of its prompt or of its reasoning, it is an error
/// to retry: typed as it is, it would replace the user's words.
pub(crate) fn validate_polish_output(text: String) -> ProviderResult<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ProviderError::retryable(ErrorKind::BadResponse, "empty model output"));
    }
    let leaked = trimmed.contains("<think>")
        || trimmed.contains("</think>")
        || trimmed.lines().any(|line| {
            let line = line.trim();
            line == FENCE || SCAFFOLD_MARKERS.iter().any(|marker| leaks(marker, line))
        });
    if leaked {
        return Err(ProviderError::retryable(ErrorKind::BadResponse, "polish output leaked its scaffold"));
    }
    Ok(if trimmed.len() == text.len() { text } else { trimmed.to_string() })
}

/// Whether a line repeats a piece of the prompt: a tag opens or closes a block wherever the line starts with it,
/// while a section header (`#Section#`) stands alone or takes a colon, so prose that merely begins like one is kept.
fn leaks(marker: &str, line: &str) -> bool {
    let Some(rest) = line.strip_prefix(marker) else {
        return false;
    };
    !marker.starts_with('#') || rest.is_empty() || rest.starts_with([':', '\u{ff1a}'])
}

async fn checked_attempt(
    cancel: &CancellationToken,
    text_model: &dyn TextModel,
    request: &TextRequest<'_>,
    what: &'static str,
) -> Result<ProviderResult<String>, PipelineError> {
    or_cancel(cancel, checked_polish(text_model, request, what)).await
}

async fn checked_polish(text_model: &dyn TextModel, request: &TextRequest<'_>, what: &str) -> ProviderResult<String> {
    validate_polish_output(call_text_model(text_model, what, request).await?)
}

pub struct PolishJob<'a> {
    /// Passed in rather than read from the config because the Prompts page previews unsaved drafts.
    pub prompts: &'a Prompts,
    pub target: AppTarget,
    pub text: &'a str,
    pub wordbook: &'a [String],
    /// Whose prompt set supplies the user's rules: the language of `text`.
    pub lang: Lang,
}

/// ASR hotwords are not subject to `wordbook_for_polish`.
pub fn polish_wordbook<'a>(cfg: &Config, words: &'a [String]) -> &'a [String] {
    if cfg.wordbook_for_polish { words } else { &[] }
}

/// The one place that builds the system prompt and calls the model; dictation, polishing a history entry again and the
/// Prompts page preview all use it.
pub async fn polish_text(text_model: &dyn TextModel, job: PolishJob<'_>) -> ProviderResult<String> {
    let PolishJob { prompts, target: style, text, wordbook, lang } = job;
    let prompt = build_prompt(&PromptInput { prompts, target: style, lang, text, wordbook, context: None });
    call_text_model(
        text_model,
        "polish",
        &TextRequest { system: &prompt.system, examples: prompt.examples, text: &prompt.user },
    )
    .await
}

/// Every model call that rewrites text goes through here, so the debug log holds the full system prompt and user message
/// that were sent for `what` (a dictation polish or the name of a command tool), the model's output and how long it took.
pub(crate) async fn call_text_model(
    text_model: &dyn TextModel,
    what: &str,
    request: &TextRequest<'_>,
) -> ProviderResult<String> {
    trace_log!(
        tool = what,
        system = ?request.system,
        examples = request.examples.len(),
        user = ?request.text,
        "polish request"
    );
    let started = Instant::now();
    let result = text_model.polish(request).await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(output) => trace_log!(tool = what, elapsed_ms, output = ?output, "polish output"),
        Err(error) => trace_log!(tool = what, elapsed_ms, %error, "polish failed"),
    }
    result
}

/// The language an engine reported for a transcript, or the one its script suggests when the engine gave none or one
/// Dito has no prompt set for.
pub fn transcript_lang(reported: Option<&str>, text: &str) -> Lang {
    reported.and_then(lang_from_code).unwrap_or_else(|| detect_lang(text))
}

/// The language spoken forms are matched in: the one the engine reported, when it is a language a form can be scoped
/// to, and `None` when the engine reported any other language, so that only a form for every language applies. A
/// transcript whose language the engine did not report is read by its script, as the polish rules are chosen.
pub(crate) fn spoken_forms_lang(reported: Option<&str>, text: &str) -> Option<Lang> {
    match reported.map(str::trim).filter(|code| !code.is_empty()) {
        Some(code) => lang_from_code(code),
        None => Some(detect_lang(text)),
    }
}

fn lang_from_code(code: &str) -> Option<Lang> {
    match code.to_ascii_lowercase().get(..2)? {
        "ja" => Some(Lang::Ja),
        "en" => Some(Lang::En),
        "zh" => Some(Lang::Zh),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::factory::FixedEngines;
    use crate::provider::mock::{MockTextModel, MockTranscriber};
    use crate::provider::{Transcriber, Transcript};

    fn tone() -> AudioClip {
        AudioClip::new(vec![0.3; 16_000])
    }

    fn engines(asr: MockTranscriber, polish: MockTextModel) -> FixedEngines {
        FixedEngines::new(Arc::new(asr), Arc::new(polish))
    }

    async fn go(e: &dyn Engines, cfg: &Config, clip: &AudioClip) -> Result<Output, PipelineError> {
        run(
            e,
            cfg,
            &PipelineJob { clip, target: AppTarget::General, wordbook: &[], pre: None, context: None, bundle_id: "" },
            &|_| {},
            &CancellationToken::new(),
        )
        .await
    }

    #[tokio::test]
    async fn transcribes_then_polishes_in_order() {
        let e = engines(MockTranscriber::new("えーと 会議です"), MockTextModel::default());
        let phases = std::sync::Mutex::new(Vec::new());
        let out = run(
            &e,
            &Config::default(),
            &PipelineJob {
                clip: &tone(),
                target: AppTarget::General,
                wordbook: &[],
                pre: None,
                context: None,
                bundle_id: "",
            },
            &|p| phases.lock().unwrap().push(p),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(matches!(
            phases.lock().unwrap().as_slice(),
            [PipelinePhase::Transcribing, PipelinePhase::Polishing { input_chars: 8, .. }]
        ));
        assert_eq!(out.raw, "えーと 会議です");
        assert_eq!(out.text(), "会議です。");
        assert_eq!(out.lang, Lang::Ja);
    }

    #[tokio::test]
    async fn disabled_polish_delivers_the_raw_text_without_calling_the_model() {
        let polish = Arc::new(MockTextModel::default());
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone());
        let mut cfg = Config::default();
        cfg.polish.enabled = false;
        let out = go(&e, &cfg, &tone()).await.unwrap();
        assert_eq!(out.text(), "hello");
        assert_eq!(polish.calls(), 0);
    }

    #[tokio::test]
    async fn polish_failure_falls_back_to_the_transcript() {
        let e = engines(MockTranscriber::new("hello"), MockTextModel::default().script([Err(ErrorKind::RateLimit)]));
        let out = go(&e, &Config::default(), &tone()).await.unwrap();
        assert_eq!(out.text(), "hello");
        assert_eq!(out.polish_error.as_ref().unwrap().kind, ErrorKind::RateLimit);
    }

    #[tokio::test]
    async fn a_retryable_polish_failure_retries_once_and_can_succeed() {
        let polish = Arc::new(MockTextModel::default().script_provider([
            Err(ProviderError::retryable(ErrorKind::Network, "before response")),
            Ok("cleaned".into()),
        ]));
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone());

        let out = go(&e, &Config::default(), &tone()).await.unwrap();

        assert_eq!(out.text(), "cleaned");
        assert_eq!(out.polish_error, None);
        assert_eq!(polish.calls(), 2);
    }

    #[tokio::test]
    async fn a_second_polish_failure_replaces_the_first_and_delivers_raw_text() {
        let polish = Arc::new(MockTextModel::default().script_provider([
            Err(ProviderError::retryable(ErrorKind::Network, "first")),
            Err(ProviderError::retryable(ErrorKind::Timeout, "second")),
        ]));
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone());

        let out = go(&e, &Config::default(), &tone()).await.unwrap();

        assert_eq!(out.text(), "hello");
        assert_eq!(out.polish_error.as_ref().unwrap().message, "second");
        assert_eq!(polish.calls(), 2);
    }

    #[tokio::test]
    async fn non_retryable_polish_failures_are_not_retried() {
        for error in [
            ProviderError::new(ErrorKind::Auth, "bad credentials"),
            ProviderError::new(ErrorKind::RateLimit, "slow down"),
            ProviderError::new(ErrorKind::Timeout, "response started"),
        ] {
            let polish = Arc::new(MockTextModel::default().script_provider([Err(error)]));
            let e = FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone());
            let out = go(&e, &Config::default(), &tone()).await.unwrap();
            assert_eq!(out.text(), "hello");
            assert_eq!(polish.calls(), 1);
        }
    }

    #[tokio::test]
    async fn empty_output_is_retried_before_a_good_output_is_accepted() {
        let polish = Arc::new(MockTextModel::default().script_provider([Ok("  ".into()), Ok("good".into())]));
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone());

        let out = go(&e, &Config::default(), &tone()).await.unwrap();

        assert_eq!(out.text(), "good");
        assert_eq!(polish.calls(), 2);
    }

    struct RecoveringEngines {
        base: FixedEngines,
        status: Option<EngineStatus>,
        resolutions: AtomicUsize,
        fail_resolution: usize,
    }

    #[async_trait::async_trait]
    impl Engines for RecoveringEngines {
        async fn transcriber(&self, cfg: &Config) -> ProviderResult<std::sync::Arc<dyn crate::provider::Transcriber>> {
            self.base.transcriber(cfg).await
        }

        async fn text_model(&self, cfg: &Config) -> ProviderResult<Option<std::sync::Arc<dyn TextModel>>> {
            let resolution = self.resolutions.fetch_add(1, Ordering::SeqCst) + 1;
            if resolution == self.fail_resolution {
                return Err(ProviderError::retryable(ErrorKind::Unavailable, "reload failed"));
            }
            self.base.text_model(cfg).await
        }

        async fn router(&self, cfg: &Config) -> ProviderResult<std::sync::Arc<dyn crate::provider::Router>> {
            self.base.router(cfg).await
        }

        fn text_model_status(&self, _: &Config) -> Option<EngineStatus> {
            self.status.clone()
        }
    }

    #[tokio::test]
    async fn a_stopped_local_model_is_resolved_again_before_retry() {
        let polish = Arc::new(MockTextModel::default().script_provider([
            Err(ProviderError::retryable(ErrorKind::Unavailable, "stopped")),
            Ok("recovered".into()),
        ]));
        let engines = RecoveringEngines {
            base: FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone()),
            status: Some(EngineStatus::Stopped),
            resolutions: AtomicUsize::new(0),
            fail_resolution: usize::MAX,
        };

        let out = go(&engines, &Config::default(), &tone()).await.unwrap();

        assert_eq!(out.text(), "recovered");
        assert_eq!(polish.calls(), 2);
        assert_eq!(engines.resolutions.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_retryable_initial_model_resolution_is_attempted_once_more() {
        let polish = Arc::new(MockTextModel::default().script_provider([Ok("loaded".into())]));
        let engines = RecoveringEngines {
            base: FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone()),
            status: Some(EngineStatus::Stopped),
            resolutions: AtomicUsize::new(0),
            fail_resolution: 1,
        };

        let out = go(&engines, &Config::default(), &tone()).await.unwrap();

        assert_eq!(out.text(), "loaded");
        assert_eq!(polish.calls(), 1);
        assert_eq!(engines.resolutions.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_failed_local_model_recovery_delivers_raw_text_without_a_second_call() {
        let polish = Arc::new(
            MockTextModel::default()
                .script_provider([Err(ProviderError::retryable(ErrorKind::Unavailable, "stopped"))]),
        );
        let engines = RecoveringEngines {
            base: FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone()),
            status: Some(EngineStatus::Stopped),
            resolutions: AtomicUsize::new(0),
            fail_resolution: 2,
        };

        let out = go(&engines, &Config::default(), &tone()).await.unwrap();

        assert_eq!(out.text(), "hello");
        assert_eq!(out.polish_error.as_ref().unwrap().message, "reload failed");
        assert_eq!(polish.calls(), 1);
    }

    #[tokio::test]
    async fn a_model_that_is_not_installed_is_not_retried() {
        let polish = Arc::new(
            MockTextModel::default()
                .script_provider([Err(ProviderError::retryable(ErrorKind::Unavailable, "not installed"))]),
        );
        let engines = RecoveringEngines {
            base: FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone()),
            status: Some(EngineStatus::NotInstalled),
            resolutions: AtomicUsize::new(0),
            fail_resolution: usize::MAX,
        };

        let out = go(&engines, &Config::default(), &tone()).await.unwrap();

        assert_eq!(out.text(), "hello");
        assert_eq!(polish.calls(), 1);
        assert_eq!(engines.resolutions.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unchanged_output_is_accepted_without_a_retry() {
        let polish = Arc::new(MockTextModel::default().script_provider([Ok("hello".into())]));
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("hello")), polish.clone());

        let out = go(&e, &Config::default(), &tone()).await.unwrap();

        assert_eq!(out.text(), "hello");
        assert_eq!(polish.calls(), 1);
    }

    #[test]
    fn polish_output_check_rejects_only_known_broken_shapes() {
        for marker in SCAFFOLD_MARKERS {
            // A whole line of the prompt, or one with a note after it.
            for leaked in [format!("before\n{marker}\nafter"), format!("before\n{marker}: note\nafter")] {
                let error = validate_polish_output(leaked).unwrap_err();
                assert!(error.is_retryable(), "{marker}");
            }
        }
        // A tag opens a block wherever the line starts with it; a section header must stand alone or take a colon,
        // so prose that merely begins like one stays.
        assert!(validate_polish_output("<instruction>text</instruction>".into()).unwrap_err().is_retryable());
        assert!(validate_polish_output("#Outputs#\u{ff1a} note".into()).unwrap_err().is_retryable());
        for text in ["#Style# and more", "#Purpose#ful"] {
            assert_eq!(validate_polish_output(text.to_string()).unwrap(), text, "{text}");
        }
        for leaked in ["===\ntext\n===", " #Outputs# ", "#Outputs#: text", "<think>hmm</think>hi", "hi</think>"] {
            let error = validate_polish_output(leaked.to_string()).unwrap_err();
            assert!(error.is_retryable(), "{leaked}");
        }
        for text in ["hello", "x", "hello hello hello", "a === b and 1 < 2", &"x".repeat(20_000)] {
            assert_eq!(validate_polish_output(text.to_string()).unwrap(), text);
        }
        assert_eq!(validate_polish_output("  padded\n".into()).unwrap(), "padded");
    }

    #[tokio::test]
    async fn asr_failures_surface_with_their_class() {
        let e = engines(MockTranscriber::new("x").script([Err(ErrorKind::Auth)]), MockTextModel::default());
        match go(&e, &Config::default(), &tone()).await {
            Err(PipelineError::Failed(err)) => assert_eq!(err.kind, ErrorKind::Auth),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_empty_transcript_is_no_speech_and_is_not_polished() {
        let polish = Arc::new(MockTextModel::default());
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("  ")), polish.clone());
        match go(&e, &Config::default(), &tone()).await {
            Err(PipelineError::Failed(err)) => assert_eq!(err.kind, ErrorKind::NoSpeech),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(polish.calls(), 0);
    }

    #[tokio::test]
    async fn silent_audio_never_reaches_the_engine() {
        let asr = Arc::new(MockTranscriber::new("x"));
        let e = FixedEngines::new(asr.clone(), Arc::new(MockTextModel::default()));
        match go(&e, &Config::default(), &AudioClip::silence(1.0)).await {
            Err(PipelineError::Failed(err)) => assert_eq!(err.kind, ErrorKind::NoSpeech),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(asr.calls(), 0);
    }

    #[tokio::test]
    async fn cancelling_during_polish_aborts_and_reports_cancelled() {
        let e = engines(
            MockTranscriber::new("hello"),
            MockTextModel::default().with_delay(std::time::Duration::from_secs(30)),
        );
        let cancel = CancellationToken::new();
        let seen = Arc::new(AtomicUsize::new(0));
        let (c2, s2) = (cancel.clone(), seen.clone());
        let on_phase = move |p: PipelinePhase| {
            if matches!(p, PipelinePhase::Polishing { .. }) {
                s2.fetch_add(1, Ordering::SeqCst);
                c2.cancel();
            }
        };
        let r = run(
            &e,
            &Config::default(),
            &PipelineJob {
                clip: &tone(),
                target: AppTarget::General,
                wordbook: &[],
                pre: None,
                context: None,
                bundle_id: "",
            },
            &on_phase,
            &cancel,
        )
        .await;
        assert!(matches!(r, Err(PipelineError::Cancelled)));
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelling_during_the_second_attempt_reports_cancelled() {
        struct CancelSecond {
            calls: AtomicUsize,
            cancel: CancellationToken,
        }
        #[async_trait::async_trait]
        impl TextModel for CancelSecond {
            async fn polish(&self, _: &TextRequest<'_>) -> ProviderResult<String> {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(ProviderError::retryable(ErrorKind::Network, "before response"));
                }
                self.cancel.cancel();
                std::future::pending().await
            }
        }
        let cancel = CancellationToken::new();
        let model = Arc::new(CancelSecond { calls: AtomicUsize::new(0), cancel: cancel.clone() });
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("hello")), model.clone());

        let result = run(
            &e,
            &Config::default(),
            &PipelineJob {
                clip: &tone(),
                target: AppTarget::General,
                wordbook: &[],
                pre: None,
                context: None,
                bundle_id: "",
            },
            &|_| {},
            &cancel,
        )
        .await;

        assert!(matches!(result, Err(PipelineError::Cancelled)));
        assert_eq!(model.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn wordbook_terms_are_written_as_themselves_before_and_after_polish() {
        // Spells the term out again, and remembers the text the model was given.
        struct SpellsOut(std::sync::Mutex<String>);
        #[async_trait::async_trait]
        impl TextModel for SpellsOut {
            async fn polish(&self, r: &TextRequest<'_>) -> ProviderResult<String> {
                *self.0.lock().unwrap() = r.text.to_string();
                Ok("Let's do a one-on-one.".into())
            }
        }
        async fn dictate(e: &dyn Engines, cfg: &Config, wordbook: &[WordbookEntry]) -> Output {
            run(
                e,
                cfg,
                &PipelineJob {
                    clip: &tone(),
                    target: AppTarget::General,
                    wordbook,
                    pre: None,
                    context: None,
                    bundle_id: "",
                },
                &|_| {},
                &CancellationToken::new(),
            )
            .await
            .unwrap()
        }
        let said = || Arc::new(MockTranscriber::new("let's do a one on one"));
        let dict = vec![WordbookEntry::plain("1on1")];
        let mut cfg = Config::default();
        cfg.polish.enabled = false;

        let e = FixedEngines::new(said(), Arc::new(MockTextModel::default()));
        let out = dictate(&e, &cfg, &dict).await;
        assert_eq!((out.raw.as_str(), out.polished.as_deref()), ("let's do a 1on1", None));

        cfg.polish.enabled = true;
        let model = Arc::new(SpellsOut(std::sync::Mutex::new(String::new())));
        let e = FixedEngines::new(said(), model.clone());
        let out = dictate(&e, &cfg, &dict).await;
        assert_eq!(crate::prompts::unfenced(&model.0.lock().unwrap()), "let's do a 1on1");
        assert_eq!(out.polished.as_deref(), Some("Let's do a 1on1."));
    }

    #[tokio::test]
    async fn polish_rules_follow_the_language_of_what_asr_heard() {
        struct Spy(std::sync::Mutex<String>);
        #[async_trait::async_trait]
        impl TextModel for Spy {
            async fn polish(&self, r: &TextRequest<'_>) -> ProviderResult<String> {
                *self.0.lock().unwrap() = r.system.to_string();
                Ok("ok".into())
            }
        }
        let spy = Arc::new(Spy(Default::default()));
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("twenty four seven")), spy.clone());
        let cfg = Config::default();
        let dict = [WordbookEntry::plain("24/7")];
        let clip = tone();
        let out = run(
            &e,
            &cfg,
            &PipelineJob {
                clip: &clip,
                target: AppTarget::General,
                wordbook: &dict,
                pre: None,
                context: None,
                bundle_id: "",
            },
            &|_| {},
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(out.raw, "24/7");
        assert_eq!(out.lang, Lang::En);
        let system = spy.0.lock().unwrap();
        assert!(system.contains(cfg.prompts.en.base.trim()) && !system.contains(cfg.prompts.ja.base.trim()));
    }

    /// A text model that always answers with the same text.
    struct Says(&'static str);

    #[async_trait::async_trait]
    impl TextModel for Says {
        async fn polish(&self, _: &TextRequest<'_>) -> ProviderResult<String> {
            Ok(self.0.to_string())
        }
    }

    #[tokio::test]
    async fn a_spoken_form_scoped_to_a_language_is_written_only_in_that_language() {
        let wordbook = [WordbookEntry {
            term: "MTG".to_string(),
            spoken: vec!["meeting".to_string(), "ミーティング".to_string()],
            lang: Some(Lang::Ja),
        }];
        // The model spells the form out again, as a style rule may, so the polished text is restored as well.
        async fn dictate(heard: &str, spelled_out: &'static str, wordbook: &[WordbookEntry]) -> Output {
            let e = FixedEngines::new(Arc::new(MockTranscriber::new(heard)), Arc::new(Says(spelled_out)));
            run(
                &e,
                &Config::default(),
                &PipelineJob {
                    clip: &tone(),
                    target: AppTarget::General,
                    wordbook,
                    pre: None,
                    context: None,
                    bundle_id: "",
                },
                &|_| {},
                &CancellationToken::new(),
            )
            .await
            .unwrap()
        }

        let japanese = dictate("明日のミーティング", "明日のミーティングです。", &wordbook).await;
        assert_eq!(
            (japanese.lang, japanese.raw.as_str(), japanese.polished.as_deref()),
            (Lang::Ja, "明日のMTG", Some("明日のMTGです。"))
        );
        let english = "We have a meeting tomorrow";
        let out = dictate(english, english, &wordbook).await;
        assert_eq!((out.lang, out.raw.as_str(), out.polished.as_deref()), (Lang::En, english, Some(english)));
    }

    /// A speech engine that reports a language with every transcript.
    struct Reports(&'static str);

    #[async_trait::async_trait]
    impl Transcriber for Reports {
        async fn transcribe(&self, _: &AsrRequest<'_>) -> ProviderResult<Transcript> {
            Ok(Transcript { text: "On a un meeting et une pull request demain".into(), language: Some(self.0.into()) })
        }
    }

    #[tokio::test]
    async fn a_form_scoped_to_a_language_needs_the_engine_to_report_that_language() {
        let scoped =
            WordbookEntry { term: "MTG".to_string(), spoken: vec!["meeting".to_string()], lang: Some(Lang::En) };
        let unscoped = WordbookEntry { term: "PR".to_string(), spoken: vec!["pull request".to_string()], lang: None };
        let wordbook = [scoped, unscoped];
        async fn dictate(reported: &'static str, wordbook: &[WordbookEntry]) -> Output {
            // The model spells both forms out again.
            let spelled_out = "On a un meeting et une pull request.";
            let e = FixedEngines::new(Arc::new(Reports(reported)), Arc::new(Says(spelled_out)));
            run(
                &e,
                &Config::default(),
                &PipelineJob {
                    clip: &tone(),
                    target: AppTarget::General,
                    wordbook,
                    pre: None,
                    context: None,
                    bundle_id: "",
                },
                &|_| {},
                &CancellationToken::new(),
            )
            .await
            .unwrap()
        }

        // French takes the English polish rules, but the engine said French: only the form for every language applies.
        let french = dictate("fr", &wordbook).await;
        assert_eq!(
            (french.lang, french.raw.as_str(), french.polished.as_deref()),
            (Lang::En, "On a un meeting et une PR demain", Some("On a un meeting et une PR."))
        );
        let english = dictate("en", &wordbook).await;
        assert_eq!(
            (english.raw.as_str(), english.polished.as_deref()),
            ("On a un MTG et une PR demain", Some("On a un MTG et une PR."))
        );
    }

    #[tokio::test]
    async fn wordbook_reaches_polish_only_when_enabled() {
        struct Spy(std::sync::Mutex<String>);
        #[async_trait::async_trait]
        impl crate::provider::TextModel for Spy {
            async fn polish(&self, r: &TextRequest<'_>) -> crate::error::ProviderResult<String> {
                *self.0.lock().unwrap() = r.system.to_string();
                Ok("ok".into())
            }
        }
        let spy = Arc::new(Spy(Default::default()));
        let e = FixedEngines::new(Arc::new(MockTranscriber::new("Acme")), spy.clone());
        let dict = [WordbookEntry::plain("Acme")];
        let clip = tone();
        let job = PipelineJob {
            clip: &clip,
            target: AppTarget::General,
            wordbook: &dict,
            pre: None,
            context: None,
            bundle_id: "",
        };
        let mut cfg = Config::default();
        run(&e, &cfg, &job, &|_| {}, &CancellationToken::new()).await.unwrap();
        assert!(!spy.0.lock().unwrap().contains("<reference_vocabulary>"));
        cfg.wordbook_for_polish = true;
        run(&e, &cfg, &job, &|_| {}, &CancellationToken::new()).await.unwrap();
        assert!(spy.0.lock().unwrap().contains("Acme"));
    }

    #[tokio::test]
    async fn polish_text_sends_the_rules_of_the_given_language_and_the_transcript_as_the_last_turn() {
        struct Capture(std::sync::Mutex<(String, usize, String)>);
        #[async_trait::async_trait]
        impl TextModel for Capture {
            async fn polish(&self, r: &TextRequest<'_>) -> ProviderResult<String> {
                *self.0.lock().unwrap() = (r.system.to_string(), r.examples.len(), r.text.to_string());
                Ok("ok".into())
            }
        }
        let capture = Capture(Default::default());
        let prompts = Prompts::default();
        let text = "hello there";
        let job = |lang| PolishJob { prompts: &prompts, target: AppTarget::General, text, wordbook: &[], lang };

        polish_text(&capture, job(Lang::En)).await.unwrap();
        let (english, examples, sent) = capture.0.lock().unwrap().clone();
        assert!(english.contains(prompts.en.base.trim()) && !english.contains(prompts.ja.base.trim()));
        assert!(examples > 0, "the demonstrations travel with the request");
        assert_eq!(crate::prompts::unfenced(&sent), text);

        polish_text(&capture, job(Lang::Ja)).await.unwrap();
        let japanese = capture.0.lock().unwrap().0.clone();
        assert!(japanese.contains(prompts.ja.base.trim()), "the language is the caller's, never read from the text");
    }

    /// Answers each request with the next scripted reply and keeps every request it was sent.
    struct Turns {
        replies: std::sync::Mutex<std::collections::VecDeque<&'static str>>,
        seen: std::sync::Mutex<Vec<Seen>>,
    }

    #[derive(Clone, Debug)]
    struct Seen {
        system: String,
        examples: &'static [crate::provider::Example],
        user: String,
    }

    impl Seen {
        /// Whether the request carried cursor context anywhere: the rule, the demonstrations or the block.
        fn has_context(&self) -> bool {
            self.system.contains("#Context#")
                || self.examples.iter().any(|example| example.said.contains("<surrounding_text>"))
                || self.user.contains("<surrounding_text>")
        }
    }

    impl Turns {
        fn new(replies: impl IntoIterator<Item = &'static str>) -> Arc<Self> {
            Arc::new(Self { replies: std::sync::Mutex::new(replies.into_iter().collect()), seen: Default::default() })
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl TextModel for Turns {
        async fn polish(&self, r: &TextRequest<'_>) -> ProviderResult<String> {
            let seen = Seen { system: r.system.to_string(), examples: r.examples, user: r.text.to_string() };
            self.seen.lock().unwrap().push(seen);
            Ok(self.replies.lock().unwrap().pop_front().expect("a scripted reply").to_string())
        }
    }

    async fn dictate_with_context(heard: &'static str, model: Arc<Turns>, context: Surrounding) -> Output {
        let e = FixedEngines::new(Arc::new(MockTranscriber::new(heard)), model);
        let job = PipelineJob {
            clip: &tone(),
            target: AppTarget::General,
            wordbook: &[],
            pre: None,
            context: Some(context),
            bundle_id: "",
        };
        run(&e, &Config::default(), &job, &|_| {}, &CancellationToken::new()).await.unwrap()
    }

    fn greeting() -> Surrounding {
        Surrounding::Around { before: "Dear Mr. Smith, thank you for the quick reply.\n".into(), after: String::new() }
    }

    #[tokio::test]
    async fn cursor_context_reaches_polish_as_reference() {
        let model = Turns::new(["I will send the report tomorrow, Mr. Smith."]);
        let out = dictate_with_context("i will send the report tomorrow mr smith", model.clone(), greeting()).await;
        assert_eq!(out.text(), "I will send the report tomorrow, Mr. Smith.");
        let seen = model.seen();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].system.contains("#Context#\n"), "the context rule is part of the system prompt");
        assert_eq!(seen[0].examples.len(), 6, "the context demonstrations follow the plain ones");
        assert!(seen[0].user.starts_with("<surrounding_text><before>Dear Mr. Smith"), "{}", seen[0].user);
        assert!(seen[0].user.ends_with("</surrounding_text>\n===\ni will send the report tomorrow mr smith\n==="));
    }

    #[tokio::test]
    async fn an_output_that_copies_the_context_is_polished_once_more_without_it() {
        let model = Turns::new([
            "Dear Mr. Smith, thank you for the quick reply. I will send the report tomorrow.",
            "I will send the report tomorrow.",
        ]);
        let out = dictate_with_context("i will send the report tomorrow", model.clone(), greeting()).await;
        assert_eq!(out.text(), "I will send the report tomorrow.");
        assert_eq!(out.polish_error, None);
        let seen = model.seen();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].has_context());
        assert!(!seen[1].has_context(), "the retry is the plain prompt: {:?}", seen[1]);
        assert_eq!(seen[1].examples.len(), 3);
        assert_eq!(crate::prompts::unfenced(&seen[1].user), "i will send the report tomorrow");
    }

    #[tokio::test]
    async fn a_leaked_context_block_is_polished_once_more_without_it_and_a_second_failure_delivers_the_transcript() {
        let model = Turns::new(["<surrounding_text>\nI will send it.", "I will send it."]);
        let out = dictate_with_context("i will send it", model.clone(), greeting()).await;
        assert_eq!(out.text(), "I will send it.");
        assert!(!model.seen()[1].has_context());

        let model = Turns::new(["Dear Mr. Smith, thank you for the quick reply. Sure.", "  "]);
        let out = dictate_with_context("sure", model.clone(), greeting()).await;
        assert_eq!((out.text(), out.polished.as_deref()), ("sure", None));
        assert_eq!(out.polish_error.as_ref().map(|error| error.kind), Some(ErrorKind::BadResponse));
        assert_eq!(model.seen().len(), 2, "the context-free run is the only retry");
    }

    #[tokio::test]
    async fn a_long_transcript_is_polished_without_context() {
        let heard: &'static str = "word ".repeat(4_000).leak();
        let model = Turns::new(["Words."]);
        dictate_with_context(heard, model.clone(), greeting()).await;
        let seen = model.seen();
        assert!(!seen[0].has_context());
    }

    /// The rig's engines with a tiered polish target that is always running.
    struct Tiered {
        engines: FixedEngines,
        secondary: Arc<Turns>,
    }

    #[async_trait::async_trait]
    impl Engines for Tiered {
        async fn transcriber(&self, cfg: &Config) -> ProviderResult<Arc<dyn Transcriber>> {
            self.engines.transcriber(cfg).await
        }

        async fn text_model(&self, cfg: &Config) -> ProviderResult<Option<Arc<dyn TextModel>>> {
            self.engines.text_model(cfg).await
        }

        async fn router(&self, cfg: &Config) -> ProviderResult<Arc<dyn crate::provider::Router>> {
            self.engines.router(cfg).await
        }

        fn text_model_status_for(&self, _: &crate::config::EngineConfig) -> Option<EngineStatus> {
            Some(EngineStatus::Running)
        }

        async fn escalation_text_model(&self, _: &crate::config::EngineConfig) -> ProviderResult<Arc<dyn TextModel>> {
            Ok(self.secondary.clone())
        }
    }

    async fn escalate_with_context(heard: &'static str, primary: Arc<Turns>, secondary: Arc<Turns>) -> Output {
        let engines = Tiered { engines: FixedEngines::new(Arc::new(MockTranscriber::new(heard)), primary), secondary };
        let mut cfg = Config::default();
        cfg.polish.escalation = crate::config::PolishEscalation {
            enabled: true,
            target: Some(crate::config::TextModelRef::Local("qwen3.5-27b".into())),
            min_chars: Some(1),
            app_bundle_ids: Vec::new(),
        };
        let job = PipelineJob {
            clip: &tone(),
            target: AppTarget::General,
            wordbook: &[],
            pre: None,
            context: Some(greeting()),
            bundle_id: "",
        };
        run(&engines, &cfg, &job, &|_| {}, &CancellationToken::new()).await.unwrap()
    }

    #[tokio::test]
    async fn the_secondary_model_gets_the_cursor_context_and_an_echo_falls_back_to_one_plain_primary_call() {
        let secondary = Turns::new(["I will send the report tomorrow."]);
        let out = escalate_with_context("i will send the report tomorrow", Turns::new([]), secondary.clone()).await;
        assert_eq!((out.text(), out.secondary_label.is_some()), ("I will send the report tomorrow.", true));
        assert!(secondary.seen()[0].has_context(), "the target sees the context");

        let echo = "Dear Mr. Smith, thank you for the quick reply. I will send the report tomorrow.";
        let (primary, secondary) = (Turns::new(["I will send the report tomorrow."]), Turns::new([echo]));
        let out = escalate_with_context("i will send the report tomorrow", primary.clone(), secondary.clone()).await;
        assert_eq!((out.text(), out.secondary_label.as_deref()), ("I will send the report tomorrow.", None));
        assert_eq!((secondary.seen().len(), primary.seen().len()), (1, 1), "two model calls at most");
        let plain = &primary.seen()[0];
        assert!(!plain.has_context(), "{plain:?}");
    }

    #[test]
    fn the_language_reported_for_the_most_audio_decides() {
        assert_eq!(main_language([(Some("ja"), 80_000), (Some("en"), 16_000)].into_iter()), Some("ja"));
        let spans = [(Some("en"), 10), (None, 1_000), (Some("EN "), 10), (Some("ja"), 15)];
        assert_eq!(main_language(spans.into_iter()), Some("en"), "spans without a language do not vote");
        assert_eq!(main_language([(Some("ja"), 10), (Some("en"), 10)].into_iter()), Some("ja"), "a tie: the earliest");
        assert_eq!(main_language([(None, 10)].into_iter()), None);
    }

    #[tokio::test]
    async fn only_the_tail_after_the_recognized_spans_is_sent_however_quiet_it_is() {
        let pre = PreTranscript { segments: vec![PreSegment { end: 16_000, text: "Hello.".into(), language: None }] };
        let clip = |level: f32, samples: usize| AudioClip::new([vec![0.3; 16_000], vec![level; samples]].concat());
        let mut cfg = Config::default();
        cfg.polish.enabled = false;
        async fn dictate(asr: &Arc<MockTranscriber>, cfg: &Config, clip: &AudioClip, pre: &PreTranscript) -> Output {
            let e = FixedEngines::new(asr.clone(), Arc::new(MockTextModel::default()));
            let job = PipelineJob {
                clip,
                target: AppTarget::General,
                wordbook: &[],
                pre: Some(pre),
                context: None,
                bundle_id: "",
            };
            run(&e, cfg, &job, &|_| {}, &CancellationToken::new()).await.unwrap()
        }

        let asr = Arc::new(MockTranscriber::new("World"));
        let out = dictate(&asr, &cfg, &clip(0.3, 8_000), &pre).await;
        assert_eq!((out.raw.as_str(), out.asr_audio_ms, asr.calls()), ("Hello. World", 500, 1));

        // Below the silence gate on its own, but the whole clip would have reached the engine with it.
        let whispered = clip(0.002, 8_000);
        assert!(AudioClip::new(whispered.samples[16_000..].to_vec()).is_effectively_silent());
        let asr = Arc::new(MockTranscriber::new("whispered words"));
        let out = dictate(&asr, &cfg, &whispered, &pre).await;
        assert_eq!((out.raw.as_str(), asr.calls()), ("Hello. whispered words", 1), "a quiet tail is still sent");

        let asr = Arc::new(MockTranscriber::new("x"));
        let out = dictate(&asr, &cfg, &clip(0.3, 1_000), &pre).await;
        assert_eq!((out.raw.as_str(), asr.calls()), ("Hello.", 0), "a tail too short to hold a word is not sent");

        let asr = Arc::new(MockTranscriber::new("x").script([Err(ErrorKind::NoSpeech)]));
        assert_eq!(dictate(&asr, &cfg, &clip(0.0, 8_000), &pre).await.raw, "Hello.", "nothing heard in the tail");
        let asr = Arc::new(MockTranscriber::new("Hello. World, all of it").script([Err(ErrorKind::Network)]));
        let out = dictate(&asr, &cfg, &clip(0.3, 8_000), &pre).await;
        assert_eq!((out.raw.as_str(), out.asr_audio_ms, asr.calls()), ("Hello. World, all of it", 1_500, 2));
    }

    #[test]
    fn a_transcript_takes_the_language_its_engine_reported() {
        assert_eq!(transcript_lang(Some("zh-CN"), "うん、接下来"), Lang::Zh);
        assert_eq!(transcript_lang(None, "明日の会議"), Lang::Ja);
        assert_eq!(transcript_lang(Some("ko"), "hello"), Lang::En, "no prompt set for it: the script decides");
    }

    #[test]
    fn a_form_scoped_to_a_language_waits_for_the_engine_to_report_it() {
        assert_eq!(spoken_forms_lang(Some("ja-JP"), "hello"), Some(Lang::Ja));
        assert_eq!(spoken_forms_lang(None, "明日の会議"), Some(Lang::Ja));
        assert_eq!(spoken_forms_lang(Some(""), "Thanks"), Some(Lang::En), "no language reported: the script decides");
        for other in ["fr", "ko", "de", "French", "mn-Cyrl"] {
            assert_eq!(spoken_forms_lang(Some(other), "hello"), None, "{other} was reported");
        }
    }
}
