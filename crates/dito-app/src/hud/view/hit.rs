//! Window-relative hit testing: which part of the HUD the pointer is on.

use dito_core::config::RecordMode;
use dito_core::controller::{ErrorAction, HudState};

use crate::hud::buttons::BTN;
use crate::hud::capsule::{CAPSULE_H, CAPSULE_PAD, CAPSULE_W};
use crate::hud::window::{WIN_PAD, WIN_W};

use super::language_chip::CHIP_H;
use super::layout::{CAPSULE_TOP, ERROR_BUBBLE_H, ZONE_GAP};

const SIDE_HALF_W: f32 = 90.;
const SIDE_H: f32 = 38.;
const ERROR_NOTE_HALF_W: f32 = 135.;
const ERROR_NOTE_BELOW_SLACK: f32 = 4.;
const STOP_REACH: f32 = 35.;

pub(super) struct Hit {
    pub(super) in_zone: bool,
    pub(super) button: Option<&'static str>,
    /// Clicks here must reach the HUD instead of passing through the transparent window.
    pub(super) interactive: bool,
}

/// What the capsule shows next to itself while the pointer is on it.
#[derive(Clone, Copy)]
pub(super) struct Beside {
    /// The language row above it, or 0 without one.
    pub(super) chip_width: f32,
    pub(super) stop_width: f32,
    /// The confirmation card stands above the capsule, so the Stop button and the reason of an error are below.
    pub(super) under_card: bool,
}

pub(super) fn pointer_hit(state: &HudState, width: f32, beside: Beside, hover_zone: bool, x: f32, y: f32) -> Hit {
    let Beside { chip_width, stop_width, under_card } = beside;
    let center = (WIN_W + 2. * WIN_PAD) / 2.;
    let top = CAPSULE_TOP;
    let bottom = top + CAPSULE_H;
    let left = center - width / 2.;
    let on_capsule = x >= left && x <= left + width && y >= top && y <= top + CAPSULE_H;
    let toggle = matches!(state, HudState::Listening { mode: RecordMode::Toggle });
    let error = matches!(state, HudState::Error { .. });
    let processing = matches!(state, HudState::Transcribing | HudState::Polishing);
    let inside_circle = |cx: f32| (x - cx).powi(2) + (y - (top + CAPSULE_H / 2.)).powi(2) <= (BTN / 2.).powi(2);
    let left_button = (toggle || error) && inside_circle(center - CAPSULE_W / 2. + CAPSULE_PAD + BTN / 2.);
    let error_action = matches!(state, HudState::Error { action: ErrorAction::Retry | ErrorAction::OpenSettings, .. });
    let right_button = (toggle || error_action) && inside_circle(center + CAPSULE_W / 2. - CAPSULE_PAD - BTN / 2.);
    let on_side = if under_card { y > bottom && y <= bottom + SIDE_H } else { y >= top - SIDE_H && y < top };
    let in_side = x >= center - SIDE_HALF_W && x <= center + SIDE_HALF_W && on_side;
    let reason_top = if under_card { top } else { top - ERROR_BUBBLE_H - ZONE_GAP };
    let in_error_note = error
        && x >= center - ERROR_NOTE_HALF_W
        && x <= center + ERROR_NOTE_HALF_W
        && y >= reason_top
        && y <= bottom + ZONE_GAP + ERROR_BUBBLE_H + ERROR_NOTE_BELOW_SLACK;
    // The notice has no buttons and its reason never leaves the top, so only that strip and the capsule count.
    let in_notice = matches!(state, HudState::NotRecognized)
        && x >= center - ERROR_NOTE_HALF_W
        && x <= center + ERROR_NOTE_HALF_W
        && y >= top - ERROR_BUBBLE_H - ZONE_GAP
        && y <= top + CAPSULE_H;
    let in_zone = on_capsule || in_error_note || in_notice || ((toggle || processing) && hover_zone && in_side);
    let button = hovered_button(state, left_button, right_button);
    let chip = toggle
        && hover_zone
        && button.is_none()
        && chip_width > 0.
        && (x - center).abs() <= chip_width / 2.
        && y >= top - ZONE_GAP - CHIP_H
        && y <= top - ZONE_GAP;
    let stop = processing
        && hover_zone
        && x >= center - stop_width / 2.
        && x <= center + stop_width / 2.
        && if under_card {
            y >= bottom + ZONE_GAP && y <= bottom + STOP_REACH
        } else {
            y >= top - STOP_REACH && y <= top - ZONE_GAP
        };
    let button = if stop { Some("hud-stop") } else { button };
    Hit { in_zone, button, interactive: left_button || right_button || chip || stop }
}

