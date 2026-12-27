//! Where the keys of a record that TS puts together step by step stand: `record.endedAt = …` adds a key behind all others, also
//! behind the ones this build does not know, and a rewrite of the file keeps it there.
//!
//! ```ignore
//! #[derive(Clone, Serialize, Deserialize)]
//! #[serde(rename_all = "camelCase", remote = "Self")]
//! pub struct Row {
//!     pub id: String,
//!     #[serde(skip_serializing_if = "Option::is_none")]
//!     pub ended_at: Option<String>,
//!     #[serde(flatten)]
//!     pub extra: Map,
//!     #[serde(skip)]
//!     pub key_order: rt::KeyOrder,
//! }
//! rt::keys_as_set!(Row: ["id", "endedAt"]);
//! ```
//!
//! Every time the row is written, the keys it got since the last time go behind the others, those of one go in the order of the
//! macro's list (its literal's, then the later ones), one the list lacks after them. Where TS sets them in another order, call
//! `row.note_keys()` in between; also after a delete, when the key is set again before the next write. A literal with an order of
//! its own is made with [`KeyOrder::of`]. A row that was read has the order it was read in, a copy the one of its original; but what
//! a written copy learns its original does not, so a store that writes copies calls `row.note_keys()` before it takes them.
//!
//! This only says where keys stand: a value the struct cannot hold needs an [`Origin`](crate::Origin).
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

type Keys = Vec<Cow<'static, str>>;

/// See the module. Never a difference between two records.
#[derive(Default)]
pub struct KeyOrder(Mutex<Keys>);

impl KeyOrder {
    /// Nothing written yet, in a `const`.
    pub const fn new() -> Self {
        KeyOrder(Mutex::new(Vec::new()))
    }

    /// The keys in the order one literal has them, where it is not the usual one.
    pub fn of(keys: &[&'static str]) -> Self {
        KeyOrder(Mutex::new(keys.iter().map(|key| Cow::Borrowed(*key)).collect()))
    }

    /// The order of an object that was read.
    pub fn read(object: &Map<String, Value>) -> Self {
        KeyOrder(Mutex::new(object.keys().map(|key| Cow::Owned(key.clone())).collect()))
    }

    /// `{ ...rest, key: … }` of a row whose `rest` is without these keys: each comes last when it is set again.
    pub fn without(&self, gone: &[&str]) -> Self {
        KeyOrder(Mutex::new(self.keys().iter().filter(|key| !gone.contains(&key.as_ref())).cloned().collect()))
    }

    fn keys(&self) -> MutexGuard<'_, Keys> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes where the keys of `written` stand and puts them there.
    pub fn arrange(&self, written: &mut Map<String, Value>, usual: &[&'static str]) {
        let mut keys = self.keys();
        keys.retain(|key| written.contains_key(key.as_ref()));
        if keys.len() < written.len() {
            let new = |keys: &[Cow<'static, str>], key: &str| !keys.iter().any(|kept| kept == key);
            for key in usual.iter().filter(|key| written.contains_key(**key)) {
                if new(&keys, key) {
                    keys.push(Cow::Borrowed(key));
                }
            }
            for key in written.keys() {
                if new(&keys, key) {
                    keys.push(Cow::Owned(key.clone()));
                }
            }
        }
        if !written.keys().eq(keys.iter()) {
            crate::json::keys_first(written, keys.iter().map(|key| &**key));
        }
    }

    /// [`KeyOrder::arrange`] of what `record` writes without its order.
    pub fn write<T: Serialize, S: Serializer>(&self, record: &T, usual: &[&'static str], serializer: S) -> Result<S::Ok, S::Error> {
        let mut written = serde_json::to_value(record).map_err(serde::ser::Error::custom)?;
        if let Value::Object(written) = &mut written {
            self.arrange(written, usual);
        }
        written.serialize(serializer)
    }
}

impl Clone for KeyOrder {
    fn clone(&self) -> Self {
        KeyOrder(Mutex::new(self.keys().clone()))
    }
}
impl PartialEq for KeyOrder {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for KeyOrder {}
impl fmt::Debug for KeyOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("_")
    }
}

/// Serde for structs with a [`KeyOrder`] field `key_order`, derived with `#[serde(remote = "Self")]`. See the module.
#[macro_export]
macro_rules! keys_as_set {
    ($name:ident: $keys:expr) => {
        const _: () = {
            use $crate::origin::{serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error}, serde_json::Value};

            const USUAL: &[&str] = &$keys;
            /// The struct without its order.
            struct Fields<'a>(&'a $name);
            impl Serialize for Fields<'_> {
                fn serialize<S: Serializer>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error> {
                    $name::serialize(self.0, serializer)
                }
            }
            impl Serialize for $name {
                fn serialize<S: Serializer>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error> {
                    self.key_order.write(&Fields(self), USUAL, serializer)
                }
            }
            impl<'de> Deserialize<'de> for $name {
                fn deserialize<D: Deserializer<'de>>(deserializer: D) -> ::std::result::Result<Self, D::Error> {
                    let raw = <Value as Deserialize>::deserialize(deserializer)?;
                    let order = raw.as_object().map($crate::KeyOrder::read).unwrap_or_default();
                    let mut value = $name::deserialize(raw).map_err(D::Error::custom)?;
                    value.key_order = order;
                    Ok(value)
                }
            }
            impl $name {
                /// Notes where the keys set so far stand: the next ones come behind them.
                pub fn note_keys(&self) {
                    let _ = self.key_order.write(&Fields(self), USUAL, $crate::origin::serde_json::value::Serializer);
                }
            }
        };
    };
}

#[cfg(test)]
mod tests {
    use super::KeyOrder;
    use serde::{Deserialize, Serialize};
    use serde_json::{Map, Value};

    #[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", remote = "Self")]
    struct Row {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ended_at: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        state: String,
        #[serde(flatten)]
        extra: Map<String, Value>,
        #[serde(skip)]
        key_order: KeyOrder,
    }
    keys_as_set!(Row: ["id", "state", "note", "endedAt"]);

    fn keys(row: &Row) -> String {
        serde_json::to_value(row).unwrap().as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(",")
    }

    #[test]
    fn a_key_stands_where_it_was_set() {
        let mut row = Row { id: "a".into(), state: "new".into(), ..Row::default() };
        assert_eq!(keys(&row), "id,state");
        row.extra.insert("held".into(), true.into());
        assert_eq!(keys(&row.clone()), "id,state,held", "a copy");
        row.note_keys();
        row.state = "over".into();
        row.ended_at = Some(1);
        row.note = Some("n".into());
        assert_eq!(keys(&row), "id,state,held,note,endedAt", "two in one go");
        let kept = row.note.take();
        row.note_keys();
        row.note = kept;
        assert_eq!(keys(&row), "id,state,held,endedAt,note", "deleted and set again");

        let mut read: Row = crate::json::parse_as(r#"{"new":1,"note":"n","state":"s","id":"a"}"#).unwrap();
        read.ended_at = Some(2);
        assert_eq!(crate::json::stringify(&read), r#"{"new":1,"note":"n","state":"s","id":"a","endedAt":2}"#);
        let moved = Row { key_order: read.key_order.without(&["new", "state"]), ..read };
        assert_eq!(keys(&moved), "note,id,endedAt,state,new");
        let own = Row { key_order: KeyOrder::of(&["note", "endedAt", "state", "id"]), ended_at: None, ..row };
        assert_eq!(keys(&own), "note,state,id,held");
        assert_eq!(keys(&Row { ended_at: Some(1), ..own }), "note,state,id,held,endedAt");
    }
}
