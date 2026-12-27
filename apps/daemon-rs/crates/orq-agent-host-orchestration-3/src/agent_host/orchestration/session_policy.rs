//! Port of apps/daemon/src/agent-host/orchestration/session-policy.ts
//!
//! Agent host: the session restart policy (spec §3.4).
//!
//! Ported from T3 Code (MIT): `apps/server/src/orchestration/Layers/ProviderCommandReactor.ts:752-779` (`runtimeModeChanged` / `cwdChanged` /
//! `instanceChanged` / `shouldRestartForModelChange` / `shouldRestartForModelSelectionChange`).
//!
//! This lives in orchestration, not in an adapter: a thread's session restarts, carrying its resume cursor, when any of runtime mode, cwd, account,
//! autocompact limit or (Claude only) the whole model-selection object changed. A model change on an adapter declaring
//! `session_model_switch: "in-session"` is applied live, and plan mode is a per-turn field that never restarts anything.
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ModelSelection, ProviderSession, RuntimeMode, SessionModelSwitch, ThreadSessionStatus,
};
use rt::{json, str16};
use std::ops::{Deref, DerefMut};

/// What the thread now wants, as the head (and its `launch.json`) records it.
#[derive(Clone, Debug, PartialEq)]
pub struct DesiredSessionShape {
    pub adapter: AgentAdapterId,
    pub runtime_mode: RuntimeMode,
    pub cwd: String,
    pub account_key: String,
    pub model_selection: ModelSelection,
    /// The Agent Profile the thread launches with, as [`profile_key_of`] spells it: `""` for Global. Kept apart from `account_key` on purpose: a
    /// profile change restarts the session with reason `"profile"` and carries the cursor, and is never an account switch (transcripts and session
    /// stores are shared across profiles, spec 2026-10-18 §7 "Resume identity").
    pub profile_key: String,
    /// The autocompact limits the session's CLI starts with, as [`auto_compact_key_of`] spells them.
    pub auto_compact_key: String,
}

/// What the live session was started with. Derefs to the [`DesiredSessionShape`] it was started on, whose fields are its own in TS
/// (`bound.cwd`).
#[derive(Clone, Debug, PartialEq)]
pub struct BoundSessionShape {
    pub shape: DesiredSessionShape,
    pub session: ProviderSession,
    /// The prepared profile dir the live provider session STARTED on (`None`: Global). It outlives a switch that rewrites `launch.json` until the
    /// session restarts, so it is what the prepared-dir leases name.
    pub prepared_dir: Option<String>,
}

impl Deref for BoundSessionShape {
    type Target = DesiredSessionShape;
    fn deref(&self) -> &DesiredSessionShape {
        &self.shape
    }
}
impl DerefMut for BoundSessionShape {
    fn deref_mut(&mut self) -> &mut DesiredSessionShape {
        &mut self.shape
    }
}

/// A launch profile as one comparable string: `""` without one (Global), else its id, revision and prepared directory, so switching to another
/// revision of the same profile restarts too.
pub fn profile_key_of(profile: Option<&HostThreadProfile>) -> String {
    profile.map_or_else(String::new, |profile| json::stringify(&[&profile.profile_id, &profile.revision, &profile.prepared_dir]))
}

/// The autocompact limits a session depends on, as one comparable string, so a changed limit, or a switch to a model with another one, restarts it:
/// every CLI reads its limit at launch. Claude takes a limit per model, its subagents' included, so all of them count; the others take one for the
/// process, the selected model's. OpenCode's are its shared server's, which a change recycles (`recycle_idle_servers`), so they never restart a thread.
pub fn auto_compact_key_of(adapter: AgentAdapterId, model: &str, limits: &IndexMap<String, i64>) -> String {
    match adapter {
        AgentAdapterId::Opencode => String::new(),
        AgentAdapterId::Claude => {
            let mut entries: Vec<_> = limits.iter().collect();
            entries.sort_by(|(a, _), (b, _)| str16::compare(a, b));
            if entries.is_empty() { String::new() } else { json::stringify(&entries) }
        }
        _ => limits.get(model).map_or_else(String::new, i64::to_string),
    }
}

