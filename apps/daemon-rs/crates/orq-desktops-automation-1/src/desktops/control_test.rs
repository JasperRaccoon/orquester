//! Port of apps/daemon/src/desktops/control.test.ts
//!
//! The handoff rules. The lapse timer lives in the automation service (`automation_service_test.rs`).
use super::*;

fn chat(thread_id: &str, label: &str) -> DesktopActor {
    DesktopActor::Chat { thread_id: thread_id.into(), label: label.into() }
}
fn control(controller: DesktopController, actor: Option<DesktopActor>, since: &str) -> DesktopControl {
    DesktopControl { controller, actor, since: since.into() }
}
const T0: &str = "2026-11-10T10:00:00.000Z";
const T1: &str = "2026-11-10T10:01:00.000Z";
use DesktopController::{Agent, User};

/// agent input claims control unless the user has it; the holder keeps its since, another agent takes over
#[test]
fn agent_input_claims_control_unless_the_user_has_it() {
    let (claude, codex) = (chat("t1", "Claude"), chat("t2", "Codex"));
    let held = agent_input_control(None, &claude, T0);
    assert_eq!(held, Some(control(Agent, Some(claude.clone()), T0)));
    assert_eq!(agent_input_control(held.as_ref(), &chat("t1", "Claude Opus"), T1), held);
    assert_eq!(agent_input_control(held.as_ref(), &codex, T1), Some(control(Agent, Some(codex), T1)));
    assert_eq!(agent_input_control(Some(&control(User, Some(claude.clone()), T0)), &claude, T1), None);
}

/// take over remembers the agent; give back returns to it (clears without one); null clears
#[test]
fn take_over_remembers_the_agent_and_give_back_returns_to_it() {
    let claude = chat("t1", "Claude");
    let agent = control(Agent, Some(claude.clone()), T0);
    let user = requested_control(Some(&agent), Some(User), T1);
    assert_eq!(user, Some(control(User, Some(claude.clone()), T1)));
    let user = user.as_ref();
    assert_eq!(requested_control(user, Some(User), T0).as_ref(), user, "taking over twice changes nothing");
    assert_eq!(requested_control(user, Some(Agent), T0), Some(control(Agent, Some(claude), T0)));
    assert_eq!(requested_control(Some(&control(User, None, T0)), Some(Agent), T1), None, "no agent to give it back to");
    assert_eq!(requested_control(Some(&agent), Some(Agent), T1), Some(agent));
    assert_eq!(requested_control(user, None, T1), None);
    assert_eq!(requested_control(None, Some(User), T1), Some(control(User, None, T1)));
}
