//! The Agents page against `design:tools/agents`, in both appearances and in the languages with the longest lines.
//! Opt-in: `DITO_SHOTS_ONLY=agents`.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use dito_agent::Rights;
use dito_core::agents::{Access, Action, ClaimError, Outcome, PromptName, ServiceStatus, Setting, SettingChange};
use dito_core::config::{Appearance, DisplayLanguage};
use dito_core::i18n::Lang;
use dito_core::prompts::PromptId;
use dito_platform::{CommandLink, CommandState};
use gpui_kit::*;
use serde_json::json;

use super::capture::{close_window, resize_tools_window, theme_tag, tools_page_shot};
use super::input::on_tools_window;
use crate::services;
use crate::state::AppState;
use crate::tools::agents::AgentsPage;
use crate::tools::{self, ToolsPage};

const ALL_RIGHTS: Rights = Rights {
    read_history_and_meetings: true,
    add_words: true,
    use_models: true,
    change_settings_and_prompts: true,
    record_meetings: true,
};

pub async fn agents_shots(st: &Arc<AppState>, dir: &Path, cx: &mut AsyncApp) {
    let original = st.cfg.get();
    for (appearance, language, tag) in [
        (Appearance::Light, DisplayLanguage::Ja, "ja"),
        (Appearance::Dark, DisplayLanguage::Ja, "ja"),
        (Appearance::Light, DisplayLanguage::Fr, "fr"),
        (Appearance::Light, DisplayLanguage::Mn, "mn"),
    ] {
        let shots = Shots { st, dir, tag: format!("{tag}-{}", theme_tag(appearance)) };
        services::save_config(st, |c| {
            c.general.appearance = appearance;
            c.general.display_language = language;
            c.agents = Default::default();
        });
        cx.update(|cx| tools::open(st.clone(), cx));
        shots.states(cx).await;
        shots.connection(cx).await;
        if let Some((window, _)) = cx.update(|cx| tools::handle(cx)) {
            close_window(cx, window);
        }
    }
    services::save_config(st, |c| {
        c.general.appearance = original.general.appearance;
        c.general.display_language = original.general.display_language;
        c.agents = original.agents.clone();
    });
}

struct Shots<'a> {
    st: &'a Arc<AppState>,
    dir: &'a Path,
    tag: String,
}