/// [`decide_session_restart`]'s answer. The orchestrator may still turn it into a restart for a reason of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestartDecision {
    pub restart: bool,
    /// Every trigger that fired, for the log and for the tests.
    pub reasons: Vec<&'static str>,
    /// False when the model itself changed on an adapter that cannot switch in session: the cursor is dropped so the provider starts a clean thread.
    /// *T3: `ProviderCommandReactor.ts:781-784`.*
    pub carry_resume_cursor: bool,
}

/// Deep structural equality over a [`ModelSelection`], option order included.
pub fn model_selection_equals(left: Option<&ModelSelection>, right: Option<&ModelSelection>) -> bool {
    let (Some(left), Some(right)) = (left, right) else { return left.is_none() && right.is_none() };
    left.model == right.model
        && left.instance_id == right.instance_id
        && left.options.as_deref().unwrap_or_default() == right.options.as_deref().unwrap_or_default()
}

/// §3.4. A restart is a no-op when nothing changed, so the common case costs one comparison.
pub fn decide_session_restart(desired: &DesiredSessionShape, bound: &BoundSessionShape, capabilities: &AdapterCapabilities) -> RestartDecision {
    let mut reasons = Vec::new();

    if desired.adapter != bound.adapter {
        reasons.push("adapter");
    }
    if desired.runtime_mode != bound.runtime_mode {
        reasons.push("runtimeMode");
    }
    if desired.cwd != bound.cwd {
        reasons.push("cwd");
    }
    if desired.account_key != bound.account_key {
        reasons.push("account");
    }
    if desired.profile_key != bound.profile_key {
        reasons.push("profile");
    }
    if desired.auto_compact_key != bound.auto_compact_key {
        reasons.push("autoCompact");
    }

    let model_changed = desired.model_selection.model != bound.model_selection.model;
    let model_restart = model_changed && capabilities.session_model_switch == SessionModelSwitch::Unsupported;
    if model_restart {
        reasons.push("model");
    }

    // Claude only, and compared by deep equality on the WHOLE selection object: thinking level and fast mode are launch configuration there.
    let selection_restart =
        desired.adapter == AgentAdapterId::Claude && !model_selection_equals(Some(&desired.model_selection), Some(&bound.model_selection));
    if selection_restart && !model_restart {
        reasons.push("modelSelection");
    }

    RestartDecision { restart: !reasons.is_empty(), reasons, carry_resume_cursor: !model_restart }
}

// §3.4: switching the account of an EXISTING thread

/// Everything the identity gate reads, as data.
///
/// The switch is applied on the next message: it rewrites the thread's launch configuration and its head, and [`decide_session_restart`] then restarts
/// the provider child on the send path with reason `"account"`. That is only safe while nothing is in flight: a restart under a running turn would kill
/// work the user is watching, and a parked approval belongs to a provider process that is about to be replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentitySwitchState {
    /// The head's session status.
    pub status: ThreadSessionStatus,
    pub active_turn_id: Option<String>,
    /// A turn row that has not reached a settled state.
    pub has_unsettled_turn: bool,
    /// Open approvals + open questions.
    pub pending_request_count: usize,
    /// `/turn`s parked behind a running compaction.
    pub queued_turn_count: usize,
    pub compacting: bool,
    /// A background shell or task is still reporting.
    pub background_live: bool,
    /// The thread's goal is CONTINUING, in the summary's sense (goals §4.7, §5.5): `active` on an adapter whose provider starts its next turn by itself
    /// (`goals.continues_across_turns`, Codex), with a live session running a turn or inside the continuation grace, or a restart's resume still owed.
    /// Between its turns the thread only looks idle: a turn the provider starts under the old account would be killed by the next message's account
    /// restart. A stopped or errored session is not continuing, and may switch, unless its resume mark is still pending (after a handover the head may
    /// read `stopped` or `error`), which reads as continuing.
    pub goal_continuing: bool,
    /// The thread's goal is HELD for an Orquester update (goals §5.7): a deploy's drain paused it between two of its turns, and the next host, or this
    /// one, once the lease runs out, sets it going again by itself. It reads as continuing, but it is paused already, so "pause the goal" is the wrong
    /// advice: the user's own `/goal pause` takes it back instead, and the goal then stays paused, continues no more and may switch. A held goal the
    /// host has just set going again is not held any more: it continues.
    pub goal_held_for_update: bool,
    /// The switch is a busy account switch's own (`SetThreadIdentityRequest::busy_switch`): the daemon stopped the work first, which paused a continuing
    /// goal, though the summary's predicate may still read it continuing, or found a goal held for an update, whose hold the switch keeps. Only the two
    /// goal refusals may be skipped, and only for a goal that is not going on (`goal_running`) or one an update really holds.
    pub busy_switch: bool,
    /// The goal is going on right now: the fold reads it `active`, or the host has just set it going again and the provider's own update has not landed
    /// (`goal_just_resumed`). A busy switch's stop pauses such a goal first; one still going on keeps the continuing refusal.
    pub goal_running: bool,
}

