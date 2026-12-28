use std::sync::Arc;
use std::time::Duration;

use dito_core::controller::DictationHandle;
use dito_core::i18n::{Lang, Tr};
use dito_core::transcription::TranscriptionHandle;
use dito_platform::hotkey::dictation_shortcut;
use dito_platform::{HotkeyService, Permission, Status, permissions};
use gpui_kit::*;

use crate::dev::demo_run;
use crate::state::{AppGlobal, AppState};
use crate::{hotkeys, hud, menubar, onboarding, settings};

actions!(dito, [Quit, OpenSettings, OpenHistory, OpenWordbook, OpenStatus, OpenTools]);

/// Needs no app state: the startup failure window runs it too.
pub fn init(cx: &mut App) {
    crate::ui::init(cx, crate::ui::startup_options());
    dito_platform::system::set_app_icon(include_bytes!("../../../assets/icon/AppIcon-1024.png"));
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
}

pub fn run(st: Arc<AppState>, cx: &mut App) {
    init(cx);
    launch(st, cx);
}

/// Runs once the services are built. That is after GPUI started when the startup failure window came first.
pub fn launch(st: Arc<AppState>, cx: &mut App) {
    cx.set_global(AppGlobal(st.clone()));

    end_everything_on_quit(&st, cx);
    install_app_menu(&st, cx);
    crate::dock::run(st.clone(), cx);

    #[cfg(feature = "screenshots")]
    if let Some(dir) = st.opts.screenshots.clone() {
        crate::dev::shots::run(dir, cx);
        return;
    }

    if st.opts.demo_run {
        demo_run::run(st, cx);
        return;
    }
    if !st.opts.mock {
        let cfg = st.cfg.clone();
        let command = st.command.clone();
        st.rt.spawn_blocking(move || {
            if let Err(error) = command.follow_app() {
                tracing::warn!("the dito command could not follow the app: {error}");
            }
            if let Err(error) = dito_platform::system::migrate_legacy_launch_agent(|| cfg.get().general.launch_at_login)
            {
                tracing::warn!("legacy login item migration failed: {error}");
            }
        });
    }
    if permissions::status(Permission::Accessibility) == Status::Granted {
        start_hotkeys(&st);
    } else {
        st.hotkeys.set_service(None);
    }
    retry_hotkeys_when_allowed(st.clone(), cx);
    st.rt.spawn(crate::services::follow_local_models(st.local.clone(), st.cfg.subscribe()));
    crate::services::follow_chat_model(&st);
    crate::services::follow_meeting_notes(&st);
    follow_shortcuts(&st);
    open_tools_on_press(&st, cx);
    crate::services::serve_own_window_inserts(&st, cx);
    st.updater.start_busy_tracker(&st.dictation, &st.transcription);
    if !st.opts.mock && st.cfg.get().general.auto_check_updates {
        st.updater.check_on_launch();
    }
    hud::run(st.clone(), cx);
    menubar::run(st.clone(), cx);
    open_first_window(&st, cx);
}

/// A quit waits this long for the dictation's history to be written.
const SHUT_DOWN_WAIT: Duration = Duration::from_secs(1);
/// And this long for the last words of a meeting to be recognized. `scripts/quit.sh` gives the whole quit 5 seconds.
const LAST_WORDS_WAIT: Duration = Duration::from_secs(3);

/// Both are waited for in the hook's body, because GPUI gives the returned futures only 200 ms. It runs every
/// hook's body before any future, so the exit in the future cuts no other hook off.
fn end_everything_on_quit(st: &AppState, cx: &mut App) {
    let (rt, updater) = (st.rt.clone(), st.updater.clone());
    let (dictation, transcription) = (st.dictation.clone(), st.transcription.clone());
    cx.on_app_quit(move |_| {
        updater.clear_busy_marker();
        rt.block_on(save_what_runs(&dictation, &transcription));
        async { dito_platform::system::exit_without_destructors() }
    })
    .detach();
}

