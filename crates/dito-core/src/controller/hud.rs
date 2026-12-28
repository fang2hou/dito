use tokio::sync::watch;

use crate::config::RecordMode;
use crate::error::ErrorKind;
use crate::intent::Intent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorAction {
    Retry,
    OpenSettings,
    /// The failure left nothing to run again (a command, or a text that could be neither inserted nor copied): the
    /// capsule keeps only its close button (`design:hud`, 21.03.3).
    CloseOnly,
}

/// Palette selector for the HUD: gold for dictation, ocean blue for command mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunKind {
    #[default]
    Dictation,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    /// Never `Intent::Cancel`.
    pub intent: Intent,
    pub percent: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultWrite {
    ReplaceSelection,
    InsertAtCursor,
    /// Reply results and uneditable selections are never written over the source text.
    CopyOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HudState {
    Hidden,
    Listening {
        mode: RecordMode,
    },
    Transcribing,
    Polishing,
    Inserted,
    Copied,
    /// Polishing failed and the original text was inserted (`design:hud/states/not-polished`).
    NotPolished,
    /// As `NotPolished`, with the original text on the clipboard instead.
    NotPolishedCopied,
    Error {
        kind: ErrorKind,
        detail: String,
        action: ErrorAction,
    },
    /// Command instruction routed to `Intent::None`; shows a transient notice without buttons.
    NotRecognized,
    Thinking,
    Working,
    Choosing {
        choices: Vec<Choice>,
    },
    TypingInstruction,
    NeedsText,
    Answer {
        text: String,
    },
    Confirm {
        text: String,
        write: ResultWrite,
    },
    Replaced,
}

impl HudState {
    /// A dictation or a command is recording or needs its models.
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Listening { .. } | Self::Transcribing | Self::Polishing | Self::Thinking | Self::Working)
    }

    /// For work that leaves a local model to the user: never returns once the controller is gone.
    pub(crate) async fn wait_until_busy(hud: &mut watch::Receiver<Self>) {
        if hud.wait_for(Self::is_busy).await.is_err() {
            std::future::pending().await
        }
    }
}
