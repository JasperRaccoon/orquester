//! Port of apps/daemon/src/agent-host/adapters/grok/questions.test.ts
//!
//! `_x.ai/ask_user_question` answer mapping, against the shape recorded in `07b-ask-user-question.ndjson`.
use super::*;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::XaiAskUserQuestionOption;
use serde_json::json;

const TEXT: &str = "Should the new file be named alpha.txt or beta.txt?";

/// Verbatim from the capture: note the question carries no `id`.
fn real() -> XaiAskUserQuestionParams {
    json::from_value(json!({
        "sessionId": "01a0c1ff-cb2c-7322-9c33-ebbc9dad9133",
        "toolCallId": "call-cc7ef02f-0141-40ad-824f-75c0e97f820d-0",
        "questions": [{
            "question": TEXT,
            "options": [
                { "label": "alpha.txt", "description": "Create the new file as alpha.txt" },
                { "label": "beta.txt", "description": "Create the new file as beta.txt" }
            ],
            "multiSelect": null
        }],
        "mode": "default"
    }))
    .unwrap()
}

fn respond(params: &XaiAskUserQuestionParams, answers: Value) -> XaiAnswerEnvelope {
    answers_to_xai_response(params, answers.as_object().unwrap())
}

fn answers(labels: &[&str]) -> IndexMap<String, Vec<String>> {
    IndexMap::from([(TEXT.to_owned(), labels.iter().map(|label| (*label).to_owned()).collect())])
}

fn annotation(response: &XaiAnswerEnvelope) -> Option<XaiAnswerAnnotation> {
    response.annotations.as_ref()?.get(TEXT).cloned()
}

/// the envelope is keyed by question TEXT — the only key that can work here
#[test]
fn the_envelope_is_keyed_by_question_text() {
    let response = json::to_value(&respond(&real(), json!({ (TEXT): "alpha.txt" })));
    assert_eq!(response, json!({ "outcome": "accepted", "answers": { (TEXT): ["alpha.txt"] } }));
}

/// an array of answers is accepted, trimmed, and blanks dropped
#[test]
fn an_array_of_answers_is_trimmed_and_blanks_dropped() {
    let response = json::to_value(&respond(&real(), json!({ (TEXT): [" alpha.txt ", "", "beta.txt"] })));
    assert_eq!(response, json!({ "outcome": "accepted", "answers": { (TEXT): ["alpha.txt", "beta.txt"] } }));
}

/// an option whose label has surrounding whitespace is still the user's pick
#[test]
fn an_option_with_a_padded_label_is_still_the_users_pick() {
    let mut params = real();
    params.questions[0].options =
        vec![XaiAskUserQuestionOption { label: "alpha.txt ".into(), preview: Some("creates alpha".into()), ..Default::default() }];
    let response = respond(&params, json!({ (TEXT): "alpha.txt " }));
    assert_eq!(response.answers, answers(&["alpha.txt "]));
    assert_eq!(annotation(&response), Some(XaiAnswerAnnotation { notes: None, preview: Some("creates alpha".into()) }));
}

/// free text that matches no option becomes `Other` plus a note
#[test]
fn free_text_becomes_other_plus_a_note() {
    let response = respond(&real(), json!({ (TEXT): "gamma.txt" }));
    assert_eq!(response.answers, answers(&["Other"]));
    assert_eq!(annotation(&response), Some(XaiAnswerAnnotation { notes: Some("gamma.txt".into()), preview: None }));
}

/// a mix of a known label and free text keeps the label and notes the text
#[test]
fn a_mix_keeps_the_label_and_notes_the_text() {
    let response = respond(&real(), json!({ (TEXT): ["alpha.txt", "or maybe gamma"] }));
    assert_eq!(response.answers, answers(&["alpha.txt"]));
    assert_eq!(annotation(&response).unwrap().notes.as_deref(), Some("or maybe gamma"));
}

/// an unanswered question is dropped from the envelope
#[test]
fn an_unanswered_question_is_dropped() {
    assert_eq!(json::to_value(&respond(&real(), json!({}))), json!({ "outcome": "accepted", "answers": {} }));
    assert!(respond(&real(), json!({ (TEXT): "   " })).answers.is_empty());
}

/// an explicit question id is honoured, and the text still works as a fallback
#[test]
fn an_explicit_question_id_is_honoured() {
    let mut with_id = real();
    with_id.questions[0].id = Some("q1".into());
    assert_eq!(respond(&with_id, json!({ "q1": "beta.txt" })).answers, answers(&["beta.txt"]));
    assert_eq!(respond(&with_id, json!({ (TEXT): "beta.txt" })).answers, answers(&["beta.txt"]));
}

/// a preview rides as an annotation on a single-select question only
#[test]
fn a_preview_rides_on_a_single_select_question_only() {
    let mut params = real();
    params.questions[0].options =
        vec![XaiAskUserQuestionOption { label: "alpha.txt".into(), preview: Some("creates alpha".into()), ..Default::default() }];
    let answer = json!({ (TEXT): "alpha.txt" });
    assert_eq!(annotation(&respond(&params, answer.clone())).unwrap().preview.as_deref(), Some("creates alpha"));

    params.questions[0].multi_select = Some(Some(true));
    assert_eq!(respond(&params, answer).annotations, None);
}

/// a question that came without its list, or with odd options, is still answered
#[test]
fn an_odd_question_is_still_answered() {
    let read = |params: Value| json::from_ref::<XaiAskUserQuestionParams>(&params).unwrap();
    assert_eq!(json::to_value(&respond(&read(json!({})), json!({ (TEXT): "x" }))), json!({ "outcome": "accepted", "answers": {} }));
    let odd = read(json!({ "questions": [null, { "question": TEXT, "options": [3, { "label": "alpha.txt", "preview": 4 }] }] }));
    let expected = json!({ "outcome": "accepted", "answers": { (TEXT): ["alpha.txt"] } });
    assert_eq!(json::to_value(&respond(&odd, json!({ (TEXT): "alpha.txt" }))), expected);
}