async fn save_what_runs(dictation: &DictationHandle, transcription: &TranscriptionHandle) {
    let (dictated, recorded) = tokio::join!(
        tokio::time::timeout(SHUT_DOWN_WAIT, dictation.shut_down()),
        tokio::time::timeout(LAST_WORDS_WAIT, transcription.shut_down()),
    );
    if dictated.is_err() {
        tracing::warn!("the dictation did not end in time for the quit");
    }
    if recorded.is_err() {
        tracing::warn!("the last words of the meeting were not recognized in time for the quit");
    }
}

fn install_app_menu(st: &Arc<AppState>, cx: &mut App) {
    on_open_page::<OpenSettings>(st, settings::Page::General, cx);
    on_open_page::<OpenHistory>(st, settings::Page::History, cx);
    on_open_page::<OpenWordbook>(st, settings::Page::Wordbook, cx);
    on_open_page::<OpenStatus>(st, settings::Page::Status, cx);
    on_open_tools(st, cx);
    set_menus(st.cfg.get().general.lang(), cx);
    let mut config_rx = st.cfg.subscribe();
    cx.spawn(async move |cx| {
        let mut shown = config_rx.borrow().general.lang();
        while config_rx.changed().await.is_ok() {
            let lang = config_rx.borrow_and_update().general.lang();
            if lang != shown {
                shown = lang;
                cx.update(|cx| set_menus(lang, cx));
            }
        }
    })
    .detach();
}

fn on_open_page<A: Action>(st: &Arc<AppState>, page: settings::Page, cx: &mut App) {
    let st = st.clone();
    cx.on_action(move |_: &A, cx| settings::open(st.clone(), page, cx));
}

fn on_open_tools(st: &Arc<AppState>, cx: &mut App) {
    let st = st.clone();
    cx.on_action(move |_: &OpenTools, cx| crate::tools::open(st.clone(), cx));
}

fn set_menus(lang: Lang, cx: &mut App) {
    set_app_menu(lang, cx);
    set_dock_menu(lang, cx);
    gpui_kit::component::set_locale(component_locale(lang));
}

/// The language of the texts the component library brings, such as the right-click menu of a text field. It has none
/// in Korean, Mongolian and French.
fn component_locale(lang: Lang) -> &'static str {
    match lang {
        Lang::Ja => "ja",
        Lang::Zh => "zh-CN",
        Lang::ZhHant => "zh-TW",
        Lang::En | Lang::Ko | Lang::Mn | Lang::Fr => "en",
    }
}

pub fn set_app_menu(lang: Lang, cx: &mut App) {
    cx.set_menus(vec![Menu {
        name: "Dito".into(),
        items: vec![MenuItem::action(lang.tr(Tr::MenubarQuit), Quit)],
        disabled: false,
    }]);
}

fn set_dock_menu(lang: Lang, cx: &mut App) {
    cx.set_dock_menu(vec![
        MenuItem::action(lang.tr(Tr::MenubarOpenTools), OpenTools),
        MenuItem::action(lang.tr(Tr::MenubarSettings), OpenSettings),
        MenuItem::action(lang.tr(Tr::HistoryOpen), OpenHistory),
        MenuItem::action(lang.tr(Tr::MenubarAddWord), OpenWordbook),
        MenuItem::action(lang.tr(Tr::NavStatus), OpenStatus),
    ]);
}

/// Starting Dito means the user wants to dictate, so every other window waits for a request from the menu bar, the
/// Dock or a second launch. The exceptions are setup, a missing permission, and the first launch after an in-app update,
/// which opens About once to confirm it (ADR-0014).
#[derive(Debug, PartialEq, Eq)]
enum LaunchWindow {
    Onboarding,
    Settings(settings::Page),
}

fn launch_window(
    onboarded: bool,
    open_settings: bool,
    just_updated: bool,
    accessibility: Status,
    microphone: Status,
) -> Option<LaunchWindow> {
    if !onboarded {
        Some(LaunchWindow::Onboarding)
    } else if accessibility != Status::Granted {
        Some(LaunchWindow::Settings(settings::Page::General))
    } else if microphone == Status::Denied {
        Some(LaunchWindow::Settings(settings::Page::Status))
    } else if just_updated {
        Some(LaunchWindow::Settings(settings::Page::About))
    } else if open_settings {
        Some(LaunchWindow::Settings(settings::Page::General))
    } else {
        None
    }
}

