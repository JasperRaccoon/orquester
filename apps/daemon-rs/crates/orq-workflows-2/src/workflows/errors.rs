//! Port of apps/daemon/src/workflows/errors.ts
//!
//! The one error type every workflow route answers with (spec §8.1). A [`WorkflowError`] carries its HTTP status, a stable machine
//! code and a message for people; `INVALID_WORKFLOW` also carries the validation problems. Anything else a route fails with is a 500
//! with a generic message, never the error's text, which could quote a value the daemon holds (a secret, a path outside the sandbox).
use orq_api_5::api_pkg::{WorkflowErrorBody, WorkflowErrorCode, WorkflowErrorDetail, WorkflowProblem};
use rt::json::{self, Map, Value};
use rt::{ErrorClass, str16};
use std::borrow::Cow;

/// 400, 403, 404, 409, 413, 500 or 503.
pub type WorkflowErrorStatus = i64;

/// A refusal of a workflow route.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowError {
    pub status: WorkflowErrorStatus,
    pub code: WorkflowErrorCode,
    pub message: String,
    pub problems: Option<Vec<WorkflowProblem>>,
    /// The op (patch) or entry (create: nodes, then edges) a refusal names.
    pub op_index: Option<usize>,
}
impl WorkflowError {
    /// `new WorkflowError(status, code, message)`; the rest with `WorkflowError { problems: Some(…), ..WorkflowError::new(…) }`.
    pub fn new(status: WorkflowErrorStatus, code: WorkflowErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into(), problems: None, op_index: None }
    }
    /// The answer's body.
    pub fn body(&self) -> WorkflowErrorBody {
        let error = WorkflowErrorDetail {
            code: self.code,
            message: self.message.clone(),
            problems: self.problems.clone(),
            op_index: self.op_index,
            input_errors: None,
        };
        WorkflowErrorBody { error }
    }
}
impl ErrorClass for WorkflowError {
    fn name(&self) -> Cow<'static, str> {
        "WorkflowError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("status".to_owned(), self.status.into())]);
        if let Some(problems) = &self.problems {
            props.insert("problems".into(), json::to_value(problems));
        }
        if let Some(op_index) = self.op_index {
            props.insert("opIndex".into(), op_index.into());
        }
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "problems", "opIndex", "name"]
    }
}

/// A user-supplied string quoted in an error message, bounded to 120 UTF-16 units.
pub fn excerpt(value: &str) -> String {
    excerpt_max(value, 120)
}

/// `excerpt(value, max)`.
pub fn excerpt_max(value: &str, max: usize) -> String {
    if str16::len(value) > max { format!("{}…", str16::slice(value, 0, max as i64)) } else { value.to_owned() }
}

/// 404 `WORKFLOW_NOT_FOUND`.
pub fn workflow_not_found(id: &str) -> WorkflowError {
    WorkflowError::new(404, WorkflowErrorCode::WorkflowNotFound, format!("No workflow with id {}.", excerpt(id)))
}

/// 404 `RUN_NOT_FOUND`.
pub fn run_not_found(run_id: &str) -> WorkflowError {
    WorkflowError::new(404, WorkflowErrorCode::RunNotFound, format!("No workflow run with id {}.", excerpt(run_id)))
}

/// 404 `NODE_NOT_FOUND`.
pub fn node_not_found(node_id: &str) -> WorkflowError {
    WorkflowError::new(404, WorkflowErrorCode::NodeNotFound, format!("No block with id {}.", excerpt(node_id)))
}

/// 400 `INVALID_REQUEST`.
pub fn invalid_request(message: impl Into<String>) -> WorkflowError {
    WorkflowError::new(400, WorkflowErrorCode::InvalidRequest, message)
}

/// 503 `ENGINE_UNAVAILABLE`.
pub fn engine_unavailable() -> WorkflowError {
    WorkflowError::new(503, WorkflowErrorCode::EngineUnavailable, "The workflow engine is not running yet; try again in a moment.")
}