/// The refusal for a continuing goal: the composer mirror shows these very words.
const GOAL_CONTINUING_SWITCH_REFUSAL: &str = "Pause the goal before switching accounts.";

/// The refusal for a goal held for an Orquester update (goals §5.7): the composer mirror shows these very words. It says what waiting would bring (the
/// goal going again, which refuses the switch too) and what takes the goal back.
const GOAL_HELD_SWITCH_REFUSAL: &str = "The goal is paused for an Orquester update and resumes by itself once the agent host has restarted. Send /goal pause to keep it paused, then switch accounts.";

rt::string_enum! {
    /// What [`identity_switch_refusal`] names in the words.
    #[derive(Default)]
    pub enum IdentitySwitchSubject {
        #[default]
        Accounts = "accounts",
        Profiles = "profiles",
    }
}

/// The refusal message for an account switch, or `None` when the thread is idle enough to take one. One expression, so the host's 409 and the composer's
/// disabled chip can never disagree about what "idle" means.
///
/// `subject` names what is being switched in the words: an Agent Profile switch restarts the session exactly as an account switch does, so it is gated
/// by the same rule and only says "profiles" instead.
pub fn identity_switch_refusal(state: &IdentitySwitchState, subject: IdentitySwitchSubject) -> Option<String> {
    let refusal = identity_switch_refusal_words(state)?;
    Some(match subject {
        IdentitySwitchSubject::Accounts => refusal.to_owned(),
        _ => rt::re!(r"\b(switch|switching) accounts\b", "g").replace(refusal, &format!("$1 {subject}")),
    })
}

fn identity_switch_refusal_words(state: &IdentitySwitchState) -> Option<&'static str> {
    if state.compacting {
        return Some("Wait for the context compaction to finish before switching accounts.");
    }
    // Ahead of the turn check: between a continuing goal's turns idle never comes, so waiting is the wrong advice; pausing the goal is the one that
    // works. Behind the compaction, which a goal command waits for too. A held goal continues as well, but its pause is the deploy's: its own words
    // say how to take it back (goals §5.7).
    // A busy switch keeps a held goal held (it reads continuing, maybe still `active` while its pause's update trails); any other goal it may switch
    // only once the stop paused it.
    let busy_may_switch_goal = state.busy_switch && (state.goal_held_for_update || !state.goal_running);
    if state.goal_held_for_update && !busy_may_switch_goal {
        return Some(GOAL_HELD_SWITCH_REFUSAL);
    }
    if state.goal_continuing && !busy_may_switch_goal {
        return Some(GOAL_CONTINUING_SWITCH_REFUSAL);
    }
    if state.active_turn_id.is_some()
        || state.has_unsettled_turn
        || matches!(state.status, ThreadSessionStatus::Starting | ThreadSessionStatus::Running)
    {
        return Some("Wait for the agent to finish the current turn before switching accounts.");
    }
    if state.pending_request_count > 0 {
        return Some("Answer the agent's open request before switching accounts.");
    }
    if state.queued_turn_count > 0 {
        return Some("Send or clear the queued messages before switching accounts.");
    }
    if state.background_live {
        return Some("Wait for the background work to finish before switching accounts.");
    }
    None
}

#[cfg(test)]
#[path = "session_policy_test.rs"]
mod session_policy_test;
