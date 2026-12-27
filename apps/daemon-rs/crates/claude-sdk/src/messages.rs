//! `SDKMessage`: what the CLI says, kept as the JSON it sent.
use rt::json::{self, Value};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::ops::Deref;
use std::rc::Rc;

/// `SDKMessage`: one line of the CLI's output, as is. It reads as a [`Value`] (`message["type"]`, `message.get("usage")`) and
/// is cheap to clone. Nothing is checked: an unknown kind, or even a bare number, arrives as it came.
#[derive(Clone, PartialEq, Default)]
pub struct SDKMessage(Rc<Value>);

/// `SDKUserMessage`: what a prompt stream gives. Any `SDKMessage` will do; [`SDKMessage::user`] makes the usual one.
pub type SDKUserMessage = SDKMessage;

impl SDKMessage {
    pub fn new(value: Value) -> Self {
        Self(Rc::new(value))
    }
    /// `{ type: "user", session_id: "", parent_tool_use_id: null, message: { role: "user", content } }`.
    pub fn user(content: impl Into<Value>) -> Self {
        serde_json::json!({ "type": "user", "session_id": "", "parent_tool_use_id": null, "message": { "role": "user", "content": content.into() } }).into()
    }
    /// `{ ...message, [key]: value }`.
    pub fn with(self, key: &str, value: impl Into<Value>) -> Self {
        let mut all = self.into_value();
        if let Value::Object(fields) = &mut all {
            fields.insert(key.into(), value.into());
        }
        all.into()
    }
    /// The JSON; copied when another handle holds the message.
    pub fn into_value(self) -> Value {
        Rc::unwrap_or_clone(self.0)
    }
    pub fn as_value(&self) -> &Value {
        &self.0
    }
    /// `message.type`, `""` without one.
    pub fn type_(&self) -> &str {
        self.str("type").unwrap_or_default()
    }
    /// `message.subtype` (of `system` and `result`).
    pub fn subtype(&self) -> Option<&str> {
        self.str("subtype")
    }
    pub fn uuid(&self) -> Option<&str> {
        self.str("uuid")
    }
    pub fn session_id(&self) -> Option<&str> {
        self.str("session_id")
    }
    /// `message.parent_tool_use_id`: set on what a subagent says.
    pub fn parent_tool_use_id(&self) -> Option<&str> {
        self.str("parent_tool_use_id")
    }
    /// `message.message`: the API message of `assistant` and `user`.
    pub fn message(&self) -> Option<&Value> {
        self.get("message").filter(|m| json::truthy(m))
    }
    /// `message.message.content`, when it is an array; else empty.
    pub fn content(&self) -> &[Value] {
        json::get_array(&self.0, &["message", "content"]).map_or(&[], Vec::as_slice)
    }
    /// `message.event`: the API's stream event, of a `stream_event`.
    pub fn event(&self) -> Option<&Value> {
        self.get("event")
    }
    /// `message.is_error`, of a `result`.
    pub fn is_error(&self) -> bool {
        json::truthy_opt(self.get("is_error"))
    }
    /// A field that is a string.
    pub fn str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }
}
impl Deref for SDKMessage {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.0
    }
}
impl From<Value> for SDKMessage {
    fn from(value: Value) -> Self {
        Self::new(value)
    }
}
impl From<SDKMessage> for Value {
    fn from(message: SDKMessage) -> Self {
        message.into_value()
    }
}
impl std::fmt::Debug for SDKMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&json::stringify(&*self.0))
    }
}
impl Serialize for SDKMessage {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}
impl<'de> Deserialize<'de> for SDKMessage {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Value::deserialize(d).map(Self::new)
    }
}
