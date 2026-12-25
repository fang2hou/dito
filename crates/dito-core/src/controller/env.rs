use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

use super::recorder_error::RecorderError;
use crate::audio::AudioClip;
use crate::config::{ConfigStore, InsertMethod};
use crate::factory::Engines;
use crate::i18n::Lang;
use crate::store::Store;
use crate::surrounding::Surrounding;
use crate::transcription::{TranscriptionStatus, VoiceDetectors};

pub trait Recorder: Send + Sync {
    fn start(&self) -> Result<(), RecorderError>;
    fn stop(&self) -> AudioClip;
    /// The same clip as [`Recorder::stop`] for a recording that was cancelled or abandoned, without waiting for audio
    /// still on its way from the device.
    fn abort(&self) -> AudioClip {
        self.stop()
    }
    /// Smoothed input level 0..1 for the waveform.
    fn level(&self) -> f32;
    /// The samples of the recording in progress as they arrive, for recognizing finished spans while the user still
    /// speaks. `None` when the recorder has no live buffer.
    fn tap(&self) -> Option<SampleTap> {
        None
    }
}

/// A read-only view of one recording's 16 kHz buffer, which only grows until the recording stops. Every read copies
/// under a short lock, so recognition and voice detection never hold the audio thread's lock.
#[derive(Clone)]
pub struct SampleTap(Arc<Mutex<Vec<f32>>>);

impl SampleTap {
    pub fn new(samples: Arc<Mutex<Vec<f32>>>) -> Self {
        Self(samples)
    }

    /// The samples from `from` on; empty when nothing new has arrived or the recording has stopped.
    pub fn read_from(&self, from: usize) -> Vec<f32> {
        self.0.lock().map(|samples| samples.get(from..).map(<[f32]>::to_vec).unwrap_or_default()).unwrap_or_default()
    }

    /// The samples of `range`, or `None` once the buffer no longer holds all of it.
    pub fn read(&self, range: Range<usize>) -> Option<Vec<f32>> {
        self.0.lock().ok()?.get(range).map(<[f32]>::to_vec)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Inserted,
    /// There was no place to insert; the text is on the clipboard.
    Copied,
    Failed(String),
}

pub trait Sink: Send + Sync {
    fn deliver(&self, text: &str, method: InsertMethod) -> Delivery;
    /// Puts `text` on the clipboard and nowhere else, whether or not a text target is focused. `Copied` or `Failed`.
    fn copy(&self, text: &str) -> Delivery;
}

/// Reads the selection when a command starts and again when its recording ends.
pub trait SelectionSource: Send + Sync {
    /// The selected text and the text around it in the focused element of the app in front, read through
    /// Accessibility, or copied from an app without Accessibility text. `None`: nothing is selected and the field has
    /// no text, or it cannot be read; the second reading of a run then keeps the first.
    ///
    /// Without `surrounding` the text around the selection is not read at all, and the reading has none. An empty
    /// selection is then `None` unless the field is sure to hold text.
    fn capture(&self, surrounding: bool) -> Option<Arc<dyn CapturedSelection>>;

    /// The text around the cursor of the focused field of the app in front when a dictation starts, read through
    /// Accessibility alone and only as reference for polish. A selection is left out of it, because the dictated text
    /// replaces it. `None` when it cannot be read that way, without falling back to the clipboard, and for a field that
    /// may hold secrets (a password field, secure keyboard entry, a terminal). Blocking.
    fn cursor_context(&self) -> Option<Surrounding> {
        None
    }
}

/// What was read from the focused element.
pub trait CapturedSelection: Send + Sync {
    /// The selected text; empty when nothing is selected and only the field's text was read.
    fn text(&self) -> &str;
    /// The rest of the field's text, as reference only: it is never the text a tool works on. `None` when it was not
    /// asked for, the field exposes no text beyond the selection, or the field may hold secrets (a password field,
    /// secure keyboard entry, a terminal).
    fn surrounding(&self) -> Option<&Surrounding>;
    /// Whether the text can be written over. A preview, a web page or a read-only view cannot: a tool that would
    /// replace the selection leaves its result to be copied instead.
    fn editable(&self) -> bool;
    /// Gives keyboard focus back to the source app if a Dito window took it, then writes `text` over the selection.
    /// Blocking. Only called when there is a selection.
    fn replace(&self, text: &str, method: InsertMethod) -> Delivery;
}

/// Reads a dictation again where it was inserted, to learn the words the user corrected. Both calls block.
pub trait CorrectionSource: Send + Sync {
    /// Remembers where `inserted` stands, right after its insertion, without keeping any text of the field. `None`
    /// where it is not certain, and in a field that is never read: a password field, a terminal, or any field during
    /// secure keyboard entry.
    fn mark(&self, inserted: &str) -> Option<Box<dyn InsertedSpan>>;
    /// The reading of Japanese, Chinese or Korean text in lowercase Latin letters, to tell a misheard word from
    /// another one.
    fn reading(&self, text: &str, lang: Option<Lang>) -> Option<String>;
}

pub trait InsertedSpan: Send {
    /// The text that stands there now. `None` when another field has the focus, the field may no longer be read, or
    /// the span is not found for certain. Blocking.
    fn read_back(&self) -> Option<String>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppInfo {
    pub name: String,
    pub bundle_id: String,
}

pub trait Frontmost: Send + Sync {
    fn frontmost(&self) -> AppInfo;
}

/// Warms the insertion target's accessibility state when recording starts, so lazily built trees (Electron/Chromium)
/// are ready by delivery.
pub trait FocusWarmer: Send + Sync {
    fn warm(&self);
}

pub trait MusicMute: Send + Sync {
    /// Dropping the session restores the previous state.
    fn mute_if_active(&self) -> Box<dyn MuteSession>;
}

pub trait MuteSession: Send {}

#[derive(Clone)]
pub struct Env {
    pub recorder: Arc<dyn Recorder>,
    pub sink: Arc<dyn Sink>,
    pub frontmost: Arc<dyn Frontmost>,
    pub focus_warmer: Arc<dyn FocusWarmer>,
    pub music_mute: Arc<dyn MusicMute>,
    pub selection: Arc<dyn SelectionSource>,
    pub corrections: Arc<dyn CorrectionSource>,
}

pub struct Deps {
    pub env: Env,
    pub config: Arc<ConfigStore>,
    pub store: Arc<Store>,
    pub engines: Arc<dyn Engines>,
    /// Where recordings are kept for replay and re-transcription. `None` disables saving.
    pub audio_dir: Option<PathBuf>,
    /// Voice detectors that find where a dictation can be cut, so its finished spans are recognized while the user
    /// still speaks. `None` recognizes every dictation after its recording ends.
    pub detectors: Option<Arc<dyn VoiceDetectors>>,
    /// The meeting transcription's status: while a session runs, it keeps the speech engine busy and dictation does
    /// not recognize spans early.
    pub meeting: Option<watch::Receiver<TranscriptionStatus>>,
}
