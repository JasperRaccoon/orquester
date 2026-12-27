//! `api/Dialog.ts`: an `alert`, `confirm`, `prompt` or `beforeunload` of the page, which waits until it is handled.
use crate::connection::CdpCDPSession;
use crate::errors::ensure;
use crate::value::{defined, text_or_empty};
use crate::{Async, fail};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

/// `Dialog`. Nothing closes it but `accept` or `dismiss`.
#[derive(Clone)]
pub struct Dialog(Rc<Inner>);
struct Inner {
    client: Rc<CdpCDPSession>,
    kind: String,
    message: String,
    default_value: String,
    handled: Cell<bool>,
}
impl Dialog {
    pub(crate) fn new(client: &Rc<CdpCDPSession>, event: &Value) -> Self {
        let of = |key| text_or_empty(event, key).to_owned();
        let (kind, message, default_value) = (of("type"), of("message"), of("defaultPrompt"));
        Self(Rc::new(Inner { client: client.clone(), kind, message, default_value, handled: Cell::new(false) }))
    }
    /// `dialog.type()`: `alert`, `beforeunload`, `confirm` or `prompt`.
    pub fn dialog_type(&self) -> &str {
        &self.0.kind
    }
    /// `dialog.message()`.
    pub fn message(&self) -> &str {
        &self.0.message
    }
    /// `dialog.defaultValue()`: of a `prompt`.
    pub fn default_value(&self) -> &str {
        &self.0.default_value
    }
    /// `dialog.accept(promptText)`.
    pub fn accept(&self, prompt_text: Option<&str>) -> Async<()> {
        self.handle("accept", json!({ "accept": true, "promptText": prompt_text }))
    }
    /// `dialog.dismiss()`.
    pub fn dismiss(&self) -> Async<()> {
        self.handle("dismiss", json!({ "accept": false }))
    }
    fn handle(&self, how: &str, params: Value) -> Async<()> {
        if let Err(e) = ensure(!self.0.handled.replace(true), || format!("Cannot {how} dialog which is already handled!")) {
            return fail(e);
        }
        let answer = self.0.client.call("Page.handleJavaScriptDialog", defined(params));
        rt::spawn(async move { answer.await.map(drop) })
    }
}