/// Does nothing while the startup failure window is all there is: there is no app state to open a page of.
pub fn reopen(cx: &mut App) {
    let Some(st) = cx.try_global::<AppGlobal>().map(|g| g.0.clone()) else { return };
    if st.opts.is_headless() {
        return;
    }
    if st.cfg.get().onboarded && !onboarding::is_open(cx) {
        settings::open(st, settings::Page::General, cx);
    } else {
        onboarding::restart(st, cx);
    }
}

fn open_first_window(st: &Arc<AppState>, cx: &mut App) {
    let window = launch_window(
        st.cfg.get().onboarded,
        st.opts.open_settings,
        st.updater.take_just_updated_marker(),
        permissions::status(Permission::Accessibility),
        permissions::status(Permission::Microphone),
    );
    match window {
        Some(LaunchWindow::Onboarding) => onboarding::open(st.clone(), cx),
        Some(LaunchWindow::Settings(page)) => settings::open(st.clone(), page, cx),
        None => {}
    }
}

fn start_hotkeys(st: &Arc<AppState>) {
    let id = st.cfg.get().general.shortcut.clone();
    match HotkeyService::start(dictation_shortcut(&id)) {
        Ok((service, rx)) => {
            tracing::info!("shortcut tap live ({id})");
            st.hotkeys.set_service(Some(Arc::new(service)));
            st.hotkeys.sync_shortcuts(&st.cfg);
            hotkeys::spawn_dispatcher(rx, st.hotkeys.clone(), st.cfg.clone(), st.dictation.clone());
        }
        Err(e) => {
            tracing::warn!("global shortcut unavailable: {e}");
            st.hotkeys.set_service(None);
        }
    }
}

/// Hotkeys follow the persisted settings, including edits from onboarding.
fn follow_shortcuts(st: &Arc<AppState>) {
    let (hotkeys, store) = (st.hotkeys.clone(), st.cfg.clone());
    let mut cfg = store.subscribe();
    st.rt.spawn(async move {
        loop {
            cfg.borrow_and_update();
            hotkeys.sync_shortcuts(&store);
            if cfg.changed().await.is_err() {
                break;
            }
        }
    });
}

/// The hotkey dispatcher thread has no window context, so a Tools press is drained here and opens the window.
fn open_tools_on_press(st: &Arc<AppState>, cx: &mut App) {
    let (st, mut pressed) = (st.clone(), st.hotkeys.subscribe_tools_pressed());
    cx.spawn(async move |cx| {
        while pressed.changed().await.is_ok() {
            cx.update(|cx| crate::tools::open(st.clone(), cx));
        }
    })
    .detach();
}

