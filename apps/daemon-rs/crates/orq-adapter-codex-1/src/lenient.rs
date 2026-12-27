//! How a field of the generated types is read: TS only casts a frame, so an odd member costs itself, never the frame.
use serde::de::{Deserialize, DeserializeOwned, Deserializer};
use serde_json::{Map, Value};

/// A field that does not read as its type (`null` where TS promises a string, a number written as text) is its default.
/// Of a list or a map, only the members that do not read are left out; a fraction where a whole number is due is cut.
pub fn field<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(read(&Value::deserialize(d)?).unwrap_or_default())
}

/// [`field`] for `x?: T | null`: `Some(None)` is a `null` that was there. A value that does not read is as an absent key.
pub fn nullable<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(if value.is_null() { Some(None) } else { read(&value).map(Some) })
}

/// [`nullable`] for a permission grant: a list that lost an odd member would grant more than what was proposed.
pub fn nullable_whole<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(if value.is_null() { Some(None) } else { T::deserialize(&value).ok().map(Some) })
}

fn read<T: DeserializeOwned>(value: &Value) -> Option<T> {
    let parse = |value: &Value| T::deserialize(value).ok();
    parse(value).or_else(|| match value {
        Value::Number(number) => parse(&Value::from(number.as_f64()? as i64)),
        Value::Array(items) => {
            let reads = |item: &&Value| parse(&Value::Array(vec![(*item).clone()])).is_some();
            parse(&Value::Array(items.iter().filter(reads).cloned().collect()))
        }
        Value::Object(entries) => {
            let mut kept = Map::new();
            for (key, entry) in entries {
                let one = Map::from_iter([(key.clone(), entry.clone())]);
                if parse(&Value::Object(one)).is_some() {
                    kept.insert(key.clone(), entry.clone());
                }
            }
            parse(&Value::Object(kept))
        }
        _ => None,
    })
}
