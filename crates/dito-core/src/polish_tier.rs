//! Which text model polishes a dictation when tiered polish is set up ([`PolishEscalation`]).

use crate::config::{PolishEscalation, TextModelRef};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolishTier {
    /// The text model the settings select.
    Primary,
    /// The escalation target, with the text model as its fallback.
    Secondary { reason: EscalationReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationReason {
    Length,
    App,
    LengthAndApp,
}

/// `primary` is the text model the settings select ([`crate::config::Config::primary_text_model`]); a target that
/// names it stays on the primary tier, so a run never polishes twice with one model.
pub fn select_tier(
    policy: &PolishEscalation,
    primary: Option<&TextModelRef>,
    transcript_chars: usize,
    frontmost_bundle_id: &str,
) -> PolishTier {
    if !policy.enabled {
        return PolishTier::Primary;
    }
    let Some(target) = policy.target.as_ref().filter(|target| target.is_set()) else {
        return PolishTier::Primary;
    };
    if primary == Some(target) {
        return PolishTier::Primary;
    }
    let long = policy.min_chars.is_some_and(|min| min > 0 && transcript_chars >= min);
    let app = listed_app(&policy.app_bundle_ids, frontmost_bundle_id);
    let reason = match (long, app) {
        (true, true) => EscalationReason::LengthAndApp,
        (true, false) => EscalationReason::Length,
        (false, true) => EscalationReason::App,
        (false, false) => return PolishTier::Primary,
    };
    PolishTier::Secondary { reason }
}

fn listed_app(bundle_ids: &[String], frontmost: &str) -> bool {
    let frontmost = frontmost.trim();
    !frontmost.is_empty() && bundle_ids.iter().any(|id| id.trim().eq_ignore_ascii_case(frontmost))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLACK: &str = "com.tinyspeck.slackmacgap";

    fn local(id: &str) -> TextModelRef {
        TextModelRef::Local(id.into())
    }

    fn policy() -> PolishEscalation {
        PolishEscalation {
            enabled: true,
            target: Some(TextModelRef::Cloud("compat".into())),
            min_chars: Some(200),
            app_bundle_ids: vec![SLACK.into()],
        }
    }

    fn tier(policy: &PolishEscalation, chars: usize, app: &str) -> PolishTier {
        select_tier(policy, Some(&local("qwen3.5-9b-instruct")), chars, app)
    }

    fn secondary(reason: EscalationReason) -> PolishTier {
        PolishTier::Secondary { reason }
    }

    #[test]
    fn a_disabled_or_default_policy_keeps_every_run_on_the_primary_model() {
        let off = PolishEscalation { enabled: false, ..policy() };
        assert_eq!(tier(&off, 10_000, SLACK), PolishTier::Primary);
        assert_eq!(tier(&PolishEscalation::default(), 10_000, SLACK), PolishTier::Primary);
    }

    #[test]
    fn a_missing_or_empty_target_escalates_nothing() {
        for target in [None, Some(TextModelRef::Cloud(String::new())), Some(local("  "))] {
            let policy = PolishEscalation { target, ..policy() };
            assert_eq!(tier(&policy, 10_000, SLACK), PolishTier::Primary);
        }
    }

    #[test]
    fn a_target_that_is_the_primary_model_stays_on_the_primary_tier() {
        let same = PolishEscalation { target: Some(local("qwen3.5-9b-instruct")), ..policy() };
        assert_eq!(tier(&same, 10_000, SLACK), PolishTier::Primary);
        let cloud = policy();
        let primary = TextModelRef::Cloud("compat".into());
        assert_eq!(select_tier(&cloud, Some(&primary), 10_000, SLACK), PolishTier::Primary);
        let other = TextModelRef::Cloud("azure".into());
        assert_eq!(select_tier(&cloud, Some(&other), 10_000, SLACK), secondary(EscalationReason::LengthAndApp));
    }

    #[test]
    fn the_length_threshold_counts_from_its_value_inclusive() {
        let policy = PolishEscalation { app_bundle_ids: Vec::new(), ..policy() };
        assert_eq!(tier(&policy, 199, ""), PolishTier::Primary);
        assert_eq!(tier(&policy, 200, ""), secondary(EscalationReason::Length));
        assert_eq!(tier(&policy, 201, ""), secondary(EscalationReason::Length));
    }

    #[test]
    fn a_zero_or_missing_threshold_sets_no_length_condition() {
        for min_chars in [None, Some(0)] {
            let policy = PolishEscalation { min_chars, ..policy() };
            assert_eq!(tier(&policy, 10_000, "com.apple.Notes"), PolishTier::Primary);
            assert_eq!(tier(&policy, 0, SLACK), secondary(EscalationReason::App));
        }
    }

    #[test]
    fn bundle_ids_match_without_case_and_never_by_prefix_or_when_unknown() {
        let policy = PolishEscalation { min_chars: None, ..policy() };
        assert_eq!(tier(&policy, 1, "COM.TinySpeck.SlackMacGap"), secondary(EscalationReason::App));
        assert_eq!(tier(&policy, 1, "com.tinyspeck.slackmacgap.helper"), PolishTier::Primary);
        assert_eq!(tier(&policy, 1, ""), PolishTier::Primary);
        let blank = PolishEscalation { app_bundle_ids: vec![String::new(), " ".into()], ..policy.clone() };
        assert_eq!(tier(&blank, 1, ""), PolishTier::Primary, "a blank entry never matches an unknown app");
        let none = PolishEscalation { app_bundle_ids: Vec::new(), ..policy };
        assert_eq!(tier(&none, 1, SLACK), PolishTier::Primary);
    }

    #[test]
    fn both_conditions_report_both_and_neither_stays_primary() {
        assert_eq!(tier(&policy(), 500, SLACK), secondary(EscalationReason::LengthAndApp));
        assert_eq!(tier(&policy(), 500, "com.apple.Notes"), secondary(EscalationReason::Length));
        assert_eq!(tier(&policy(), 5, SLACK), secondary(EscalationReason::App));
        assert_eq!(tier(&policy(), 5, "com.apple.Notes"), PolishTier::Primary);
    }
}
