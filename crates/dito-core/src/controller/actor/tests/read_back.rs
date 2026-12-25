//! Reading an inserted dictation again to suggest the words the user corrected
//! (`design:settings/wordbook/suggestions`). The clock is paused, so every wait is exact.

use super::*;
use crate::controller::read_back::READ_BACK_DELAY;
use crate::wordbook_learn::LearnedCandidate;

const HEARD: &str = "ディトで入力すると速いです";
const INSERTED: &str = "ディトで入力すると速いです。";
const CORRECTED: &str = "Ditoで入力すると速いです。";

fn corrected_rig(options: RigOptions) -> Rig {
    rig(MockTranscriber::new(HEARD), MockTextModel::default(), RigOptions { edited: Some(CORRECTED), ..options })
}

/// Lets the blocking pool and the tasks waiting for it finish without moving the clock.
async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_micros(50))).await.unwrap();
    }
}

async fn wait(time: Duration) {
    settle().await;
    tokio::time::advance(time).await;
    settle().await;
}

async fn start(r: &Rig) {
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
}

async fn dictate(r: &Rig) {
    start(r).await;
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Inserted | HudState::NotPolished | HudState::Copied)).await;
    settle().await;
}

fn reads(r: &Rig) -> usize {
    r.corrections.reads.load(Ordering::SeqCst)
}

fn marked(r: &Rig) -> Vec<String> {
    r.corrections.marked.lock().unwrap().clone()
}

fn suggested(r: &Rig) -> Vec<LearnedCandidate> {
    r.h.suggestions().subscribe().borrow().words.clone()
}

#[tokio::test(start_paused = true)]
async fn a_dictation_is_read_again_once_when_its_time_is_over() {
    let r = corrected_rig(RigOptions::default());
    dictate(&r).await;
    assert_eq!(marked(&r), [INSERTED], "the comparison is with the text that was inserted");
    wait(READ_BACK_DELAY - Duration::from_millis(1)).await;
    assert_eq!(reads(&r), 0, "the user still has time");
    wait(Duration::from_millis(1)).await;
    assert_eq!(reads(&r), 1);
    let expected = LearnedCandidate {
        term: "Dito".into(),
        spoken_form: Some("ディト".into()),
        lang: Some(Lang::Ja),
        seen_count: 1,
    };
    assert_eq!(suggested(&r), [expected]);
    assert!(r.store.wordbook_entries(None).unwrap().is_empty(), "nothing enters the wordbook by itself");

    start(&r).await;
    wait(WARM_UP_DELAY).await;
    wait(READ_BACK_DELAY).await;
    assert_eq!(reads(&r), 1, "and never again");
    assert_eq!(r.asr.calls(), 1, "learning asks no provider");
}

#[tokio::test(start_paused = true)]
async fn the_next_recording_reads_it_sooner() {
    let r = corrected_rig(RigOptions::default());
    dictate(&r).await;
    start(&r).await;
    wait(WARM_UP_DELAY - Duration::from_millis(1)).await;
    assert_eq!(reads(&r), 0, "the press may still turn out to be typing");
    wait(Duration::from_millis(1)).await;
    assert_eq!(reads(&r), 1);
    assert_eq!(suggested(&r).len(), 1);

    let r = corrected_rig(RigOptions::default());
    dictate(&r).await;
    dictate(&r).await;
    assert_eq!(reads(&r), 1, "a recording shorter than that reads it when it ends");
}

#[tokio::test(start_paused = true)]
async fn a_modifier_held_to_type_leaves_the_user_the_whole_time() {
    let r = corrected_rig(RigOptions::default());
    dictate(&r).await;
    start(&r).await;
    r.h.send(Command::ChordAbort);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    wait(WARM_UP_DELAY).await;
    assert_eq!(reads(&r), 0);
    wait(READ_BACK_DELAY - WARM_UP_DELAY).await;
    assert_eq!(reads(&r), 1);
}

#[tokio::test(start_paused = true)]
async fn a_command_reads_the_dictation_before_it_and_its_own_text_is_never_read() {
    let r = rig(
        MockTranscriber::new(HEARD),
        MockTextModel::default(),
        RigOptions {
            edited: Some(CORRECTED),
            selection: Some("teh text"),
            router: MockRouter::default().script([Ok(decision(Intent::Polish, 0.95))]),
            ..Default::default()
        },
    );
    dictate(&r).await;
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    settle().await;
    assert_eq!(reads(&r), 1, "before the command could change the text");
    wait(READ_BACK_DELAY).await;
    assert_eq!((marked(&r).len(), reads(&r)), (1, 1), "a replaced selection is not a dictation");
}

#[tokio::test(start_paused = true)]
async fn copied_text_is_not_read() {
    let r = corrected_rig(RigOptions { no_insertion_target: true, ..Default::default() });
    dictate(&r).await;
    wait(READ_BACK_DELAY).await;
    assert_eq!((marked(&r).len(), reads(&r)), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn text_that_is_not_found_for_certain_suggests_nothing() {
    let r = rig(MockTranscriber::new(HEARD), MockTextModel::default(), RigOptions::default());
    dictate(&r).await;
    wait(READ_BACK_DELAY).await;
    assert_eq!(reads(&r), 1);
    assert!(suggested(&r).is_empty());
}

#[tokio::test(start_paused = true)]
async fn switched_off_nothing_is_read_and_waiting_suggestions_leave() {
    let r = corrected_rig(RigOptions::default());
    r.config.update(|c| c.wordbook_suggestions = false).unwrap();
    dictate(&r).await;
    wait(READ_BACK_DELAY).await;
    assert_eq!((marked(&r).len(), reads(&r)), (0, 0), "not even its place is kept");

    r.config.update(|c| c.wordbook_suggestions = true).unwrap();
    dictate(&r).await;
    wait(READ_BACK_DELAY).await;
    assert_eq!(suggested(&r).len(), 1);
    dictate(&r).await;
    let already_read = reads(&r);
    r.config.update(|c| c.wordbook_suggestions = false).unwrap();
    settle().await;
    assert!(suggested(&r).is_empty());
    wait(READ_BACK_DELAY).await;
    assert_eq!(reads(&r), already_read, "a dictation waiting to be read is let go");
}

#[tokio::test(start_paused = true)]
async fn an_app_that_stopped_answering_holds_up_no_recording_and_no_insertion() {
    let r = corrected_rig(RigOptions::default());
    let (stuck, is_stuck) = std::sync::mpsc::channel();
    let (answer, answers) = std::sync::mpsc::channel::<()>();
    let app = r.corrections.clone();
    std::thread::spawn(move || {
        let _answering = app.answering.lock().unwrap();
        stuck.send(()).unwrap();
        let _ = answers.recv();
    });
    is_stuck.recv().unwrap();
    for _ in 0..2 {
        start(&r).await;
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| *s == HudState::Inserted).await;
    }
    assert_eq!(r.sink.delivered.lock().unwrap().len(), 2);
    assert!(marked(&r).is_empty());
    drop(answer);
}

#[tokio::test(start_paused = true)]
async fn an_added_suggestion_is_used_by_the_next_dictation() {
    let r = corrected_rig(RigOptions::default());
    dictate(&r).await;
    wait(READ_BACK_DELAY).await;
    r.h.suggestions().add(&r.store, &suggested(&r)[0], 0).unwrap();
    dictate(&r).await;
    assert_eq!(*r.sink.delivered.lock().unwrap(), [INSERTED, CORRECTED]);
    assert_eq!(reads(&r), 1);
    assert!(suggested(&r).is_empty());
}
