//! Port of apps/daemon/src/agent-host/orchestration/slash.test.ts
//!
//! The host-parsed `/goal` (goals §5.1): the table every Codex `/goal …` is decided by before anything is committed. Codex's own TUI grammar
//! (`/goal [<objective>|clear|edit|pause|resume]`, subcommands matched on the WHOLE argument, case-insensitively) plus the two host bounds: an
//! objective of 1 to 4000 characters and no attachments.
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{FileAttachmentRef, ImageAttachmentRef};

type Parsed = Option<Result<HostGoalCommand, String>>;

fn parse(text: &str) -> Parsed {
    parse_host_goal_command(text, &[])
}
fn set(objective: &str) -> Parsed {
    Some(Ok(HostGoalCommand::Set { objective: objective.to_owned() }))
}
fn edit(objective: &str) -> Parsed {
    Some(Ok(HostGoalCommand::Edit { objective: objective.to_owned() }))
}
fn refused(parsed: Parsed) -> bool {
    matches!(parsed, Some(Err(_)))
}

/// "a bare /goal and `status` both ask for the status, in any case"
#[test]
fn a_bare_goal_and_status_ask_for_the_status() {
    for text in ["/goal", "  /goal  ", "/GOAL", "/Goal status", "/goal STATUS", "/goal\tstatus  "] {
        assert_eq!(parse(text), Some(Ok(HostGoalCommand::Status)), "{text:?}");
    }
}

/// "pause, resume and clear match the WHOLE argument, case-insensitively"
#[test]
fn pause_resume_and_clear_match_the_whole_argument() {
    assert_eq!(parse("/goal pause"), Some(Ok(HostGoalCommand::Pause)));
    assert_eq!(parse("/goal Pause"), Some(Ok(HostGoalCommand::Pause)));
    assert_eq!(parse("/goal RESUME"), Some(Ok(HostGoalCommand::Resume)));
    assert_eq!(parse("/goal resume"), Some(Ok(HostGoalCommand::Resume)));
    assert_eq!(parse("/goal clear"), Some(Ok(HostGoalCommand::Clear)));
    assert_eq!(parse("/GOAL  cLeAr  "), Some(Ok(HostGoalCommand::Clear)));
    // An objective that merely STARTS with a subcommand's word is an objective.
    assert_eq!(parse("/goal pause the deploy until Monday"), set("pause the deploy until Monday"));
    assert_eq!(parse("/goal clearer error messages"), set("clearer error messages"));
    assert_eq!(parse("/goal status page for the API"), set("status page for the API"));
}

/// "edit takes an objective, and without one is a usage error"
#[test]
fn edit_takes_an_objective() {
    assert_eq!(parse("/goal edit ship v2 by Friday"), edit("ship v2 by Friday"));
    assert_eq!(parse("/goal EDIT   ship it  "), edit("ship it"));
    assert_eq!(parse("/goal edit\nship it"), edit("ship it"));
    assert!(refused(parse("/goal edit")));
    assert!(refused(parse("/goal Edit   ")));
    // `edit` is a word, not a prefix.
    assert_eq!(parse("/goal editorial pass on the docs"), set("editorial pass on the docs"));
}

/// "anything else sets a goal with that objective — trimmed, otherwise verbatim"
#[test]
fn anything_else_sets_a_goal() {
    assert_eq!(parse("/goal   make the build green  "), set("make the build green"));
    assert_eq!(parse("/GOAL Ship It"), set("Ship It"));
    assert_eq!(parse("/goal\nfix the flaky test\nand keep CI green"), set("fix the flaky test\nand keep CI green"));
}

/// "an objective is 1–4000 characters after trimming"
#[test]
fn an_objective_is_1_to_4000_characters() {
    let exact = "x".repeat(4_000);
    assert_eq!(parse(&format!("/goal {exact}")), set(&exact));
    assert_eq!(parse(&format!("/goal {exact}   ")), set(&exact));
    assert!(refused(parse(&format!("/goal {exact}x"))));
    assert_eq!(parse(&format!("/goal edit {exact}")), edit(&exact));
    assert!(refused(parse(&format!("/goal edit {exact}x"))));
}

/// "counts characters the way Codex does — code points, not UTF-16 units"
#[test]
fn counts_code_points_not_utf16_units() {
    // Codex validates `objective.chars().count() <= 4000`; 4000 astral-plane characters are 8000 UTF-16 units and must still be accepted, or the
    // host would refuse an objective the provider takes.
    let astral = "🎯".repeat(4_000);
    assert_eq!(parse(&format!("/goal {astral}")), set(&astral));
    assert!(refused(parse(&format!("/goal {astral}🎯"))));
}

/// "refuses attachments with every goal command"
#[test]
fn refuses_attachments_with_every_goal_command() {
    let file = [AttachmentRef::File(FileAttachmentRef {
        id: "a1".to_owned(),
        name: "notes.txt".to_owned(),
        size_bytes: 3,
        ..Default::default()
    })];
    let image = [AttachmentRef::Image(ImageAttachmentRef {
        id: "a2".to_owned(),
        name: "shot.png".to_owned(),
        mime_type: "image/png".to_owned(),
        size_bytes: 10,
        ..Default::default()
    })];
    for text in ["/goal", "/goal status", "/goal pause", "/goal ship it", "/goal edit ship it"] {
        assert!(refused(parse_host_goal_command(text, &file)), "{text}");
    }
    assert!(refused(parse_host_goal_command("/goal ship it", &image)));
    // Attachments on anything that is not a goal command are not this parser's business, and an empty list is no attachment at all.
    assert_eq!(parse_host_goal_command("/goals", &file), None);
    assert_eq!(parse_host_goal_command("look at this", &file), None);
    assert_eq!(parse_host_goal_command("/goal ship it", &[]), set("ship it"));
}
