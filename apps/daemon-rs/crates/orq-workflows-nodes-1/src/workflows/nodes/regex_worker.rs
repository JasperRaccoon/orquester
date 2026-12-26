//! Port of apps/daemon/src/workflows/nodes/regex-worker.ts
//!
//! The IF / Switch `matches` operator, run OFF the event loop (spec §4).
//!
//! The pattern guard in `@orquester/api` (`unsafe_regex_reason`) refuses the classic catastrophic shapes, but no heuristic catches
//! every slow pattern. So the daemon runs every `matches` search in ONE lazily started worker with a hard deadline: past it the worker
//! is ended (the next search starts a fresh one) and the rule reads false, with a warning on the block. Searches are serialized: one
//! worker, one search at a time.
use orq_api_5::api_pkg::{RuleMatchAnswer, RuleMatchJob, RuleMatcher};
use rt::Promise;
use std::rc::Rc;

const RULE_MATCH_TIMEOUT_MS: i64 = 250;

/// Runs `matches` searches one at a time, each under the deadline. Shared as `Rc<RegexMatcher>`.
pub struct RegexMatcher {}

impl RegexMatcher {
    /// Queues a search now, behind the ones already asked for. Never fails: a search that cannot be evaluated, or is stopped at the
    /// deadline, reads false with a warning.
    pub fn r#match(self: &Rc<Self>, job: RuleMatchJob) -> Promise<RuleMatchAnswer> {
        todo!()
    }
    /// [`RegexMatcher::match`] as the function `evaluate_rules_async` and `evaluate_switch_async` take.
    pub fn matcher(self: &Rc<Self>) -> RuleMatcher {
        let this = self.clone();
        Rc::new(move |job| {
            let answer = this.r#match(job);
            Box::pin(async move { Ok(answer.await) })
        })
    }
    /// Terminates the worker (tests, daemon stop); a later search starts a new one.
    pub async fn close(&self) {
        todo!()
    }
}

/// The daemon's one matcher (lazy: no worker exists until a `matches` rule runs).
pub fn shared_regex_matcher() -> Rc<RegexMatcher> {
    todo!()
}
