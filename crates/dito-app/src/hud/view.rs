//! The HUD window view.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dito_core::controller::{Command, HudState, RunKind};
use dito_core::i18n::Tr;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::services;
use crate::settings::{self, Page};
use crate::state::AppState;
use crate::theme;
use crate::ui;

use super::buttons::{self, Btn, Circle};
use super::capsule;
use super::processing_motion::{Fill, ProcessingMotion};
use super::waveform::Waveform;
use super::{Scale, WIN_PAD, px};

mod accessories;
mod agent_card;
mod capsule_stack;
mod clock;
mod command;
pub(in crate::hud) use command::KeyStep;
mod hit;
mod language_chip;
mod layout;
pub(in crate::hud) use layout::CARD_BOTTOM;
mod opening;
#[cfg(feature = "screenshots")]
mod probe;
#[cfg(feature = "screenshots")]
pub use probe::PreviewHover;

const HOVER_MS: u64 = 140;
pub(crate) const POP_MS: u64 = 300;

/// The smaller pills (tooltip, stop, language chip) use a thinner hairline than the capsule.
const PILL_HAIRLINE: f32 = 0.75;
/// Hovering away keeps the extras for this long, so the pointer can travel to them.
const LEAVE_GRACE: Duration = Duration::from_millis(250);

const LABEL_FADE_S: f32 = 0.12;
type OnPress = Box<dyn Fn(&mut HudView, &mut Window, &mut Context<HudView>)>;

impl Btn {
    fn on_press(self) -> OnPress {
        match self {
            Self::Cancel => Box::new(|v, _, _| v.send(Command::Cancel)),
            Self::Finish => Box::new(|v, _, _| v.send(Command::Finish)),
            Self::Dismiss => Box::new(|v, _, _| v.send(Command::Dismiss)),
            Self::Retry => Box::new(|v, _, _| v.send(Command::Retry)),
            Self::Settings => Box::new(|v, _, cx| {
                v.send(Command::Dismiss);
                let st = v.st.clone();
                settings::open(st, Page::Status, cx);
            }),
        }
    }
}
pub struct HudView {
    pub(super) st: Arc<AppState>,
    state: HudState,
    since: Instant,
    /// The width eases from here to the new state's own ([`capsule::rest_width`]) over [`WIDEN_S`], so hold mode's
    /// narrow capsule widens on release.
    width_from: super::motion::Spring,
    /// The pointer is over the hover zone: the capsule or the controls above it.
    hover_zone: bool,
    pointer_in_zone: bool,
    leave: ui::Requests,
    hover_btn: Option<&'static str>,
    /// Drives the pop-in; state changes do not replay it.
    opened: Instant,
    /// The pop-in starts on the frame clock's first tick, just before the window's first presented frame is drawn.
    entry_pending: bool,
    processing: Option<ProcessingMotion>,
    processing_pending: bool,
    displayed_fill: Fill,
    /// Keeps the outgoing capsule's bar while the surface cross-fades.
    previous_fill: Option<f32>,
    /// Retained while the fill settles and the labels cross-fade.
    previous: Option<HudState>,
    /// Preview mode: fixed animation time, no live updates.
    freeze: Option<f32>,
    /// Its hover tweens belong to this window's view, not to any page or the settings shell.
    motion: ui::MotionScope,
    waveform: Waveform,
    wave_tick: Instant,
    opening: Option<opening::Opening>,
    /// A next-frame callback is pending, or a preview timer stands in for it. The clock parks once nothing moves and
    /// the next render arms it again, so whatever starts motion must notify the view.
    frame_clock_armed: bool,
    error_reason: super::motion::Spring,
    error_tick: Instant,
    recording_started: Option<Instant>,
    /// The kind of run the capsule is drawn for, and when it last changed under a visible recording.
    kind: RunKind,
    kind_fade: Option<Instant>,
    countdown_exit: Option<u64>,
    countdown_tick: Option<u64>,
    /// The command windows' fields and hit regions, created with the first one.
    command: Option<command::CommandUi>,
    card: agent_card::CardUi,
    /// How much taller the window is than what a dictation or a command needs, for the card.
    headroom: f32,
    #[cfg(feature = "screenshots")]
    preview_kind: Option<RunKind>,
    #[cfg(feature = "screenshots")]
    wave_preview_gain: Option<f32>,
    /// Dropping the view cancels the hidden-capture frame loop.
    #[cfg(feature = "screenshots")]
    preview_clock: Option<Task<()>>,
}

