//! Port of packages/api/src/workflows/expression-preview.ts
//!
//! Automated workflows: the expression preview's request contract (`POST …/expression-preview`). Pure: the daemon route and its
//! callers share one reading of the body, so a refusal names the same field wherever it is judged.
use orq_api_workflows_1::api_pkg::workflows::expressions::MAX_TEMPLATE_LENGTH;
use serde_json::Value;

use super::types::PreviewWorkflowExpressionRequest;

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
    todo!()
}
