//! Port of packages/api/src/saved-prompts.test.ts
use super::PromptVariableName::{Branch, ChangedFiles, Date, Diff, Project};
use super::*;

fn render(body: &str, values: &[(PromptVariableName, &str)]) -> String {
    render_prompt_template(body, &values.iter().map(|(name, value)| (*name, value.to_string())).collect())
}

/// prompt variables: lists the known variables a body uses, once each, in first-use order
#[test]
fn lists_the_known_variables_once_each_in_first_use_order() {
    assert_eq!(prompt_variables_used("Review {branch} in {project}; {branch} again, {issue}, {{diff}}"), [Branch, Project]);
    assert_eq!(prompt_variables_used("no variables here"), []);
}

/// prompt variables: renders known variables and leaves everything else as written
#[test]
fn renders_known_variables_and_leaves_everything_else() {
    let text = render("On {branch} of {project}: {issue} ${x} { a: 1 } {model}", &[(Branch, "main"), (Project, "orquester")]);
    // `{issue}` is unknown, `{model}` has no value supplied, code braces are code.
    assert_eq!(text, "On main of orquester: {issue} ${x} { a: 1 } {model}");
}

/// prompt variables: renders an escaped known name as its literal text
#[test]
fn renders_an_escaped_known_name_as_its_literal_text() {
    assert_eq!(render("Write {{branch}} here", &[(Branch, "main")]), "Write {branch} here");
    // An escaped unknown name is not an escape at all.
    assert_eq!(render("{{issue}}", &[]), "{{issue}}");
}

/// prompt variables: substitutes a value verbatim, even one that looks like a variable
#[test]
fn substitutes_a_value_verbatim() {
    assert_eq!(render("{diff}", &[(Diff, "+{project}\n")]), "+{project}\n");
}

/// prompt variables: substitutes an empty value
#[test]
fn substitutes_an_empty_value() {
    assert_eq!(render("[{changedFiles}]", &[(ChangedFiles, "")]), "[]");
}

/// escapePromptVariables: keeps a sent prompt literal through a save and a render
#[test]
fn keeps_a_sent_prompt_literal_through_a_save_and_a_render() {
    let sent = "On {date}, check {branch} and {{diff}}; ${x} { a: 1 } {issue}";
    let saved = escape_prompt_variables(sent);
    assert_eq!(saved, "On {{date}}, check {{branch}} and {{{diff}}}; ${x} { a: 1 } {issue}");
    assert_eq!(prompt_variables_used(&saved).len(), 0, "nothing in it is a live variable");
    assert_eq!(render(&saved, &[(Date, "2026-09-27"), (Branch, "main"), (Diff, "x")]), sent);
}
