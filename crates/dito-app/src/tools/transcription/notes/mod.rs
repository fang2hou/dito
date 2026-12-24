//! The meeting notes beside the open transcript, live while it records (`design:tools/recording/live-notes`) and as they
//! were saved after it (`design:tools/detail/meeting-notes`). This module is the recording page's side of them: whether
//! the panel is open and how far its slide has come, the notes it follows, and the questions asked from it. The notes
//! themselves are held and written by `dito_core::meeting_notes`; `panel` draws them.

mod ask;
mod panel;
mod reveal;

use std::time::Instant;

use dito_core::meeting_notes::{Left, NotesPhase, NotesView, Stale};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::sync::watch;

pub(super) use self::ask::Ask;
pub(super) use self::panel::{PANEL_W, view as panel_view};
use self::reveal::{Reveal, compact_for};
use super::TranscriptionPage;
use crate::services;
use crate::tools::chat::Handoff;
use crate::ui;

/// The panel and the transcript trade 340 pt of width plus the 16 pt gap between them.
pub(super) const GAP: f32 = 16.;

/// What the recording page tells the window around it.
#[derive(Clone)]
pub(crate) enum TranscriptionEvent {
    /// A question asked in the panel goes on in Chat.
    OpenInChat(Handoff),
}

pub(super) struct NotesPane {
    /// The user's choice. It ends with the transcript on screen, not with a switch to another page.
    pub open: bool,
    reveal: Reveal,
    /// Transcript and notes take turns, because the page is too narrow for both.
    pub compact: bool,
    /// The meeting whose notes the panel follows.
    meeting: Option<i64>,
    pub view: NotesView,
    #[cfg(feature = "screenshots")]
    shot_view: Option<NotesView>,
    watching: Option<Task<()>>,
    pub scroll: ScrollHandle,
    pub ask: Ask,
    _config: Option<Task<()>>,
}

impl NotesPane {
    pub fn new(ask: Ask) -> Self {
        Self {
            open: false,
            reveal: Reveal::new(),
            compact: false,
            meeting: None,
            view: NotesView {
                phase: NotesPhase::Waiting,
                notes: None,
                stale: Stale::default(),
                ended: false,
                left: Left::default(),
                seq: 0,
            },
            #[cfg(feature = "screenshots")]
            shot_view: None,
            watching: None,
            scroll: ScrollHandle::new(),
            ask,
            _config: None,
        }
    }

    /// How far the panel has come, for the width, and how far it has faded in.
    pub fn sample(&self, now: Instant) -> (f32, f32) {
        self.reveal.sample(now)
    }

    pub fn settled(&self, now: Instant) -> bool {
        self.reveal.settled(now)
    }

    /// Aims the motion at the open or closed panel.
    pub fn retarget(&mut self, motion: ui::Motion, now: Instant) {
        self.reveal.retarget(self.open, motion, now);
    }

    /// Moves to the closed pose without motion, for a panel that closes because its transcript went away.
    fn settle_closed(&mut self, now: Instant) {
        self.reveal.close_now(now);
    }

    /// Follows the width the page has: side by side while 776 pt fit, taking turns below that.
    pub fn follow_width(&mut self, width: Option<f32>) {
        let Some(width) = width else { return };
        self.compact = compact_for(width, self.compact);
    }

    /// Whether anything of the panel is drawn.
    pub fn visible(&self, now: Instant) -> bool {
        self.open || self.sample(now).0 > 0.001 || self.sample(now).1 > 0.001
    }

    fn panel_view(&self) -> &NotesView {
        #[cfg(feature = "screenshots")]
        if let Some(view) = &self.shot_view {
            return view;
        }
        &self.view
    }
}

impl TranscriptionPage {
    /// The book button: opens or closes the panel. Only the open transcript has notes, and only while it is the one
    /// on screen.
    pub(super) fn toggle_notes(&mut self, cx: &mut Context<Self>) {
        if !self.detail_shown() {
            return;
        }
        self.notes.open = !self.notes.open;
        self.notes.retarget(ui::Motion::system(), Instant::now());
        self.sync_notes(cx);
        cx.notify();
    }

    /// Follows the notes of the transcript the panel is open on, and none otherwise.
    pub(super) fn sync_notes(&mut self, cx: &mut Context<Self>) {
        let wanted = self
            .open
            .as_ref()
            .map(|open| open.summary.id)
            .filter(|_| self.notes.open && self.detail_shown() && self.active);
        let resumed = wanted.is_some_and(|id| self.status.state.transcript_id() == Some(id)) && self.notes.view.ended;
        if self.notes.meeting == wanted && !resumed {
            return;
        }
        self.leave_notes();
        if let Some(id) = wanted {
            self.enter_notes(id, cx);
        }
    }