fn hovered_button(state: &HudState, left: bool, right: bool) -> Option<&'static str> {
    match state {
        HudState::Listening { mode: RecordMode::Toggle } if left => Some("hud-cancel"),
        HudState::Listening { mode: RecordMode::Toggle } if right => Some("hud-finish"),
        HudState::Error { .. } if left => Some("hud-dismiss"),
        HudState::Error { action: ErrorAction::Retry, .. } if right => Some("hud-retry"),
        HudState::Error { action: ErrorAction::OpenSettings, .. } if right => Some("hud-settings"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use dito_core::config::RecordMode;
    use dito_core::controller::{ErrorAction, HudState};

    use super::{BTN, Beside, CAPSULE_H, CAPSULE_PAD, CAPSULE_TOP, CAPSULE_W, WIN_PAD, WIN_W, pointer_hit};

    fn beside(chip_width: f32) -> Beside {
        Beside { chip_width, stop_width: 64.5, under_card: false }
    }

    #[test]
    fn the_lower_error_reason_pauses_dismissal_but_does_not_intercept_clicks() {
        let error = HudState::Error {
            kind: dito_core::error::ErrorKind::Mic,
            detail: String::new(),
            action: ErrorAction::OpenSettings,
        };
        let center = (WIN_W + 2. * WIN_PAD) / 2.;
        let hit = pointer_hit(&error, CAPSULE_W, beside(143.5), true, center, CAPSULE_TOP + 55.);
        assert!(hit.in_zone);
        assert!(hit.button.is_none());
        assert!(!hit.interactive);
        assert!(!pointer_hit(&error, CAPSULE_W, beside(143.5), true, center, CAPSULE_TOP + 80.).in_zone);
    }

    #[test]
    fn a_close_only_error_has_no_button_on_the_right() {
        let error =
            |action| HudState::Error { kind: dito_core::error::ErrorKind::Other, detail: String::new(), action };
        let center = (WIN_W + 2. * WIN_PAD) / 2.;
        let y = CAPSULE_TOP + 16.5;
        let right_x = center + CAPSULE_W / 2. - CAPSULE_PAD - BTN / 2.;
        let left_x = center - CAPSULE_W / 2. + CAPSULE_PAD + BTN / 2.;
        let hit = |action, x| pointer_hit(&error(action), CAPSULE_W, beside(143.5), true, x, y);
        assert_eq!(hit(ErrorAction::Retry, right_x).button, Some("hud-retry"));
        let right = hit(ErrorAction::CloseOnly, right_x);
        assert!(right.button.is_none() && !right.interactive && right.in_zone);
        assert_eq!(hit(ErrorAction::CloseOnly, left_x).button, Some("hud-dismiss"));
    }

    #[test]
    fn the_language_hit_area_follows_the_configured_width() {
        let toggle = HudState::Listening { mode: RecordMode::Toggle };
        let center = (WIN_W + 2. * WIN_PAD) / 2.;
        let y = CAPSULE_TOP - 20.;
        assert!(!pointer_hit(&toggle, CAPSULE_W, beside(0.), true, center, y).interactive);
        assert!(pointer_hit(&toggle, CAPSULE_W, beside(75.5), true, center, y).interactive);
        assert!(!pointer_hit(&toggle, CAPSULE_W, beside(75.5), true, center + 50., y).interactive);
    }

    #[test]
    fn only_controls_intercept_clicks() {
        let toggle = HudState::Listening { mode: RecordMode::Toggle };
        let hold = HudState::Listening { mode: RecordMode::Hold };
        let center = (WIN_W + 2. * WIN_PAD) / 2.;
        let top = CAPSULE_TOP;
        let button_x = center - CAPSULE_W / 2. + CAPSULE_PAD + BTN / 2.;
        let interactive =
            |state: &HudState, width, zone, x, y| pointer_hit(state, width, beside(143.5), zone, x, y).interactive;
        assert!(interactive(&toggle, CAPSULE_W, false, button_x, top + 16.5));
        assert!(!interactive(&toggle, CAPSULE_W, false, center, top + 16.5));
        assert!(!interactive(&hold, 72., false, button_x, top + 16.5));
        assert!(!interactive(&toggle, CAPSULE_W, true, center, top + 50.));
        assert!(interactive(&toggle, CAPSULE_W, true, center, top - 20.));
        assert!(interactive(&HudState::Transcribing, CAPSULE_W, true, center, top - 20.));
        assert!(!interactive(&HudState::Transcribing, CAPSULE_W, true, center + 80., top - 20.));
    }

    #[test]
    fn the_stop_button_is_below_the_capsule_while_a_card_stands_above() {
        let center = (WIN_W + 2. * WIN_PAD) / 2.;
        let under_card = Beside { under_card: true, ..beside(0.) };
        let hit = |y| pointer_hit(&HudState::Transcribing, CAPSULE_W, under_card, true, center, y);
        let below = hit(CAPSULE_TOP + CAPSULE_H + 20.);
        assert_eq!(below.button, Some("hud-stop"));
        assert!(below.in_zone && below.interactive);
        let above = hit(CAPSULE_TOP - 20.);
        assert!(!above.in_zone && !above.interactive);
    }
}
