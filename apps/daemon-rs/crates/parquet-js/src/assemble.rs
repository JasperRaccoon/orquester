//! Nested values from flat ones: Dremel levels to lists, columns to structs and maps (`assemble.js`).
use crate::decoded::Decoded;
use crate::reader::null_read;
use crate::schema::{SchemaTree, is_list_like, is_map_like, max_definition_level};
use crate::value::{Object, Value, key_set};
use crate::variant::decode_variant_column;
use rt_core::{Error, Result};
use std::collections::HashMap;
use std::rc::Rc;

pub(crate) enum Assembled {
    /// `output`, with the page's rows after the ones it had.
    Output(Vec<Value>),
    /// The page's values are the rows; `output` comes back untouched.
    Values { output: Vec<Value>, values: Decoded },
}

pub(crate) fn assemble_lists(output: Vec<Value>, definition_levels: &[i32], repetition_levels: &[i32], values: Decoded, schema_path: &[&SchemaTree]) -> Result<Assembled> {
    let max_definition = max_definition_level(schema_path);
    let mut n = if definition_levels.is_empty() { repetition_levels.len() } else { definition_levels.len() };
    if n == 0 {
        if max_definition == 0 || values.len() == 0 {
            return Ok(Assembled::Values { output, values });
        }
        n = values.len();
    }
    let repetition: Vec<Option<&str>> = schema_path.iter().map(|s| s.element.repetition_type).collect();
    let at = |depth: usize| repetition.get(depth).copied().flatten();
    let deepest = repetition.len() as i64 - 2;
    let mut value_index = 0;

    // The open lists, outermost first: each is the last item of the one before it once closed.
    let mut stack = vec![output];
    let (mut depth, mut definition, mut level) = (0usize, 0i32, 0i32);
    let close = |stack: &mut Vec<Vec<Value>>| {
        if stack.len() > 1
            && let (Some(list), Some(parent)) = (stack.pop(), stack.last_mut())
        {
            parent.push(Value::array(list));
        }
    };

    let first = repetition_levels.first().copied().unwrap_or(0);
    if first != 0 {
        // The first row continues the previous page's last.
        while (depth as i64) < deepest && level < first {
            depth += 1;
            if at(depth) != Some("REQUIRED") {
                match stack.last_mut().and_then(Vec::pop) {
                    Some(Value::Array(list)) => stack.push(Rc::unwrap_or_clone(list)),
                    Some(Value::Null) => return Err(null_read("at")),
                    _ => return Err(Error::undefined_read("at")),
                }
                definition += 1;
            }
            if at(depth) == Some("REPEATED") {
                level += 1;
            }
        }
    }

    for i in 0..n {
        let def = if definition_levels.is_empty() { max_definition as i32 } else { definition_levels.get(i).copied().unwrap_or(-1) };
        // No level compares as `undefined` does: neither below nor above.
        let below = |level: i32| repetition_levels.get(i).is_some_and(|rep| *rep < level);
        while depth > 0 && (below(level) || at(depth) != Some("REPEATED")) {
            if at(depth) != Some("REQUIRED") {
                close(&mut stack);
                definition -= 1;
            }
            if at(depth) == Some("REPEATED") {
                level -= 1;
            }
            depth -= 1;
        }
        while ((depth as i64) < deepest || at(depth + 1) == Some("REPEATED")) && (definition < def || at(depth + 1) == Some("REQUIRED")) {
            depth += 1;
            if depth >= repetition.len() {
                return Err(Error::range_error("Invalid array length"));
            }
            if at(depth) != Some("REQUIRED") {
                stack.push(Vec::new());
                definition += 1;
            }
            if at(depth) == Some("REPEATED") {
                level += 1;
            }
        }
        let item = if def == max_definition as i32 {
            value_index += 1;
            values.get(value_index - 1)
        } else if depth as i64 == deepest {
            Value::Null
        } else {
            Value::array(Vec::new())
        };
        if let Some(list) = stack.last_mut() {
            list.push(item);
        }
    }
    while stack.len() > 1 {
        close(&mut stack);
    }
    Ok(Assembled::Output(stack.pop().unwrap_or_default()))
}

pub(crate) type Subcolumns = HashMap<String, Vec<Value>>;

