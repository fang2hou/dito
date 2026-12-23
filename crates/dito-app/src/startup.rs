use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use dito_core::factory::LocalBackend;
use dito_core::health::EngineStatus;
use dito_core::i18n::{Lang, Tr};
use dito_platform::hotkey::dictation_shortcut;
use dito_platform::{HotkeyService, Permission, Status, permissions};
use gpui_kit::*;

use crate::dev::demo_run;
use crate::state::{AppGlobal, AppState};
use crate::{hotkeys, hud, menubar, onboarding, settings};

actions!(dito, [Quit, OpenSettings, OpenHistory, OpenWordbook, OpenStatus, OpenTools]);

/// Needs no app state: the startup failure window runs it too.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    dito_platform::system::set_app_icon(include_bytes!("../../../assets/icon/AppIcon-1024.png"));
    cx.text_system().add_fonts(crate::assets::fonts()).expect("bundled fonts");
    crate::ui::install_reduce_motion_source(dito_platform::system::reduce_motion);
    crate::ui::init_text_system(cx);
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
        st.rt.spawn_blocking(move || {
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
    autostart_local_models(&st);
    crate::services::follow_chat_model(&st);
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

/// The dictation is waited for in the hook's body, because GPUI gives the returned futures only 200 ms. It runs every
/// hook's body before any future, so the exit in the future cuts no other hook off.
fn end_everything_on_quit(st: &AppState, cx: &mut App) {
    let (rt, dictation, local, updater) = (st.rt.clone(), st.dictation.clone(), st.local.clone(), st.updater.clone());
    cx.on_app_quit(move |_| {
        updater.clear_busy_marker();
        let ended = rt.block_on(async { tokio::time::timeout(SHUT_DOWN_WAIT, dictation.shut_down()).await });
        if ended.is_err() {
            tracing::warn!("the dictation did not end in time for the quit");
        }
        local.unload_all();
        async { dito_platform::system::exit_without_destructors() }
    })
    .detach();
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
    if st.cfg.get().onboarded {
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

/// A model the user stopped by hand stays stopped: only newly selected ones start.
fn autostart_local_models(st: &Arc<AppState>) {
    let (local, mut cfg) = (st.local.clone(), st.cfg.subscribe());
    st.rt.spawn(async move {
        let mut started = BTreeSet::new();
        loop {
            let wanted = cfg.borrow_and_update().local_models_in_use();
            for id in wanted.difference(&started) {
                if local.status(id) == EngineStatus::Stopped {
                    let (local, id) = (local.clone(), id.clone());
                    tokio::spawn(async move { local.warm(&id).await });
                }
            }
            started = wanted;
            if cfg.changed().await.is_err() {
                break;
            }
        }
    });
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
