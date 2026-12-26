//! Port of the AskUserQuestion suites of apps/daemon/src/agent-host/adapters/claude/skills.test.ts. Its other suites test `skills.ts` and
//! `skill-dispatch.ts`, and are in `orq-adapter-claude-1`.
use super::*;
use rt::json;
use serde_json::json;

fn doc(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}
fn reply_value(input: &Map<String, Value>, answers: Value) -> Value {
    json::to_value(&build_ask_user_question_reply(input, &doc(answers)))
}

// --- claude AskUserQuestion: the id is the question text ---

fn file_choice() -> Map<String, Value> {
    doc(json!({
        "questions": [{
            "question": "Which file should I read?",
            "header": "File choice",
            "options": [{ "label": "a.txt", "description": "Read a.txt" }, { "label": "b.txt", "description": "Read b.txt" }],
            "multiSelect": false,
        }],
    }))
}

/// keys every question on its exact text
#[test]
fn keys_every_question_on_its_exact_text() {
    let parsed = parse_ask_user_question_input(&file_choice());
    assert_eq!(parsed.questions.len(), 1);
    assert_eq!(parsed.questions[0].id, "Which file should I read?");
    assert_eq!(parsed.questions[0].header, "File choice");
    assert_eq!(parsed.questions[0].multi_select, Some(false));
    assert_eq!(parsed.duplicate_question_text, None);
}

/// never trims or normalises the id
#[test]
fn never_trims_or_normalises_the_id() {
    let parsed = parse_ask_user_question_input(&doc(json!({ "questions": [{ "question": "  spaced?  ", "options": [] }] })));
    assert_eq!(parsed.questions[0].id, "  spaced?  ");
}

/// reports two questions with identical text rather than answering one
#[test]
fn reports_two_questions_with_identical_text() {
    let same = json!({ "question": "Same?", "options": [] });
    let parsed = parse_ask_user_question_input(&doc(json!({ "questions": [same, same] })));
    assert_eq!(parsed.duplicate_question_text.as_deref(), Some("Same?"));
}

/// builds the reply shape the SDK looks up by text
#[test]
fn builds_the_reply_shape_the_sdk_looks_up_by_text() {
    let input = file_choice();
    let reply = reply_value(&input, json!({ "Which file should I read?": "a.txt" }));
    // No `annotations` key: no option had a preview, so there is nothing to annotate.
    assert_eq!(reply, json!({ "questions": input["questions"], "answers": { "Which file should I read?": "a.txt" } }));
}

// --- claude AskUserQuestion: option previews (SDK 0.3.278 `preview`, `annotations`) ---

const SIDEBAR: &str = "┌──┬──────┐\n│ ▤│ main │\n└──┴──────┘";
const TOP_BAR: &str = "┌─────────┐\n│ ▤ ▤ ▤   │\n└─────────┘";

/// The SDK's own shape: `preview` on an option, single-select only.
fn layouts() -> Map<String, Value> {
    doc(json!({
        "questions": [
            {
                "question": "Which layout?",
                "header": "Layout",
                "options": [
                    { "label": "Sidebar (Recommended)", "description": "Nav on the left", "preview": SIDEBAR },
                    { "label": "Top bar", "description": "Nav on top", "preview": TOP_BAR },
                    { "label": "None", "description": "No navigation" },
                ],
                "multiSelect": false,
            },
            {
                "question": "Which features?",
                "header": "Features",
                "options": [
                    { "label": "Search", "description": "", "preview": "[ search… ]" },
                    { "label": "Export", "description": "" },
                ],
                "multiSelect": true,
            },
        ],
    }))
}

