//! Time-derived state of the HUD view.

use std::time::Instant;

use dito_core::controller::{HudState, MAX_RECORDING_DURATION};

use crate::hud::capsule::{self, WIDEN_S};
use crate::hud::motion::{Spring, smooth};
use crate::hud::outcome_icon::Outcome;
use crate::hud::processing_motion::{Fill, ProcessingMotion};
use crate::hud::timing::{self, COPY_END, OUTCOME_END, OUTCOME_ICON_DELAY, SETTLE_S};
use crate::ui::{self, Motion};

use super::capsule_stack::{STATE_FADE_S, is_processing};
use super::opening;
use super::{HudView, LABEL_FADE_S, POP_MS};

pub(super) const COUNTDOWN_START_S: f32 = 240.;
pub(super) const COUNTDOWN_FADE_S: f32 = 0.18;

/// Whether the frame clock asks for the next frame itself. Otherwise it parks until a render arms it again, which is
/// safe only where every start of motion notifies the view: the microphone level arrives without a notify, and a
/// processing state resumes its motion when Reduce Motion is switched off.
pub(super) fn keeps_ticking(state: &HudState, advancing: bool) -> bool {
    advancing || matches!(state, HudState::Listening { .. }) || is_processing(state)
}

impl HudView {
    pub(super) fn start_processing(&mut self, from: Fill) {
        let reduced = Motion::system().is_reduced();
        let forecast = self.st.dictation.processing_estimate();
        self.processing = match self.state {
            HudState::Transcribing => Some(ProcessingMotion::transcribing(forecast.transcription_secs, reduced)),
            HudState::Polishing => {
                let (running, estimate) =
                    forecast.polishing.map_or((0., 1.5), |(start, secs)| (start.elapsed().as_secs_f32(), secs));
                Some(ProcessingMotion::polishing(from, estimate, running, reduced))
            }
            // Routing takes tens of milliseconds, so it is mostly one frame; it carries on from the transcription.
            HudState::Thinking => Some(ProcessingMotion::polishing(from, 0.5, 0., reduced)),
            HudState::Working => {
                let engine = &self.st.cfg.get().text_model;
                let estimate = self.st.dictation.step_times().polishing_secs(engine).unwrap_or(2.);
                Some(ProcessingMotion::continuing(from, estimate, reduced))
            }
            _ => Outcome::of(&self.state).map(|_| ProcessingMotion::finished(from, reduced)),
        };
        self.processing_pending = self.processing.is_some();
        self.displayed_fill = self.processing.map(|motion| motion.at(0.)).unwrap_or_default();
        // The watch channel may coalesce very fast stages. The fill still starts at zero and the processing shell
        // remains visible while it catches up, even if the view first receives a later state.
        if matches!(
            self.state,
            HudState::Polishing
                | HudState::Inserted
                | HudState::Copied
                | HudState::NotPolished
                | HudState::NotPolishedCopied
        ) && !self.previous.as_ref().is_some_and(is_processing)
        {
            self.previous = Some(HudState::Transcribing);
        }
    }

    pub(super) fn catch_up(&self) -> f32 {
        self.processing.map_or(0., |motion| motion.catch_up)
    }

    /// The outcome animation begins after the fill's final catch-up.
    pub(super) fn outcome_elapsed(&self, elapsed: f32) -> f32 {
        self.processing.map_or(elapsed, |motion| elapsed + SETTLE_S - motion.catch_up)
    }

    /// Returns whether another frame is needed.
    pub(super) fn advance_clock(&mut self) -> bool {
        let listening = matches!(self.state, HudState::Listening { .. });
        let motion = Motion::system();
        if listening {
            let now = Instant::now();
            let dt = now.duration_since(self.wave_tick).as_secs_f32();
            self.wave_tick = now;
            let level = self.st.recorder.level();
            #[cfg(feature = "screenshots")]
            let level = self
                .wave_preview_gain
                .map_or(level, |gain| crate::hud::waveform::speech_sample(self.opened.elapsed().as_secs_f32(), gain));
            self.waveform.advance(level, dt);
            if let Some(opening) = &mut self.opening {
                opening.heard(level, self.waveform.calibrated());
            }
        }
        if self.opening.as_mut().is_some_and(opening::Opening::tick) {
            self.opening = None;
        }
        let error_target = self.error_reason_target();
        let in_error = matches!(self.state, HudState::Error { .. });
        let error_moving = in_error && self.error_reason.moving(error_target);
        let now = Instant::now();
        let dt = now.duration_since(self.error_tick).as_secs_f32();
        self.error_tick = now;
        if in_error {
            if motion.is_reduced() {
                self.error_reason = Spring { position: error_target, velocity: 0. };
            } else {
                self.error_reason.advance(error_target, dt, 0.72, 22.);
            }
        }
        let moving = is_processing(&self.state);
        let ocean_moving = listening && self.waveform.needs_redraw(motion.is_reduced());
        let entry = self.opened.elapsed().as_millis() < POP_MS as u128;
        let countdown = self.remaining();
        let countdown_changed = countdown != self.countdown_tick;
        self.countdown_tick = countdown;
        let countdown_entering = countdown.is_some()
            && self.recording_started.is_some_and(|s| {
                (COUNTDOWN_START_S..COUNTDOWN_START_S + COUNTDOWN_FADE_S).contains(&s.elapsed().as_secs_f32())
            });
        let card_moving = self.card.advance();
        card_moving
            || ocean_moving
            || (moving && (!motion.is_reduced() || self.elapsed() < 0.30))
            || entry
            || self.widening()
            || self.completing()
            || self.field_moving()
            || self.state_fading()
            || self.kind_blend().is_some()
            || error_moving
            || countdown_changed
            || countdown_entering
            || (self.countdown_exit.is_some() && self.elapsed() < LABEL_FADE_S)
    }

