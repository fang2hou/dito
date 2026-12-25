use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::chat::Limits;
use crate::controller::HudState;
use crate::meeting_notes::prompt::tests::UNREADABLE_MEMOS;
use crate::meeting_notes::runner::tests::{Scripted, deps, recording};
use crate::meeting_notes::{Left, ModelFuture, NotesModel, NotesModelSource, Stale, Unavailable};
use crate::store::{Sources, Speaker, Store};
use crate::transcription::SessionState;

/// A local model on its way into memory. As with an embedded one, a load whose caller goes away runs to its end, and
/// until then the model refuses every request.
#[derive(Default)]
struct Memory {
    load_ms: AtomicU64,
    loads: AtomicUsize,
    loaded: AtomicBool,
    one_load: tokio::sync::Mutex<()>,
    stopping_until: Mutex<Option<Instant>>,
}

struct Load<'a> {
    memory: &'a Memory,
    until: Instant,
}

impl Drop for Load<'_> {
    fn drop(&mut self) {
        if !self.memory.loaded.load(Ordering::SeqCst) {
            *self.memory.stopping_until.lock().unwrap() = Some(self.until);
        }
    }
}

impl Memory {
    fn stopping(&self) -> bool {
        self.stopping_until.lock().unwrap().is_some_and(|until| Instant::now() < until)
    }