/// The event tap cannot be created until the user grants permission in System Settings, while the app runs. Nothing
/// takes a started service away again, so the retry ends with the first start.
fn retry_hotkeys_when_allowed(st: Arc<AppState>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while !st.hotkeys.available() {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            if permissions::status(Permission::Accessibility) == Status::Granted {
                start_hotkeys(&st);
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use dito_platform::Status;

    use super::{LaunchWindow, launch_window};
    use crate::settings;

    const OK: Status = Status::Granted;

    #[test]
    fn a_normal_launch_opens_nothing() {
        assert_eq!(launch_window(true, false, false, OK, OK), None);
        assert_eq!(
            launch_window(true, false, false, OK, Status::NotDetermined),
            None,
            "the system asks on first recording"
        );
    }

    #[test]
    fn first_run_opens_onboarding_whatever_the_permissions() {
        assert_eq!(launch_window(false, false, false, OK, OK), Some(LaunchWindow::Onboarding));
        assert_eq!(launch_window(false, false, false, Status::Denied, Status::Denied), Some(LaunchWindow::Onboarding));
    }

    #[test]
    fn a_missing_permission_opens_the_page_that_explains_it() {
        let general = Some(LaunchWindow::Settings(settings::Page::General));
        let status = Some(LaunchWindow::Settings(settings::Page::Status));
        assert_eq!(launch_window(true, false, false, Status::Denied, OK), general);
        assert_eq!(launch_window(true, false, false, OK, Status::Denied), status);
        assert_eq!(
            launch_window(true, false, false, Status::Denied, Status::Denied),
            general,
            "the General banner comes first"
        );
    }

    #[test]
    fn the_first_launch_after_an_in_app_update_opens_about() {
        let about = Some(LaunchWindow::Settings(settings::Page::About));
        assert_eq!(launch_window(true, false, true, OK, OK), about);
        assert_eq!(launch_window(true, true, true, OK, OK), about, "over the dev flag");
        assert_eq!(launch_window(false, false, true, OK, OK), Some(LaunchWindow::Onboarding));
        assert_eq!(
            launch_window(true, false, true, Status::Denied, OK),
            Some(LaunchWindow::Settings(settings::Page::General)),
            "a missing permission still comes first"
        );
        assert_eq!(
            launch_window(true, false, true, OK, Status::Denied),
            Some(LaunchWindow::Settings(settings::Page::Status))
        );
    }

    #[test]
    fn the_dev_flag_opens_settings() {
        assert_eq!(launch_window(true, true, false, OK, OK), Some(LaunchWindow::Settings(settings::Page::General)));
    }
}

#[cfg(all(test, feature = "screenshots"))]
mod quit_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use dito_core::controller::RecorderError;
    use dito_core::factory::FixedEngines;
    use dito_core::provider::mock::{MockTextModel, MockTranscriber};
    use dito_core::store::Sources;
    use dito_core::transcription::{
        self, AudioSource, ChunkSink, EnergyDetectors, LiveAudio, LiveInput, SessionState, TranscriptionDeps,
    };

    use super::{LAST_WORDS_WAIT, save_what_runs};
    use crate::dev::test_app::{TestApp, wait_until};

    struct Talking;

    impl LiveInput for Talking {}

    impl LiveAudio for Talking {
        fn open(&self, _: AudioSource, mut on_chunk: ChunkSink) -> Result<Box<dyn LiveInput>, RecorderError> {
            let quiet = std::iter::repeat_n(0., 8_000);
            let voice: Vec<f32> = quiet.chain((0..16_000).map(|i| (i as f32 * 0.05).sin() * 0.3)).collect();
            voice.chunks(1_600).for_each(&mut on_chunk);
            Ok(Box::new(Self))
        }
    }

    /// How long a quit waits for a meeting whose words take `recognition`, and the words it keeps.
    fn quit_during_a_meeting(recognition: Duration) -> (Duration, Vec<String>) {
        let app = TestApp::new();
        let st = &app.st;
        let _runtime = st.rt.enter();
        let transcription = transcription::spawn(TranscriptionDeps {
            audio: Arc::new(Talking),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(
                Arc::new(MockTranscriber::new("last words").with_delay(recognition)),
                Arc::new(MockTextModel::default()),
            )),
            config: st.cfg.clone(),
            store: st.store.clone(),
        });
        transcription.start(Sources { system: true, microphone: false });
        wait_until("the meeting is recorded", || {
            matches!(transcription.status().state, SessionState::Recording { .. })
        });
        let id = transcription.status().state.transcript_id().unwrap();
        let begun = Instant::now();
        st.rt.block_on(save_what_runs(&st.dictation, &transcription));
        let paragraphs = st.store.get_transcript(id).unwrap().unwrap().paragraphs;
        (begun.elapsed(), paragraphs.into_iter().map(|paragraph| paragraph.raw).collect())
    }

    #[test]
    fn a_quit_keeps_the_last_words_of_a_meeting_but_never_hangs() {
        let (_, words) = quit_during_a_meeting(Duration::from_millis(300));
        assert_eq!(words, ["last words"]);
        let (waited, words) = quit_during_a_meeting(Duration::from_secs(60));
        assert!(words.is_empty());
        assert!(waited < LAST_WORDS_WAIT + Duration::from_secs(1), "{waited:?}");
    }
}
