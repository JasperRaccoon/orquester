//! The package's error classes, mapped from `transcribe_status`.
use crate::types::TranscriptionResult;
use rt_core::{Error, ErrorClass};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::sync::Arc;

/// `TranscribeError` and its subclasses; `error.name()` is the class (`error.constructor.name`).
#[derive(Clone, Debug)]
pub struct TranscribeError {
    /// `"OutputTruncated"`, `"InputTooLong"`, `"Busy"`…, or `"TranscribeError"` for the base class.
    pub class: &'static str,
    pub message: String,
    /// The `transcribe_status` (0 for errors the binding itself raises).
    pub status: i32,
    /// What was recovered before an `Aborted`, `OutputTruncated` or `OutputRepetition`.
    pub partial_result: Option<Arc<TranscriptionResult>>,
}
impl ErrorClass for TranscribeError {
    fn name(&self) -> Cow<'static, str> {
        self.class.into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

pub(crate) const OK: i32 = 0;
pub(crate) const ERR_BACKEND: i32 = 8;
pub(crate) const ERR_ABORTED: i32 = 13;
pub(crate) const ERR_BAD_STRUCT_SIZE: i32 = 14;
pub(crate) const ERR_OUTPUT_TRUNCATED: i32 = 18;
pub(crate) const ERR_OUTPUT_REPETITION: i32 = 19;

/// `new <class>(message)`.
pub(crate) fn error(class: &'static str, message: impl Into<String>) -> Error {
    with_status(class, message, OK, None)
}
pub(crate) fn with_status(class: &'static str, message: impl Into<String>, status: i32, partial_result: Option<Arc<TranscriptionResult>>) -> Error {
    TranscribeError { class, message: message.into(), status, partial_result }.into()
}

/// `STATUS_TO_EXC`.
fn class_of(status: i32) -> &'static str {
    match status {
        1 | 9 => "InvalidArgument",
        2 => "NotImplementedByModel",
        3 => "ModelFileNotFound",
        4..=6 => "ModelLoadError",
        7 => "OutOfMemory",
        8 => "BackendError",
        10..=12 | 15 | 16 => "UnsupportedRequest",
        13 => "Aborted",
        14 => "AbiError",
        17 => "InputTooLong",
        18 => "OutputTruncated",
        19 => "OutputRepetition",
        20 => "UnsupportedRole",
        21 => "InputTooShort",
        _ => "TranscribeError",
    }
}
/// `exceptionForStatus`.
pub(crate) fn for_status(status: i32, status_string: &str, context: &str) -> Error {
    with_status(class_of(status), format!("{context}: {status_string} (status {status})"), status, None)
}
