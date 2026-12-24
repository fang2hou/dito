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
    desk: Mutex<Desk>,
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
    /// The cloud model in use when the run began.
    cloud: Option<String>,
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

    fn start(
        &mut self,
        deps: NotesDeps,
        meeting: i64,
        purpose: Purpose,
        turn: &Arc<tokio::sync::Mutex<()>>,
    ) -> watch::Receiver<NotesView> {
        self.put_away(meeting);
        let seed = self.seed.take_if(|(seeded, _)| *seeded == meeting).map(|(_, notes)| notes);
        let (status, cloud) = (deps.status.clone(), deps.source.cloud());
        let handle = spawn(deps, meeting, purpose, seed, turn.clone());
        let view = handle.subscribe();
        self.runs.insert(meeting, Run { handle, status, cloud });
        view
    }
}

impl MeetingNotes {
    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().expect("meeting notes mutex poisoned")
    }

    /// The panel opens on `meeting`. Notes of the meeting being recorded are written while it is open; for an ended
    /// meeting it shows the run that is writing, or what is saved. Needs a Tokio runtime, as every start does.
    pub fn open(&self, deps: NotesDeps, meeting: i64) -> watch::Receiver<NotesView> {
        let recording = records(&deps.status, meeting);
        let mut desk = self.desk();
        if let Some(run) = desk.runs.get(&meeting)
            && !(recording && run.handle.view().ended)
        {
            return run.handle.subscribe();
        }
        let purpose = if recording { Purpose::Live } else { Purpose::Read };
        desk.start(deps, meeting, purpose, &self.turn)
    }

    /// The panel on `meeting` closed. During the recording this ends the work and cancels a request in flight. After
    /// it, writing goes on, and a failure stays for the next time the panel opens.
    pub fn close(&self, meeting: i64) {
        let mut desk = self.desk();
        let Some(run) = desk.runs.get(&meeting) else { return };
        if records(&run.status, meeting) || run.handle.is_over() && !run.handle.view().stale.memo {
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
        desk.start(deps, meeting, Purpose::Finish { cloud }, &self.turn)
    }

    /// The transcript was deleted, and its notes with it.
    pub fn forget(&self, meeting: i64) {
        let mut desk = self.desk();
        desk.runs.remove(&meeting);
        desk.seed.take_if(|(seeded, _)| *seeded == meeting);
    }

    /// The chat model or its settings changed. A model that could not start is no longer the answer, and neither is a
    /// failure of another model: the panel offers to write again instead.
    pub fn model_changed(&self, cloud: Option<&str>) {
        let mut desk = self.desk();
        let outdated: Vec<i64> = desk
            .runs
            .iter()
            .filter(|(_, run)| {
                let view = run.handle.view();
                matches!(view.phase, NotesPhase::Unavailable(_))
                    || view.ended && view.stale.memo && run.handle.is_over() && run.cloud.as_deref() != cloud
            })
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
            desk.start(deps, meeting, Purpose::Finish { cloud: None }, &self.turn);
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
