//! Port of packages/api/src/workflows/expression-preview.ts
//!
//! Automated workflows: the expression preview's request contract (`POST …/expression-preview`). Pure: the daemon route and its
//! callers share one reading of the body, so a refusal names the same field wherever it is judged.
use orq_api_workflows_1::api_pkg::workflows::expressions::MAX_TEMPLATE_LENGTH;
use rt::{json, str16};
use serde_json::Value;

use super::types::{ExpressionPreviewMode, PreviewWorkflowExpressionRequest};

/// The shape of [`EXPRESSION_PREVIEW_LIMITS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpressionPreviewLimits {
    /// Templates per request.
    pub max_templates: usize,
    /// A template longer than this (UTF-16 units) is refused: the renderer would not read its expressions either.
    pub max_template_length: usize,
    /// A rendered text (or a value's JSON) is cut past this many UTF-8 bytes.
    pub max_rendered_bytes: usize,
}

pub const EXPRESSION_PREVIEW_LIMITS: ExpressionPreviewLimits =
    ExpressionPreviewLimits { max_templates: 20, max_template_length: MAX_TEMPLATE_LENGTH, max_rendered_bytes: 256 * 1024 };

/// TS's `{ ok: true, request } | { ok: false, error }`: `Err` is the message that names the odd field.
pub type ExpressionPreviewRequestParse = Result<PreviewWorkflowExpressionRequest, String>;

/// Read a preview request body (no body: `Value::Null`); unknown keys are ignored (a newer client may send more).
pub fn parse_expression_preview_request(body: &Value) -> ExpressionPreviewRequestParse {
    let Some(body) = json::record(Some(body)) else {
        return Err("The body must be {templates, node?, runId?, usePinned?, mode?}.".into());
    };
    let ExpressionPreviewLimits { max_templates, max_template_length, .. } = EXPRESSION_PREVIEW_LIMITS;
    let templates = match body.get("templates") {
        Some(Value::Array(templates)) if !templates.is_empty() => templates,
        _ => return Err("templates must be a list of 1 to 20 texts.".into()),
    };
    if templates.len() > max_templates {
        return Err(format!("templates holds {} texts; at most {max_templates} are previewed at once.", templates.len()));
    }
    let mut texts = Vec::with_capacity(templates.len());
    for (index, template) in templates.iter().enumerate() {
        let Value::String(template) = template else { return Err(format!("templates[{index}] must be a text.")) };
        if str16::len(template) > max_template_length {
            return Err(format!(
                "templates[{index}] is longer than {max_template_length} characters; its {{{{ … }}}} expressions would not be read."
            ));
        }
        texts.push(template.clone());
    }
    let text = |key: &str, error: &str| match body.get(key) {
        None => Ok(None),
        Some(Value::String(text)) if !text.is_empty() => Ok(Some(text.clone())),
        Some(_) => Err(error.to_owned()),
    };
    Ok(PreviewWorkflowExpressionRequest {
        templates: texts,
        node: text("node", "node must be a block id or name.")?,
        run_id: text("runId", "runId must be a run id.")?,
        use_pinned: match body.get("usePinned") {
            None => None,
            Some(Value::Bool(use_pinned)) => Some(*use_pinned),
            Some(_) => return Err("usePinned must be true or false.".into()),
        },
        mode: match body.get("mode") {
            None => None,
            Some(Value::String(mode)) if mode == "text" => Some(ExpressionPreviewMode::Text),
            Some(Value::String(mode)) if mode == "value" => Some(ExpressionPreviewMode::Value),
            Some(_) => return Err(r#"mode must be "text" or "value"."#.into()),
        },
    })
}

#[cfg(test)]
#[path = "expression_preview_test.rs"]
mod expression_preview_test;