    async fn load(&self) -> Result<(), Unavailable> {
        let _one_load = self.one_load.lock().await;
        if self.stopping() {
            return Err(Unavailable::ModelFailed("model is stopping".into()));
        }
        if !self.loaded.load(Ordering::SeqCst) {
            self.loads.fetch_add(1, Ordering::SeqCst);
            let time = Duration::from_millis(self.load_ms.load(Ordering::SeqCst));
            let _load = Load { memory: self, until: Instant::now() + time };
            tokio::time::sleep(time).await;
            self.loaded.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// The chat model of the settings, which a test replaces as the user would.
struct Chat {
    model: Arc<Scripted>,
    cloud: Mutex<Option<String>>,
    broken: Mutex<bool>,
    memory: Memory,
}

impl NotesModelSource for Chat {
    fn stopping(&self) -> bool {
        self.memory.stopping()
    }

    fn cloud(&self) -> Option<String> {
        self.cloud.lock().unwrap().clone()
    }

    fn model(&self) -> ModelFuture<'_> {
        Box::pin(async {
            if *self.broken.lock().unwrap() {
                return Err(Unavailable::ModelFailed("not downloaded".into()));
            }
            let cloud = self.cloud();
            if cloud.is_none() {
                self.memory.load().await?;
            }
            Ok(NotesModel {
                model: self.model.clone(),
                limits: Limits::local(None),
                cloud,
                thinking_off: true,
                max_tokens: None,
            })
        })
    }
}

struct Rig {
    store: Arc<Store>,
    status: watch::Sender<TranscriptionStatus>,
    dictation: watch::Sender<HudState>,
    chat: Arc<Chat>,
    notes: Arc<MeetingNotes>,
}

impl Rig {
    /// The app after its start: `cloud` is the cloud chat model in use, if it is one.
    fn new(cloud: Option<&str>) -> Self {
        let rig = Self {
            store: Arc::new(Store::open_in_memory().unwrap()),
            status: watch::channel(TranscriptionStatus::default()).0,
            dictation: watch::channel(HudState::Hidden).0,
            chat: Arc::new(Chat {
                model: Arc::default(),
                cloud: Mutex::new(cloud.map(Into::into)),
                broken: Mutex::default(),
                memory: Memory::default(),
            }),
            notes: Arc::default(),
        };
        let (notes, status, deps) = (rig.notes.clone(), rig.status.subscribe(), rig.deps_source());
        tokio::spawn(async move { notes.follow(status, deps).await });
        rig
    }

    fn deps_source(&self) -> impl Fn() -> NotesDeps + Send + use<> {
        let (store, status, dictation, chat) =
            (self.store.clone(), self.status.subscribe(), self.dictation.subscribe(), self.chat.clone());
        move || NotesDeps { dictation: dictation.clone(), ..deps(&store, status.clone(), chat.clone()) }
    }

    fn deps(&self) -> NotesDeps {
        self.deps_source()()
    }

    fn meeting(&self) -> i64 {
        self.store.create_transcript(0, Sources::default()).unwrap()
    }

    /// One long paragraph fills a request, so a meeting with `n` of them needs `n` requests.
    fn say_long(&self, meeting: i64, n: u64) {
        for i in 0..n {
            self.say(meeting, i * 60_000, &"あ".repeat(3_100));
        }
    }

    fn say(&self, meeting: i64, start_ms: u64, text: &str) {
        let p = self.store.add_paragraph(meeting, Speaker::Others, start_ms, start_ms + 2_000, text).unwrap();
        self.store.finish_paragraph(p, text, None).unwrap();
    }

    async fn record(&self, meeting: i64) {
        let closed = self.store.get_transcript(meeting).unwrap().unwrap().paragraphs.len();
        self.status.send_replace(recording(meeting, false, closed));
        self.wait(30).await;
    }

    fn end(&self) {
        self.status.send_modify(|s| s.state = SessionState::Idle);
    }

    fn requests(&self) -> usize {
        self.chat.model.requests.lock().unwrap().len()
    }

    fn slow(&self, ms: u32) {
        self.chat.model.memo_delay_ms.store(ms, Ordering::SeqCst);
    }

    fn saved_ms(&self, meeting: i64) -> Option<u64> {
        self.store.load_meeting_notes(meeting).unwrap().map(|saved| saved.covered_ms)
    }

    /// The user picks another chat model in the settings.
    fn choose(&self, cloud: Option<&str>) {
        *self.chat.cloud.lock().unwrap() = cloud.map(Into::into);
        self.notes.model_changed();
    }

    fn over(&self, meeting: i64) -> bool {
        self.notes.desk().runs.get(&meeting).is_none_or(|run| run.handle.is_over())
    }

    async fn wait(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    async fn until(&self, what: &str, mut ok: impl FnMut() -> bool) {
        for _ in 0..300 {
            if ok() {
                return;
            }
            self.wait(10).await;
        }
        panic!("timed out waiting for {what}");
    }
}

async fn settled(view: &mut watch::Receiver<NotesView>) -> NotesView {
    let settled = tokio::time::timeout(Duration::from_secs(5), view.wait_for(|v| v.left != Left::Unread)).await;
    settled.expect("the panel learns what is left").unwrap().clone()
}

#[tokio::test]
async fn opening_an_ended_meeting_only_reads_whatever_the_model_is() {
    for cloud in [None, Some("cloud")] {
        let rig = Rig::new(cloud);
        let (silent, none) = (rig.meeting(), rig.meeting());
        rig.say_long(none, 2);
        assert_eq!(settled(&mut rig.notes.open(rig.deps(), silent)).await.left, Left::NoSpeech);
        let view = settled(&mut rig.notes.open(rig.deps(), none)).await;
        assert_eq!((view.left, view.notes, view.ended), (Left::Speech, None, true));
        assert_eq!(rig.requests(), 0);

        rig.notes.write(rig.deps(), none, cloud.map(Into::into));
        rig.until("the whole memo", || rig.saved_ms(none) == Some(62_000)).await;
        rig.until("the run to end", || rig.over(none)).await;
        rig.notes.close(none);
        rig.say(none, 120_000, "later speech");
        let asked = rig.requests();
        let view = settled(&mut rig.notes.open(rig.deps(), none)).await;
        assert_eq!((view.left, view.notes.unwrap().memo.covered_ms), (Left::Speech, 62_000), "the memo stops early");
        assert_eq!(rig.requests(), asked, "opening it again asks nothing");
    }
}

#[tokio::test]
async fn a_local_model_finishes_the_notes_when_the_meeting_ends() {
    let rig = Rig::new(None);
    let never_opened = rig.meeting();
    rig.say_long(never_opened, 2);
    rig.record(never_opened).await;
    rig.end();
    rig.until("notes nobody opened", || rig.saved_ms(never_opened) == Some(62_000)).await;

    let closed = rig.meeting();
    rig.record(closed).await;
    rig.notes.open(rig.deps(), closed);
    rig.notes.close(closed);
    rig.say(closed, 0, "said after the panel closed");
    rig.end();
    rig.until("notes of the closed panel", || rig.saved_ms(closed) == Some(2_000)).await;

    let silent = rig.meeting();
    let asked = rig.requests();
    rig.record(silent).await;
    rig.end();
    rig.wait(50).await;
    assert_eq!(settled(&mut rig.notes.open(rig.deps(), silent)).await.left, Left::NoSpeech);
    assert_eq!(rig.requests(), asked);
}

#[tokio::test]
async fn a_cloud_model_writes_the_last_memo_only_for_a_panel_open_at_the_end() {
    let rig = Rig::new(Some("cloud"));
    let closed = rig.meeting();
    rig.say_long(closed, 1);
    rig.record(closed).await;
    rig.end();
    rig.wait(100).await;
    assert_eq!(rig.requests(), 0, "the panel is closed, so nothing is sent");

    let open = rig.meeting();
    rig.record(open).await;
    rig.notes.open(rig.deps(), open);
    rig.say_long(open, 2);
    rig.end();
    rig.notes.close(open);
    rig.until("the last memo", || rig.saved_ms(open) == Some(62_000)).await;
}

#[tokio::test]
async fn two_meetings_are_written_in_turns_while_a_third_is_recorded() {
    let rig = Rig::new(None);
    rig.slow(40);
    let (first, second, third) = (rig.meeting(), rig.meeting(), rig.meeting());
    rig.say_long(first, 3);
    rig.say_long(second, 3);
    rig.record(first).await;
    rig.end();
    rig.record(second).await;
    // The scripted model fails the test when two requests overlap.
    rig.record(third).await;
    rig.until("both", || [first, second].iter().all(|m| rig.saved_ms(*m) == Some(122_000))).await;
    assert_eq!(rig.chat.model.memos(), 6);
    assert!(!rig.notes.holds(third), "a recording without a panel has no notes yet");
}

#[tokio::test]
async fn deleting_a_meeting_stops_its_notes() {
    let rig = Rig::new(None);
    rig.slow(100);
    let meeting = rig.meeting();
    rig.say_long(meeting, 3);
    rig.notes.write(rig.deps(), meeting, None);
    rig.until("the first request", || rig.requests() == 1).await;
    rig.store.delete_transcript(meeting).unwrap();
    rig.notes.forget(meeting);
    rig.until("the request to stop", || rig.chat.model.in_flight.load(Ordering::SeqCst) == 0).await;
    rig.wait(150).await;
    assert_eq!((rig.requests(), rig.saved_ms(meeting)), (1, None));
}

#[tokio::test]
async fn a_cloud_model_chosen_while_writing_gets_nothing_until_the_user_asks() {
    for agreed in [None, Some("first")] {
        let rig = Rig::new(agreed);
        rig.slow(80);
        let meeting = rig.meeting();
        rig.say_long(meeting, 3);
        let mut view = rig.notes.write(rig.deps(), meeting, agreed.map(Into::into));
        rig.until("the first request", || rig.requests() == 1).await;
        *rig.chat.cloud.lock().unwrap() = Some("second".into());
        let shown = settled(&mut view).await;
        assert_eq!((shown.phase, shown.left, shown.stale), (NotesPhase::Ready, Left::Speech, Stale::default()));
        assert_eq!((rig.requests(), rig.saved_ms(meeting)), (1, Some(2_000)), "the request in flight is kept");

        rig.notes.write(rig.deps(), meeting, Some("second".into()));
        rig.until("the rest", || rig.saved_ms(meeting) == Some(122_000)).await;
        assert_eq!(rig.requests(), 3);
    }
}

#[tokio::test]
async fn writing_gives_a_local_model_to_a_dictation_and_goes_on_after_it() {
    let rig = Rig::new(None);
    rig.slow(200);
    let meeting = rig.meeting();
    rig.say_long(meeting, 1);
    rig.notes.write(rig.deps(), meeting, None);
    rig.until("the request", || rig.requests() == 1).await;
    rig.dictation.send_replace(HudState::Transcribing);
    rig.until("the request to stop", || rig.chat.model.in_flight.load(Ordering::SeqCst) == 0).await;
    rig.wait(100).await;
    assert_eq!((rig.requests(), rig.saved_ms(meeting)), (1, None), "nothing runs beside the dictation");

    rig.dictation.send_replace(HudState::Inserted);
    rig.until("the memo", || rig.saved_ms(meeting) == Some(2_000)).await;
    assert_eq!(rig.requests(), 2);
}

#[tokio::test]
async fn a_dictation_lets_the_model_finish_loading_and_the_notes_go_on_after_it() {
    for (dictation_ms, busy) in [(50, HudState::Transcribing), (400, HudState::Working)] {
        let rig = Rig::new(None);
        rig.chat.memory.load_ms.store(200, Ordering::SeqCst);
        let meeting = rig.meeting();
        rig.say_long(meeting, 1);
        rig.record(meeting).await;
        rig.end();
        rig.until("the load", || rig.chat.memory.loads.load(Ordering::SeqCst) == 1).await;
        rig.dictation.send_replace(busy);
        rig.wait(20).await;
        assert!(rig.chat.model().await.is_ok(), "a command that needs the same model waits for the load");
        rig.wait(dictation_ms).await;
        assert_eq!(rig.requests(), 0, "nothing is asked beside the dictation");
        rig.dictation.send_replace(HudState::Inserted);
        rig.until("the memo", || rig.saved_ms(meeting) == Some(2_000)).await;
        assert_eq!(rig.chat.memory.loads.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn deleting_a_meeting_lets_the_model_finish_loading() {
    let rig = Rig::new(None);
    rig.chat.memory.load_ms.store(150, Ordering::SeqCst);
    let meeting = rig.meeting();
    rig.say_long(meeting, 1);
    rig.notes.write(rig.deps(), meeting, None);
    rig.until("the load", || rig.chat.memory.loads.load(Ordering::SeqCst) == 1).await;
    rig.notes.forget(meeting);
    rig.wait(20).await;
    assert!(rig.chat.model().await.is_ok());
    assert_eq!((rig.chat.memory.loads.load(Ordering::SeqCst), rig.requests()), (1, 0));
}

#[tokio::test]
async fn a_model_that_is_stopping_is_waited_out() {
    let rig = Rig::new(None);
    *rig.chat.memory.stopping_until.lock().unwrap() = Some(Instant::now() + Duration::from_millis(200));
    let meeting = rig.meeting();
    rig.say_long(meeting, 1);
    rig.notes.write(rig.deps(), meeting, None);
    rig.until("the memo", || rig.saved_ms(meeting) == Some(2_000)).await;
}

#[tokio::test]
async fn a_meeting_with_nothing_to_note_is_finished_until_more_is_said() {
    let rig = Rig::new(None);
    let meeting = rig.meeting();
    rig.say(meeting, 0, "small talk");
    rig.chat.model.replies(&["END"]);
    rig.record(meeting).await;
    rig.end();
    rig.until("the empty memo", || rig.saved_ms(meeting) == Some(2_000)).await;
    rig.until("the run to end", || rig.over(meeting)).await;
    let view = settled(&mut rig.notes.open(rig.deps(), meeting)).await;
    assert_eq!((view.left, view.stale), (Left::Nothing, Stale::default()));
    assert!(view.notes.unwrap().memo.is_empty());
    rig.notes.close(meeting);

    let restarted = MeetingNotes::default();
    let mut view = restarted.open(rig.deps(), meeting);
    assert_eq!(settled(&mut view).await.left, Left::Nothing, "the result is saved with the meeting");
    restarted.close(meeting);
    let mut again = restarted.open(rig.deps(), meeting);
    assert_eq!((settled(&mut again).await.left, rig.requests()), (Left::Nothing, 1), "opening it sends nothing");

    rig.say(meeting, 60_000, "a decision");
    let view = settled(&mut rig.notes.open(rig.deps(), meeting)).await;
    assert_eq!(view.left, Left::Speech, "new speech is offered as in any meeting");
    rig.notes.close(meeting);
    rig.record(meeting).await;
    rig.end();
    rig.until("the memo", || rig.saved_ms(meeting) == Some(62_000)).await;
    let memo = rig.store.load_meeting_notes(meeting).unwrap().unwrap();
    assert!(!memo.memo.decided.is_empty());
    assert_eq!(memo.span_ms, Some((0, 62_000)));
    assert_eq!(rig.requests(), 2);
    let last = rig.chat.model.requests.lock().unwrap().last().unwrap().messages.last().unwrap().content.clone();
    assert!(last.contains("small talk") && last.contains("a decision"), "the whole meeting is judged again");
}

#[tokio::test]
async fn a_later_part_with_nothing_to_note_keeps_the_memo_and_completes_it() {
    let rig = Rig::new(None);
    let meeting = rig.meeting();
    rig.say(meeting, 0, "a decision");
    rig.record(meeting).await;
    rig.end();
    rig.until("the memo", || rig.saved_ms(meeting) == Some(2_000)).await;
    let first = rig.store.load_meeting_notes(meeting).unwrap().unwrap().memo;
    rig.say(meeting, 60_000, "goodbye");
    rig.chat.model.replies(&["END"]);
    let view = settled(&mut rig.notes.write(rig.deps(), meeting, None)).await;
    assert_eq!((view.left, view.stale), (Left::Nothing, Stale::default()), "no line and nothing left to write");
    let saved = rig.store.load_meeting_notes(meeting).unwrap().unwrap();
    assert_eq!((saved.memo, saved.covered_ms), (first, 62_000));
}

#[tokio::test]
async fn finished_notes_leave_memory_unless_the_panel_shows_them() {
    let rig = Rig::new(None);
    let (closed, shown) = (rig.meeting(), rig.meeting());
    for meeting in [closed, shown] {
        rig.say(meeting, 0, "speech");
        rig.record(meeting).await;
        if meeting == shown {
            rig.notes.open(rig.deps(), meeting);
        }
        rig.end();
        rig.until("the memo", || rig.saved_ms(meeting) == Some(2_000)).await;
    }
    rig.until("the closed one to go", || !rig.notes.holds(closed)).await;
    rig.until("the run to end", || rig.over(shown)).await;
    rig.wait(30).await;
    assert!(rig.notes.holds(shown));
    rig.notes.close(shown);
    assert!(!rig.notes.holds(shown));
}

#[tokio::test]
async fn recording_on_ends_the_writing_and_the_next_end_starts_it_again() {
    let rig = Rig::new(None);
    rig.slow(60);
    let meeting = rig.meeting();
    rig.say_long(meeting, 3);
    rig.record(meeting).await;
    rig.end();
    rig.until("the first request", || rig.requests() == 1).await;
    rig.record(meeting).await;
    rig.wait(150).await;
    assert_eq!((rig.requests(), rig.chat.model.hints()), (1, 0), "a closed panel writes no notes of a recording");
    rig.end();
    rig.until("the whole memo", || rig.saved_ms(meeting) == Some(122_000)).await;
}

#[tokio::test]
async fn a_failure_keeps_the_saved_notes_and_waits_for_a_press() {
    let rig = Rig::new(None);
    let meeting = rig.meeting();
    rig.say_long(meeting, 1);
    rig.record(meeting).await;
    rig.end();
    rig.until("the memo", || rig.saved_ms(meeting) == Some(2_000)).await;
    rig.say(meeting, 60_000, "later speech");
    rig.chat.model.fail.store(true, Ordering::SeqCst);
    let mut view = rig.notes.write(rig.deps(), meeting, None);
    let failed = settled(&mut view).await;
    assert!(failed.stale.memo && failed.notes.unwrap().memo.covered_ms == 2_000);
    rig.until("the run to end", || rig.over(meeting)).await;

    rig.notes.close(meeting);
    let asked = rig.requests();
    assert!(rig.notes.open(rig.deps(), meeting).borrow().stale.memo, "the failure is still there");
    assert_eq!((rig.requests(), rig.saved_ms(meeting)), (asked, Some(2_000)));

    rig.chat.model.fail.store(false, Ordering::SeqCst);
    rig.notes.write(rig.deps(), meeting, None);
    rig.until("the retry", || rig.saved_ms(meeting) == Some(62_000)).await;
}

#[tokio::test]
async fn a_new_chat_model_clears_what_the_last_one_failed_at_and_writes_nothing() {
    let rig = Rig::new(None);
    *rig.chat.broken.lock().unwrap() = true;
    let meeting = rig.meeting();
    rig.say_long(meeting, 1);
    let mut view = rig.notes.write(rig.deps(), meeting, None);
    view.wait_for(|v| matches!(v.phase, NotesPhase::Unavailable(_))).await.unwrap();

    *rig.chat.broken.lock().unwrap() = false;
    rig.notes.model_changed();
    assert!(!rig.notes.holds(meeting));
    assert_eq!(settled(&mut rig.notes.open(rig.deps(), meeting)).await.left, Left::Speech);

    rig.chat.model.fail.store(true, Ordering::SeqCst);
    let mut view = rig.notes.write(rig.deps(), meeting, None);
    let failed = settled(&mut view).await;
    assert!(failed.stale.memo && failed.may_send_to(None), "the same model is offered for a retry");
    assert!(!failed.may_send_to(Some("cloud")), "a cloud model is named before anything is sent to it");
    assert_eq!((failed.left, rig.requests()), (Left::Speech, 1));
}

#[tokio::test]
async fn a_chat_model_chosen_after_the_end_gets_nothing_until_the_user_asks() {
    for (before, after) in [(None, "cloud"), (Some("first"), "second")] {
        for closed in [false, true] {
            for finishing in [false, true] {
                let rig = Rig::new(before);
                rig.slow(120);
                let meeting = rig.meeting();
                rig.say_long(meeting, 4);
                rig.record(meeting).await;
                let mut view = rig.notes.open(rig.deps(), meeting);
                rig.until("a memo in flight", || rig.chat.model.memos() == 1).await;
                if finishing {
                    rig.status.send_modify(|s| s.state = SessionState::Finishing { id: meeting });
                } else {
                    rig.end();
                }
                rig.wait(20).await;
                let asked = rig.requests();
                rig.choose(Some(after));
                rig.end();
                if closed {
                    rig.notes.close(meeting);
                }
                let shown = settled(&mut view).await;
                assert_eq!((shown.phase, shown.left, shown.stale), (NotesPhase::Ready, Left::Speech, Stale::default()));
                rig.wait(150).await;
                assert_eq!(rig.requests(), asked, "{before:?} to {after}, closed: {closed}, finishing: {finishing}");

                rig.notes.write(rig.deps(), meeting, Some(after.into()));
                rig.until("the rest", || rig.saved_ms(meeting) == Some(182_000)).await;
            }
        }
    }
}

#[tokio::test]
async fn a_run_opened_after_the_user_ended_the_recording_sends_to_no_cloud_model() {
    let finishing = |rig: &Rig, id| rig.status.send_modify(|s| s.state = SessionState::Finishing { id });

    // The local model could not start, and the panel's own button leads to the settings.
    let failed = Rig::new(None);
    *failed.chat.broken.lock().unwrap() = true;
    let meeting = failed.meeting();
    failed.say_long(meeting, 2);
    failed.record(meeting).await;
    let mut view = failed.notes.open(failed.deps(), meeting);
    view.wait_for(|v| matches!(v.phase, NotesPhase::Unavailable(_))).await.unwrap();
    finishing(&failed, meeting);
    failed.wait(20).await;
    *failed.chat.broken.lock().unwrap() = false;
    failed.choose(Some("cloud"));
    assert!(!failed.notes.holds(meeting), "the page opens the notes again");

    // The first meeting has the same id in every store. The user ends it, switches, and comes back to the panel.
    let switched = Rig::new(None);
    switched.say_long(switched.meeting(), 2);
    switched.record(meeting).await;
    switched.notes.open(switched.deps(), meeting);
    switched.until("a request", || switched.requests() > 0).await;
    finishing(&switched, meeting);
    switched.choose(Some("cloud"));
    switched.notes.close(meeting);

    // The panel was closed when the user ended the meeting. The model never changed.
    let closed = Rig::new(Some("cloud"));
    closed.say_long(closed.meeting(), 2);
    closed.record(meeting).await;
    finishing(&closed, meeting);

    for (what, rig) in [("failed", failed), ("switched", switched), ("closed", closed)] {
        rig.wait(60).await;
        let asked = rig.requests();
        let mut view = rig.notes.open(rig.deps(), meeting);
        rig.wait(40).await;
        rig.end();
        let shown = settled(&mut view).await;
        assert!(!shown.may_send_to(Some("cloud")), "the panel names the model first");
        assert_eq!((shown.phase, shown.left, shown.stale), (NotesPhase::Ready, Left::Speech, Stale::default()));
        rig.wait(100).await;
        assert_eq!(rig.requests(), asked, "{what}");
        rig.notes.write(rig.deps(), meeting, Some("cloud".into()));
        rig.until("the memo", || rig.saved_ms(meeting) == Some(62_000)).await;
    }
}

#[tokio::test]
async fn the_last_speech_is_written_by_a_local_model_or_the_cloud_model_of_an_open_panel() {
    for (cloud, open_before) in [(None, true), (None, false), (Some("cloud"), true)] {
        let rig = Rig::new(cloud);
        let meeting = rig.meeting();
        rig.record(meeting).await;
        if open_before {
            rig.notes.open(rig.deps(), meeting);
            rig.wait(30).await;
        }
        rig.status.send_modify(|s| s.state = SessionState::Finishing { id: meeting });
        rig.wait(30).await;
        rig.notes.open(rig.deps(), meeting);
        rig.say_long(meeting, 2);
        rig.end();
        rig.until("the last memo", || rig.saved_ms(meeting) == Some(62_000)).await;
    }
}

#[tokio::test]
async fn a_reply_that_cannot_be_read_is_a_failure_and_moves_nothing() {
    for reply in UNREADABLE_MEMOS {
        for earlier in [false, true] {
            let rig = Rig::new(None);
            let meeting = rig.meeting();
            if earlier {
                rig.say(meeting, 0, "a decision");
                rig.notes.write(rig.deps(), meeting, None);
                rig.until("the first memo", || rig.saved_ms(meeting) == Some(2_000) && rig.over(meeting)).await;
            }
            let before = rig.store.load_meeting_notes(meeting).unwrap().map(|saved| (saved.memo, saved.covered_ms));
            rig.say(meeting, 60_000, "what was decided");
            rig.chat.model.replies(&[reply]);
            let view = settled(&mut rig.notes.write(rig.deps(), meeting, None)).await;
            assert!(view.stale.memo, "the panel offers another try: {reply}");
            assert_eq!(view.left, Left::Speech);
            let after = rig.store.load_meeting_notes(meeting).unwrap().map(|saved| (saved.memo, saved.covered_ms));
            assert_eq!(after, before, "{reply}");
        }
    }
}

#[tokio::test]
async fn a_failure_never_offers_a_retry_with_a_cloud_model_that_was_not_named() {
    let rig = Rig::new(Some("first"));
    let meeting = rig.meeting();
    rig.say_long(meeting, 1);
    rig.record(meeting).await;
    let mut view = rig.notes.open(rig.deps(), meeting);
    rig.until("the first topic", || rig.requests() == 1).await;
    rig.choose(None);
    rig.chat.model.fail.store(true, Ordering::SeqCst);
    rig.end();
    let failed = settled(&mut view).await;
    assert!(failed.stale.memo && failed.may_send_to(None));
    assert!(!failed.may_send_to(Some("first")), "the model of the recording was not the one in use at its end");
}
