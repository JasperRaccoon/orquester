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

/// Not in the TS suite: TS only casts the daemon's prompts, so a missing or odd field costs itself; one that decides who may edit the
/// prompt refuses it instead of reading as "global" or "unused".
#[test]
fn an_odd_prompt_still_reads() {
    use serde_json::json;
    let row = json!({ "id": "p", "body": "b", "tags": ["x", 1], "useCount": "3", "repoKey": null, "pinned": null, "newer": 1,
        "createdBy": { "kind": "robot", "title": 4 }, "usedByWorkflows": [{ "workflowId": "w", "name": null }] });
    let prompt: SavedPrompt = serde_json::from_value(row).unwrap();
    assert_eq!((prompt.title.as_str(), prompt.body.as_str(), prompt.use_count, prompt.pinned), ("", "b", 0, false));
    assert_eq!((&prompt.tags[..], &prompt.repo_key), (&["x".to_owned()][..], &Some(None)));
    assert_eq!(prompt.extra.get("newer"), Some(&json!(1)));
    let by = prompt.created_by.unwrap();
    assert_eq!((by.kind.as_str(), by.title), ("robot", None));
    assert_eq!(prompt.used_by_workflows.unwrap()[0].workflow_id, "w");
    for odd in [json!({ "projectPath": 3 }), json!({ "usedByWorkflows": [3] }), json!({ "usedByWorkflows": "w" })] {
        assert!(serde_json::from_value::<SavedPrompt>(odd.clone()).is_err(), "{odd}");
    }
}

/// Not in the TS suite: a stored record answers with every key it had, `null` and unknown ones included, and is stored back the same.
#[test]
fn a_stored_prompt_keeps_its_keys_both_ways() {
    let text = r#"{"id":"p","title":"t","description":"","body":"b","tags":[],"projectPath":null,"repoKey":null,"pinned":false,"createdAt":"c","updatedAt":"u","lastUsedAt":null,"useCount":2,"createdBy":{"kind":"agent","threadId":"t1","newer":true},"extra":[1]}"#;
    let record: SavedPromptRecord = serde_json::from_str(text).unwrap();
    let prompt = SavedPrompt::from(record);
    assert_eq!(rt::json::stringify(&prompt), text);
    let listed = SavedPrompt { uses_unknown: Some(true), used_by_workflows: Some(vec![]), ..prompt };
    assert!(rt::json::stringify(&listed).ends_with(r#""extra":[1],"usedByWorkflows":[],"usesUnknown":true}"#));
    assert_eq!(rt::json::stringify(&SavedPromptRecord::from(listed)), text);
}