impl HudView {
    pub fn new(st: Arc<AppState>, headroom: f32, cx: &mut Context<Self>) -> Self {
        services::watch_config(&st, cx);
        let mut rx = st.dictation.hud();
        let initial = rx.borrow_and_update().clone();
        let recording_started = st.dictation.recording_started();
        ui::observe(rx, cx, Self::enter_state);
        // A dictation that becomes a command keeps its HUD state; only the look changes.
        ui::notify_on_change(st.dictation.run_kinds(), cx);
        let mut card = st.confirmations.card();
        let open_card = card.borrow_and_update().clone();
        ui::observe(card, cx, Self::set_card);
        let mut view = Self { recording_started, headroom, ..Self::idle(st, initial) };
        view.start_processing(Fill::default());
        view.set_card(open_card, cx);
        view
    }

    /// No listeners are attached.
    fn idle(st: Arc<AppState>, state: HudState) -> Self {
        let kind = st.dictation.run_kind();
        Self {
            st,
            width_from: super::motion::Spring { position: capsule::rest_width(&state), velocity: 0. },
            state,
            since: Instant::now(),
            hover_zone: false,
            pointer_in_zone: false,
            leave: ui::Requests::default(),
            hover_btn: None,
            opened: Instant::now(),
            entry_pending: true,
            processing: None,
            processing_pending: false,
            displayed_fill: Fill::default(),
            previous_fill: None,
            previous: None,
            freeze: None,
            motion: ui::MotionScope::new(),
            waveform: Waveform::default(),
            wave_tick: Instant::now(),
            opening: opening::Opening::new(),
            frame_clock_armed: false,
            error_reason: super::motion::Spring::default(),
            error_tick: Instant::now(),
            recording_started: None,
            kind,
            kind_fade: None,
            countdown_exit: None,
            countdown_tick: None,
            command: None,
            card: agent_card::CardUi::default(),
            headroom: 0.,
            #[cfg(feature = "screenshots")]
            preview_kind: None,
            #[cfg(feature = "screenshots")]
            wave_preview_gain: None,
            #[cfg(feature = "screenshots")]
            preview_clock: None,
        }
    }

    fn enter_state(&mut self, state: HudState, cx: &mut Context<Self>) {
        if self.state == state {
            return;
        }
        if self.state == HudState::Hidden || state == HudState::Hidden {
            self.restart(state);
            cx.notify();
            return;
        }
        let elapsed = self.elapsed();
        let displayed = self.displayed_fill;
        self.width_from = self.base_width();
        self.previous_fill = self.progress();
        let was_listening = matches!(self.state, HudState::Listening { .. });
        let now_listening = matches!(state, HudState::Listening { .. });
        if was_listening && !now_listening {
            self.countdown_exit = self.remaining();
        }
        // A result can arrive during the midpoint chase, while the user still sees Transcribing.
        self.previous = Some(if self.state == HudState::Polishing && elapsed < self.catch_up() + LABEL_FADE_S / 2. {
            HudState::Transcribing
        } else {
            self.state.clone()
        });
        if now_listening && !was_listening {
            self.waveform = Waveform::default();
            self.wave_tick = Instant::now();
            self.recording_started = self.st.dictation.recording_started();
            self.countdown_exit = None;
            // A capsule that comes up draws in the run's kind at once, whatever kind the last one had.
            self.kind = self.st.dictation.run_kind();
            self.kind_fade = None;
        }
        if matches!(state, HudState::Error { .. } | HudState::NotRecognized) {
            self.pointer_in_zone = false;
        }
        self.error_reason = super::motion::Spring { position: self.error_reason_target(), velocity: 0. };
        self.error_tick = Instant::now();
        self.state = state;
        self.since = Instant::now();
        self.start_processing(displayed);
        cx.notify();
    }

