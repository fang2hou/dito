//! The page in the Tools window, used with the pointer.

use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::SystemTime;

use dito_agent::Rights;
use dito_core::agents::{Access, Action, ClaimError, Outcome, PromptName, ServiceStatus, Setting, SettingChange};
use dito_core::config::DisplayLanguage;
use dito_core::i18n::Lang;
use dito_core::prompts::PromptId;
use dito_platform::CommandState;
use gpui_kit::{AnyWindowHandle, Bounds, Entity, Pixels, VisualTestContext, point, px, size};
use serde_json::json;

use super::AgentsPage;
use crate::dev::test_app::{TestApp, wait_until};
use crate::services;
use crate::tools::{self, Tools, ToolsPage};
use crate::ui;

/// Tall enough for the whole page, because a click outside the window reaches nothing.
const WINDOW: (f32, f32) = (1120., 1300.);

struct Rig {
    window: AnyWindowHandle,
    view: Entity<Tools>,
    app: TestApp,
}

impl Rig {
    fn open(prepare: impl FnOnce(&TestApp)) -> Self {
        let app = TestApp::new();
        services::save_config(&app.st, |cfg| cfg.general.display_language = DisplayLanguage::En);
        prepare(&app);
        let (window, view) = app.cx.update(|cx| {
            tools::open(app.st.clone(), cx);
            tools::handle(cx).expect("the tools window opened")
        });
        let mut rig = Self { window: window.into(), view, app };
        rig.visual().simulate_resize(size(px(WINDOW.0), px(WINDOW.1)));
        rig.click(&format!("nav-{}", ToolsPage::Agents as usize));
        rig
    }

    fn turned_on(prepare: impl FnOnce(&TestApp)) -> Self {
        Self::open(|app| {
            services::save_config(&app.st, |cfg| cfg.agents.enabled = true);
            prepare(app);
        })
    }

    fn visual(&self) -> VisualTestContext {
        VisualTestContext::from_window(self.window, &self.app.cx)
    }

    /// Whether the page has drawn the element by itself.
    fn shows(&self, name: &'static str) -> bool {
        self.app.cx.run_until_parked();
        self.visual().debug_bounds(name).is_some()
    }

    /// Where the element is, drawn anew.
    fn find(&mut self, name: &str) -> Option<Bounds<Pixels>> {
        self.app.cx.run_until_parked();
        self.window
            .update(&mut self.app.cx, |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            })
            .unwrap();
        self.visual().debug_bounds(name.to_owned().leak())
    }

    fn click(&mut self, name: &str) {
        let at = self.find(name).unwrap_or_else(|| panic!("{name} is on screen")).center();
        self.app.click(self.window, at);
    }

    /// Points at the end of the banner, where its button is. Says whether there is one.
    fn points_at_retry(&mut self) -> bool {
        let banner = self.find("agents-failed").expect("the banner is on screen");
        self.app.point_at(self.window, point(banner.right() - px(30.), banner.center().y));
        self.page(|page| ui::is_hovered_in(&page.motion.handle(), &"agents-retry".into()))
    }

    fn page<R>(&mut self, read: impl FnOnce(&AgentsPage) -> R) -> R {
        self.app.cx.read(|cx| read(self.view.read(cx).agents().read(cx)))
    }

    fn command_caption(&self) -> String {
        self.app.cx.read(|cx| {
            let page = self.view.read(cx).agents().read(cx);
            page.command_caption(&page.ctx(cx)).0
        })
    }

    fn agents(&self) -> (bool, Rights) {
        let agents = self.app.st.cfg.get().agents.clone();
        (agents.enabled, agents.rights)
    }

    fn command_path(&self) -> PathBuf {
        self.app.st.command.path().to_owned()
    }

    fn waits_for(&self, what: &str, reached: fn(&ServiceStatus) -> bool) {
        wait_until(what, || reached(&self.app.st.agents.status.borrow()));
    }
}

fn data_dir(app: &TestApp) -> PathBuf {
    app.st.opts.data_dir.clone().unwrap()
}

