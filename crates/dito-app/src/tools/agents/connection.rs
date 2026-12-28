//! The connection section: the `dito` command and how an agent is told to use it.

use std::io::{self, ErrorKind};
use std::rc::Rc;

use dito_core::i18n::{Lang, Tr, fmt};
use dito_platform::{COMMAND_LINK, CommandLink, CommandState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::AgentsPage;
use super::view::{note, setting_row};
use crate::settings::Ctx;
use crate::tools::service_page::{copy_to_clipboard, mono};
use crate::ui::{self, BtnKind, Cb, cbk, text};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Program {
    ClaudeCode,
    Codex,
    Skill,
}

impl Program {
    pub(super) const ALL: [Self; 3] = [Self::ClaudeCode, Self::Codex, Self::Skill];

    fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Skill => "Skill",
        }
    }

    pub(super) fn command_line(self) -> String {
        match self {
            Self::ClaudeCode => {
                format!("claude mcp add --scope user --transport stdio dito -- {COMMAND_LINK} mcp")
            }
            Self::Codex => format!("codex mcp add dito -- {COMMAND_LINK} mcp"),
            Self::Skill => "npx skills add fang2hou/dito --skill dito".to_owned(),
        }
    }

    fn hint(self, lang: Lang) -> String {
        match self {
            Self::ClaudeCode | Self::Codex => fmt::agents_connect_hint(lang, self.name()),
            Self::Skill => lang.tr(Tr::AgentsSkillHint).to_owned(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Failure {
    NoPermission,
    Other,
}

impl From<&io::Error> for Failure {
    fn from(error: &io::Error) -> Self {
        match error.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Self::NoPermission,
            _ => Self::Other,
        }
    }
}

impl Failure {
    fn reason(self, lang: Lang) -> &'static str {
        lang.tr(match self {
            Self::NoPermission => Tr::AgentsCommandNoPermission,
            Self::Other => Tr::AgentsCommandCheckFolder,
        })
    }
}

impl AgentsPage {
    pub(super) fn connection(&self, c: &Ctx, cx: &mut Context<Self>) -> [Div; 3] {
        [
            ui::card(&c.p).child(self.command_row(c, cx)),
            div().flex().child(self.programs(c, cx)),
            if self.command == CommandState::Installed { self.instructions(c) } else { install_first(c) },
        ]
    }

    fn command_row(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let (caption, color) = self.command_caption(c);
        let caption = text(caption, 12., FontWeight::NORMAL, color);
        let actions = self.command_actions(c, cx);
        setting_row(c, c.t(Tr::AgentsCommand), caption, true).when(!actions.is_empty(), |row| {
            row.child(div().flex_none().flex().items_center().gap(px(8.)).children(actions))
        })
    }

    pub(super) fn command_caption(&self, c: &Ctx) -> (String, Hsla) {
        let p = &c.p;
        if let Some(failure) = self.failure {
            let reason = failure.reason(c.lang);
            match self.command {
                CommandState::Missing | CommandState::Moved => {
                    return (fmt::agents_command_failed(c.lang, reason), p.danger);
                }
                CommandState::Installed => return (fmt::agents_command_remove_failed(c.lang, reason), p.danger),
                CommandState::Foreign | CommandState::Temporary => {}
            }
        }
        match self.command {
            CommandState::Missing => (c.t(Tr::AgentsCommandMissing).into(), p.muted),
            CommandState::Installed => (fmt::agents_command_installed(c.lang, COMMAND_LINK), p.muted),
            CommandState::Foreign => (fmt::agents_command_foreign(c.lang, COMMAND_LINK), p.text),
            CommandState::Moved => (c.t(Tr::AgentsCommandMoved).into(), p.text),
            CommandState::Temporary => (c.t(Tr::AgentsCommandTemporary).into(), p.text),
        }
    }

    fn command_actions(&self, c: &Ctx, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let button = |id: &'static str, label: Tr, on_click: Cb| {
            ui::button(id, &c.p, &c.t(label), BtnKind::Secondary, None, on_click).debug_selector(|| id.into())
        };
        let install = cbk(cx, |page: &mut Self, _, cx| page.change_command(CommandLink::install, cx));
        match self.command {
            CommandState::Missing | CommandState::Moved if self.failure.is_some() => {
                vec![button("agents-command-again", Tr::UpdaterRetry, install)]
            }
            CommandState::Missing => vec![button("agents-command-install", Tr::AgentsInstall, install)],
            CommandState::Moved => vec![button("agents-command-repair", Tr::AgentsRepair, install)],
            CommandState::Installed => {
                let remove = cbk(cx, |page: &mut Self, _, cx| page.change_command(CommandLink::remove, cx));
                vec![button("agents-command-remove", Tr::ModelsDelete, remove)]
            }
            CommandState::Foreign => {
                let path = self.st.command.path().to_owned();
                let show = Rc::new(move |_: &mut Window, cx: &mut App| cx.reveal_path(&path));
                let check = cbk(cx, |page: &mut Self, _, cx| page.check_command(cx));
                vec![
                    button("agents-command-show", Tr::MenubarShowInFinder, show),
                    button("agents-command-check", Tr::StatusCheckAll, check),
                ]
            }
            CommandState::Temporary => Vec::new(),
        }
    }

    fn programs(&self, c: &Ctx, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = Program::ALL.iter().position(|program| *program == self.program).unwrap_or_default();
        ui::seg(
            "agents-program",
            &c.p,
            &Program::ALL.map(|program| program.name().into()),
            selected,
            ui::cbk_idx(cx, |page: &mut Self, index, _, cx| {
                page.program = Program::ALL[index];
                cx.notify();
            }),
        )
        .debug_selector(|| "agents-program".into())
    }

    fn instructions(&self, c: &Ctx) -> Div {
        let command = self.program.command_line();
        let copy = copy_to_clipboard("agents-copy", &c.p, command.clone()).debug_selector(|| "agents-copy".into());
        let line = mono(command, c.p.text).flex_1().min_w(px(0.)).line_height(px(20.));
        let code = code_box(c).pl(px(18.)).pr(px(10.)).gap(px(12.)).child(line).child(copy);
        div().w_full().flex().flex_col().gap(px(8.)).child(code).child(note(c, self.program.hint(c.lang)))
    }
}

fn install_first(c: &Ctx) -> Div {
    code_box(c)
        .px(px(18.))
        .child(text(c.t(Tr::AgentsInstallFirst), 13., FontWeight::NORMAL, c.p.muted).line_height(px(20.)))
}

fn code_box(c: &Ctx) -> Div {
    div().w_full().h(px(46.)).flex().items_center().rounded(px(12.)).bg(c.p.sub).border_1().border_color(c.p.border)
}