/// carries an option's preview, tagged with the format the session asked for
#[test]
fn carries_an_options_preview_tagged_with_its_format() {
    let parsed = parse_ask_user_question_input(&layouts());
    let [sidebar, top, none] = parsed.questions[0].options.as_slice() else { panic!("three options") };
    assert_eq!(
        json::to_value(sidebar),
        json!({
            "label": "Sidebar (Recommended)", "description": "Nav on the left", "preview": SIDEBAR,
            "previewFormat": CLAUDE_QUESTION_PREVIEW_FORMAT,
        })
    );
    assert_eq!(CLAUDE_QUESTION_PREVIEW_FORMAT.as_str(), "markdown");
    assert_eq!(top.preview.as_deref(), Some(TOP_BAR));
    assert_eq!(json::to_value(none), json!({ "label": "None", "description": "No navigation" }), "no preview, no format");
}

/// drops a preview of any other shape, and an empty one, but keeps the option
#[test]
fn drops_a_preview_of_any_other_shape_but_keeps_the_option() {
    let parsed = parse_ask_user_question_input(&doc(json!({
        "questions": [{
            "question": "Pick?",
            "options": [
                { "label": "A", "description": "", "preview": { "html": "<b>A</b>" } },
                { "label": "B", "description": "", "preview": "" },
                { "label": "C", "description": "", "preview": 3 },
            ],
        }],
    })));
    assert_eq!(
        json::to_value(&parsed.questions[0].options),
        json!([{ "label": "A", "description": "" }, { "label": "B", "description": "" }, { "label": "C", "description": "" }])
    );
}

/// sends the chosen option's preview back as `annotations`, keyed by question text
#[test]
fn sends_the_chosen_options_preview_back_as_annotations() {
    let input = layouts();
    let answers = json!({ "Which layout?": "Sidebar (Recommended)", "Which features?": ["Search"] });
    // Single-select only: the tool supports previews on single-select questions alone. The original questions ride back untouched.
    assert_eq!(
        reply_value(&input, answers.clone()),
        json!({ "questions": input["questions"], "answers": answers, "annotations": { "Which layout?": { "preview": SIDEBAR } } })
    );
}

/// annotates nothing for a typed answer or an option without a preview
#[test]
fn annotates_nothing_for_a_typed_answer_or_an_option_without_a_preview() {
    for answers in [json!({ "Which layout?": "Something else" }), json!({ "Which layout?": "None" }), json!({})] {
        assert_eq!(reply_value(&layouts(), answers.clone()).get("annotations"), None, "{answers}");
    }
}

// --- Not in skills.test.ts: odd input, the answers read off the TS module ---

/// An entry of any shape is a question, a stand-in id can collide with a real text, and the first collision is the one reported.
#[test]
fn reads_odd_questions_field_by_field() {
    let parsed = parse_ask_user_question_input(&doc(json!({ "questions": [
        null,
        { "question": "q-0", "options": [1, [], { "label": 3, "value": "v" }], "multiSelect": "x", "allowCustomAnswer": true },
        { "question": "D" },
        { "question": "D" },
    ] })));
    assert_eq!(
        json::to_value(&parsed.questions),
        json!([
            { "id": "q-0", "header": "Question 1", "question": "", "options": [] },
            {
                "id": "q-0", "header": "Question 2", "question": "q-0", "allowCustomAnswer": true,
                "options": [{ "label": "", "description": "" }, { "label": "", "description": "", "value": "v" }],
            },
            { "id": "D", "header": "Question 3", "question": "D", "options": [] },
            { "id": "D", "header": "Question 4", "question": "D", "options": [] },
        ])
    );
    assert_eq!(parsed.duplicate_question_text.as_deref(), Some("q-0"));
    assert_eq!(parse_ask_user_question_input(&doc(json!({ "questions": "x" }))), AskUserQuestionParse::default());
}

/// No `questions` in, none out; of two options with the chosen label, the one with a preview gives it.
#[test]
fn replies_to_odd_input_as_ts_does() {
    assert_eq!(json::stringify(&reply_value(&Map::new(), json!({ "a": 1 }))), r#"{"answers":{"a":1}}"#);
    let input = doc(json!({ "questions": [
        { "question": "q", "options": [{ "label": "a", "preview": "" }, { "label": "a", "preview": "P" }] },
    ] }));
    assert_eq!(reply_value(&input, json!({ "q": "a" }))["annotations"], json!({ "q": { "preview": "P" } }));
}