fn occupy(app: &TestApp) {
    let link = app.st.command.path();
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    fs::write(link, "theirs").unwrap();
}

#[test]
fn the_main_switch_turns_on_no_right_and_leaves_them_as_they_are_later() {
    let mut rig = Rig::open(|_| {});
    assert_eq!(rig.agents(), (false, Rights::default()));
    assert!(rig.find("agents-read").is_none(), "off, the page shows no rights");

    rig.click("agents-service");
    assert_eq!(rig.agents(), (true, Rights::default()));

    rig.click("agents-words");
    let words = Rights { add_words: true, ..Rights::default() };
    assert_eq!(rig.agents(), (true, words));

    rig.click("agents-service");
    rig.click("agents-service");
    assert_eq!(rig.agents(), (true, words));
}

#[test]
fn every_right_has_its_own_switch() {
    let cases = [
        ("agents-read", Rights { read_history_and_meetings: true, ..Rights::default() }),
        ("agents-words", Rights { add_words: true, ..Rights::default() }),
        ("agents-settings", Rights { change_settings_and_prompts: true, ..Rights::default() }),
        ("agents-record", Rights { record_meetings: true, ..Rights::default() }),
        ("agents-models", Rights { use_models: true, ..Rights::default() }),
    ];
    let mut rig = Rig::turned_on(|_| {});
    for (switch, right) in cases {
        rig.click(switch);
        assert_eq!(rig.agents().1, right, "{switch}");
        rig.click(switch);
        assert_eq!(rig.agents().1, Rights::default(), "{switch}");
    }
}

#[test]
fn the_command_is_installed_and_removed_and_the_agents_are_connected_with_it_only_in_between() {
    let mut rig = Rig::turned_on(|_| {});
    assert!(rig.find("agents-copy").is_none(), "nothing to copy without the command");

    rig.click("agents-command-install");
    assert!(rig.command_path().is_symlink());
    let mut copied = Vec::new();
    for segment in 0..3 {
        let programs = rig.find("agents-program").unwrap();
        let at = programs.left() + programs.size.width * ((segment as f32 + 0.5) / 3.);
        rig.app.click(rig.window, point(at, programs.center().y));
        rig.click("agents-copy");
        copied.push(rig.app.cx.read_from_clipboard().and_then(|item| item.text()).unwrap());
    }
    let expected = [
        "claude mcp add --scope user --transport stdio dito -- ~/.local/bin/dito mcp",
        "codex mcp add dito -- ~/.local/bin/dito mcp",
        "npx skills add fang2hou/dito --skill dito",
    ];
    assert_eq!(copied, expected);

    rig.click("agents-command-remove");
    assert!(!rig.command_path().is_symlink());
    assert!(rig.find("agents-command-install").is_some() && rig.find("agents-copy").is_none());
}

#[test]
fn a_file_of_someone_else_can_only_be_looked_at_until_it_is_gone() {
    let mut rig = Rig::turned_on(occupy);
    let on_offer = ["install", "repair", "remove", "again", "show", "check"]
        .map(|action| rig.find(&format!("agents-command-{action}")).is_some());
    assert_eq!(on_offer, [false, false, false, false, true, true]);

    rig.click("agents-command-check");
    assert_eq!(fs::read_to_string(rig.command_path()).unwrap(), "theirs");

    fs::remove_file(rig.command_path()).unwrap();
    rig.click("agents-command-check");
    assert_eq!(rig.page(|page| page.command), CommandState::Missing);
}

#[test]
fn a_link_to_an_app_that_is_gone_is_repaired() {
    let mut rig = Rig::turned_on(|app| {
        let link = app.st.command.path();
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(data_dir(app).join("old/Dito.app/Contents/Helpers/dito"), link).unwrap();
    });
    assert!(rig.find("agents-copy").is_none());
    rig.click("agents-command-repair");
    assert!(rig.command_path().exists());
    assert!(rig.find("agents-copy").is_some());
}