impl Shots<'_> {
    async fn take(&self, cx: &mut AsyncApp, name: &str) {
        tools_page_shot(cx, self.dir, &format!("agents-{name}-{}.png", self.tag)).await;
    }

    fn pose(&self, cx: &mut AsyncApp, pose: impl FnOnce(&mut AgentsPage, &mut Context<AgentsPage>)) {
        on_tools_window(cx, |_, cx, view| {
            view.update(cx, |tools, cx| tools.select_page_for_shot(ToolsPage::Agents, cx));
            view.read(cx).agents().clone().update(cx, |page, cx| pose(page, cx));
        });
    }

    async fn states(&self, cx: &mut AsyncApp) {
        let size = |cx: &mut AsyncApp, width, height| cx.update(|cx| resize_tools_window(cx, width, height));
        let _ = self.st.command.remove();
        size(cx, 1120., 680.);
        self.pose(cx, |page, cx| page.show_recent(Vec::new(), cx));
        self.take(cx, "off").await;

        services::save_config(self.st, |c| c.agents.enabled = true);
        size(cx, 1120., 1122.);
        self.pose(cx, |page, cx| page.set_active(true, cx));
        self.take(cx, "first-on").await;
        size(cx, 900., 1046.);
        self.take(cx, "rail").await;

        let _ = self.st.command.install();
        services::save_config(self.st, |c| c.agents.rights = ALL_RIGHTS);
        size(cx, 1120., 1572.);
        self.pose(cx, |page, cx| {
            page.set_active(true, cx);
            page.show_recent(sample_accesses(), cx);
        });
        self.take(cx, "everything").await;

        size(cx, 1120., 680.);
        for (name, error) in [
            ("in-use", ClaimError::AnotherInstance),
            ("path", ClaimError::PathTooLong("socket".into())),
            ("other", ClaimError::Io(io::ErrorKind::Other.into())),
        ] {
            self.pose(cx, |page, cx| page.show_status(ServiceStatus::Failed(error), cx));
            self.take(cx, &format!("failed-{name}")).await;
        }
        self.pose(cx, |page, cx| page.show_status(ServiceStatus::Running, cx));
    }

    async fn connection(&self, cx: &mut AsyncApp) {
        cx.update(|cx| resize_tools_window(cx, 1120., 1100.));
        self.pose(cx, |page, cx| page.show_recent(Vec::new(), cx));
        for (index, name) in ["claude-code", "codex", "skill"].into_iter().enumerate() {
            self.pose(cx, |page, cx| page.show_program(index, cx));
            self.take(cx, name).await;
        }
        self.pose(cx, |page, cx| page.show_program(0, cx));

        let link = self.st.command.path();
        let _ = self.st.command.remove();
        let _ = fs::write(link, "");
        self.pose(cx, |page, cx| page.set_active(true, cx));
        self.take(cx, "command-foreign").await;
        let _ = fs::remove_file(link);

        let _ = symlink(link.with_file_name("Dito.app/Contents/Helpers/dito"), link);
        self.pose(cx, |page, cx| page.set_active(true, cx));
        self.take(cx, "command-moved").await;
        let _ = self.st.command.remove();

        let bin = link.parent().unwrap_or(link);
        let allow = |mode| fs::set_permissions(bin, Permissions::from_mode(mode));
        let _ = allow(0o500);
        self.failed_change(cx, CommandLink::install, "command-failed").await;
        let _ = allow(0o700);
        let _ = self.st.command.install();
        let _ = allow(0o500);
        self.failed_change(cx, CommandLink::remove, "command-remove-failed").await;
        let _ = allow(0o700);
        let _ = self.st.command.remove();
        let _ = fs::remove_dir(bin);
        let _ = fs::write(bin, "");
        self.failed_change(cx, CommandLink::install, "command-check-folder").await;
        let _ = fs::remove_file(bin);

        self.pose(cx, |page, cx| page.show_command(CommandState::Temporary, cx));
        self.take(cx, "command-temporary").await;
    }

    async fn failed_change(&self, cx: &mut AsyncApp, change: fn(&CommandLink) -> io::Result<()>, name: &str) {
        self.pose(cx, |page, cx| page.change_command_for_shot(change, cx));
        self.take(cx, name).await;
        cx.update(|cx| resize_tools_window(cx, 900., 1100.));
        self.take(cx, &format!("{name}-rail")).await;
        cx.update(|cx| resize_tools_window(cx, 1120., 1100.));
    }
}

/// The entries of the design, and one that is too long for its row.
fn sample_accesses() -> Vec<Access> {
    let change = |setting, old, new| Action::ChangeSettings(vec![SettingChange { setting, old, new }]);
    let words = |words: &[&str]| Action::AddWords(words.iter().map(|word| (*word).to_owned()).collect());
    let count = |count| Outcome::Done { count: Some(count) };
    let done = Outcome::Done { count: None };
    let common_rules = PromptName { id: PromptId { language: Lang::Ja, target: None }, app: None };
    let long = ["Contoso", "gpui-kit", "Fabrikam", "Northwind", "Tailspin", "Litware", "Proseware", "Adventure Works"];
    [
        ("claude-code", Action::StopRecording, done),
        ("claude-code", Action::StartRecording, done),
        ("claude-code", Action::SearchHistory, count(5)),
        ("claude-code", Action::ReadMeetings, count(1)),
        ("codex", Action::GenerateText, count(1)),
        ("codex", words(&["Contoso", "gpui-kit"]), count(2)),
        ("claude-code", change(Setting::PreferredLanguage, json!("auto"), json!("ja")), done),
        ("claude-code", Action::ChangePrompt(Some(common_rules.clone())), done),
        ("claude-code", Action::UndoPromptChange(Some(common_rules)), done),
        ("claude-code", Action::ReadSettings, done),
        ("codex", change(Setting::InsertMethod, json!("key_input"), json!("paste")), Outcome::Refused),
        ("codex", change(Setting::Polish, json!(false), json!(true)), Outcome::TimedOut),
        ("codex", change(Setting::AutoCheckUpdates, json!(true), json!(false)), Outcome::Cancelled),
        ("claude-code", words(&["Contoso"]), Outcome::NoRight),
        ("an-agent-with-a-very-long-name", words(&long), count(8)),
        ("codex", Action::GenerateText, Outcome::Busy),
    ]
    .into_iter()
    .enumerate()
    .map(|(minutes, (agent, action, outcome))| Access {
        at: SystemTime::now() - Duration::from_secs(60 * 7 * minutes as u64),
        agent: agent.into(),
        action,
        outcome,
    })
    .collect()
}
