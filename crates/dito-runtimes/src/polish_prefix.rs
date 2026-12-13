//! Which context a local polish call runs in, decided from tokens and sizes alone.
//!
//! Every polish prompt of one setup (app rules, language, wordbook, with or without cursor context) starts with the
//! same system turn and demonstrations. That static prefix stays decoded in one sequence of a resident context, and
//! each call copies it into a second sequence and decodes only its own transcript. The prefix is never cut back:
//! Qwen3.5 keeps recurrent state that cannot drop the tail of a sequence, so a changed prefix builds the sequence again
//! from position zero.

use std::time::Duration;

/// How long a resident polish context is kept after its last use, before its memory is given back.
pub(crate) const POLISH_RESIDENT_TTL: Duration = Duration::from_secs(10 * 60);

/// Room a resident context leaves for one dictation after the prefix: the transcript and the assistant header. A
/// prompt whose remainder runs longer gets a one-off context, so a rare long dictation never makes the resident one
/// bigger.
const POLISH_TAIL_TOKENS: usize = 1024;

/// llama.cpp pads its cache to this many cells, so a resident context is sized in these steps.
const CONTEXT_STEP: u32 = 256;

/// How many tokens a polish reply may take. A rewrite runs about as long as the input and long dictations need the
/// headroom; `cap` (the user's `max_tokens` or the catalog's) can only lower that.
pub(crate) fn output_budget(prompt_tokens: usize, cap: Option<u32>) -> u32 {
    let computed = (u32::try_from(prompt_tokens).unwrap_or(u32::MAX).saturating_mul(3) / 2).clamp(256, 4096);
    cap.map_or(computed, |cap| computed.min(cap))
}

/// The cells a call fills: its prompt and its reply.
pub(crate) fn needed_cells(prompt_tokens: usize, budget: u32) -> u32 {
    u32::try_from(prompt_tokens).unwrap_or(u32::MAX).saturating_add(budget)
}

/// How many leading tokens of `full` are the static prefix, given `anchor`, the tokens of the same prompt with an
/// empty final user turn. Zero when the two never part (no user turn to tell apart), so the call keeps no prefix.
pub(crate) fn static_prefix_len<T: PartialEq>(full: &[T], anchor: &[T]) -> usize {
    let shared = full.iter().zip(anchor).take_while(|(a, b)| a == b).count();
    if shared == full.len() || shared == anchor.len() { 0 } else { shared }
}

/// The context size a resident prefix of `prefix_len` tokens gets: the prefix, a normal dictation and its reply,
/// within what the model was trained on.
pub(crate) fn resident_capacity(prefix_len: usize, cap: Option<u32>, n_ctx_train: u32) -> u32 {
    let normal_prompt = prefix_len.saturating_add(POLISH_TAIL_TOKENS);
    let needed = needed_cells(normal_prompt, output_budget(normal_prompt, cap));
    needed.div_ceil(CONTEXT_STEP).saturating_mul(CONTEXT_STEP).min(n_ctx_train)
}

/// The time left before a context idle for `idle` expires; `None` once it has.
pub(crate) fn time_left(idle: Duration, ttl: Duration) -> Option<Duration> {
    ttl.checked_sub(idle).filter(|left| !left.is_zero())
}

/// What the plan needs to know of the kept resident context.
pub(crate) struct Resident<'a, T> {
    /// The tokens its prefix sequence holds from position zero.
    pub prefix: &'a [T],
    pub n_ctx: u32,
    pub idle: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plan {
    /// The kept context holds this prompt's prefix and has room for the rest.
    Reuse,
    /// A new resident context of the normal capacity, its prefix decoded first. Any kept one is dropped.
    Rebuild,
    /// A fresh context for this call alone; the kept one, if any, stays as it is.
    OneOff,
}

/// Decides where each polish call runs. Every caller of the runtime shares one resident context, and some (meeting
/// paragraphs, with their rolling context in the system turn) never send the same prefix twice. A prefix therefore
/// becomes resident only on its second sighting in a row: a first sighting runs one-off and leaves the resident
/// prefix alone, and a call the resident prefix serves forgets the candidate, so a stable prefix used now and then
/// between dictations (a command tool) does not evict the dictation prefix either.
pub(crate) struct Planner<T> {
    /// The prefix of the last call that ran one-off, waiting for a second sighting.
    candidate: Option<Vec<T>>,
}

impl<T> Default for Planner<T> {
    fn default() -> Self {
        Self { candidate: None }
    }
}