#[test]
fn an_install_that_failed_can_be_tried_again() {
    let mut rig = Rig::turned_on(|app| {
        let bin = app.st.command.path().parent().unwrap().to_owned();
        fs::create_dir_all(&bin).unwrap();
        fs::set_permissions(bin, Permissions::from_mode(0o500)).unwrap();
    });
    rig.click("agents-command-install");
    assert!(rig.page(|page| page.failure.is_some()));

    fs::set_permissions(rig.command_path().parent().unwrap(), Permissions::from_mode(0o700)).unwrap();
    rig.click("agents-command-again");
    assert_eq!(rig.page(|page| (page.command, page.failure.is_some())), (CommandState::Installed, false));
}

#[test]
fn a_failure_is_told_in_the_words_of_dito() {
    let mut rig = Rig::turned_on(|_| {});
    let bin = rig.command_path().parent().unwrap().to_owned();
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::write(&bin, "a file where the folder belongs").unwrap();
    rig.click("agents-command-install");
    assert_eq!(rig.command_caption(), "The command could not be installed. Check ~/.local/bin.");

    fs::remove_file(&bin).unwrap();
    rig.click("agents-command-again");
    fs::set_permissions(&bin, Permissions::from_mode(0o500)).unwrap();
    rig.click("agents-command-remove");
    let caption = rig.command_caption();
    fs::set_permissions(&bin, Permissions::from_mode(0o700)).unwrap();
    assert_eq!(caption, "The command could not be deleted. You do not have permission to write to ~/.local/bin.");
}

#[test]
fn the_command_is_looked_at_again_whenever_the_page_is_opened() {
    let mut rig = Rig::turned_on(|_| {});
    assert!(rig.find("agents-command-install").is_some());
    rig.click(&format!("nav-{}", ToolsPage::Transcription as usize));
    rig.app.st.command.install().unwrap();
    rig.click(&format!("nav-{}", ToolsPage::Agents as usize));
    assert!(rig.find("agents-command-remove").is_some());
}

#[test]
fn a_connection_that_could_not_open_is_tried_again_by_the_banner() {
    let mut rig = Rig::open(|app| fs::create_dir_all(dito_agent::socket_path(&data_dir(app))).unwrap());
    rig.click("agents-service");
    rig.waits_for("the socket is refused", |status| matches!(status, ServiceStatus::Failed(ClaimError::Io(_))));

    fs::remove_dir(dito_agent::socket_path(&data_dir(&rig.app))).unwrap();
    assert!(rig.points_at_retry());
    let banner = rig.find("agents-failed").unwrap();
    rig.app.click(rig.window, point(banner.right() - px(30.), banner.center().y));
    rig.waits_for("the socket is open", |status| matches!(status, ServiceStatus::Running));
    assert!(rig.find("agents-failed").is_none());
}

#[test]
fn while_another_dito_has_the_connection_there_is_nothing_to_press_and_the_rest_works() {
    let mut other = None;
    let mut rig = Rig::open(|app| {
        fs::create_dir_all(dito_agent::socket_dir(&data_dir(app))).unwrap();
        let lock = File::create(dito_agent::socket_dir(&data_dir(app)).join("agent.lock")).unwrap();
        lock.try_lock().unwrap();
        other = Some(lock);
    });
    rig.click("agents-service");
    rig.waits_for("the other Dito is noticed", |status| {
        matches!(status, ServiceStatus::Failed(ClaimError::AnotherInstance))
    });
    assert!(!rig.points_at_retry());

    rig.click("agents-read");
    rig.click("agents-command-install");
    assert!(rig.agents().1.read_history_and_meetings && rig.command_path().exists());

    drop(other);
    rig.waits_for("the connection is taken over", |status| matches!(status, ServiceStatus::Running));
    wait_until("the banner is gone", || !rig.shows("agents-failed"));
}

