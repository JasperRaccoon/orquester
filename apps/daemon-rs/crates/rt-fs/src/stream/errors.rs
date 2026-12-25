//! The errors `node:stream` makes.
use rt_core::Error;

pub(crate) fn premature_close() -> Error {
    Error::node("Error", "ERR_STREAM_PREMATURE_CLOSE", "Premature close")
}
pub(crate) fn destroyed(call: &str) -> Error {
    Error::node("Error", "ERR_STREAM_DESTROYED", format!("Cannot call {call} after a stream was destroyed"))
}
pub(crate) fn already_finished(call: &str) -> Error {
    Error::node("Error", "ERR_STREAM_ALREADY_FINISHED", format!("Cannot call {call} after a stream was finished"))
}
pub(crate) fn write_after_end() -> Error {
    Error::node("Error", "ERR_STREAM_WRITE_AFTER_END", "write after end")
}
pub(crate) fn push_after_eof() -> Error {
    Error::node("Error", "ERR_STREAM_PUSH_AFTER_EOF", "stream.push() after EOF")
}
pub(crate) fn unshift_after_end() -> Error {
    Error::node("Error", "ERR_STREAM_UNSHIFT_AFTER_END_EVENT", "stream.unshift() after end event")
}
pub(crate) fn unable_to_pipe() -> Error {
    Error::node("Error", "ERR_STREAM_UNABLE_TO_PIPE", "Cannot pipe to a closed or destroyed stream")
}
pub(crate) fn not_implemented(method: &str) -> Error {
    Error::node("Error", "ERR_METHOD_NOT_IMPLEMENTED", format!("The {method} method is not implemented"))
}
pub(crate) fn missing_streams() -> Error {
    Error::node("TypeError", "ERR_MISSING_ARGS", "The \"streams\" argument must be specified")
}
pub(crate) fn not_a_source(class: &str) -> Error {
    Error::node(
        "TypeError",
        "ERR_INVALID_ARG_TYPE",
        format!(
            "The \"val\" argument must be an instance of Readable, Iterable, AsyncIterable, ReadableStream, or TransformStream. Received an instance of {class}"
        ),
    )
}

/// Node's `aggregateTwoErrors`: both, or whichever there is.
pub(crate) fn aggregate(inner: Option<Error>, outer: Option<Error>) -> Option<Error> {
    match (inner, outer) {
        (Some(i), Some(o)) if !i.same(&o) => {
            let mut e = Error::named("AggregateError", o.message());
            if let Some(code) = o.code() {
                e = e.with_code(code);
            }
            Some(e.with_cause(o))
        }
        (i, o) => i.or(o),
    }
}
