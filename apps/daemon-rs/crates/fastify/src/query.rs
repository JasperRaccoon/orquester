//! `request.query` (`fast-querystring`) and `request.params`.
use indexmap::IndexMap;
use rt::http::HeaderValue;
use rt::{Result, uri};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::ops::Deref;

/// `request.query`: each name with its value, a list when it came several times.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query(pub IndexMap<String, HeaderValue>);
impl Query {
    /// `querystring.parse(text)`: `+` is a space, and what is not valid percent-encoding stays as it is.
    pub fn parse(text: &str) -> Self {
        let mut all = IndexMap::<String, HeaderValue>::new();
        for pair in text.split('&') {
            let (key, value) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None if pair.is_empty() => continue,
                None => (pair, ""),
            };
            let decode = |text: &str| {
                let text = text.replace('+', " ");
                if text.contains('%') { uri::decode_uri_component(&text).unwrap_or(text) } else { text }
            };
            let (key, value) = (decode(key), decode(value));
            match all.get_mut(&key) {
                None => {
                    all.insert(key, value.into());
                }
                Some(HeaderValue::Many(list)) => list.push(value),
                Some(one) => *one = HeaderValue::Many(vec![one.to_string(), value]),
            }
        }
        Self(all)
    }
    /// `query[name]` when it is a string: `None` when it is missing or came several times.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).and_then(HeaderValue::as_str)
    }
    /// `query[name]`: a string or a list.
    pub fn value(&self, name: &str) -> Option<&HeaderValue> {
        self.0.get(name)
    }
    /// `name in query`.
    pub fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
    /// The object as JSON, for a schema.
    pub fn to_value(&self) -> Value {
        let entry = |(k, v): (&String, &HeaderValue)| {
            let v = match v {
                HeaderValue::One(v) => Value::from(v.as_str()),
                HeaderValue::Many(v) => Value::from(v.clone()),
            };
            (k.clone(), v)
        };
        let mut all: Map<String, Value> = self.0.iter().map(entry).collect();
        rt::json::order_keys(&mut all);
        Value::Object(all)
    }
    /// `request.query as T`.
    pub fn parse_as<T: DeserializeOwned>(&self) -> Result<T> {
        rt::json::from_value(self.to_value())
    }
}

/// `request.params`: decoded path parameters; the wildcard is `*`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Params(pub IndexMap<String, String>);
impl Deref for Params {
    type Target = IndexMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Params {
    /// The object as JSON, for a schema.
    pub fn to_value(&self) -> Value {
        Value::Object(self.0.iter().map(|(k, v)| (k.clone(), Value::from(v.as_str()))).collect())
    }
    /// `request.params as T`.
    pub fn parse_as<T: DeserializeOwned>(&self) -> Result<T> {
        rt::json::from_value(self.to_value())
    }
}
