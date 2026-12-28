use std::cell::RefCell;
use std::rc::Rc;

use dito_core::config::Config;
use dito_core::i18n::{Lang, Tr, fmt};
use dito_core::store::Sources;
use dito_core::transcription::SessionState;
use tray_icon::menu::{IsMenuItem, MenuItem, MenuItemKind};

use super::recording::{Group, ID_PAUSE, ID_STOP, Meeting};
use super::{Health, Rows, choose, fill, refresh};

use crate::dev::test_app::{TestApp, wait_until};

#[derive(Clone, Default)]
struct List(Rc<RefCell<Vec<MenuItemKind>>>);

impl Rows for List {
    fn items(&self) -> Vec<MenuItemKind> {
        self.0.borrow().clone()
    }

    fn insert(&self, item: &dyn IsMenuItem, position: usize) {
        self.0.borrow_mut().insert(position, item.kind());
    }

    fn remove(&self, item: &dyn IsMenuItem) {
        self.0.borrow_mut().retain(|row| row.id() != item.id());
    }
}

impl List {
    fn texts(&self) -> Vec<String> {
        self.items().iter().map(|row| row.as_menuitem().map_or("-".into(), MenuItem::text)).collect()
    }
}

fn meeting(paused: bool, time: &str) -> Meeting {
    Meeting { paused, time: time.into() }
}

#[test]
fn the_group_leads_the_menu_and_leaves_nothing_behind() {
    let cfg = Config::default();
    let lang = Lang::En;
    let settings = cfg.general.lang().tr(Tr::MenubarSettings);
    let health = Health::compute(&cfg, None);
    let menu = List::default();
    let mut tray = fill(menu.clone());
    refresh(&mut tray, &cfg, &health, Some(0), None);
    let mut group = Group::new(menu.clone());
    let usual = menu.texts();

    group.show(Some(&meeting(false, "12:34")), lang);
    group.show(Some(&meeting(false, "12:35")), lang);
    let recording = [
        fmt::menubar_meeting_recording(lang, "12:35"),
        lang.tr(Tr::MenubarOpenRecording).into(),
        lang.tr(Tr::TranscriptionPause).into(),
        lang.tr(Tr::TranscriptionStop).into(),
        "-".into(),
    ];
    assert_eq!(menu.texts(), [recording.as_slice(), &usual].concat());

    refresh(&mut tray, &cfg, &health, Some(0), Some("9.9.9"));
    let shown = menu.texts();
    let update = shown.iter().position(|text| text == settings).unwrap() - 1;
    assert_eq!(shown[update], fmt::menubar_update_available(cfg.general.lang(), "9.9.9"));

    group.show(None, lang);
    assert_eq!(menu.texts(), shown[recording.len()..]);
    refresh(&mut tray, &cfg, &health, Some(0), None);
    assert_eq!(menu.texts(), usual);
}

#[test]
fn the_rows_pause_resume_and_stop_the_meeting() {
    let app = TestApp::new();
    let st = app.st.clone();
    let press = |id| app.cx.update(|cx| choose(id, &st, cx));
    let paused = || match st.transcription.status().state {
        SessionState::Recording { segment_start, .. } => Some(segment_start.is_none()),
        _ => None,
    };
    st.transcription.start(Sources { system: true, microphone: false });
    wait_until("the meeting is recorded", || paused() == Some(false));
    let id = st.transcription.status().state.transcript_id().unwrap();

    press(ID_PAUSE);
    wait_until("it is paused", || paused() == Some(true));
    press(ID_PAUSE);
    wait_until("it goes on", || paused() == Some(false));
    press(ID_STOP);
    wait_until("it has ended", || st.transcription.status().state == SessionState::Idle);
    assert!(st.store.get_transcript(id).unwrap().unwrap().summary.ended_ts.is_some());
}
