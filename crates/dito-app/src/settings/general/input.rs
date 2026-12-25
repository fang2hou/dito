use dito_core::config::Source;
use dito_core::i18n::Tr;
use gpui_kit::*;

use super::bindings::{
    CONFIRM_BEFORE_REPLACE, CURSOR_TEXT_TO_CLOUD, INSERT_METHOD, MUSIC_MUTE, POLISH_ENABLED, RECORD_MODE,
};
use super::page::GeneralPage;
use super::system::folding_row;
use crate::assets::Ic;
use crate::hotkeys::{CaptureState, ShortcutTarget};
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui::{self, cbk, text};

/// Two description lines as the shared row lays them out, so the fold ends where the row rests.
const CURSOR_TEXT_ROW_H: f32 = 94.;

impl GeneralPage {
    pub(super) fn input_group(&self, c: &Ctx, cx: &mut Context<Self>) -> impl IntoElement {
        let p = c.p;
        ui::group(
            &p,
            c.t(Tr::GeneralDictation),
            vec![
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralShortcut),
                    c.t(self.shortcut_description(
                        ShortcutTarget::Dictation,
                        Tr::GeneralShortcutHint,
                        Tr::GeneralEitherDictationShortcut,
                    )),
                    self.shortcut_control(c, cx, ShortcutTarget::Dictation),
                    false,
                ),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralKeyPress),
                    c.t(Tr::GeneralKeyPressHint),
                    self.record_mode_seg(c),
                    false,
                ),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralMuteMusic),
                    c.t(Tr::GeneralMuteMusicHint),
                    self.music_mute_seg(c),
                    false,
                ),
                ui::row_described(&p, c.t(Tr::ModelsPolish), c.t(Tr::GeneralPolishHint), self.polish_switch(&p), false),
                self.cursor_text_row(c),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralInsertMethod),
                    c.t(Tr::GeneralInsertMethodHint),
                    self.insert_method_seg(c),
                    true,
                ),
            ],
        )
    }

    pub(super) fn command_group(&self, c: &Ctx, cx: &mut Context<Self>) -> impl IntoElement {
        let p = c.p;
        ui::group(
            &p,
            c.t(Tr::GeneralCommand),
            vec![
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralShortcut),
                    c.t(self.shortcut_description(
                        ShortcutTarget::Command,
                        Tr::GeneralCommandShortcutHint,
                        Tr::GeneralEitherCommandShortcut,
                    )),
                    self.shortcut_control(c, cx, ShortcutTarget::Command),
                    false,
                ),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralConfirmBeforeReplace),
                    c.t(Tr::GeneralConfirmBeforeReplaceHint),
                    self.confirm_before_replace_switch(&p),
                    true,
                ),
            ],
        )
    }

    fn record_mode_seg(&self, c: &Ctx) -> Stateful<Div> {
        self.bound_seg(c, "mode", &[c.t(Tr::GeneralToggle), c.t(Tr::GeneralHold)], &RECORD_MODE)
    }

    fn insert_method_seg(&self, c: &Ctx) -> Stateful<Div> {
        self.bound_seg(c, "insert", &[c.t(Tr::GeneralKeyInput), c.t(Tr::GeneralPaste)], &INSERT_METHOD)
    }

    fn music_mute_seg(&self, c: &Ctx) -> Stateful<Div> {
        self.bound_seg(c, "music-mute", &[c.t(Tr::GeneralOff), c.t(Tr::GeneralAuto)], &MUSIC_MUTE)
    }

    fn polish_switch(&self, p: &Palette) -> Stateful<Div> {
        self.bound_switch(p, "polish-enabled", &POLISH_ENABLED)
    }

    /// `design:settings/general/cursor-text`. A local text model gets the text whatever the switch says, so the row
    /// shows only while the text model in use is a cloud one.
    fn cursor_text_row(&self, c: &Ctx) -> Div {
        let (p, st) = (c.p, self.st.clone());
        let title = c.t(Tr::GeneralCursorText);
        let hints = [c.t(Tr::GeneralCursorTextHint), c.t(Tr::GeneralCursorTextNever)];
        let shown = st.cfg.get().text_model.source == Source::Provider;
        folding_row(p, "cursor-text-row", shown, CURSOR_TEXT_ROW_H, move || {
            let on = CURSOR_TEXT_TO_CLOUD.is_on(&st.cfg.get());
            let switch = ui::switch("cursor-text", &p, on, CURSOR_TEXT_TO_CLOUD.on_toggle(&st));
            ui::row_described_lines(&p, title.clone(), hints.clone(), switch, false)
        })
    }

    fn confirm_before_replace_switch(&self, p: &Palette) -> Stateful<Div> {
        self.bound_switch(p, "confirm-before-replace", &CONFIRM_BEFORE_REPLACE)
    }

    fn shortcut_description(&self, target: ShortcutTarget, single: Tr, dual: Tr) -> Tr {
        let secondary = target.secondary().expect("dictation and command have a second slot");
        if self.show_secondary(target, secondary) { dual } else { single }
    }

    fn show_secondary(&self, target: ShortcutTarget, secondary: ShortcutTarget) -> bool {
        let config = self.st.cfg.get();
        target.current(&config.general).is_some()
            && (secondary.current(&config.general).is_some() || self.capture.is_waiting_for(secondary))
    }

    /// `design:settings/general/multiple-shortcuts`
    fn shortcut_control(&self, c: &Ctx, cx: &mut Context<Self>, target: ShortcutTarget) -> Div {
        let secondary = target.secondary().expect("dictation and command have a second slot");
        let show_secondary = self.show_secondary(target, secondary);
        let config = self.st.cfg.get();
        let button = target.current(&config.general).is_some().then(|| {
            let (icon, label) = if show_secondary {
                (Ic::X, Tr::GeneralRemoveSecondShortcut)
            } else {
                (Ic::Plus, Tr::GeneralAddSecondShortcut)
            };
            shortcut_button(
                c,
                ElementId::from((target.id(), 1usize)),
                icon,
                label,
                cbk(cx, move |this: &mut Self, _, cx| {
                    if this.st.hotkeys.capture.borrow().is_waiting_for(secondary) {
                        this.st.hotkeys.cancel_capture();
                    } else if show_secondary {
                        this.st.hotkeys.remove_secondary(&this.st.cfg, secondary);
                    } else {
                        this.st.hotkeys.begin_capture(secondary);
                    }
                    cx.notify();
                }),
            )
        });
        let reset = (target == ShortcutTarget::Command).then(|| self.command_reset(c, cx)).flatten();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .children(reset)
            .children(button)
            .child(self.shortcut_field(c, cx, target))
            .children(show_secondary.then(|| self.shortcut_field(c, cx, secondary)))
    }

    fn command_reset(&self, c: &Ctx, cx: &mut Context<Self>) -> Option<Div> {
        let set = !self.st.cfg.get().general.command_shortcut.is_empty();
        let duration = if ui::Motion::system().is_reduced() { 80 } else { ui::HOVER_MS };
        let (opacity, fading) =
            ui::fade_value(&ElementId::from("command-shortcut-reset-fade"), f32::from(set), duration);
        if fading {
            self.fading.set(true);
        }
        (set || opacity > 0.).then(|| {
            let button = shortcut_button(
                c,
                ElementId::from("command-shortcut-reset"),
                Ic::Reset,
                Tr::GeneralRestoreDefault,
                cbk(cx, |this: &mut Self, _, cx| {
                    if this.capture.is_waiting_for(ShortcutTarget::Command)
                        || this.capture.is_waiting_for(ShortcutTarget::SecondaryCommand)
                    {
                        this.st.hotkeys.cancel_capture();
                    }
                    this.st.hotkeys.reset_command(&this.st.cfg);
                    cx.notify();
                }),
            );
            div().opacity(opacity).child(button)
        })
    }

    pub(super) fn shortcut_field(&self, c: &Ctx, cx: &mut Context<Self>, target: ShortcutTarget) -> Div {
        let p = &c.p;
        let waiting = self.capture.is_waiting_for(target);
        let field = if waiting { self.capturing_field(c, target) } else { self.idle_field(c, cx, target) };
        let (hint, shown) = match self.capture {
            CaptureState::Refused { target: refused, .. }
                if refused.is_secondary()
                    && (refused == target
                        || (target.secondary() == Some(refused) && !self.show_secondary(target, refused))) =>
            {
                (Tr::GeneralShortcutAlreadyUsed, true)
            }
            CaptureState::Refused { target: refused, conflicting } if refused == target => {
                (shortcut_taken_message(conflicting), true)
            }
            _ => {
                let hint = match target {
                    ShortcutTarget::Dictation => Tr::GeneralPressEscToCancel,
                    _ => Tr::GeneralShortcutTakenHint,
                };
                (hint, waiting)
            }
        };
        let hint = c.t(hint);
        let hint_id = ElementId::from((target.id(), 2usize));
        div().relative().child(field).child(ui::tip_pop(p, hint_id, hint, shown))
    }

    fn capturing_field(&self, c: &Ctx, target: ShortcutTarget) -> AnyElement {
        let p = &c.p;
        div()
            .id((target.id(), 3usize))
            .min_w(px(120.))
            .px(px(12.))
            .h(px(ui::CONTROL_H))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .rounded(px(12.))
            .bg(p.accent_soft)
            .border_2()
            .border_color(p.accent)
            .child(div().size(px(8.)).rounded_full().bg(p.danger))
            .child(
                text(c.t(Tr::GeneralWaitingForInput), 13., FontWeight::MEDIUM, p.accent_text).line_height(relative(1.)),
            )
            .into_any_element()
    }

    fn idle_field(&self, c: &Ctx, cx: &mut Context<Self>, target: ShortcutTarget) -> AnyElement {
        let p = &c.p;
        let config = self.st.cfg.get();
        let general = &config.general;
        let label = target
            .current(general)
            .map_or_else(|| c.t(Tr::GeneralOff).to_string(), |key| dito_platform::keymap::label(&key, c.lang));
        div()
            .id(target.id())
            .min_w(px(120.))
            .px(px(12.))
            .h(px(ui::CONTROL_H))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(12.))
            .bg(p.input_bg)
            .border_1()
            .border_color(p.border_strong)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, _| this.st.hotkeys.begin_capture(target)))
            .child(text(label, 15., FontWeight::BOLD, p.text).line_height(relative(1.)))
            .into_any_element()
    }
}

fn shortcut_button(c: &Ctx, id: ElementId, icon: Ic, label: Tr, on_click: ui::Cb) -> Stateful<Div> {
    let label = c.t(label);
    ui::tip_label(id.clone(), label.clone());
    ui::icon_button(id.clone(), &c.p, icon, false, on_click)
        .role(Role::Button)
        .aria_label(label)
        .child(ui::tip_above(&c.p, &id))
}

/// The bubble that says which shortcut a refused combination already belongs to.
fn shortcut_taken_message(taken: ShortcutTarget) -> Tr {
    match taken {
        ShortcutTarget::Dictation | ShortcutTarget::SecondaryDictation => Tr::GeneralShortcutSameAsDictation,
        ShortcutTarget::Command | ShortcutTarget::SecondaryCommand => Tr::GeneralShortcutSameAsCommand,
        ShortcutTarget::Tools => Tr::GeneralShortcutSameAsTools,
    }
}
