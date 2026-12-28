//! A meeting recording in the menu bar (`design:hud/menu-bar/meeting-recording`): the mark with the time beside it, and
//! the group at the top of the menu.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dito_core::config::ConfigStore;
use dito_core::i18n::{Lang, Tr, fmt};
use dito_core::transcription::{SessionState, TranscriptionStatus};
use dito_platform::system::{NapGuard, use_equal_width_digits};
use gpui_kit::*;
use tokio::sync::watch;
use tray_icon::TrayIcon;
use tray_icon::menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem};

use super::{Label, Rows};
use crate::assets::TrayGlyph;
use crate::state::AppState;
use crate::timefmt::clock;

pub const ID_OPEN: &str = "recording-open";
pub const ID_PAUSE: &str = "recording-pause";
pub const ID_STOP: &str = "recording-stop";

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Meeting {
    pub(super) paused: bool,
    pub(super) time: String,
}

impl Meeting {
    /// `None` while a recording is still starting or already finishing: the waveform stays then.
    fn of(state: &SessionState) -> Option<Self> {
        let SessionState::Recording { segment_start, .. } = state else { return None };
        Some(Self { paused: segment_start.is_none(), time: clock(state.elapsed_ms()) })
    }

    fn glyph(meeting: Option<&Self>) -> TrayGlyph {
        match meeting {
            None => TrayGlyph::Waveform,
            Some(Self { paused: false, .. }) => TrayGlyph::Recording,
            Some(Self { paused: true, .. }) => TrayGlyph::Paused,
        }
    }

    /// What the rows of the group say, from the top.
    fn rows(&self, lang: Lang) -> [String; 4] {
        let state = if self.paused { fmt::menubar_meeting_paused } else { fmt::menubar_meeting_recording };
        let toggle = if self.paused { Tr::TranscriptionResume } else { Tr::TranscriptionPause };
        [
            state(lang, &self.time),
            lang.tr(Tr::MenubarOpenRecording).into(),
            lang.tr(toggle).into(),
            lang.tr(Tr::TranscriptionStop).into(),
        ]
    }
}

pub(super) struct Group<M> {
    menu: M,
    rows: [Label; 4],
    separator: PredefinedMenuItem,
    visible: bool,
}

impl<M: Rows> Group<M> {
    pub(super) fn new(menu: M) -> Self {
        Self {
            menu,
            rows: [
                MenuItem::new("", false, None),
                MenuItem::with_id(ID_OPEN, "", true, None),
                MenuItem::with_id(ID_PAUSE, "", true, None),
                MenuItem::with_id(ID_STOP, "", true, None),
            ]
            .map(Label::new),
            separator: PredefinedMenuItem::separator(),
            visible: false,
        }
    }

    pub(super) fn show(&mut self, meeting: Option<&Meeting>, lang: Lang) {
        if let Some(meeting) = meeting {
            for (row, text) in self.rows.iter_mut().zip(meeting.rows(lang)) {
                row.set(text);
            }
        }
        if self.visible == meeting.is_some() {
            return;
        }
        self.visible = meeting.is_some();
        let [state, open, pause, stop] = &self.rows;
        let items: [&dyn IsMenuItem; 5] = [&state.item, &open.item, &pause.item, &stop.item, &self.separator];
        for (position, item) in items.into_iter().enumerate() {
            if self.visible {
                self.menu.insert(item, position);
            } else {
                self.menu.remove(item);
            }
        }
    }
}

struct Mark {
    icon: TrayIcon,
    shown: Option<Meeting>,
    /// Held while the time runs: often no window is open then, and a napped app would let the seconds stall.
    nap: Option<NapGuard>,
}

impl Mark {
    fn new(icon: TrayIcon) -> Self {
        if let Some(item) = icon.ns_status_item() {
            use_equal_width_digits(&item);
        }
        Self { icon, shown: None, nap: None }
    }

    /// The tooltip stays as it is: macOS keeps showing and moving one that changes each second.
    fn show(&mut self, meeting: Option<Meeting>) {
        if self.shown == meeting {
            return;
        }
        let glyph = Meeting::glyph(meeting.as_ref());
        if glyph != Meeting::glyph(self.shown.as_ref()) {
            self.icon.set_icon_templated(Some(glyph.icon())).expect("tray icon");
            self.nap = (glyph == TrayGlyph::Recording).then(|| NapGuard::new("menu-bar-recording"));
        }
        self.icon.set_title(meeting.as_ref().map(|meeting| &meeting.time));
        self.shown = meeting;
    }
}

/// The time counts whole seconds of the system clock, so waiting for the next one shows each second once.
fn until_next_second(now: SystemTime) -> Duration {
    let into = now.duration_since(UNIX_EPOCH).map_or(0, |since| since.subsec_nanos());
    Duration::from_secs(1) - Duration::from_nanos(into.into())
}

/// Never ends unless a time is running.
async fn tick(meeting: Option<&Meeting>, cx: &AsyncApp) {
    if meeting.is_some_and(|meeting| !meeting.paused) {
        cx.background_executor().timer(until_next_second(SystemTime::now())).await;
    } else {
        std::future::pending().await
    }
}

