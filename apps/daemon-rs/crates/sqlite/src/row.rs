//! One result row.
use crate::Value;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json};
use std::rc::Rc;

/// How a statement's rows are shaped (`pluck()`, `raw()`, `expand()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Mode {
    #[default]
    Flat,
    Pluck,
    Expand,
    Raw,
}

/// The names of a result's columns, and in `expand()` mode their tables' (`$` for none).
#[derive(Debug, PartialEq)]
pub(crate) struct Columns {
    pub names: Vec<String>,
    pub tables: Vec<String>,
}

/// A row: read a column with `row.text("title")`, or take the whole of it with [`Row::to_json`] or [`Row::deserialize`].
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub(crate) mode: Mode,
    pub(crate) columns: Rc<Columns>,
    pub(crate) values: Vec<Value>,
}

impl Row {
    /// `row.name`: `None` when there is no such column. Of two columns with one name, the last, as in JavaScript.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(self.columns.names.iter().rposition(|n| n == name)?)
    }
    /// `row[index]`, as with `raw()`.
    pub fn at(&self, index: usize) -> Option<&Value> {
        self.values.get(index)
    }
    /// The first column: the value itself after `pluck(true)`.
    pub fn value(&self) -> &Value {
        self.at(0).unwrap_or(&Value::Null)
    }
    /// Every value, in column order.
    pub fn values(&self) -> &[Value] {
        &self.values
    }
    pub fn into_values(self) -> Vec<Value> {
        self.values
    }
    /// The column names, in order.
    pub fn columns(&self) -> &[String] {
        &self.columns.names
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
    /// What the TypeScript call returned, as JSON: an object, or after `pluck`/`raw`/`expand` the value, the array, the object per table.
    pub fn to_json(&self) -> Json {
        self.clone().into_json()
    }
    /// [`Row::to_json`] without the copy.
    pub fn into_json(self) -> Json {
        let Self { mode, columns, mut values } = self;
        match mode {
            Mode::Pluck => values.drain(..).next().unwrap_or_default().into_json(),
            Mode::Raw => Json::Array(values.into_iter().map(Value::into_json).collect()),
            Mode::Flat => object(columns.names.iter().zip(values).map(|(name, v)| (name.clone(), v.into_json())).collect()),
            Mode::Expand => {
                let mut tables: Map<String, Json> = Map::new();
                for ((table, name), value) in columns.tables.iter().zip(&columns.names).zip(values) {
                    let nested = tables.entry(table.clone()).or_insert_with(|| Json::Object(Map::new()));
                    if let Json::Object(nested) = nested {
                        nested.insert(name.clone(), value.into_json());
                    }
                }
                object(
                    tables
                        .into_iter()
                        .map(|(table, nested)| match nested {
                            Json::Object(nested) => (table, object(nested)),
                            other => (table, other),
                        })
                        .collect(),
                )
            }
        }
    }
    /// The row as a struct whose fields are the columns (`as RowType`, but checked).
    pub fn deserialize<T: DeserializeOwned>(&self) -> rt_core::Result<T> {
        Ok(serde_json::from_value(self.to_json())?)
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
