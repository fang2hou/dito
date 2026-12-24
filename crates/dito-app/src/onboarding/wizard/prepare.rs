use dito_local::ModelState;
use gpui_kit::*;

use crate::onboarding::steps;
use crate::services;

use super::Onboarding;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::onboarding) enum PreparePhase {
    Idle,
    Downloading,
    Failed,
    Ready,
}

impl PreparePhase {
    fn of(states: &[ModelState; 2]) -> Self {
        if states.iter().all(|s| *s == ModelState::Installed) {
            Self::Ready
        } else if states.iter().any(ModelState::is_active) {
            Self::Downloading
        } else if states.iter().any(|s| matches!(s, ModelState::Failed { .. })) {
            Self::Failed
        } else {
            Self::Idle
        }
    }
}

impl Onboarding {
    pub(in crate::onboarding) fn local_ids(&self) -> [String; 2] {
        let cfg = self.st.cfg.get();
        [cfg.asr.local_model.clone(), cfg.text_model.local_model.clone()]
    }

    pub(in crate::onboarding) fn prepare_phase(&self) -> PreparePhase {
        PreparePhase::of(&self.local_ids().map(|id| self.st.models.state(&id)))
    }

    /// The Start preparing button: the only place a local model download begins.
    pub(in crate::onboarding) fn start_prepare(&mut self, cx: &mut Context<Self>) {
        if matches!(self.prepare_phase(), PreparePhase::Downloading | PreparePhase::Ready) {
            return;
        }
        for id in self.local_ids() {
            let _ = self.st.models.start_download(&id);
        }
        cx.notify();
    }

    pub(in crate::onboarding) fn models_bytes(&self, ids: &[&str]) -> u64 {
        ids.iter().filter_map(|id| self.st.models.spec(id)).flat_map(|s| s.files.iter().map(|f| f.size)).sum()
    }

    /// Choose the local ASR and text models. It only changes the choice: the download waits for the Start preparing
    /// button, and the choice is locked while a download runs.
    pub(in crate::onboarding) fn pick_tier(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.prepare_phase() == PreparePhase::Downloading {
            return;
        }
        let t = &steps::TIERS[i];
        services::save_config(&self.st, |c| {
            c.asr.local_model = t.asr.to_string();
            c.text_model.local_model = t.polish.to_string();
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{ModelState, PreparePhase};

    #[test]
    fn a_download_that_stopped_offers_its_button_again() {
        let paused = ModelState::Paused { done: 1, total: 2 };
        assert_eq!(PreparePhase::of(&[ModelState::Installed, paused.clone()]), PreparePhase::Idle);
        assert_eq!(PreparePhase::of(&[ModelState::NotInstalled, ModelState::NotInstalled]), PreparePhase::Idle);
        let running = ModelState::Verifying { done: 1, total: 2, fell_back: false };
        assert_eq!(PreparePhase::of(&[paused, running]), PreparePhase::Downloading);
    }
}