    /// Only a confirmation card keeps the window open without a dictation, so the next capsule comes up as in a new
    /// window. The command fields stay, because they may still hold the front of the app the user works in.
    fn restart(&mut self, state: HudState) {
        let recording_started = self.st.dictation.recording_started();
        *self = Self {
            recording_started,
            frame_clock_armed: self.frame_clock_armed,
            command: self.command.take(),
            card: std::mem::take(&mut self.card),
            headroom: self.headroom,
            ..Self::idle(self.st.clone(), state)
        };
        self.start_processing(Fill::default());
    }

    /// Called at the start of every frame, so the colors and the fade start agree. A recording turned into the other
    /// kind of run: while its capsule is on screen the colors fade, so the new kind shows only as the fade goes.
    fn sync_kind(&mut self) {
        if self.freeze.is_some() {
            return;
        }
        let kind = self.st.dictation.run_kind();
        if kind != self.kind {
            self.kind = kind;
            let visible = matches!(self.state, HudState::Listening { .. });
            self.kind_fade = visible.then(Instant::now);
        }
    }

    pub(super) fn send(&self, c: Command) {
        self.st.dictation.send(c);
    }

    fn circle_button(
        &self,
        c: Circle,
        on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        scale: Scale,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Circle { id, .. } = c;
        let weak = cx.entity().downgrade();
        let w2 = weak.clone();
        // The interactive element stays put; its background and glyph layers cross-fade (see `tweened`).
        let target = if self.hover_btn == Some(id) { 1. } else { 0. };
        let (lc, gc) = (c, c);
        let bg_layer = ui::tweened(ElementId::from((ElementId::from(id), "bg")), target, HOVER_MS, move |t| {
            buttons::hover_layer(&lc, scale, t)
        });
        let glyph_layer = ui::tweened(ElementId::from((ElementId::from(id), "glyph")), target, HOVER_MS, move |t| {
            buttons::hover_glyph(&gc, scale, t)
        });
        buttons::circle_shell(&c, scale, bg_layer, glyph_layer)
            .id(id)
            .cursor_pointer()
            .on_click(move |_, window, app| {
                weak.update(app, |v, cx| on(v, window, cx)).ok();
            })
            .on_hover(move |over: &bool, _, app| {
                w2.update(app, |v, cx| {
                    v.hover_btn = if *over { Some(id) } else { None };
                    cx.notify();
                })
                .ok();
            })
    }

    /// Window-relative hit testing is independent of GPUI hover events: transparent areas must continue tracking the
    /// pointer while the native window lets mouse events pass through.
    pub(super) fn pointer_update(&mut self, x: f32, y: f32, cx: &mut Context<Self>) -> bool {
        if self.state == HudState::Hidden {
            return self.card.over(x, y);
        }
        let width = self.width();
        let from_top = y - self.headroom;
        let cfg = self.st.cfg.get();
        let under_card = self.card.is_open();
        let beside = hit::Beside {
            chip_width: if under_card { 0. } else { self.chip_row_width(&cfg) },
            stop_width: buttons::stop_width(cfg.general.lang()),
            under_card,
        };
        let in_zone = hit::pointer_hit(&self.state, width, beside, self.hover_zone, x, from_top).in_zone;
        if in_zone != self.pointer_in_zone {
            self.pointer_in_zone = in_zone;
            if matches!(self.state, HudState::Error { .. } | HudState::NotRecognized) {
                self.send(Command::ErrorHover(in_zone));
            }
            self.zone_hover(in_zone, cx);
        }
        let pointer = hit::pointer_hit(&self.state, width, beside, self.hover_zone, x, from_top);
        if self.hover_btn != pointer.button {
            self.hover_btn = pointer.button;
            cx.notify();
        }
        pointer.interactive || self.over_command_region(x, y) || self.card.over(x, y)
    }

    /// The width of the row above a listening capsule: the language selector and, in a command run, its two buttons.
    pub(super) fn chip_row_width(&self, cfg: &dito_core::config::Config) -> f32 {
        let chip = language_chip::chip_width(cfg.general.hud_languages());
        if self.command_run() { language_chip::command_row_width(chip) } else { chip }
    }

    /// A run started by the command shortcut draws in blue.
    pub(super) fn command_run(&self) -> bool {
        #[cfg(feature = "screenshots")]
        if let Some(kind) = self.preview_kind {
            return kind == RunKind::Command;
        }
        self.kind == RunKind::Command
    }

