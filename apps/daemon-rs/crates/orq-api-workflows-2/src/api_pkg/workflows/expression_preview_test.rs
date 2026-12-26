use super::super::types::workflow_routes;
use super::*;
use serde_json::json;

/// "reads every field and ignores unknown keys"
#[test]
fn reads_every_field_and_ignores_unknown_keys() {
    assert_eq!(
        parse_expression_preview_request(
            &json!({ "templates": ["{{ input }}", "x"], "node": "Claude", "runId": "run-1", "usePinned": true, "mode": "value", "extra": 1 })
        ),
        Ok(PreviewWorkflowExpressionRequest {
            templates: vec!["{{ input }}".into(), "x".into()],
            node: Some("Claude".into()),
            run_id: Some("run-1".into()),
            use_pinned: Some(true),
            mode: Some(ExpressionPreviewMode::Value),
        })
    );
    assert_eq!(
        parse_expression_preview_request(&json!({ "templates": [""] })),
        Ok(PreviewWorkflowExpressionRequest { templates: vec!["".into()], ..Default::default() })
    );
}

/// "refuses a body without templates, too many, or a non-text one"
#[test]
fn refuses_a_body_without_templates_too_many_or_a_non_text_one() {
    for body in [json!(null), json!([]), json!("x"), json!({}), json!({ "templates": [] }), json!({ "templates": "{{ input }}" })] {
        assert!(parse_expression_preview_request(&body).is_err(), "{body}");
    }
    assert!(parse_expression_preview_request(&json!({ "templates": vec!["x"; 21] })).is_err());
    let typed = parse_expression_preview_request(&json!({ "templates": ["ok", 3] }));
    assert!(typed.unwrap_err().contains("templates[1]"));
}

/// "refuses a template the renderer would not parse (past MAX_TEMPLATE_LENGTH)"
#[test]
fn refuses_a_template_the_renderer_would_not_parse() {
    let limit = 1024 * 1024;
    let parsed = parse_expression_preview_request(&json!({ "templates": ["x".repeat(limit + 1)] }));
    assert!(parsed.unwrap_err().contains("templates[0]"));
    assert!(parse_expression_preview_request(&json!({ "templates": ["x".repeat(limit)] })).is_ok());
}

/// "refuses malformed optional fields"
#[test]
fn refuses_malformed_optional_fields() {
    for (key, value) in
        [("node", json!("")), ("node", json!(3)), ("runId", json!("")), ("usePinned", json!("yes")), ("mode", json!("raw"))]
    {
        assert!(parse_expression_preview_request(&json!({ "templates": ["x"], key: value })).is_err(), "{key}: {value}");
    }
}

/// "has a route under the workflow"
#[test]
fn has_a_route_under_the_workflow() {
    assert_eq!(workflow_routes::expression_preview("a b"), "/api/workflows/a%20b/expression-preview");
}
