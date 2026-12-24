use std::sync::atomic::Ordering;
use std::time::Duration;

use super::*;
use crate::chat::Limits;
use crate::controller::HudState;
use crate::meeting_notes::runner::tests::{Scripted, deps, recording};
use crate::meeting_notes::{Left, ModelFuture, NotesModel, NotesModelSource, Stale, Unavailable};
use crate::store::{Sources, Speaker, Store};
use crate::transcription::SessionState;

/// The chat model of the settings, which a test replaces as the user would.
struct Chat {
    model: Arc<Scripted>,
    cloud: Mutex<Option<String>>,
    broken: Mutex<bool>,
}

impl NotesModelSource for Chat {
    fn cloud(&self) -> Option<String> {
        self.cloud.lock().unwrap().clone()
    }

    fn model(&self) -> ModelFuture<'_> {
        Box::pin(async {
            if *self.broken.lock().unwrap() {
                return Err(Unavailable::ModelFailed("not downloaded".into()));
            }
            Ok(NotesModel {
                model: self.model.clone(),
                limits: Limits::local(None),
                cloud: self.cloud(),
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

    fn over(&self, meeting: i64) -> bool {
        self.notes.desk().runs[&meeting].handle.is_over()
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
    rig.until("the silent meeting", || rig.notes.holds(silent)).await;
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
    rig.notes.model_changed(None);
    assert!(!rig.notes.holds(meeting));
    assert_eq!(settled(&mut rig.notes.open(rig.deps(), meeting)).await.left, Left::Speech);

    rig.chat.model.fail.store(true, Ordering::SeqCst);
    let mut view = rig.notes.write(rig.deps(), meeting, None);
    settled(&mut view).await;
    rig.until("the run to end", || rig.over(meeting)).await;
    rig.notes.model_changed(None);
    assert!(rig.notes.holds(meeting), "the same kind of model keeps its failure and the retry");
    rig.notes.model_changed(Some("cloud"));
    assert!(!rig.notes.holds(meeting), "a cloud model is named before anything is sent to it");
    assert_eq!(rig.requests(), 1);
}
