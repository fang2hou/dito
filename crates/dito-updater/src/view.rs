// design:settings/updater

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dito_core::config::{Appearance, UpdateChannel};
use dito_core::i18n::{Lang, Tr};
use dito_core::updater::{UpdaterLaunchPayload, is_https_browser_url, offer_path, read_current_offer};
use dito_platform::system::HudNativeWindow;
use dito_platform::updater::{
    BUSY_STALE_AFTER, Installability, assess_installability, bundle_identifier_at, is_main_app_busy, is_pid_alive,
};
use dito_ui::{
    BannerTone, BtnKind, BtnSize, Edge, Ic, MotionScope, NoteBlock, Palette, StatusTone, baseline_in_line, button, cbk,
    disabled_button, drag_area, edge_fade, hex, hex_alpha, icon, markdown_notes, notice_strip, parse_markdown_notes,
    render_with_scope, status_chip, text, tracked,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::runner::{DownloadEvent, InstallEvent, spawn_download_and_verify, spawn_install};
use crate::state::{
    InstallStep, OfferFollow, Origin, RetryTarget, UpdaterState, download_fraction, download_percent,
    error_message_key, follow_offer, format_mb, manual_reason_key,
};

pub const WINDOW_W: f32 = 500.0;
pub const WINDOW_H: f32 = 390.0;

const BUSY_POLL_INTERVAL: Duration = Duration::from_millis(500);
const NOTES_MAX_H: f32 = 124.;
const NOTES_FADE: f32 = 20.;
const PERCENT_SLOT_W: f32 = 82.;

pub struct UpdaterView {
    payload: UpdaterLaunchPayload,
    work_dir: PathBuf,
    rt: tokio::runtime::Handle,
    lang: Lang,
    state: UpdaterState,
    notes: Vec<NoteBlock>,
    notes_scroll: ScrollHandle,
    cancel: Option<CancellationToken>,
    quit_after_cancel: bool,
    motion: MotionScope,
    close_enabled: bool,
    _busy_poll: Option<Task<()>>,
    _worker: Option<Task<()>>,
    _appearance: Subscription,
    _activation: Subscription,
}

impl UpdaterView {
    pub fn new(
        payload: UpdaterLaunchPayload,
        work_dir: PathBuf,
        rt: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lang = payload.language.resolve();
        let installability = preflight_target(&payload);
        let state = UpdaterState::initial(installability);
        let appearance = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        let activation = cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                this.follow_current_offer(cx);
            }
        });
        let notes = parse_notes(&payload);
        Self {
            payload,
            work_dir,
            rt,
            lang,
            state,
            notes,
            notes_scroll: ScrollHandle::new(),
            cancel: None,
            quit_after_cancel: false,
            motion: MotionScope::new(),
            close_enabled: true,
            _busy_poll: None,
            _worker: None,
            _appearance: appearance,
            _activation: activation,
        }
    }

    pub fn can_close(&self) -> bool {
        self.state.can_close()
    }

    /// Handles window close and Cmd-Q requests:
    /// - blocked during `Installing`;
    /// - deferred while a download/verification worker is active so it cancels and releases `.part` before quitting;
    /// - allowed immediately otherwise.
    pub fn request_close(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.can_close() {
            return false;
        }
        if self._worker.is_some() {
            self.quit_after_cancel = true;
            if let Some(cancel) = self.cancel.as_ref() {
                cancel.cancel();
            }
            if let UpdaterState::Downloading { done, total, .. } = self.state {
                self.state = UpdaterState::Downloading { done, total, cancelling: true };
                cx.notify();
            }
            return false;
        }
        self._busy_poll = None;
        true
    }

    fn palette(&self, window: &Window) -> Palette {
        let dark = match self.payload.appearance {
            Appearance::Light => false,
            Appearance::Dark => true,
            Appearance::System => matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
        };
        if dark { Palette::dark() } else { Palette::light() }
    }

    fn t(&self, key: Tr) -> SharedString {
        SharedString::new_static(self.lang.tr(key))
    }

    /// Follows the current offer first, so a stale window never opens the page of an obsolete release.
    fn open_offered_release_page(&mut self, cx: &mut Context<Self>) {
        if self.follow_current_offer(cx) {
            self.open_release_page(cx);
        }
    }

    /// A link in the notes, under the same rules as the release page.
    fn open_notes_link(&mut self, url: &str, cx: &mut Context<Self>) {
        if self.follow_current_offer(cx) && is_https_browser_url(url) {
            cx.open_url(url);
        }
    }

    fn open_release_page(&self, cx: &mut App) {
        let url = &self.payload.release.html_url;
        if is_https_browser_url(url) {
            cx.open_url(url);
        }
    }

    /// Re-reads the offer Dito selects now and follows it while nothing has started. Returns whether the release shown
    /// still stands.
    fn follow_current_offer(&mut self, cx: &mut Context<Self>) -> bool {
        let current = read_current_offer(&offer_path(&self.work_dir));
        let origin = Origin { main_pid: self.payload.main_pid, running: is_pid_alive(self.payload.main_pid) };
        match follow_offer(&self.state, &self.payload.release, origin, current) {
            OfferFollow::Keep => true,
            OfferFollow::Show(release) => {
                tracing::info!(version = %release.version, "following the update Dito now offers");
                self.payload.release = *release;
                self.notes = parse_notes(&self.payload);
                self.notes_scroll = ScrollHandle::new();
                if matches!(self.state, UpdaterState::Error { .. }) {
                    self.state = UpdaterState::Available;
                }
                cx.notify();
                false
            }
            OfferFollow::Close => {
                tracing::info!("the Dito that opened this updater no longer offers its update; closing");
                cx.quit();
                false
            }
        }
    }

    fn start_download(&mut self, cx: &mut Context<Self>) {
        // Never overlap two workers touching the same `.part` file or staging directory.
        if self._worker.is_some() {
            return;
        }
        if !self.follow_current_offer(cx) {
            return;
        }
        self._busy_poll = None;
        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        let total = self.payload.release.asset_size;
        self.state = UpdaterState::Downloading { done: 0, total, cancelling: false };
        cx.notify();

        let (tx, mut rx) = mpsc::unbounded_channel();
        spawn_download_and_verify(&self.rt, self.work_dir.clone(), self.payload.release.clone(), cancel, tx);

        self._worker = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                let keep = this.update(cx, |view, cx| match event {
                    DownloadEvent::Progress(progress) => {
                        let total = if progress.total > 0 { progress.total } else { view.payload.release.asset_size };
                        let cancelling = matches!(view.state, UpdaterState::Downloading { cancelling: true, .. });
                        view.state = UpdaterState::Downloading { done: progress.done, total, cancelling };
                        cx.notify();
                        true
                    }
                    DownloadEvent::Verifying => {
                        // Keep `view.cancel` alive across Verifying: a stale file that fails SHA-256 can fall back to
                        // downloading, and a deferred window close still needs the token until a terminal event arrives.
                        view.state = UpdaterState::Verifying;
                        cx.notify();
                        true
                    }
                    DownloadEvent::Ready(staged_app) => {
                        view.cancel = None;
                        view._worker = None;
                        if view.quit_after_cancel {
                            view.quit_after_cancel = false;
                            view.state = UpdaterState::Available;
                            cx.quit();
                            return false;
                        }
                        let recording =
                            is_main_app_busy(&view.payload.busy_file, view.payload.main_pid, BUSY_STALE_AFTER);
                        view.state = UpdaterState::Ready { staged_app, recording };
                        view.start_busy_poll(cx);
                        cx.notify();
                        false
                    }
                    DownloadEvent::Cancelled => {
                        view.cancel = None;
                        view._worker = None;
                        view.state = UpdaterState::Available;
                        if view.quit_after_cancel {
                            view.quit_after_cancel = false;
                            cx.quit();
                            return false;
                        }
                        view.follow_current_offer(cx);
                        cx.notify();
                        false
                    }
                    DownloadEvent::Failed(error) => {
                        tracing::warn!("download or verification failed: {error}");
                        view.cancel = None;
                        view._worker = None;
                        if view.quit_after_cancel {
                            view.quit_after_cancel = false;
                            view.state = UpdaterState::Available;
                            cx.quit();
                            return false;
                        }
                        view.state = UpdaterState::Error { error, retry_target: RetryTarget::Download };
                        cx.notify();
                        false
                    }
                });
                if !keep.unwrap_or(false) {
                    break;
                }
            }
            let _ = this.update(cx, |view, cx| {
                view.cancel = None;
                view._worker = None;
                if view.quit_after_cancel {
                    view.quit_after_cancel = false;
                    view.state = UpdaterState::Available;
                    cx.quit();
                } else if matches!(view.state, UpdaterState::Downloading { cancelling: true, .. }) {
                    view.state = UpdaterState::Available;
                    view.follow_current_offer(cx);
                    cx.notify();
                }
            });
        }));
    }

    fn cancel_download(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.cancel.as_ref() {
            cancel.cancel();
        }
        // Wait for the worker's Cancelled event so `.part` is closed before Download can start again.
        if let UpdaterState::Downloading { done, total, .. } = self.state {
            self.state = UpdaterState::Downloading { done, total, cancelling: true };
            cx.notify();
        }
    }

    fn start_busy_poll(&mut self, cx: &mut Context<Self>) {
        let busy_file = self.payload.busy_file.clone();
        let main_pid = self.payload.main_pid;
        self._busy_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BUSY_POLL_INTERVAL).await;
                let busy = is_main_app_busy(&busy_file, main_pid, BUSY_STALE_AFTER);
                let keep = this.update(cx, |view, cx| match &mut view.state {
                    UpdaterState::Ready { recording, .. } => {
                        if *recording != busy {
                            *recording = busy;
                            cx.notify();
                        }
                        true
                    }
                    _ => false,
                });
                if !keep.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    fn start_install(&mut self, staged_app: PathBuf, cx: &mut Context<Self>) {
        if self._worker.is_some() {
            return;
        }
        if !staged_app.is_dir() {
            self.start_download(cx);
            return;
        }
        // Re-check immediately before entering the installing state.
        if is_main_app_busy(&self.payload.busy_file, self.payload.main_pid, BUSY_STALE_AFTER) {
            self.state = UpdaterState::Ready { staged_app, recording: true };
            self.start_busy_poll(cx);
            cx.notify();
            return;
        }
        self._busy_poll = None;
        self.state = UpdaterState::Installing { step: InstallStep::QuittingMainApp };
        cx.notify();

        let (tx, mut rx) = mpsc::unbounded_channel();
        spawn_install(&self.rt, self.work_dir.clone(), self.payload.clone(), staged_app.clone(), tx);

        self._worker = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                let keep = this.update(cx, |view, cx| match event {
                    InstallEvent::Step(step) => {
                        view.state = UpdaterState::Installing { step };
                        cx.notify();
                        true
                    }
                    InstallEvent::Busy => {
                        view._worker = None;
                        view.state = UpdaterState::Ready { staged_app: staged_app.clone(), recording: true };
                        view.start_busy_poll(cx);
                        cx.notify();
                        false
                    }
                    InstallEvent::Completed => {
                        view._worker = None;
                        // Allow window close before quitting so on_window_should_close never blocks exit.
                        view.state = UpdaterState::Available;
                        cx.quit();
                        false
                    }
                    InstallEvent::Failed { error, retry_target } => {
                        view._worker = None;
                        view.state = UpdaterState::Error { error, retry_target };
                        cx.notify();
                        false
                    }
                });
                if !keep.unwrap_or(false) {
                    break;
                }
            }
            let _ = this.update(cx, |view, _| view._worker = None);
        }));
    }

    fn retry(&mut self, retry_target: RetryTarget, cx: &mut Context<Self>) {
        match retry_target {
            RetryTarget::Download => self.start_download(cx),
            RetryTarget::Install { staged_app } => self.start_install(staged_app, cx),
        }
    }

    fn sync_close_button(&mut self, window: &Window) {
        let should_enable = self.can_close();
        if self.close_enabled == should_enable {
            return;
        }
        self.close_enabled = should_enable;
        set_window_close_enabled(window, should_enable);
    }

    fn header_band(&self, p: &Palette, calm: bool, bottom_pad: f32, content: impl IntoElement) -> Div {
        let bg = if calm {
            p.side
        } else if p.dark {
            hex("#3A3327")
        } else {
            hex("#FAF2DF")
        };
        div()
            .w_full()
            .relative()
            .bg(bg)
            .border_b_1()
            .border_color(p.border)
            .pt(px(44.))
            .px(px(28.))
            .pb(px(bottom_pad))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(drag_area("updater-header-drag").absolute().inset_0())
            .child(brand_wordmark(p))
            .child(content)
    }

    fn body_pane(&self, main_content: impl IntoElement, footer: impl IntoElement) -> Div {
        div()
            .flex_1()
            .w_full()
            .min_h(px(0.))
            .pt(px(20.))
            .px(px(28.))
            .pb(px(22.))
            .flex()
            .flex_col()
            .justify_between()
            .child(main_content)
            .child(footer)
    }

    fn render_available(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let current = format!("v{}", env!("CARGO_PKG_VERSION"));
        let target = format!("v{}", self.payload.release.version);
        let mut version_row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(text(current, 13., FontWeight::NORMAL, p.muted).line_height(px(18.)))
            .child(text("→", 13., FontWeight::NORMAL, p.muted).line_height(px(18.)))
            .child(text(target, 13., FontWeight::SEMIBOLD, p.text).line_height(px(18.)));
        let badge = match self.payload.release.channel {
            UpdateChannel::Stable => None,
            UpdateChannel::Beta => Some((Tr::UpdaterChannelBeta, StatusTone::Info)),
            UpdateChannel::Alpha => Some((Tr::UpdaterChannelAlpha, StatusTone::WarningSolid)),
        };
        if let Some((label, tone)) = badge {
            version_row = version_row.child(status_chip(p, self.t(label), tone));
        }

        let header = self.header_band(
            p,
            false,
            18.,
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    text(self.t(Tr::UpdaterAvailableTitle), 20., FontWeight::BOLD, p.text).line_height(relative(1.4)),
                )
                .child(version_row),
        );

        let mut notes_section = div().w_full().flex().flex_col().gap(px(8.));
        if !self.notes.is_empty() {
            notes_section = notes_section.child(self.notes_card(p, cx));
        }
        notes_section = notes_section.child(
            div()
                .id("updater-release-notes-link")
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.open_offered_release_page(cx)))
                .child(
                    text(self.t(Tr::UpdaterViewReleaseNotes), 12., FontWeight::MEDIUM, p.accent_text)
                        .line_height(px(18.))
                        .underline(),
                ),
        );

        let footer = div()
            .w_full()
            .h(px(36.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(button(
                "updater-later",
                p,
                &self.t(Tr::UpdaterLater),
                BtnKind::Secondary,
                None,
                cbk(cx, |_, _, cx| cx.quit()),
            ))
            .child(button(
                "updater-download",
                p,
                &self.t(Tr::UpdaterDownloadAndUpdate),
                BtnKind::Primary,
                None,
                cbk(cx, |this: &mut Self, _, cx| this.start_download(cx)),
            ));

        self.shell(p, header, self.body_pane(notes_section, footer))
    }

    /// `design:settings/updater/release-notes`: the notes scroll inside the card once taller than it, with a fade at
    /// each edge where more follows.
    fn notes_card(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let open: dito_ui::OpenLink = Rc::new(move |url, _, cx| {
            let url = url.to_owned();
            this.update(cx, |view, cx| view.open_notes_link(&url, cx)).ok();
        });
        let (scrolled, max_scroll) = scroll_extent(&self.notes_scroll);
        let top = (scrolled / NOTES_FADE).clamp(0., 1.);
        let bottom = ((max_scroll - scrolled) / NOTES_FADE).clamp(0., 1.);
        let handle = self.notes_scroll.clone();
        div()
            .w_full()
            .relative()
            .rounded(px(12.))
            .bg(p.sub)
            .border_1()
            .border_color(p.border)
            .overflow_hidden()
            .child(
                div()
                    .id("updater-release-notes")
                    .w_full()
                    .max_h(px(NOTES_MAX_H - 2.))
                    .overflow_y_scroll()
                    .track_scroll(&self.notes_scroll)
                    .on_scroll(cx.listener(|_, _: &ScrollEvent, _, cx| cx.notify()))
                    .p(px(14.))
                    .child(markdown_notes("updater-release-notes-text", &self.notes, p, open)),
            )
            // The scroll extent settles while the notes lay out, after the fades were sized from the previous frame;
            // when it moved, one more frame sizes them from the settled extent.
            .child(
                canvas(
                    move |_, window, _| {
                        let (now_scrolled, now_max) = scroll_extent(&handle);
                        if (now_scrolled - scrolled).abs() > 0.5 || (now_max - max_scroll).abs() > 0.5 {
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .when(top > 0.001, |d| d.child(edge_fade(Edge::Top, p.sub, NOTES_FADE, 0.).rounded_t(px(11.)).opacity(top)))
            .when(bottom > 0.001, |d| {
                d.child(edge_fade(Edge::Bottom, p.sub, NOTES_FADE, 0.).rounded_b(px(11.)).opacity(bottom))
            })
    }

    fn render_downloading(&self, p: &Palette, done: u64, total: u64, cancelling: bool, cx: &mut Context<Self>) -> Div {
        let header = self.header_band(
            p,
            false,
            18.,
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text(self.t(Tr::UpdaterDownloadingTitle), 20., FontWeight::BOLD, p.text).line_height(relative(1.4)),
                )
                .child(
                    text(self.t(Tr::UpdaterDownloadingSubtitle), 13., FontWeight::NORMAL, p.muted).line_height(px(20.)),
                ),
        );

        let fraction = download_fraction(done, total);
        let bytes = if total > 0 { format!("{} / {}", format_mb(done), format_mb(total)) } else { format_mb(done) };
        let version = format!("Dito v{}", self.payload.release.version);

        let card = progress_card(
            p,
            fraction,
            progress_label(p, version, text(bytes, 12., FontWeight::NORMAL, p.muted).font_features(tabular())),
            percent_group(p, download_percent(done, total), p.text),
        );

        let cancel_btn = if cancelling {
            disabled_button(
                "updater-cancel-disabled",
                p,
                &self.t(Tr::UpdaterCancel),
                BtnKind::Secondary,
                BtnSize::Regular,
                None,
                None,
            )
        } else {
            button(
                "updater-cancel",
                p,
                &self.t(Tr::UpdaterCancel),
                BtnKind::Secondary,
                None,
                cbk(cx, |this: &mut Self, _, cx| this.cancel_download(cx)),
            )
        };
        let footer = div().w_full().h(px(36.)).flex().items_center().justify_end().child(cancel_btn);

        self.shell(p, header, self.body_pane(card, footer))
    }

    fn render_verifying(&self, p: &Palette) -> Div {
        let header = self.header_band(
            p,
            false,
            18.,
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text(self.t(Tr::UpdaterVerifyingTitle), 20., FontWeight::BOLD, p.text).line_height(relative(1.4)),
                )
                .child(
                    text(self.t(Tr::UpdaterVerifyingSubtitle), 13., FontWeight::NORMAL, p.muted).line_height(px(20.)),
                ),
        );

        let version = format!("Dito v{}", self.payload.release.version);
        let card = progress_card(
            p,
            1.0,
            progress_label(p, version, text(self.t(Tr::UpdaterVerifyingStatus), 12., FontWeight::NORMAL, p.muted)),
            percent_group(p, 100, p.accent_text),
        );

        let footer = div().w_full().h(px(36.)).flex().items_center().justify_end().child(disabled_button(
            "updater-cancel-disabled",
            p,
            &self.t(Tr::UpdaterCancel),
            BtnKind::Secondary,
            BtnSize::Regular,
            None,
            None,
        ));

        self.shell(p, header, self.body_pane(card, footer))
    }

    fn render_ready(&self, p: &Palette, staged_app: PathBuf, recording: bool, cx: &mut Context<Self>) -> Div {
        let version = format!("Dito v{}", self.payload.release.version);
        let version_status_row = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(text(version, 14., FontWeight::SEMIBOLD, p.text).line_height(px(20.)))
            .child(status_chip(p, self.t(Tr::UpdaterReadyChip), StatusTone::Success));

        let (header, body_card, primary_btn) = if recording {
            let header = self.header_band(
                p,
                false,
                18.,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        text(self.t(Tr::UpdaterReadyTitle), 20., FontWeight::BOLD, p.text).line_height(relative(1.4)),
                    )
                    .child(version_status_row),
            );
            let notice = notice_strip(p, BannerTone::Warning, self.t(Tr::UpdaterRecordingGuard));
            let disabled = disabled_button(
                "updater-restart-disabled",
                p,
                &self.t(Tr::UpdaterRestartAndUpdate),
                BtnKind::Primary,
                BtnSize::Regular,
                None,
                None,
            );
            (header, notice, disabled)
        } else {
            let header = self.header_band(
                p,
                false,
                22.,
                text(self.t(Tr::UpdaterReadyTitle), 20., FontWeight::BOLD, p.text).line_height(relative(1.4)),
            );
            let card = div()
                .w_full()
                .px(px(16.))
                .py(px(14.))
                .rounded(px(12.))
                .bg(p.sub)
                .border_1()
                .border_color(p.border)
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(version_status_row)
                .child(text(self.t(Tr::UpdaterReadyBody), 13., FontWeight::NORMAL, p.muted).line_height(px(20.)));
            let active = button(
                "updater-restart",
                p,
                &self.t(Tr::UpdaterRestartAndUpdate),
                BtnKind::Primary,
                None,
                cbk(cx, move |this: &mut Self, _, cx| this.start_install(staged_app.clone(), cx)),
            );
            (header, card, active)
        };

        let footer = div()
            .w_full()
            .h(px(36.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(button(
                "updater-ready-later",
                p,
                &self.t(Tr::UpdaterLater),
                BtnKind::Secondary,
                None,
                cbk(cx, |_, _, cx| cx.quit()),
            ))
            .child(primary_btn);

        self.shell(p, header, self.body_pane(body_card, footer))
    }

    fn render_installing(&self, p: &Palette, step: InstallStep) -> Div {
        let header = self.header_band(
            p,
            false,
            18.,
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text(self.t(Tr::UpdaterInstallingTitle), 20., FontWeight::BOLD, p.text).line_height(relative(1.4)),
                )
                .child(
                    text(self.t(Tr::UpdaterInstallingSubtitle), 13., FontWeight::NORMAL, p.muted).line_height(px(20.)),
                ),
        );

        let step1 = match step {
            InstallStep::QuittingMainApp => (StepVisual::Active, self.t(Tr::UpdaterStepQuitting)),
            InstallStep::SwappingBundle | InstallStep::Relaunching => {
                (StepVisual::Done, self.t(Tr::UpdaterStepQuitDone))
            }
        };
        let step2 = match step {
            InstallStep::QuittingMainApp => (StepVisual::Pending, self.t(Tr::UpdaterStepSwapping)),
            InstallStep::SwappingBundle => (StepVisual::Active, self.t(Tr::UpdaterStepSwapping)),
            InstallStep::Relaunching => (StepVisual::Done, self.t(Tr::UpdaterStepSwapped)),
        };
        let step3 = match step {
            InstallStep::QuittingMainApp | InstallStep::SwappingBundle => {
                (StepVisual::Pending, self.t(Tr::UpdaterStepRelaunching))
            }
            InstallStep::Relaunching => (StepVisual::Active, self.t(Tr::UpdaterStepRelaunching)),
        };

        // Pure sub card with no progress bar and no clipped wash; steps use saturation and opacity alone.
        let steps_card = div()
            .w_full()
            .px(px(18.))
            .py(px(16.))
            .rounded(px(12.))
            .bg(p.sub)
            .border_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(install_step_row(p, step1.0, step1.1))
            .child(install_step_row(p, step2.0, step2.1))
            .child(install_step_row(p, step3.0, step3.1));

        let footer = div()
            .w_full()
            .h(px(36.))
            .flex()
            .items_center()
            .child(text(self.t(Tr::UpdaterAutoCloseNote), 12., FontWeight::NORMAL, p.muted).line_height(px(18.)));

        self.shell(p, header, self.body_pane(steps_card, footer))
    }

    fn render_non_replaceable(
        &self,
        p: &Palette,
        reason: dito_platform::updater::UnsupportedReason,
        cx: &mut Context<Self>,
    ) -> Div {
        let current = format!("v{}", env!("CARGO_PKG_VERSION"));
        let target = format!("v{}", self.payload.release.version);
        let version_row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(text(current, 13., FontWeight::NORMAL, p.muted).line_height(px(18.)))
            .child(text("→", 13., FontWeight::NORMAL, p.muted).line_height(px(18.)))
            .child(text(target, 13., FontWeight::SEMIBOLD, p.text).line_height(px(18.)));

        let header = self.header_band(
            p,
            false,
            18.,
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(text(self.t(Tr::UpdaterManualTitle), 20., FontWeight::BOLD, p.text).line_height(relative(1.4)))
                .child(version_row),
        );

        let notice = notice_strip(p, BannerTone::Warning, self.t(manual_reason_key(reason)));

        let footer = div()
            .w_full()
            .h(px(36.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(button(
                "updater-manual-close",
                p,
                &self.t(Tr::UpdaterClose),
                BtnKind::Secondary,
                None,
                cbk(cx, |_, _, cx| cx.quit()),
            ))
            .child(button(
                "updater-manual-github",
                p,
                &self.t(Tr::UpdaterDownloadOnGithub),
                BtnKind::Primary,
                None,
                cbk(cx, |this: &mut Self, _, cx| this.open_offered_release_page(cx)),
            ));

        self.shell(p, header, self.body_pane(notice, footer))
    }

    fn render_error(
        &self,
        p: &Palette,
        error: &dito_core::updater::UpdateError,
        retry_target: RetryTarget,
        cx: &mut Context<Self>,
    ) -> Div {
        let header = self.header_band(
            p,
            true,
            22.,
            text(self.t(Tr::UpdaterErrorTitle), 20., FontWeight::BOLD, p.text).line_height(relative(1.4)),
        );

        let notice = notice_strip(p, BannerTone::Danger, self.t(error_message_key(error)));

        let footer = div()
            .w_full()
            .h(px(36.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(button(
                "updater-error-manual",
                p,
                &self.t(Tr::UpdaterManualDownload),
                BtnKind::Secondary,
                None,
                cbk(cx, |this: &mut Self, _, cx| this.open_offered_release_page(cx)),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(button(
                        "updater-error-close",
                        p,
                        &self.t(Tr::UpdaterClose),
                        BtnKind::Secondary,
                        None,
                        cbk(cx, |_, _, cx| cx.quit()),
                    ))
                    .child(button(
                        "updater-error-retry",
                        p,
                        &self.t(Tr::UpdaterRetry),
                        BtnKind::Primary,
                        None,
                        cbk(cx, move |this: &mut Self, _, cx| this.retry(retry_target.clone(), cx)),
                    )),
            );

        self.shell(p, header, self.body_pane(notice, footer))
    }

    fn shell(&self, p: &Palette, header: Div, body: Div) -> Div {
        div().size_full().flex().flex_col().bg(p.bg).child(header).child(body)
    }
}

impl Render for UpdaterView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_close_button(window);
        let p = self.palette(window);
        let motion = self.motion.handle();
        render_with_scope(motion, || match &self.state {
            UpdaterState::Available => self.render_available(&p, cx),
            UpdaterState::Downloading { done, total, cancelling } => {
                self.render_downloading(&p, *done, *total, *cancelling, cx)
            }
            UpdaterState::Verifying => self.render_verifying(&p),
            UpdaterState::Ready { staged_app, recording } => self.render_ready(&p, staged_app.clone(), *recording, cx),
            UpdaterState::Installing { step } => self.render_installing(&p, *step),
            UpdaterState::NonReplaceable { reason } => self.render_non_replaceable(&p, *reason, cx),
            UpdaterState::Error { error, retry_target } => self.render_error(&p, error, retry_target.clone(), cx),
        })
    }
}

#[derive(Clone, Copy)]
enum StepVisual {
    Done,
    Active,
    Pending,
}

fn install_step_row(p: &Palette, visual: StepVisual, label: SharedString) -> Div {
    let mut row = div().w_full().flex().items_center().gap(px(10.));
    match visual {
        StepVisual::Done => {
            row = row
                .child(div().size(px(16.)).flex().items_center().justify_center().child(icon(
                    Ic::Check,
                    16.,
                    p.success,
                )))
                .child(text(label, 13., FontWeight::NORMAL, p.text).line_height(px(20.)));
        }
        StepVisual::Active => {
            row = row
                .child(
                    div()
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().size(px(8.)).rounded_full().bg(p.primary)),
                )
                .child(text(label, 13., FontWeight::MEDIUM, p.text).line_height(px(20.)));
        }
        StepVisual::Pending => {
            row = row
                .opacity(0.55)
                .child(
                    div()
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().size(px(8.)).rounded_full().bg(p.muted)),
                )
                .child(text(label, 13., FontWeight::NORMAL, p.muted).line_height(px(20.)));
        }
    }
    row
}

fn brand_wordmark(p: &Palette) -> Div {
    div()
        .flex()
        .items_end()
        .gap(px(1.))
        .child(tracked("DITO", 13., FontWeight::SEMIBOLD, p.text, 0.14))
        .child(div().size(px(5.)).mb(px(2.)).rounded_full().bg(p.success))
}

/// Full-height clipped surface wash matching Local Models (`20.04.4`): `row_idle` surface, `model/idle_border` stroke,
/// and 16% accent wash clipped left-to-right. The percentage sits in a fixed slot at the right, so its digits never
/// move the label.
fn progress_card(p: &Palette, fraction: f32, label: Div, percent: Div) -> Div {
    let row_idle = if p.dark { hex("#423F38") } else { hex("#FAF9F5") };
    let idle_border = if p.dark { hex("#716B5E") } else { hex("#D4D1C9") };
    let tint = hex_alpha(p.accent, 0.16);
    div()
        .w_full()
        .h(px(72.))
        .relative()
        .rounded(px(12.))
        .bg(row_idle)
        .overflow_hidden()
        .child(progress_fill(fraction, tint))
        .child(div().absolute().inset_0().rounded(px(12.)).border_1().border_color(idle_border))
        .child(
            div()
                .absolute()
                .inset_0()
                .px(px(16.))
                .py(px(14.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .child(label)
                .child(percent),
        )
}

fn progress_label(p: &Palette, version: String, detail: Div) -> Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(text(version, 14., FontWeight::MEDIUM, p.text).line_height(px(20.)).truncate())
        .child(detail.line_height(px(18.)).truncate())
}

/// Bold tabular digits with a smaller muted unit on their baseline, right-aligned in a fixed slot.
fn percent_group(p: &Palette, percent: u8, tone: Hsla) -> Div {
    const DIGITS: (f32, f32) = (24., 28.);
    const UNIT: (f32, f32) = (14., 18.);
    let digits = percent.to_string();
    let unit_drop = baseline_in_line(&digits, DIGITS.0, FontWeight::BOLD, DIGITS.1)
        - baseline_in_line("%", UNIT.0, FontWeight::MEDIUM, UNIT.1);
    div()
        .w(px(PERCENT_SLOT_W))
        .flex_none()
        .flex()
        .items_start()
        .justify_end()
        .gap(px(2.))
        .child(text(digits, DIGITS.0, FontWeight::BOLD, tone).line_height(px(DIGITS.1)).font_features(tabular()))
        .child(text("%", UNIT.0, FontWeight::MEDIUM, p.muted).line_height(px(UNIT.1)).mt(px(unit_drop)))
}

fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

fn parse_notes(payload: &UpdaterLaunchPayload) -> Vec<NoteBlock> {
    parse_markdown_notes(&payload.release.notes_markdown, &is_https_browser_url)
}

/// How far the notes are scrolled and how far they can scroll.
fn scroll_extent(handle: &ScrollHandle) -> (f32, f32) {
    let max = f32::from(handle.max_offset().y).max(0.);
    ((-f32::from(handle.offset().y)).clamp(0., max), max)
}

fn progress_fill(fraction: f32, tint: Hsla) -> impl IntoElement {
    let fraction = fraction.clamp(0.0, 1.0);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let mask = ContentMask {
                bounds: Bounds::new(bounds.origin, size(bounds.size.width * fraction, bounds.size.height)),
            };
            window.with_content_mask(Some(mask), |window| {
                window.paint_quad(quad(
                    bounds,
                    Corners::all(px(12.)),
                    tint,
                    Edges::all(px(0.)),
                    rgba(0),
                    BorderStyle::Solid,
                ));
            });
        },
    )
    .absolute()
    .inset_0()
}

fn preflight_target(payload: &UpdaterLaunchPayload) -> Installability {
    let bundle_id = bundle_identifier_at(&payload.target_app);
    assess_installability(cfg!(debug_assertions), bundle_id.as_deref(), Some(&payload.target_app))
}

fn set_window_close_enabled(window: &Window, enabled: bool) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    // SAFETY: GPUI's AppKit handle yields a live NSView on the main thread for the duration of this render call.
    if let Some(native) = unsafe { HudNativeWindow::from_ns_view(handle.ns_view) } {
        native.set_close_button_enabled(enabled);
    }
}
