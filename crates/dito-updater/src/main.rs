mod runner;
mod state;
mod view;

use std::borrow::Cow;
use std::path::PathBuf;

use dito_core::config::default_data_dir;
use dito_core::i18n::{Lang, Tr};
use dito_core::updater::UpdaterLaunchPayload;
use gpui_kit::assets::Assets as KitAssets;
use gpui_kit::{
    AppContext, AssetSource, Bounds, Entity, KeyBinding, Menu, MenuItem, QuitMode, Result, SharedString,
    TitlebarOptions, WindowBounds, WindowOptions, actions, point, px, size,
};

use crate::view::{UpdaterView, WINDOW_H, WINDOW_W};

actions!(dito_updater, [Quit]);

struct UpdaterAssets;

impl AssetSource for UpdaterAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "icons/lucide/check.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!("../../dito-app/assets/icons/lucide/check.svg"))));
        }
        KitAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = KitAssets.list(path)?;
        if "icons/lucide/check.svg".starts_with(path) {
            items.push(SharedString::new_static("icons/lucide/check.svg"));
        }
        Ok(items)
    }
}

fn bundled_fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!("../../dito-app/assets/fonts/Outfit-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../../dito-app/assets/fonts/Outfit-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../../dito-app/assets/fonts/Outfit-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../../dito-app/assets/fonts/Outfit-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../../dito-app/assets/fonts/MPLUS1p-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../../dito-app/assets/fonts/MPLUS1p-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../../dito-app/assets/fonts/MPLUS1p-Bold.ttf")),
    ]
}

fn set_ui_language(lang: Lang) {
    let (cjk, primary) = match lang {
        Lang::Zh => ("IBM Plex Sans SC", "IBM Plex Sans SC"),
        Lang::ZhHant => ("PingFang TC", "PingFang TC"),
        Lang::Ko => ("M PLUS 1p", "Apple SD Gothic Neo"),
        Lang::Mn => ("M PLUS 1p", "Helvetica Neue"),
        Lang::Ja | Lang::En | Lang::Fr => ("M PLUS 1p", "M PLUS 1p"),
    };
    dito_ui::set_ui_families(cjk, primary);
}

fn parse_payload_path(args: impl IntoIterator<Item = String>) -> Result<PathBuf, String> {
    let mut iter = args.into_iter();
    let mut payload = None;
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--payload" => {
                let path = iter.next().ok_or_else(|| "missing path after --payload".to_owned())?;
                payload = Some(PathBuf::from(path));
            }
            // Read by AppKit from the argument domain, so the helper app's name follows Dito's language.
            "-AppleLanguages" => {
                iter.next().ok_or_else(|| "missing value after -AppleLanguages".to_owned())?;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    payload.ok_or_else(|| "usage: dito-updater --payload <path>".to_owned())
}