#[test]
fn a_call_of_an_agent_appears_while_the_page_is_open() {
    let mut rig = Rig::turned_on(|_| {});
    rig.waits_for("the socket is open", |status| matches!(status, ServiceStatus::Running));
    let mut agent = UnixStream::connect(dito_agent::socket_path(&data_dir(&rig.app))).unwrap();
    let client = json!({ "name": "codex", "version": "1" });
    let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client });
    for message in [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": hello }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "read_settings" } }),
    ] {
        writeln!(agent, "{message}").unwrap();
    }
    wait_until("the entry is on screen", || rig.shows("agents-access-agent-0"));
    let entry = rig.page(|page| page.recent.borrow()[0].clone());
    assert_eq!((entry.agent.as_str(), entry.outcome), ("codex", Outcome::NoRight));
}

fn access(agent: &str, action: Action, outcome: Outcome) -> Access {
    Access { at: SystemTime::now(), agent: agent.into(), action, outcome }
}

#[test]
fn only_words_that_are_cut_have_a_tooltip() {
    let mut rig = Rig::turned_on(|_| {});
    let words = (0..40).map(|n| format!("word-{n}")).collect();
    let done = Outcome::Done { count: Some(1) };
    let recent = vec![
        access("codex", Action::SearchHistory, done),
        access("an-agent-with-a-very-long-name-01", Action::AddWords(words), done),
    ];
    let view = rig.view.clone();
    rig.app.cx.update(|cx| view.read(cx).agents().clone().update(cx, |page, cx| page.show_recent(recent, cx)));
    for (row, cut) in [(0, false), (1, true)] {
        for column in ["agent", "action"] {
            let name = format!("agents-access-{column}-{row}");
            let cell = rig.find(&name).unwrap();
            rig.app.point_at(rig.window, point(cell.left() + px(8.), cell.center().y));
            let id = super::access_list::cell_id(column, row);
            assert_eq!(rig.page(|page| ui::is_hovered_in(&page.motion.handle(), &id)), cut, "{name}");
        }
    }
}

#[test]
fn an_agent_that_gave_no_name_is_shown_as_such() {
    let shown = |agent| {
        let access = access(agent, Action::ReadSettings, Outcome::NoRight);
        super::access_list::agent_name(Lang::En, &access)
    };
    assert_eq!([shown("codex"), shown("")], ["codex", "No name"]);
}

#[test]
fn an_entry_says_what_was_done_and_only_names_what_was_not() {
    let shown = |action: Action, outcome| super::access_list::action_text(Lang::En, &access("a", action, outcome));
    let change = |setting, old, new| Action::ChangeSettings(vec![SettingChange { setting, old, new }]);
    let done = Outcome::Done { count: None };

    let words = || Action::AddWords(vec!["Contoso".into(), "gpui-kit".into()]);
    assert_eq!(shown(words(), done), "Added words: Contoso, gpui-kit");
    assert_eq!(shown(words(), Outcome::NoRight), "Added words");

    let language = || change(Setting::PreferredLanguage, json!("auto"), json!("ja"));
    assert_eq!(shown(language(), done), "Changed a setting: Preferred language (Auto \u{2192} Japanese)");
    assert_eq!(shown(language(), Outcome::Refused), "Changed a setting: Preferred language");
    assert_eq!(shown(Action::ChangeSettings(Vec::new()), Outcome::Refused), "Changed a setting");

    let common_rules = PromptName { id: PromptId { language: Lang::Ja, target: None }, app: None };
    type OfPrompt = fn(Option<PromptName>) -> Action;
    let actions: [(OfPrompt, &str); 2] =
        [(Action::ChangePrompt, "Changed a setting"), (Action::UndoPromptChange, "Restored a prompt")];
    for (action, label) in actions {
        assert_eq!(shown(action(Some(common_rules.clone())), done), format!("{label}: Common rules (Japanese)"));
        assert_eq!(shown(action(None), Outcome::Refused), label);
    }

    assert_eq!(shown(Action::StartRecording, done), "Started recording a meeting");
    assert_eq!(shown(Action::StopRecording, done), "Stopped recording a meeting");
}
