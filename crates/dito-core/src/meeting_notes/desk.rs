//! Holds the notes of every meeting being written or shown, so writing outlives the panel that asked for it.
//!
//! Three things start a run: the panel opening ([`MeetingNotes::open`]), a button in it ([`MeetingNotes::write`]) and
//! the end of a recording ([`MeetingNotes::follow`]). Only the last one writes without being asked, and only with a
//! model on this Mac.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::watch;

use super::prompt::Notes;
use super::runner::{NotesDeps, NotesHandle, NotesPhase, NotesView, Purpose, spawn};
use crate::transcription::TranscriptionStatus;

#[derive(Default)]
pub struct MeetingNotes {
    desk: Arc<Mutex<Desk>>,
    /// Runs ask a local model one at a time, so a long memo never uses up the time limit of another request.
    turn: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct Desk {
    runs: HashMap<i64, Run>,
    /// The notes of the run that was put away last, topic hints included, for the next run of the same meeting.
    seed: Option<(i64, Notes)>,
}

struct Run {
    handle: NotesHandle,
    status: watch::Receiver<TranscriptionStatus>,
    /// The panel is open on the meeting.
    shown: bool,
}

fn records(status: &watch::Receiver<TranscriptionStatus>, meeting: i64) -> bool {
    status.borrow().state.transcript_id() == Some(meeting)
}

impl Desk {
    fn put_away(&mut self, meeting: i64) {
        if let Some(notes) = self.runs.remove(&meeting).and_then(|run| run.handle.view().notes) {
            self.seed = Some((meeting, notes));
        }
    }

    /// The memo of a finished run is saved, so the run is only kept for an open panel, or to tell the next one about a
    /// failure.
    fn drop_finished(&mut self) {
        self.runs.retain(|_, run| run.shown || !run.handle.is_over() || run.handle.view().stale.memo);
    }
}

impl MeetingNotes {
    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().expect("meeting notes mutex poisoned")
    }

    fn start(
        &self,
        desk: &mut Desk,
        deps: NotesDeps,
        meeting: i64,
        purpose: Purpose,
        shown: bool,
    ) -> watch::Receiver<NotesView> {
        desk.put_away(meeting);
        let seed = desk.seed.take_if(|(seeded, _)| *seeded == meeting).map(|(_, notes)| notes);
        let status = deps.status.clone();
        let handle = spawn(deps, meeting, purpose, seed, self.turn.clone());
        let view = handle.subscribe();
        desk.runs.insert(meeting, Run { handle, status, shown });
        let (mut over, desk) = (view.clone(), Arc::downgrade(&self.desk));
        tokio::spawn(async move {
            while over.changed().await.is_ok() {}
            if let Some(desk) = desk.upgrade() {
                desk.lock().expect("meeting notes mutex poisoned").drop_finished();
            }
        });
        view
    }

    /// The panel opens on `meeting`. Notes of the meeting being recorded are written while it is open; for an ended
    /// meeting it shows the run that is writing, or what is saved. Needs a Tokio runtime, as every start does.
    pub fn open(&self, deps: NotesDeps, meeting: i64) -> watch::Receiver<NotesView> {
        let recording = records(&deps.status, meeting);
        let mut desk = self.desk();
        if let Some(run) = desk.runs.get_mut(&meeting)
            && !(recording && run.handle.view().ended)
        {
            run.shown = true;
            return run.handle.subscribe();
        }
        let purpose = if recording { Purpose::Live } else { Purpose::Read };
        self.start(&mut desk, deps, meeting, purpose, true)
    }

    /// The panel on `meeting` closed. During the recording this ends the work and cancels a request in flight. After
    /// it, writing goes on, and a failed memo stays for the next time the panel opens. A model that could not start has
    /// been seen, and has no retry of its own: the panel offers to write again next time.
    pub fn close(&self, meeting: i64) {
        let mut desk = self.desk();
        let Some(run) = desk.runs.get_mut(&meeting) else { return };
        run.shown = false;
        let view = run.handle.view();
        let keeps_failure = view.stale.memo && !matches!(view.phase, NotesPhase::Unavailable(_));
        if records(&run.status, meeting) || run.handle.is_over() && !keeps_failure {
            desk.put_away(meeting);
        }
    }

    /// The user asked for what the memo of an ended meeting leaves out. `cloud` names the cloud model the panel said
    /// the transcript goes to.
    pub fn write(&self, deps: NotesDeps, meeting: i64, cloud: Option<String>) -> watch::Receiver<NotesView> {
        let mut desk = self.desk();
        if let Some(run) = desk.runs.get(&meeting)
            && matches!(run.handle.view().phase, NotesPhase::Working { .. })
        {
            return run.handle.subscribe();
        }
        self.start(&mut desk, deps, meeting, Purpose::Finish { cloud }, true)
    }

    /// The transcript was deleted, and its notes with it.
    pub fn forget(&self, meeting: i64) {
        let mut desk = self.desk();
        desk.runs.remove(&meeting);
        desk.seed.take_if(|(seeded, _)| *seeded == meeting);
    }

    /// The chat model or its settings changed, so a model that could not start is no longer the answer: the panel offers
    /// to write again instead.
    pub fn model_changed(&self) {
        let mut desk = self.desk();
        let outdated: Vec<i64> = desk
            .runs
            .iter()
            .filter(|(_, run)| matches!(run.handle.view().phase, NotesPhase::Unavailable(_)))
            .map(|(meeting, _)| *meeting)
            .collect();
        for meeting in outdated {
            desk.put_away(meeting);
        }
    }

    /// Whether anything is shown or written for `meeting`.
    pub fn holds(&self, meeting: i64) -> bool {
        self.desk().runs.contains_key(&meeting)
    }

    /// Finishes the notes of each meeting as its recording ends, unless the chat model in use is a cloud model.
    /// Returns when the session is gone.
    pub async fn follow(&self, mut status: watch::Receiver<TranscriptionStatus>, deps: impl Fn() -> NotesDeps) {
        let mut recorded = None;
        loop {
            let now = status.borrow_and_update().state.transcript_id();
            if now != recorded {
                if let Some(meeting) = recorded {
                    self.ended(deps(), meeting);
                }
                if let Some(meeting) = now {
                    self.recorded_again(meeting);
                }
                recorded = now;
            }
            if status.changed().await.is_err() {
                return;
            }
        }
    }

    /// An open panel has a run of its own, which writes the last memo.
    fn ended(&self, deps: NotesDeps, meeting: i64) {
        let mut desk = self.desk();
        if deps.source.cloud().is_none() && !desk.runs.contains_key(&meeting) {
            self.start(&mut desk, deps, meeting, Purpose::Finish { cloud: None }, false);
        }
    }

    /// What an earlier recording of the meeting left makes room for the notes of this one.
    fn recorded_again(&self, meeting: i64) {
        let mut desk = self.desk();
        if desk.runs.get(&meeting).is_some_and(|run| run.handle.view().ended) {
            desk.put_away(meeting);
        }
    }
}

#[cfg(test)]
mod tests;