/// Shows every state of the session as it comes, and each second while a time runs.
async fn follow(
    mut status: watch::Receiver<TranscriptionStatus>,
    cfg: Arc<ConfigStore>,
    cx: &AsyncApp,
    mut show: impl FnMut(Option<Meeting>, Lang),
) {
    let mut config = cfg.subscribe();
    loop {
        let meeting = Meeting::of(&status.borrow_and_update().state);
        show(meeting.clone(), cfg.get().general.lang());
        tokio::select! {
            Ok(()) = status.changed() => {}
            Ok(()) = config.changed() => {}
            () = tick(meeting.as_ref(), cx) => {}
        }
    }
}

pub fn run(st: Arc<AppState>, icon: TrayIcon, menu: Menu, cx: &mut App) {
    let mut mark = Mark::new(icon);
    let mut group = Group::new(menu);
    let status = st.transcription.subscribe();
    cx.spawn(async move |cx| {
        follow(status, st.cfg.clone(), cx, |meeting, lang| {
            group.show(meeting.as_ref(), lang);
            mark.show(meeting);
        })
        .await;
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use dito_core::store::Sources;

    use super::{Duration, Lang, Meeting, SessionState, UNIX_EPOCH, until_next_second};
    use crate::assets::TrayGlyph;
    use crate::timefmt::now;

    pub(super) fn session(recorded_ms: u64, segment_start: Option<i64>) -> SessionState {
        SessionState::Recording { id: 1, started_ts: 0, sources: Sources::default(), recorded_ms, segment_start }
    }

    fn meeting(paused: bool, time: &str) -> Meeting {
        Meeting { paused, time: time.into() }
    }

    #[test]
    fn only_a_recording_or_a_pause_has_a_mark() {
        assert_eq!(Meeting::of(&session(3_754_000, None)), Some(meeting(true, "1:02:34")));
        assert_eq!(Meeting::of(&session(0, Some(now()))).map(|meeting| meeting.paused), Some(false));
        for state in [SessionState::Idle, SessionState::Starting, SessionState::Finishing { id: 1 }] {
            assert_eq!(Meeting::of(&state), None);
        }
    }

    #[test]
    fn a_pause_and_a_recording_have_marks_of_their_own() {
        assert_eq!(Meeting::glyph(None), TrayGlyph::Waveform);
        assert_eq!(Meeting::glyph(Some(&meeting(false, "0:01"))), TrayGlyph::Recording);
        assert_eq!(Meeting::glyph(Some(&meeting(true, "0:01"))), TrayGlyph::Paused);
    }

    #[test]
    fn the_time_is_read_again_when_the_next_second_begins() {
        let at = |ms| until_next_second(UNIX_EPOCH + Duration::from_millis(ms));
        assert_eq!(at(5_000), Duration::from_secs(1));
        assert_eq!(at(5_990), Duration::from_millis(10));
    }

    #[test]
    fn the_rows_follow_the_recording_and_the_pause() {
        let (lang, time) = (Lang::En, "12:34");
        assert_eq!(
            meeting(false, time).rows(lang),
            ["Recording a meeting 12:34", "Open the Meeting Being Recorded", "Pause", "Stop"]
        );
        assert_eq!(
            meeting(true, time).rows(lang),
            ["Paused 12:34", "Open the Meeting Being Recorded", "Resume", "Stop"]
        );
    }
}

#[cfg(all(test, feature = "screenshots"))]
mod follow_tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use dito_core::config::ConfigStore;
    use dito_core::transcription::TranscriptionStatus;
    use gpui_kit::TestAppContext;
    use tokio::sync::watch;

    use super::tests::session;
    use super::{Duration, SessionState, follow};
    use crate::timefmt::now;

    #[test]
    fn only_a_running_time_wakes_the_menu_bar_each_second() {
        let cx = TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        let (status, seen) = watch::channel(TranscriptionStatus::default());
        let shown = Rc::new(RefCell::new(Vec::new()));
        let log = shown.clone();
        cx.update(|cx| {
            cx.spawn(async move |cx| {
                follow(seen, cfg, cx, |meeting, _| log.borrow_mut().push(meeting.map(|meeting| meeting.paused))).await;
            })
            .detach();
        });
        let three_seconds = || {
            cx.run_until_parked();
            for _ in 0..3 {
                cx.executor().advance_clock(Duration::from_secs(1));
                cx.run_until_parked();
            }
            shown.take()
        };
        let enter = |state| status.send_modify(|status| status.state = state);

        assert_eq!(three_seconds(), [None]);
        enter(session(0, Some(now())));
        // The wait is measured on the system clock, which the test does not turn: it can be shorter than a second.
        let running = three_seconds();
        assert!(running.len() > 3 && running.iter().all(|paused| *paused == Some(false)), "{running:?}");
        enter(session(1_000, None));
        assert_eq!(three_seconds(), [Some(true)]);
        enter(SessionState::Finishing { id: 1 });
        assert_eq!(three_seconds(), [None]);
    }
}
