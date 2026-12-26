//! Port of apps/daemon/src/agent-host/orchestration/continuation-prompt.test.ts
//!
//! The continue prompts the host sends on its own (spec 2026-11-01 R8), through the builder's export: what each variant tells the agent,
//! the cap on the stopped list, and the recogniser old logs and new texts both pass (R10).
use super::*;
use crate::agent_host::orchestration::pending_wake::{is_host_restart_prompt, wake_prompt};
use orq_api_agent_chat_13::api_pkg::agent_chat::{PendingWake, PendingWakeTask, USAGE_LIMIT_CONTINUE_MESSAGE};

fn subagent(name: &str) -> ContinuationStoppedWork {
    ContinuationStoppedWork { name: name.to_owned(), kind: ContinuationStoppedWorkKind::Subagent, origin: rt::Origin::new() }
}

fn background(name: &str) -> ContinuationStoppedWork {
    ContinuationStoppedWork { name: name.to_owned(), kind: ContinuationStoppedWorkKind::Background, origin: rt::Origin::new() }
}

fn restart(stopped: &[ContinuationStoppedWork]) -> ContinuationPromptInput<'_> {
    ContinuationPromptInput::new(ContinuationCause::Restart, stopped)
}

/// "a cut turn: names what the restart stopped and asks to relaunch what is still needed"
#[rt::test]
async fn a_cut_turn_names_what_the_restart_stopped() {
    let stopped = [subagent("S34: shrink shipped player size"), background("Wait for F check completion")];
    assert_eq!(
        continuation_prompt(restart(&stopped)),
        r#"Orquester restarted while you were working, so your last turn was cut short. Continue where you left off. The restart stopped these subagents and background commands: "S34: shrink shipped player size" (subagent), "Wait for F check completion" (background command). Relaunch the subagents whose results you still need, with the same instructions, and restart the background commands you still need. Do not wait for the old ones: they will not report back. A command or action that was in progress may or may not have taken effect: check before repeating anything that changes state."#
    );
}

/// "names at most 12 items and counts the rest, the unrecorded ones included"
#[rt::test]
async fn names_at_most_12_items_and_counts_the_rest() {
    let stopped: Vec<_> = (1..=15).map(|index| subagent(&format!("agent {index}"))).collect();
    let text = continuation_prompt(ContinuationPromptInput { more_stopped: 2, ..restart(&stopped) });
    assert!(text.contains(r#""agent 12" (subagent), and 5 more."#), "{text}");
    assert!(!text.contains("agent 13"), "{text}");
}

/// "a revival says no turn was cut, but the subagents were running"
#[rt::test]
async fn a_revival_says_no_turn_was_cut() {
    let text = continuation_prompt(ContinuationPromptInput { revival: true, ..restart(&[subagent("Review")]) });
    assert!(text.starts_with("Orquester restarted while your subagents were still running. Continue where you left off."), "{text}");
    assert!(!text.contains("cut short"), "{text}");
}

/// "a crash says the host stopped unexpectedly"
#[rt::test]
async fn a_crash_says_the_host_stopped_unexpectedly() {
    let crash = |stopped| ContinuationPromptInput::new(ContinuationCause::Crash, stopped);
    assert!(continuation_prompt(crash(&[])).starts_with("Orquester stopped unexpectedly while you were working"));
    let revived = continuation_prompt(ContinuationPromptInput { revival: true, ..crash(&[background("dev server")]) });
    assert!(revived.starts_with("Orquester stopped unexpectedly while your background commands were still running."), "{revived}");
}

/// "nothing stopped: the short generic line, no list"
#[rt::test]
async fn nothing_stopped_gives_the_generic_line() {
    let text = continuation_prompt(restart(&[]));
    assert!(text.contains("If you had subagents running, relaunch any whose results you still need."), "{text}");
    assert!(!text.contains("The restart stopped these"), "{text}");
}

/// "a cancelled request adds the sentence that says to ask again"
#[rt::test]
async fn a_cancelled_request_says_to_ask_again() {
    let text = continuation_prompt(ContinuationPromptInput { request_cancelled: true, ..restart(&[]) });
    assert!(text.contains("was cancelled by the restart: ask again if the action is still needed."), "{text}");
    assert!(!continuation_prompt(restart(&[])).contains("cancelled"));
}

/// "a wake's part starts at the continuation sentence: the wake prompt says what finished"
#[rt::test]
async fn a_wakes_part_starts_at_the_continuation_sentence() {
    let text = continuation_prompt(ContinuationPromptInput::new(ContinuationCause::Wake, &[background("tests")]));
    assert!(text.starts_with(&format!(r#"{CONTINUATION_PROMPT} The restart stopped these background commands: "tests""#)), "{text}");
}

/// "every built prompt, and the literal older hosts sent"
#[rt::test]
async fn recognises_every_built_prompt_and_the_old_literal() {
    assert!(is_continuation_prompt(CONTINUATION_PROMPT), "old logs hold the bare literal");
    let (agent, command) = ([subagent("a")], [background("b")]);
    let crash = ContinuationPromptInput { request_cancelled: true, ..ContinuationPromptInput::new(ContinuationCause::Crash, &agent) };
    let revival = ContinuationPromptInput { revival: true, ..restart(&command) };
    for text in [restart(&[]), crash, revival].map(continuation_prompt) {
        assert!(is_continuation_prompt(&format!("\n{text}  ")), "{text}");
        assert!(is_host_restart_prompt(&text), "{text}");
    }
}

/// "a wake prompt of this build and of an older one, and the daemon's usage-limit continue"
#[rt::test]
async fn recognises_wake_prompts_and_the_usage_limit_continue() {
    let task = PendingWakeTask { task_id: "t1".into(), status: "completed".into(), completed_at: "x".into(), ..Default::default() };
    let wake = PendingWake { since: "x".into(), tasks: vec![task], ..Default::default() };
    let built = wake_prompt(&wake, &[]);
    assert!(is_host_restart_prompt(&built));
    let older_wake = format!("{}\n\n{CONTINUATION_PROMPT}", built.split("\n\n").next().unwrap());
    assert!(is_host_restart_prompt(&older_wake));
    assert!(is_host_restart_prompt(USAGE_LIMIT_CONTINUE_MESSAGE));
}

/// "never a message the user wrote around it"
#[rt::test]
async fn never_a_message_the_user_wrote_around_it() {
    let built = continuation_prompt(restart(&[]));
    assert!(!is_continuation_prompt(&format!("{CONTINUATION_PROMPT} Then push.")));
    assert!(!is_continuation_prompt(&format!("Please. {built}")));
    assert!(!is_host_restart_prompt("Orquester restarted while you were working, so check the logs."));
}