/// Builds a struct, list or map column out of its leaves, which it takes from `columns`.
pub(crate) fn assemble_nested(columns: &mut Subcolumns, schema: &SchemaTree, depth: usize) -> Result<()> {
    let path = schema.path.join(".");
    let optional = schema.element.repetition_type == Some("OPTIONAL");
    let next_depth = depth + usize::from(optional);

    if is_list_like(schema)? {
        let mut item = &schema.children[0];
        let mut item_depth = next_depth;
        if let [only] = &item.children[..] {
            item = only;
            item_depth += 1;
        }
        assemble_nested(columns, item, item_depth)?;
        let mut values = columns.remove(&item.path.join(".")).ok_or_else(|| Error::new("parquet list column missing values"))?;
        if optional {
            flatten_at_depth(&mut values, depth)?;
        }
        columns.insert(path, values);
        return Ok(());
    }

    if is_map_like(schema)? {
        let entries = &schema.children[0];
        for child in &entries.children {
            assemble_nested(columns, child, next_depth + 1)?;
        }
        let mut take = |name: &str| columns.remove(&format!("{path}.{}.{name}", entries.element.name));
        let (keys, values) = (take("key"), take("value"));
        let keys = keys.ok_or_else(|| Error::new("parquet map column missing keys"))?;
        let values = values.ok_or_else(|| Error::new("parquet map column missing values"))?;
        if keys.len() != values.len() {
            return Err(Error::new("parquet map column key/value length mismatch"));
        }
        let mut out = assemble_maps(&keys, &values, next_depth)?;
        if optional {
            flatten_at_depth(&mut out, depth)?;
        }
        columns.insert(path, out);
        return Ok(());
    }

    if !schema.children.is_empty() {
        let invert_depth = if schema.element.repetition_type == Some("REQUIRED") { depth } else { depth + 1 };
        let mut fields = Vec::with_capacity(schema.children.len());
        for child in &schema.children {
            assemble_nested(columns, child, invert_depth)?;
            let data = columns.get(&child.path.join(".")).cloned().ok_or_else(|| Error::new("parquet struct missing child data"))?;
            fields.push((child.element.name.as_str(), data));
        }
        for child in &schema.children {
            columns.remove(&child.path.join("."));
        }
        let keys = key_set(fields.iter().map(|(name, _)| name));
        let mut data = vec![Vec::new(); keys.len()];
        for (name, values) in fields {
            if let Some(slot) = keys.get_index_of(name).and_then(|i| data.get_mut(i)) {
                *slot = values;
            }
        }
        let mut inverted = invert_struct(&keys, data, invert_depth)?;
        if schema.element.logical_type.as_ref().is_some_and(|l| l.r#type == "VARIANT") {
            inverted = inverted.into_iter().map(decode_variant_column).collect::<Result<_>>()?;
        }
        if optional {
            flatten_at_depth(&mut inverted, depth)?;
        }
        columns.insert(path, inverted);
    }
    Ok(())
}

/// Replaces the lists an optional group adds by what is in them.
fn flatten_at_depth(items: &mut [Value], depth: usize) -> Result<()> {
    for item in items {
        match (&mut *item, depth) {
            (Value::Null, 0) => return Err(null_read("0")),
            (Value::Undefined, 0) => return Err(Error::undefined_read("0")),
            (Value::Null, _) => return Err(null_read("length")),
            (Value::Undefined, _) => return Err(Error::undefined_read("length")),
            (Value::Array(list), 0) => *item = list.first().cloned().unwrap_or_default(),
            (Value::Array(list), _) => flatten_at_depth(Rc::<Vec<Value>>::make_mut(list), depth - 1)?,
            (_, 0) => *item = Value::Undefined,
            _ => {}
        }
    }
    Ok(())
}

fn assemble_maps(keys: &[Value], values: &[Value], depth: usize) -> Result<Vec<Value>> {
    let list = |v: Option<&Value>| match v {
        Some(Value::Array(a)) => Ok(Some(a.clone())),
        None | Some(Value::Undefined) => Err(Error::undefined_read(if depth > 0 { "length" } else { "0" })),
        Some(Value::Null) => Err(null_read(if depth > 0 { "length" } else { "0" })),
        _ => Ok(None),
    };
    let mut out = Vec::with_capacity(keys.len());
    for (i, key) in keys.iter().enumerate() {
        if depth > 0 {
            let keys = list(Some(key))?.unwrap_or_default();
            let values = if keys.is_empty() { Default::default() } else { list(values.get(i))?.unwrap_or_default() };
            out.push(Value::array(assemble_maps(&keys, &values, depth - 1)?));
        } else if key.is_truthy() {
            let keys = list(Some(key))?.unwrap_or_default();
            let values = if keys.is_empty() { Default::default() } else { list(values.get(i))?.unwrap_or_default() };
            let entry = |(j, key): (usize, &Value)| {
                let value = values.get(j).cloned().unwrap_or_default();
                (key.to_js_string(), if value == Value::Undefined { Value::Null } else { value })
            };
            out.push(Value::object(Object::from_entries(keys.iter().enumerate().map(entry).collect())));
        } else {
            out.push(Value::Undefined);
        }
    }
    Ok(out)
}

/// A struct of columns to a column of structs, `depth` lists down.
fn invert_struct(keys: &Rc<indexmap::IndexSet<Rc<str>>>, columns: Vec<Vec<Value>>, depth: usize) -> Result<Vec<Value>> {
    let length = columns.first().map_or(0, Vec::len);
    if length > 0 && columns.iter().any(|c| c.len() != length) {
        return Err(Error::new("parquet struct parsing error"));
    }
    let mut columns: Vec<_> = columns.into_iter().map(Vec::into_iter).collect();
    let mut out = Vec::with_capacity(length);
    for _ in 0..length {
        let row: Vec<Value> = columns.iter_mut().map(|c| c.next().unwrap_or_default()).collect();
        if depth == 0 {
            out.push(Value::object(Object { keys: keys.clone(), values: row }));
            continue;
        }
        let list = |(i, value): (usize, Value)| match value {
            Value::Array(list) => Ok(Rc::unwrap_or_clone(list)),
            // The first column only decides the length.
            Value::Null if i > 0 => Err(null_read("length")),
            Value::Undefined if i > 0 => Err(Error::undefined_read("length")),
            _ => Ok(Vec::new()),
        };
        // Without a first list there is nothing to read the others for.
        let row = if matches!(row.first(), Some(Value::Array(first)) if !first.is_empty()) { row.into_iter().enumerate().map(list).collect::<Result<_>>()? } else { Vec::new() };
        out.push(Value::array(invert_struct(keys, row, depth - 1)?));
    }
    Ok(out)
}
