//! One result row.
use crate::Value;
use serde_json::{Map, Value as Json};
use std::rc::Rc;

/// A row: read a column with `row.text("title")`, or take the whole of it with [`Row::to_json`].
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub(crate) columns: Rc<[String]>,
    pub(crate) values: Vec<Value>,
}

impl Row {
    /// `row.name`: `None` when there is no such column. Of two columns with one name, the last, as in JavaScript.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(self.columns.iter().rposition(|n| n == name)?)
    }
    /// The column's string; `None` when it is absent, NULL or another type.
    pub fn text(&self, name: &str) -> Option<&str> {
        self.get(name)?.as_str()
    }
    /// The column's integer; `None` when it is absent, NULL, another type or a fraction.
    pub fn int(&self, name: &str) -> Option<i64> {
        self.get(name)?.as_i64()
    }
    /// The column's number; `None` when it is absent, NULL or another type.
    pub fn real(&self, name: &str) -> Option<f64> {
        self.get(name)?.as_f64()
    }
    /// The column's bytes; `None` when it is absent, NULL or another type.
    pub fn blob(&self, name: &str) -> Option<&[u8]> {
        self.get(name)?.as_blob()
    }
    /// What the TypeScript call returned, as JSON: an object.
    pub fn to_json(&self) -> Json {
        self.clone().into_json()
    }
    /// [`Row::to_json`] without the copy.
    pub fn into_json(self) -> Json {
        object(self.columns.iter().zip(self.values).map(|(name, v)| (name.clone(), v.into_json())).collect())
    }
}

/// A JavaScript object's key order: the array indices first, ascending (`SELECT 1` names its column `1`).
fn object(map: Map<String, Json>) -> Json {
    let index = |key: &str| key.parse::<u32>().ok().filter(|i| *i != u32::MAX && i.to_string() == key);
    if !map.keys().any(|k| index(k).is_some()) {
        return Json::Object(map);
    }
    let mut entries: Vec<(String, Json)> = map.into_iter().collect();
    entries.sort_by_key(|(key, _)| index(key).map_or(u64::MAX, u64::from));
    Json::Object(entries.into_iter().collect())
}
