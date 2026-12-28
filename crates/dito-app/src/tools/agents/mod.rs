//! The agents tool: what AI agents may do with Dito, how to connect them and what they did (`design:tools/agents`).
//!
//! The switches only write settings: the service follows them (see `dito_core::agents`).

mod access_list;
mod connection;
mod view;

#[cfg(all(test, feature = "screenshots"))]
mod tests;

use std::io;
use std::sync::Arc;

use dito_core::agents::{Access, ServiceStatus};
use dito_platform::{CommandLink, CommandState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::sync::watch;

use self::connection::{Failure, Program};
use crate::services;
use crate::settings::Ctx;
use crate::state::AppState;
use crate::ui;

pub(crate) struct AgentsPage {
    st: Arc<AppState>,
    motion: ui::MotionScope,
    status: watch::Receiver<ServiceStatus>,
    recent: watch::Receiver<Vec<Access>>,
    command: CommandState,
    /// Of the last install or removal.
    failure: Option<Failure>,
    program: Program,
}

impl AgentsPage {
    pub(crate) fn new(st: Arc<AppState>, cx: &mut Context<Self>) -> Self {
        services::watch_config(&st, cx);
        let (status, recent) = (st.agents.status.clone(), st.agents.recent.clone());
        ui::notify_on_change(status.clone(), cx);
        ui::notify_on_change(recent.clone(), cx);
        let command = st.command.state();
        Self {
            st,
            motion: ui::MotionScope::new(),
            status,
            recent,
            command,
            failure: None,
            program: Program::ClaudeCode,
        }
    }

    /// The page became the visible one, or stopped being it.
    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active {
            self.check_command(cx);
        } else {
            self.motion.reset();
        }
    }

    fn check_command(&mut self, cx: &mut Context<Self>) {
        self.command = self.st.command.state();
        self.failure = None;
        cx.notify();
    }

    fn change_command(&mut self, change: fn(&CommandLink) -> io::Result<()>, cx: &mut Context<Self>) {
        let changed = change(&self.st.command);
        self.check_command(cx);
        if let Err(error) = changed {
            tracing::warn!("the dito command could not be changed: {error}");
            self.failure = Some((&error).into());
        }
    }

    fn ctx(&self, cx: &App) -> Ctx {
        Ctx::new(&self.st, cx)
    }
}

impl Render for AgentsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::render_with_scope(self.motion.handle(), || self.view(cx))
    }
}

/// What the screenshot harness steers instead of the services behind the page.
#[cfg(feature = "screenshots")]
impl AgentsPage {
    pub(crate) fn show_status(&mut self, status: ServiceStatus, cx: &mut Context<Self>) {
        self.status = watch::channel(status).1;
        cx.notify();
    }

    pub(crate) fn show_recent(&mut self, recent: Vec<Access>, cx: &mut Context<Self>) {
        self.recent = watch::channel(recent).1;
        cx.notify();
    }

    pub(crate) fn show_program(&mut self, index: usize, cx: &mut Context<Self>) {
        self.program = Program::ALL[index];
        cx.notify();
    }

    pub(crate) fn show_command(&mut self, state: CommandState, cx: &mut Context<Self>) {
        (self.command, self.failure) = (state, None);
        cx.notify();
    }

    pub(crate) fn change_command_for_shot(
        &mut self,
        change: fn(&CommandLink) -> io::Result<()>,
        cx: &mut Context<Self>,
    ) {
        self.change_command(change, cx);
    }
}