    /// The transcript on screen changed or the page left it: a panel for another meeting would be wrong.
    pub(super) fn close_notes_for_other_meeting(&mut self, cx: &mut Context<Self>) {
        let on_screen = self.open.as_ref().map(|open| open.summary.id).filter(|_| self.detail_shown());
        if self.notes.open && on_screen != self.notes.meeting {
            self.notes.open = false;
            self.notes.settle_closed(Instant::now());
        }
        if self.notes.ask.meeting.is_some() && self.notes.ask.meeting != on_screen {
            self.ask_reset();
        }
        self.sync_notes(cx);
    }

    fn enter_notes(&mut self, id: i64, cx: &mut Context<Self>) {
        let view = {
            let _runtime = self.st.rt.enter();
            let deps = services::meeting_notes_deps(&self.st, self.status_source());
            self.st.meeting_notes.open(deps, id)
        };
        if !view.borrow().ended {
            services::warm_on_demand(&self.st);
        }
        self.notes.meeting = Some(id);
        self.follow_notes(view, cx);
        self.watch_chat_model(cx);
    }

    /// Writes what the notes on screen leave out. `cloud` is the cloud model the panel named, if it named one.
    fn write_notes(&mut self, cloud: Option<String>, cx: &mut Context<Self>) {
        let Some(id) = self.notes.meeting else { return };
        let view = {
            let _runtime = self.st.rt.enter();
            let deps = services::meeting_notes_deps(&self.st, self.status_source());
            self.st.meeting_notes.write(deps, id, cloud)
        };
        self.follow_notes(view, cx);
        cx.notify();
    }

    fn follow_notes(&mut self, mut rx: watch::Receiver<NotesView>, cx: &mut Context<Self>) {
        self.notes.view = rx.borrow_and_update().clone();
        self.notes.watching = Some(cx.spawn(async move |this, cx| {
            while rx.changed().await.is_ok() {
                let view = rx.borrow_and_update().clone();
                if this
                    .update(cx, |page, cx| {
                        page.notes.view = view;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn leave_notes(&mut self) {
        if let Some(id) = self.notes.meeting.take() {
            self.st.meeting_notes.close(id);
        }
        self.notes.watching = None;
        self.notes._config = None;
    }

    /// A changed or newly downloaded chat model brings the notes of a recording that could not start back to life, and
    /// offers to write those of an ended meeting again.
    fn watch_chat_model(&mut self, cx: &mut Context<Self>) {
        let mut model = services::ChatModelWatch::new(self.st.cfg.subscribe(), self.st.models.subscribe());
        self.notes._config = Some(cx.spawn(async move |this, cx| {
            while model.changed().await {
                let followed = this.update(cx, |page, cx| {
                    let notes = &page.st.meeting_notes;
                    notes.model_changed(services::cloud_chat_model(&page.st.cfg.get()).as_deref());
                    if let Some(id) = page.notes.meeting.filter(|id| !notes.holds(*id)) {
                        page.enter_notes(id, cx);
                    }
                    cx.notify();
                });
                if followed.is_err() {
                    break;
                }
            }
        }));
    }

    pub(super) fn open_chat_model_settings(&self, cx: &mut Context<Self>) {
        crate::settings::open_text_model(self.st.clone(), cx);
    }

    /// Keeps the frames coming while the panel moves.
    pub(super) fn keep_notes_moving(&self, window: &mut Window) {
        if !self.notes.settled(Instant::now()) {
            window.request_animation_frame();
        }
    }
}

#[cfg(feature = "screenshots")]
impl TranscriptionPage {
    /// Freeze the panel's presentation without changing the recording or its notes.
    pub fn pose_notes(&mut self, view: Option<NotesView>, cx: &mut Context<Self>) {
        if view.is_some() && !self.notes.open {
            self.toggle_notes(cx);
        }
        self.notes.shot_view = view;
        cx.notify();
    }

    /// Asks `question` about the meeting on screen, as typing it and pressing Enter does.
    pub fn pose_ask(&mut self, question: &str, window: &mut Window, cx: &mut Context<Self>) {
        let composer = self.notes.ask.composer.clone();
        composer.update(cx, |state, cx| state.set_value(question, window, cx));
        self.ask_send(window, cx);
    }

    /// Shows a finished question and answer in the panel without a model, to film how a reply is drawn.
    pub fn pose_conversation(&mut self, question: &str, answer: &str, cx: &mut Context<Self>) {
        self.notes.ask.pose(question, answer);
        cx.notify();
    }

    pub fn pose_conversation_reset(&mut self, cx: &mut Context<Self>) {
        self.ask_reset();
        cx.notify();
    }
}
