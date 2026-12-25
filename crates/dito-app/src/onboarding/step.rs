#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Debug)]
pub(in crate::onboarding) enum Step {
    Welcome,
    Permissions,
    Usage,
    Shortcut,
    Engine,
    Prepare,
    /// The second page of the Prepare step, on the cloud route only.
    TextModel,
    Try,
}

impl Step {
    pub(in crate::onboarding) fn number(self) -> usize {
        match self {
            Self::Welcome => 0,
            Self::Permissions => 1,
            Self::Usage => 2,
            Self::Shortcut => 3,
            Self::Engine => 4,
            Self::Prepare | Self::TextModel => 5,
            Self::Try => 6,
        }
    }

    pub(in crate::onboarding) fn next(self, local: bool) -> Option<Step> {
        match self {
            Self::Welcome => Some(Self::Permissions),
            Self::Permissions => Some(Self::Usage),
            Self::Usage => Some(Self::Shortcut),
            Self::Shortcut => Some(Self::Engine),
            Self::Engine => Some(Self::Prepare),
            Self::Prepare if local => Some(Self::Try),
            Self::Prepare => Some(Self::TextModel),
            Self::TextModel => Some(Self::Try),
            Self::Try => None,
        }
    }

    pub(in crate::onboarding) fn prev(self, local: bool) -> Option<Step> {
        match self {
            Self::Welcome => None,
            Self::Permissions => Some(Self::Welcome),
            Self::Usage => Some(Self::Permissions),
            Self::Shortcut => Some(Self::Usage),
            Self::Engine => Some(Self::Shortcut),
            Self::Prepare => Some(Self::Engine),
            Self::TextModel => Some(Self::Prepare),
            Self::Try if local => Some(Self::Prepare),
            Self::Try => Some(Self::TextModel),
        }
    }
}

pub(in crate::onboarding) fn can_continue(
    step: Step,
    local: bool,
    local_models_installed: bool,
    connection_ok: bool,
    tried_ok: bool,
) -> bool {
    match step {
        Step::Prepare if local => local_models_installed,
        Step::Prepare | Step::TextModel => connection_ok,
        Step::Try => tried_ok,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_walk_in_order_and_back() {
        use Step::*;
        for (local, order) in [
            (true, vec![Welcome, Permissions, Usage, Shortcut, Engine, Prepare, Try]),
            (false, vec![Welcome, Permissions, Usage, Shortcut, Engine, Prepare, TextModel, Try]),
        ] {
            let walked: Vec<_> = std::iter::successors(Some(Welcome), |step| step.next(local)).collect();
            assert_eq!(walked, order);
            let mut back: Vec<_> = std::iter::successors(Some(Try), |step| step.prev(local)).collect();
            back.reverse();
            assert_eq!(back, order);
            assert!(order.is_sorted(), "a page slides in from the side it is on");
        }
        assert_eq!((Prepare.number(), TextModel.number(), Try.number()), (5, 5, 6), "the list keeps six steps");
    }

    #[test]
    fn gating_rule() {
        // Prepare with a local engine: only the installed models matter.
        assert!(can_continue(Step::Prepare, true, true, false, false));
        assert!(!can_continue(Step::Prepare, true, false, true, true));
        // Prepare with a cloud engine: only the connection test matters.
        assert!(can_continue(Step::Prepare, false, false, true, false));
        assert!(!can_continue(Step::Prepare, false, true, false, true));
        // Its text model page: only its own test.
        assert!(can_continue(Step::TextModel, false, false, true, false));
        assert!(!can_continue(Step::TextModel, false, true, false, true));
        // Try: only the try-out matters.
        assert!(can_continue(Step::Try, true, false, false, true));
        assert!(!can_continue(Step::Try, true, true, true, false));
        // Every other step is open regardless of the inputs.
        for step in [Step::Welcome, Step::Permissions, Step::Usage, Step::Shortcut, Step::Engine] {
            assert!(can_continue(step, true, false, false, false));
            assert!(can_continue(step, false, false, false, false));
        }
    }
}
