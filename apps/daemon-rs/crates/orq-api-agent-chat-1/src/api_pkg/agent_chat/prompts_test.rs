//! Port of packages/api/src/agent-chat/prompts.test.ts
use super::recallable_prompt_text;

fn recalled(text: &str, expected: Option<&str>) {
    assert_eq!(recallable_prompt_text(text).as_deref(), expected, "{text:?}");
}

/// keeps what the user typed, trimmed
#[test]
fn keeps_what_the_user_typed_trimmed() {
    recalled("  fix the login bug \n", Some("fix the login bug"));
}

/// drops the rows a provider's transcript wrote itself
#[test]
fn drops_the_rows_a_providers_transcript_wrote_itself() {
    for text in [
        "<command-name>/clear</command-name>",
        "  <task-notification>done</task-notification>",
        "<local-command-stdout>ok</local-command-stdout>",
        "<system-reminder>x</system-reminder>",
        "<local-command-caveat>y</local-command-caveat>",
    ] {
        recalled(text, None);
    }
}

/// drops the verbatim /compact and the plan's Implement prompt
#[test]
fn drops_the_verbatim_compact_and_the_plans_implement_prompt() {
    recalled(" /COMPACT ", None);
    recalled("PLEASE IMPLEMENT THIS PLAN:\n# Plan\n- a", None);
}

/// removes image placeholders with the space before them
#[test]
fn removes_image_placeholders_with_the_space_before_them() {
    recalled("this one [Image #1] and [Image #2] too", Some("this one and too"));
    recalled("[Image #1] explain", Some("explain"));
}

/// drops a message that was only images or whitespace
#[test]
fn drops_a_message_that_was_only_images_or_whitespace() {
    recalled("[Image #1] [Image #2]", None);
    recalled("   ", None);
}

/// keeps a slash command the user typed
#[test]
fn keeps_a_slash_command_the_user_typed() {
    recalled("/goal pause", Some("/goal pause"));
}