    pub(super) fn elapsed(&self) -> f32 {
        self.freeze.unwrap_or_else(|| if self.processing_pending { 0. } else { self.since.elapsed().as_secs_f32() })
    }

    /// Copied uses one continuous spring toward the full localized label width.
    pub(super) fn width(&self) -> f32 {
        let mut w = self.base_width().position;
        if Outcome::of(&self.state) == Some(Outcome::Copied) && self.elapsed() >= self.catch_up() {
            let t = (self.outcome_elapsed(self.elapsed()) - OUTCOME_ICON_DELAY).max(0.);
            let clock = self.freeze.map_or(Some(t), |f| (f > 0.).then_some(f));
            w += timing::copied_growth(&self.state, clock, Motion::system(), self.st.cfg.get().general.lang());
        }
        w
    }

    pub(super) fn base_width(&self) -> Spring {
        let target = capsule::rest_width(&self.state);
        if Motion::system().is_reduced() {
            return Spring { position: target, velocity: 0. };
        }
        capsule::width_at(self.width_from, target, self.elapsed())
    }

    pub(super) fn remaining(&self) -> Option<u64> {
        if !matches!(self.state, HudState::Listening { .. }) {
            return None;
        }
        let elapsed = self.freeze.unwrap_or_else(|| self.recording_started.map_or(0., |t| t.elapsed().as_secs_f32()));
        (elapsed >= COUNTDOWN_START_S)
            .then(|| ((MAX_RECORDING_DURATION.as_secs_f32() - elapsed).max(0.) as f64).ceil() as u64)
    }

    fn widening(&self) -> bool {
        self.freeze.is_none() && self.since.elapsed().as_secs_f32() < WIDEN_S
    }

    fn state_fading(&self) -> bool {
        self.freeze.is_none()
            && self.previous.as_ref().is_some_and(|previous| *previous != self.state)
            && self.elapsed() < STATE_FADE_S
    }

    /// How far the capsule's colors have moved to the new run kind (eased), while they still move. Only a visible
    /// recording fades. Like the state cross-fade it is a change of color, not of position, so Reduce Motion keeps it.
    pub(super) fn kind_blend(&self) -> Option<f32> {
        let since = self.kind_fade.filter(|_| matches!(self.state, HudState::Listening { .. }))?;
        let u = since.elapsed().as_secs_f32() / (ui::HOVER_MS as f32 / 1000.);
        (u < 1.).then(|| smooth(u))
    }

    fn completing(&self) -> bool {
        let end = match Outcome::of(&self.state) {
            Some(Outcome::Copied) => COPY_END,
            Some(Outcome::Inserted) => OUTCOME_END,
            None => return false,
        };
        self.freeze.is_none() && self.outcome_elapsed(self.elapsed()) < end
    }

    pub(super) fn progress(&self) -> Option<f32> {
        self.processing
            .map(|_| self.displayed_fill.value)
            .or_else(|| self.freeze.and_then(|elapsed| timing::fill_at(&self.state, elapsed, None)))
    }
}

#[cfg(test)]
mod tests {
    use dito_core::config::RecordMode;
    use dito_core::controller::HudState;

    use super::keeps_ticking;

    #[test]
    fn the_frame_clock_parks_only_in_states_where_every_start_of_motion_notifies() {
        let listening = HudState::Listening { mode: RecordMode::Hold };
        assert!(keeps_ticking(&listening, false), "the microphone level arrives without a notify");
        assert!(keeps_ticking(&HudState::Transcribing, false));
        assert!(keeps_ticking(&HudState::Working, false));
        assert!(!keeps_ticking(&HudState::TypingInstruction, false));
        assert!(!keeps_ticking(&HudState::NotRecognized, false));
        assert!(keeps_ticking(&HudState::TypingInstruction, true), "an animation in flight keeps its frames");
    }
}