    fn zone_hover(&mut self, over: bool, cx: &mut Context<Self>) {
        if over {
            self.leave.bump();
            self.hover_zone = true;
            cx.notify();
            return;
        }
        let req = self.leave.begin();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LEAVE_GRACE).await;
            let _ = this.update(cx, |v, cx| {
                if v.leave.is_current(req) {
                    v.hover_zone = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for HudView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.freeze.is_none() && !self.frame_clock_armed {
            self.frame_clock_armed = true;
            // The reason spring steps by the time since its last tick, and a parked clock has not ticked.
            self.error_tick = Instant::now();
            Self::next_frame(window, cx.entity().downgrade());
        }
        // The HUD window owns its transient motion state; without this its hover tweens would run in whatever ambient
        // scope happened to be left over.
        let scope = self.motion.handle();
        ui::render_with_scope(scope, || ui::tooltip_root(self.render_scoped(window, cx)))
    }
}

impl HudView {
    fn next_frame(window: &Window, view: WeakEntity<Self>) {
        window.on_next_frame(move |window, app| {
            let armed = view.update(app, |view, cx| {
                if std::mem::take(&mut view.entry_pending) {
                    // A window draws once while it opens and presents nothing until its first frame request, which
                    // runs this callback and then draws again. Starting here keeps that wait out of the pop-in.
                    tracing::debug!(waited = ?view.opened.elapsed(), "hud pop-in starts with the first shown frame");
                    view.opened = Instant::now();
                }
                view.card.frame_shown(cx.background_executor().now());
                let advancing = view.advance_clock();
                if advancing {
                    cx.notify();
                }
                view.frame_clock_armed = clock::keeps_ticking(&view.state, advancing) || view.card.is_open();
                view.frame_clock_armed
            });
            if matches!(armed, Ok(true)) {
                Self::next_frame(window, view);
            }
        });
    }

    fn render_scoped(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.sync_kind();
        let first_processing_frame = std::mem::take(&mut self.processing_pending);
        if first_processing_frame {
            // Start on the first rendered frame, even if backend notifications arrived before it.
            self.since = Instant::now();
        }
        let elapsed = if first_processing_frame { 0. } else { self.elapsed() };
        self.displayed_fill = self.processing.map(|motion| motion.at(elapsed)).unwrap_or_default();
        let cfg = self.st.cfg.get();
        let lang = cfg.general.lang();
        let p = theme::palette(cfg.general.hud_appearance, cx);
        ui::set_ui_language(lang);
        let error_detail =
            if let HudState::Error { kind, .. } = &self.state { Some(ui::error_summary(lang, *kind)) } else { None };
        let countdown = self
            .remaining()
            .map(|s| (s, true))
            .or_else(|| (self.elapsed() < LABEL_FADE_S).then_some(self.countdown_exit).flatten().map(|s| (s, false)));
        let mut root = div()
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .h(px(layout::CONTENT_H))
            .flex()
            .flex_col()
            .justify_end()
            .items_center()
            .pb(px(layout::BOTTOM_INSET + WIN_PAD))
            .pl(px(WIN_PAD))
            .pr(px(WIN_PAD))
            .gap(px(layout::ZONE_GAP));
        // The notice has no buttons, so its reason stays above the capsule (the reason spring only moves in an error).
        let reason = match self.state {
            HudState::NotRecognized => Some(lang.tr(Tr::HudNotRecognizedReason)),
            _ => error_detail,
        };
        if let Some(msg) = reason {
            root = root.child(self.error_reason_bubble(msg, &p));
        }
        if self.state != HudState::Hidden {
            let above = self.tips_above(lang, &p, error_detail);
            let capsule = self.capsule(p, cx).into_any_element();
            root = root.child(above).child(self.zone(&p, lang, capsule, cx));
            if self.card.is_open() {
                root = root.children(self.stop_pill(&p, lang, cx).map(accessories::below_capsule));
            }
        }
        if let Some(windows) = self.command_layer(&p, lang, window, cx) {
            root = root.child(windows);
        }
        if let Some((seconds, active)) = countdown {
            root = root.child(self.countdown(&p, seconds, active));
        }
        div()
            .size_full()
            .relative()
            .text_color(p.text)
            .font_family(ui::ui_fonts().primary)
            .child(root)
            .children(self.card_layer(&p, lang, cx))
    }
}