impl<T: PartialEq + Clone> Planner<T> {
    /// Decides where a prompt of `tokens` runs. `prefix_len` comes from [`static_prefix_len`], `budget` is the
    /// reply's token budget and `capacity` the size a new resident context would get ([`resident_capacity`]).
    pub(crate) fn plan(
        &mut self,
        resident: Option<Resident<'_, T>>,
        tokens: &[T],
        prefix_len: usize,
        budget: u32,
        capacity: u32,
    ) -> Plan {
        if prefix_len == 0 || prefix_len >= tokens.len() {
            return Plan::OneOff;
        }
        let prefix = &tokens[..prefix_len];
        let needed = needed_cells(tokens.len(), budget);
        if let Some(resident) = resident.filter(|resident| resident.prefix == prefix) {
            self.candidate = None;
            return if time_left(resident.idle, POLISH_RESIDENT_TTL).is_some() && needed <= resident.n_ctx {
                Plan::Reuse
            } else if needed <= capacity {
                Plan::Rebuild
            } else {
                Plan::OneOff
            };
        }
        if needed <= capacity && self.candidate.as_deref() == Some(prefix) {
            self.candidate = None;
            return Plan::Rebuild;
        }
        self.candidate = Some(prefix.to_vec());
        Plan::OneOff
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRAIN: u32 = 262_144;
    const CAPACITY: u32 = 8192;
    const BUDGET: u32 = 256;

    /// The system turn and the demonstrations, then the final user turn and the assistant header.
    fn prompt(prefix: &[i32], user: &[i32]) -> Vec<i32> {
        [prefix, user, &[90, 91, 92]].concat()
    }

    /// What `Chat` does with each plan: a rebuild makes the prefix resident, anything else leaves the slot alone.
    #[derive(Default)]
    struct Runtime {
        planner: Planner<i32>,
        resident: Option<(Vec<i32>, u32)>,
        idle: Duration,
    }

    impl Runtime {
        fn with_resident(prefix: &[i32], n_ctx: u32) -> Self {
            Self { resident: Some((prefix.to_vec(), n_ctx)), ..Self::default() }
        }

        fn polish(&mut self, prefix: &[i32], user: &[i32]) -> Plan {
            self.polish_sized(prefix, user, BUDGET, CAPACITY)
        }

        fn polish_sized(&mut self, prefix: &[i32], user: &[i32], budget: u32, capacity: u32) -> Plan {
            let tokens = prompt(prefix, user);
            let view =
                self.resident.as_ref().map(|(prefix, n_ctx)| Resident { prefix, n_ctx: *n_ctx, idle: self.idle });
            let plan = self.planner.plan(view, &tokens, prefix.len(), budget, capacity);
            if plan == Plan::Rebuild {
                self.resident = Some((prefix.to_vec(), capacity));
            }
            plan
        }

        fn resident_prefix(&self) -> Option<&[i32]> {
            self.resident.as_ref().map(|(prefix, _)| prefix.as_slice())
        }
    }

    #[test]
    fn the_output_budget_follows_the_input_and_a_cap_only_lowers_it() {
        assert_eq!(output_budget(10, None), 256, "a short input gets the floor");
        assert_eq!(output_budget(1000, None), 1500, "a rewrite runs about as long as the input, with headroom");
        assert_eq!(output_budget(100_000, None), 4096, "a long input gets the ceiling");
        assert_eq!(output_budget(usize::MAX, None), 4096, "a count past u32 saturates");
        assert_eq!(output_budget(1000, Some(300)), 300, "a cap lowers the budget");
        assert_eq!(output_budget(1000, Some(9000)), 1500, "a cap never raises it");
    }

    #[test]
    fn the_prefix_ends_where_the_anchor_parts_from_the_prompt() {
        let prefix = [1, 2, 3, 4];
        let full = prompt(&prefix, &[50, 51]);
        let anchor = prompt(&prefix, &[]);
        assert_eq!(static_prefix_len(&full, &anchor), prefix.len());
    }

    #[test]
    fn a_prompt_without_a_boundary_keeps_no_prefix() {
        let full = prompt(&[1, 2, 3], &[50]);
        assert_eq!(static_prefix_len(&full, &full), 0, "an anchor equal to the prompt has no user turn to part at");
        assert_eq!(static_prefix_len(&full, &full[..2]), 0, "an anchor that stops inside the prompt never parts");
        assert_eq!(static_prefix_len(&full, &[9, 9]), 0, "an anchor that parts at once shares nothing");
        assert_eq!(static_prefix_len::<i32>(&[], &[1]), 0);
        assert_eq!(static_prefix_len(&[1], &[]), 0);
        assert_eq!(static_prefix_len(&[1, 2], &[1, 3]), 1, "one shared token is still a prefix");
    }

    #[test]
    fn a_prefix_becomes_resident_on_its_second_sighting() {
        let a = [1, 2, 3, 4];
        let mut runtime = Runtime::default();
        assert_eq!(runtime.polish(&a, &[50]), Plan::OneOff, "a first sighting only records the candidate");
        assert_eq!(runtime.resident_prefix(), None);
        assert_eq!(runtime.polish(&a, &[51, 52]), Plan::Rebuild, "the second sighting promotes it");
        assert_eq!(runtime.resident_prefix(), Some(&a[..]));
        for user in [[53], [54], [55]] {
            assert_eq!(runtime.polish(&a, &user), Plan::Reuse);
        }
    }

    #[test]
    fn one_off_prefixes_leave_the_resident_prefix_untouched() {
        let a = [1, 2, 3, 4];
        let mut runtime = Runtime::with_resident(&a, CAPACITY);
        for meeting_paragraph in [[1, 2, 7, 8], [1, 2, 9, 10], [1, 2, 11, 12]] {
            assert_eq!(runtime.polish(&meeting_paragraph, &[50]), Plan::OneOff);
            assert_eq!(runtime.resident_prefix(), Some(&a[..]));
        }
        assert_eq!(runtime.polish(&a, &[50]), Plan::Reuse);
    }

    #[test]
    fn a_new_stable_prefix_takes_over_on_its_second_sighting() {
        let a = [1, 2, 3, 4];
        let slack_rule = [1, 2, 5, 6, 4];
        let mut runtime = Runtime::with_resident(&a, CAPACITY);
        assert_eq!(runtime.polish(&slack_rule, &[50]), Plan::OneOff);
        assert_eq!(runtime.resident_prefix(), Some(&a[..]));
        assert_eq!(runtime.polish(&slack_rule, &[51]), Plan::Rebuild);
        assert_eq!(runtime.resident_prefix(), Some(&slack_rule[..]));
        assert_eq!(runtime.polish(&slack_rule, &[52]), Plan::Reuse);
    }

    /// Only two sightings in a row count: a call the resident prefix serves in between forgets the candidate.
    #[test]
    fn a_prefix_used_between_dictations_does_not_evict_the_resident_one() {
        let a = [1, 2, 3, 4];
        let tool = [1, 2, 6, 4];
        let mut runtime = Runtime::with_resident(&a, CAPACITY);
        for _ in 0..3 {
            assert_eq!(runtime.polish(&tool, &[50]), Plan::OneOff);
            assert_eq!(runtime.polish(&a, &[50]), Plan::Reuse);
        }
        assert_eq!(runtime.resident_prefix(), Some(&a[..]));
    }

    /// A dictation with cursor context has its own static prefix: the `#Context#` rule and three more demonstrations.
    #[test]
    fn dictations_with_and_without_cursor_context_take_turns_without_thrashing() {
        let plain = [1, 2, 3, 4];
        let with_context = [1, 2, 3, 7, 8, 4, 9];
        let mut runtime = Runtime::with_resident(&plain, CAPACITY);
        let plans = [0; 3].map(|_| runtime.polish(&with_context, &[50]));
        assert_eq!(plans, [Plan::OneOff, Plan::Rebuild, Plan::Reuse]);
        for _ in 0..3 {
            assert_eq!(runtime.polish(&plain, &[50]), Plan::OneOff);
            assert_eq!(runtime.polish(&with_context, &[50]), Plan::Reuse);
        }
        assert_eq!(runtime.resident_prefix(), Some(&with_context[..]));
    }

    #[test]
    fn a_changed_app_rule_or_wordbook_is_a_new_prefix() {
        let kept = [1, 2, 3, 4];
        for changed in [&[1, 7, 3, 4][..], &[1, 2, 3, 8, 4], &[1, 2, 4], &[1, 2, 3]] {
            let mut runtime = Runtime::with_resident(&kept, CAPACITY);
            assert_eq!(runtime.polish(changed, &[50]), Plan::OneOff, "{changed:?}");
            assert_eq!(runtime.polish(changed, &[50]), Plan::Rebuild, "{changed:?}");
        }
    }

    #[test]
    fn an_expired_resident_prefix_is_rebuilt_at_once() {
        let a = [1, 2, 3];
        let mut runtime = Runtime { idle: POLISH_RESIDENT_TTL, ..Runtime::with_resident(&a, CAPACITY) };
        assert_eq!(runtime.polish(&a, &[50]), Plan::Rebuild);
    }

    /// A raised `max_tokens` makes the kept context too small for a normal call; it is rebuilt at the new size
    /// instead of every call running one-off.
    #[test]
    fn a_resident_context_too_small_for_a_normal_call_is_rebuilt() {
        let a = [1, 2, 3];
        let mut runtime = Runtime::with_resident(&a, 300);
        assert_eq!(runtime.polish_sized(&a, &[50], 512, CAPACITY), Plan::Rebuild);
    }

    #[test]
    fn a_prompt_without_a_prefix_runs_one_off_and_records_nothing() {
        let mut planner = Planner::default();
        let tokens = prompt(&[1, 2, 3], &[50]);
        for _ in 0..2 {
            assert_eq!(planner.plan(None, &tokens, 0, BUDGET, CAPACITY), Plan::OneOff);
            assert_eq!(planner.plan(None, &tokens, tokens.len(), BUDGET, CAPACITY), Plan::OneOff);
            assert_eq!(planner.plan(None, &[], 0, BUDGET, CAPACITY), Plan::OneOff);
        }
        assert_eq!(planner.candidate, None);
    }

    #[test]
    fn a_long_dictation_runs_one_off_and_leaves_the_resident_context() {
        let prefix: Vec<i32> = (0..1500).collect();
        let capacity = resident_capacity(prefix.len(), None, TRAIN);
        let long = vec![50; 5000];
        let budget = output_budget(prefix.len() + long.len() + 3, None);
        assert!(needed_cells(prefix.len() + long.len() + 3, budget) > capacity);

        let mut runtime = Runtime::with_resident(&prefix, capacity);
        assert_eq!(runtime.polish_sized(&prefix, &long, budget, capacity), Plan::OneOff);
        assert_eq!(runtime.resident_prefix(), Some(&prefix[..]));

        let mut runtime = Runtime::default();
        for _ in 0..2 {
            assert_eq!(runtime.polish_sized(&prefix, &long, budget, capacity), Plan::OneOff);
        }
        let normal = output_budget(prefix.len() + 4, None);
        assert_eq!(runtime.polish_sized(&prefix, &[50], normal, capacity), Plan::Rebuild, "the long ones counted");
    }

    #[test]
    fn a_normal_dictation_fits_the_resident_capacity() {
        let prefix: Vec<i32> = (0..1500).collect();
        let capacity = resident_capacity(prefix.len(), None, TRAIN);
        let mut runtime = Runtime::with_resident(&prefix, capacity);
        for words in [1, 200, POLISH_TAIL_TOKENS - 3] {
            let budget = output_budget(prefix.len() + words + 3, None);
            assert_eq!(runtime.polish_sized(&prefix, &vec![50; words], budget, capacity), Plan::Reuse);
        }
    }

    #[test]
    fn the_resident_capacity_is_padded_and_bounded_by_training() {
        let capacity = resident_capacity(1500, None, TRAIN);
        assert_eq!(capacity % CONTEXT_STEP, 0);
        assert!(capacity >= 1500 + 1024 + output_budget(1500 + 1024, None));
        assert!(capacity < 1500 + 1024 + 4096 + CONTEXT_STEP, "{capacity} wastes more than one step");
        assert_eq!(resident_capacity(1500, None, 4096), 4096, "never beyond the trained context");
        assert!(resident_capacity(1500, Some(64), TRAIN) < capacity, "a cap shrinks the reply's room");
        assert_eq!(resident_capacity(usize::MAX, None, TRAIN), TRAIN, "a huge prefix saturates");
    }

    #[test]
    fn a_context_expires_once_idle_for_its_whole_ttl() {
        let ttl = Duration::from_secs(600);
        assert_eq!(time_left(Duration::ZERO, ttl), Some(ttl));
        assert_eq!(time_left(Duration::from_secs(590), ttl), Some(Duration::from_secs(10)));
        assert_eq!(time_left(ttl, ttl), None);
        assert_eq!(time_left(Duration::from_secs(601), ttl), None);
    }
}