fn load_and_delete_payload(path: &std::path::Path) -> Result<UpdaterLaunchPayload, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let _ = std::fs::remove_file(path);
    UpdaterLaunchPayload::from_json(&raw).map_err(|e| format!("invalid launch payload: {e}"))
}

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into()))
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();

    let payload_path = match parse_payload_path(std::env::args().skip(1)) {
        Ok(path) => path,
        Err(message) => {
            tracing::error!("{message}");
            eprintln!("{message}");
            std::process::exit(2);
        }
    };

    let payload = match load_and_delete_payload(&payload_path) {
        Ok(payload) => payload,
        Err(message) => {
            tracing::error!("{message}");
            eprintln!("{message}");
            std::process::exit(1);
        }
    };

    let work_dir = payload
        .busy_file
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join("updater"))
        .unwrap_or_else(|| default_data_dir().join("updater"));

    // Held until the process exits: one helper at a time owns the staging directory and the swap.
    let _instance =
        match dito_platform::updater::acquire_helper_lock(&dito_platform::updater::helper_lock_path(&work_dir)) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                tracing::info!("another updater is already open");
                std::process::exit(0);
            }
            Err(error) => {
                tracing::error!("could not take the updater lock: {error}");
                std::process::exit(1);
            }
        };

    // Only under the lock: a helper Dito started a moment ago may still be launching from its copy.
    match std::env::current_exe() {
        Ok(own_exe) => {
            if let Err(error) = dito_platform::updater::remove_helper_copies(&work_dir, &own_exe) {
                tracing::warn!("could not remove earlier updater copies: {error}");
            }
        }
        Err(error) => tracing::warn!("could not locate the running updater, keeping earlier copies: {error}"),
    }

    dito_core::i18n::set_system_language(dito_platform::system::system_language());
    let lang = payload.language.resolve();
    set_ui_language(lang);
    dito_platform::system::configure_text_rendering();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("dito-updater-rt")
        .build()
        .expect("tokio runtime");
    let handle = rt.handle().clone();

    let app = gpui_kit::application().with_assets(UpdaterAssets).with_quit_mode(QuitMode::LastWindowClosed);
    app.run(move |cx| {
        gpui_kit::init(cx);
        dito_platform::system::set_app_icon(include_bytes!("../../../assets/icon/DitoUpdater-1024.png"));
        cx.text_system().add_fonts(bundled_fonts()).expect("updater fonts");
        dito_ui::install_reduce_motion_source(dito_platform::system::reduce_motion);
        dito_ui::init_text_system(cx);

        cx.set_menus(vec![Menu {
            name: "Dito".into(),
            items: vec![MenuItem::action(lang.tr(Tr::MenubarQuit), Quit)],
            disabled: false,
        }]);
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);

        let bounds = Bounds::centered(None, size(px(WINDOW_W), px(WINDOW_H)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Dito".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(16.), px(16.))),
            }),
            is_resizable: false,
            is_minimizable: true,
            focus: true,
            show: true,
            ..Default::default()
        };

        let mut view_handle: Option<Entity<UpdaterView>> = None;
        let opened = cx.open_window(options, |window, cx| {
            window.observe_window_appearance(|window, _| window.refresh()).detach();
            let view = cx.new(|cx| UpdaterView::new(payload, work_dir, handle, window, cx));
            let close_view = view.clone();
            window.on_window_should_close(cx, move |_window, cx| {
                close_view.update(cx, |view, cx| view.request_close(cx))
            });
            view_handle = Some(view.clone());
            cx.new(|cx| dito_ui::Root::new(view, window, cx))
        });

        match (opened, view_handle) {
            (Ok(_), Some(view)) => {
                cx.on_action(move |_: &Quit, cx| {
                    if view.update(cx, |view, cx| view.request_close(cx)) {
                        cx.quit();
                    }
                });
                cx.activate(true);
            }
            (Err(error), _) => {
                tracing::error!("could not open updater window: {error}");
                cx.quit();
            }
            _ => cx.quit(),
        }
    });
    // Wait briefly for any cancelled download worker to flush and release `.part` before exit.
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_flag_parsing_accepts_expected_cli_and_rejects_bad_args() {
        assert_eq!(parse_payload_path(["--payload".into(), "/tmp/p.json".into()]), Ok(PathBuf::from("/tmp/p.json")));
        assert!(parse_payload_path(Vec::<String>::new()).is_err());
        assert!(parse_payload_path(["--payload".into()]).is_err());
        assert!(parse_payload_path(["--other".into()]).is_err());
        let with_language = ["--payload", "/tmp/p.json", "-AppleLanguages", "(zh-Hans)"].map(String::from);
        assert_eq!(parse_payload_path(with_language), Ok(PathBuf::from("/tmp/p.json")));
        assert!(parse_payload_path(["--payload", "/tmp/p.json", "-AppleLanguages"].map(String::from)).is_err());
    }

    #[test]
    fn loading_a_payload_removes_the_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.json");
        let payload = UpdaterLaunchPayload {
            release: dito_core::updater::AvailableRelease {
                version: "1.0.0-alpha.2".into(),
                tag: "v1.0.0-alpha.2".into(),
                channel: dito_core::config::UpdateChannel::Alpha,
                html_url: "https://github.com/fang2hou/dito/releases/tag/v1.0.0-alpha.2".into(),
                published_at: None,
                notes_markdown: "- Faster startup".into(),
                asset_name: "Dito-v1.0.0-alpha.2-macos-arm64.dmg".into(),
                asset_url: "https://github.com/fang2hou/dito/releases/download/v1.0.0-alpha.2/Dito.dmg".into(),
                asset_size: 1234,
                sha256: None,
                checksums_url: None,
            },
            target_app: PathBuf::from("/Applications/Dito.app"),
            main_pid: 42,
            busy_file: dir.path().join("updater_busy.json"),
            language: dito_core::config::DisplayLanguage::Ja,
            appearance: dito_core::config::Appearance::System,
            feed_url: None,
        };
        std::fs::write(&path, payload.to_json()).unwrap();
        let loaded = load_and_delete_payload(&path).unwrap();
        assert_eq!(loaded, payload);
        assert!(!path.exists(), "temp payload file must be deleted on read");
    }
}
