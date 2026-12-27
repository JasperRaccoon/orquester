//! `common/ConsoleMessage.ts`.
use crate::isolated_world::IsolatedWorld;
use crate::value::{JSHandle, text_or_empty};
use serde_json::Value;
use std::rc::Rc;

/// `ConsoleMessageLocation`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsoleMessageLocation {
    pub url: Option<String>,
    /// From 0.
    pub line_number: Option<i64>,
    /// From 0.
    pub column_number: Option<i64>,
}

/// `ConsoleMessage`: what a page logged, or the browser about it (a failed load), which has no arguments.
#[derive(Clone)]
pub struct ConsoleMessage(Rc<Inner>);
struct Inner {
    kind: String,
    text: String,
    args: Vec<JSHandle>,
    locations: Vec<ConsoleMessageLocation>,
}
impl ConsoleMessage {
    /// `new ConsoleMessage(type, text, args, stackTraceLocations)`.
    pub fn new(kind: &str, text: &str, args: Vec<JSHandle>, locations: Vec<ConsoleMessageLocation>) -> Self {
        Self(Rc::new(Inner { kind: level(kind).to_owned(), text: text.to_owned(), args, locations }))
    }
    /// From `Runtime.consoleAPICalled`.
    pub(crate) fn of_event(event: &Value, args: Vec<JSHandle>) -> Self {
        // As `[...].join(" ")` writes them: `null` and `undefined` are empty.
        let text = args.iter().map(|a| Some(a.shown()).filter(|v| !v.is_nullish()).map_or(String::new(), |v| v.to_string()));
        let text = text.collect::<Vec<_>>().join(" ");
        let frames = event.pointer("/stackTrace/callFrames").and_then(Value::as_array);
        Self::new(text_or_empty(event, "type"), &text, args, frames.into_iter().flatten().map(location).collect())
    }
    /// From `Log.entryAdded`.
    pub(crate) fn of_log_entry(entry: &Value) -> Self {
        Self::new(text_or_empty(entry, "level"), text_or_empty(entry, "text"), Vec::new(), vec![location(entry)])
    }
    /// `message.type()`: `log`, `debug`, `info`, `error`, `warn`, `dir`, `table`, `trace`, `assert`, `verbose`…
    pub fn message_type(&self) -> &str {
        &self.0.kind
    }
    /// `message.text()`: the arguments, with a space between them; objects show as `[object Object]`.
    pub fn text(&self) -> &str {
        &self.0.text
    }
    /// `message.args()`.
    pub fn args(&self) -> &[JSHandle] {
        &self.0.args
    }
    /// `message.location()`: where it was logged, all `None` when that is not known.
    pub fn location(&self) -> ConsoleMessageLocation {
        self.0.locations.first().cloned().unwrap_or_default()
    }
    /// `message.stackTrace()`.
    pub fn stack_trace(&self) -> &[ConsoleMessageLocation] {
        &self.0.locations
    }
}
fn level(kind: &str) -> &str {
    if kind == "warning" { "warn" } else { kind }
}
fn location(of: &Value) -> ConsoleMessageLocation {
    let number = |key| of.get(key).and_then(Value::as_i64);
    ConsoleMessageLocation {
        url: of.get("url").and_then(Value::as_str).map(str::to_owned),
        line_number: number("lineNumber"),
        column_number: number("columnNumber"),
    }
}
/// The arguments of a `Runtime.consoleAPICalled`.
pub(crate) fn handles(world: &Rc<IsolatedWorld>, event: &Value) -> Vec<JSHandle> {
    let args = event.get("args").and_then(Value::as_array).into_iter().flatten();
    args.map(|a| JSHandle::new(Some(world.clone()), a.clone())).collect()
}
