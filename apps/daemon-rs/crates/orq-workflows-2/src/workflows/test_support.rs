//! What this crate's tests share: a logger that keeps its lines, and the refusal check.
use super::errors::WorkflowError;
use orq_api_5::api_pkg::Workflow;
use orq_config_3::config_pkg::WORKFLOW_RECORD_SCHEMA;
use rt::Result;
use rt::console::Logger;
use rt::json::Value;
use std::cell::RefCell;
use std::fmt::Debug;
use std::rc::Rc;

/// Keeps `warn: …` and `error: …`.
#[derive(Default)]
pub struct Lines(RefCell<Vec<String>>);
impl Lines {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    pub fn all(&self) -> Vec<String> {
        self.0.borrow().clone()
    }
    pub fn text(&self) -> String {
        self.0.borrow().join("\n")
    }
}
impl Logger for Lines {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(format!("warn: {line}"));
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(format!("error: {line}"));
    }
}

#[track_caller]
pub fn rejects<T: Debug>(result: Result<T>, status: i64, code: &str) -> WorkflowError {
    let error = result.expect_err(code);
    let Some(refusal) = error.downcast_ref::<WorkflowError>() else { panic!("expected a WorkflowError, got {error:?}") };
    assert_eq!((refusal.status, refusal.code.as_str()), (status, code), "{}", refusal.message);
    refusal.clone()
}

/// `workflowRecordSchema.parse(record)`.
#[track_caller]
pub fn parse_record(record: &Value) -> Workflow {
    WORKFLOW_RECORD_SCHEMA.parse_as(record).unwrap()
}

/// The names in a directory.
#[track_caller]
pub fn names_in(dir: &str) -> Vec<String> {
    rt::fs::sync::readdir(dir).unwrap()
}
