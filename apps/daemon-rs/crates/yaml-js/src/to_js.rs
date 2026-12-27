//! Nodes → JS values: aliases, merge keys, key strings.
use crate::date;
use crate::document::Document;
use crate::errors::emit_warning;
use crate::js::{self, PushStr};
use crate::node::{Collection, CollectionKind, Node, Pair, ScalarType, Visit};
use crate::options::{LogLevel, Options};
use crate::stringify;
use crate::tags::MERGE_TAG;
use crate::value::{Object, Value};
use rt_core::{Error, Result};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

struct Anchor<'d> {
    node: &'d Node,
    alias_count: i64,
    count: i64,
    /// Unset while the value is being made.
    res: Option<Value>,
}
struct Ctx<'d> {
    doc: &'d Document,
    map_as_map: bool,
    map_key_warned: bool,
    max_alias_count: i64,
    anchors: HashMap<*const Node, Anchor<'d>>,
    /// The aliases and anchored nodes, in document order.
    alias_nodes: Option<Vec<&'d Node>>,
    /// Stands for the object being made where the source contains itself.
    circular: Option<Value>,
}
enum Target {
    Object(Object),
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
}

/// `node.toJS(doc, options)`
pub fn to_js<'d>(doc: &'d Document, node: &'d Node, options: &Options) -> Result<Value> {
    let mut ctx = Ctx {
        doc,
        map_as_map: options.map_as_map,
        map_key_warned: false,
        max_alias_count: options.max_alias_count,
        anchors: HashMap::new(),
        alias_nodes: None,
        circular: None,
    };
    let value = ctx.value_of(node)?;
    // A circular object cannot be a `Value`; what the original's callers do with one is `JSON.stringify`, which fails so.
    if let Some(circular) = ctx.circular.as_ref().and_then(Value::ref_id)
        && reaches(&value, circular, &mut HashSet::new())
    {
        return Err(Error::type_error("Converting circular structure to JSON"));
    }
    Ok(value)
}
fn reaches(value: &Value, target: usize, seen: &mut HashSet<usize>) -> bool {
    let Some(id) = value.ref_id() else { return false };
    if id == target {
        return true;
    }
    if !seen.insert(id) {
        return false;
    }
    js::grow(|| match value {
        Value::Array(a) | Value::Set(a) => a.iter().any(|v| reaches(v, target, seen)),
        Value::Object(o) => o.values().any(|v| reaches(v, target, seen)),
        Value::Map(m) => m.iter().any(|(k, v)| reaches(k, target, seen) || reaches(v, target, seen)),
        _ => false,
    })
}

fn reference_error(message: impl Into<String>) -> Error {
    Error::named("ReferenceError", message)
}

fn merge_error() -> Error {
    Error::new("Merge sources must be maps or map aliases")
}

/// A plain value standing in a node's place: `toJSON` applies to it.
fn plain_to_js(v: &Value) -> Value {
    match v {
        Value::Date(ms) => date::to_iso_string(**ms).map_or(Value::Null, Value::String),
        Value::Bytes(_) => Value::from(v.to_json()),
        Value::Array(a) => Value::array(a.iter().map(plain_to_js).collect()),
        v => v.clone(),
    }
}

impl<'d> Ctx<'d> {
    fn value_of(&mut self, node: &'d Node) -> Result<Value> {
        if node.anchor().is_none() {
            return js::grow(|| self.convert(node));
        }
        self.anchors.insert(node, Anchor { node, alias_count: 0, count: 1, res: None });
        let res = js::grow(|| self.convert(node))?;
        if let Some(data) = self.anchors.get_mut(&std::ptr::from_ref(node)) {
            data.res = Some(res.clone());
        }
        Ok(res)
    }
    fn convert(&mut self, node: &'d Node) -> Result<Value> {
        match node {
            Node::Value(v) => Ok(plain_to_js(v)),
            Node::Scalar(s) => Ok(s.value.clone()),
            Node::Alias(alias) => {
                let source = self.resolve(node, &alias.source)?;
                let Some(source) = source else {
                    return Err(reference_error(format!("Unresolved alias (the anchor must be set before the alias): {}", alias.source)));
                };
                let Some(anchor) = self.anchors.get(&std::ptr::from_ref(source)) else {
                    // An alias with an anchor of its own.
                    return Err(reference_error("This should not happen: Alias anchor was not resolved?"));
                };
                Ok(anchor.res.clone().unwrap_or_else(|| self.circular.get_or_insert_with(|| Value::object(Object::new())).clone()))
            }
            Node::Pair(pair) => {
                let mut target = if self.map_as_map { Target::Map(Vec::new()) } else { Target::Object(Object::new()) };
                self.add_pair(&mut target, pair)?;
                Ok(target.finish())
            }
            Node::Collection(c) if c.kind == CollectionKind::Seq => {
                Ok(Value::array(c.items.iter().map(|it| self.value_of(it)).collect::<Result<_>>()?))
            }
            Node::Collection(c) if c.kind == CollectionKind::OMap => {
                let mut map: Vec<(Value, Value)> = Vec::with_capacity(c.items.len());
                for item in &c.items {
                    let (key, value) = match item {
                        Node::Pair(p) => (self.value_of(&p.key)?, self.value_of(&p.value)?),
                        item => (self.value_of(item)?, Value::Undefined),
                    };
                    if map.iter().any(|(k, _)| k.same_value_zero(&key)) {
                        return Err(Error::new("Ordered maps must not include duplicate keys"));
                    }
                    map.push((map_key(key), value));
                }
                Ok(Value::Map(Arc::new(map)))
            }
            Node::Collection(c) => {
                let mut target = if c.kind == CollectionKind::Set {
                    Target::Set(Vec::new())
                } else if self.map_as_map {
                    Target::Map(Vec::new())
                } else {
                    Target::Object(Object::with_capacity(c.items.len()))
                };
                self.add_items(&mut target, c)?;
                Ok(target.finish())
            }
        }
    }
    fn add_items(&mut self, target: &mut Target, c: &'d Collection) -> Result<()> {
        for item in &c.items {
            if let Node::Pair(p) = item {
                self.add_pair(target, p)?;
            }
        }
        Ok(())
    }
    /// `addPairToJSMap`
    fn add_pair(&mut self, target: &mut Target, pair: &'d Pair) -> Result<()> {
        if self.is_merge_key(&pair.key) {
            return self.add_merge(target, &pair.value);
        }
        let key = self.value_of(&pair.key)?;
        match target {
            Target::Map(map) => {
                let value = self.value_of(&pair.value)?;
                match map.iter_mut().find(|(k, _)| k.same_value_zero(&key)) {
                    Some(entry) => entry.1 = value,
                    None => map.push((map_key(key), value)),
                }
            }
            Target::Set(set) => add_to_set(set, key),
            Target::Object(o) => {
                let key = self.string_key(&pair.key, &key)?;
                let value = self.value_of(&pair.value)?;
                o.insert(key, value);
            }
        }
        Ok(())
    }
    fn is_merge_key(&self, key: &Node) -> bool {
        let named = match key {
            Node::Scalar(s) if s.merge_key => return true,
            Node::Scalar(s) => s.r#type.is_none_or(|t| t == ScalarType::Plain) && s.value == "<<",
            Node::Value(v) => *v == "<<",
            _ => false,
        };
        named && self.doc.schema.tags.iter().any(|t| t.tag == MERGE_TAG && t.is_default())
    }
    /// `addMergeToJSMap`
    fn add_merge(&mut self, target: &mut Target, value: &'d Node) -> Result<()> {
        let source = self.resolve_value(value)?;
        match source {
            Some(Node::Collection(c)) if c.is_seq() => c.items.iter().try_for_each(|it| self.merge_value(target, it)),
            Some(Node::Value(Value::Array(a))) if a.is_empty() => Ok(()),
            Some(source) => self.merge_value(target, source),
            None => Err(merge_error()),
        }
    }
    fn merge_value(&mut self, target: &mut Target, value: &'d Node) -> Result<()> {
        let Some(Node::Collection(source)) = self.resolve_value(value)?.filter(|n| n.as_collection().is_some_and(Collection::is_map)) else {
            return Err(merge_error());
        };
        let mut entries = if source.kind == CollectionKind::Set { Target::Set(Vec::new()) } else { Target::Map(Vec::new()) };
        js::grow(|| self.add_items(&mut entries, source))?;
        let entries = match entries {
            Target::Map(m) => m,
            // Each member is destructured as `[key, value]`, which takes a string's first two characters.
            Target::Set(s) => s
                .iter()
                .map(|v| match v {
                    Value::String(s) => {
                        let mut chars = s.chars().map(|c| Value::String(c.into()));
                        Ok((chars.next().unwrap_or_default(), chars.next().unwrap_or_default()))
                    }
                    Value::Array(a) => Ok((a.first().cloned().unwrap_or_default(), a.get(1).cloned().unwrap_or_default())),
                    _ => Err(Error::type_error(".for is not iterable")),
                })
                .collect::<Result<_>>()?,
            Target::Object(_) => Vec::new(),
        };
        for (key, value) in entries {
            match target {
                Target::Map(map) => {
                    if !map.iter().any(|(k, _)| k.same_value_zero(&key)) {
                        map.push((map_key(key), value));
                    }
                }
                Target::Set(set) => add_to_set(set, key),
                Target::Object(o) => {
                    o.entry(js::to_js_string(&key)).or_insert(value);
                }
            }
        }
        Ok(())
    }
    fn resolve_value(&mut self, value: &'d Node) -> Result<Option<&'d Node>> {
        match value {
            Node::Alias(a) => self.resolve(value, &a.source),
            v => Ok(Some(v)),
        }
    }
    /// `stringifyKey`
    fn string_key(&mut self, key: &'d Node, js_key: &Value) -> Result<String> {
        if js_key.is_null() {
            return Ok(String::new());
        }
        if !js_key.is_object_type() {
            return Ok(js::to_js_string(js_key));
        }
        if matches!(key, Node::Value(_) | Node::Pair(_)) {
            return Ok(js::json_stringify(js_key));
        }
        let options = Options::default();
        let anchors = self.anchors.values().filter_map(|a| a.node.anchor()).map(str::to_owned).collect();
        let str_key = stringify::stringify_key(self.doc, &options, anchors, key)?;
        if !self.map_key_warned {
            let mut json = js::json_quote(&js::u(&str_key));
            if json.len() > 40 {
                json.truncate(36);
                json.add("...\"");
            }
            if matches!(self.doc.options.log_level, LogLevel::Warn | LogLevel::Debug) {
                emit_warning(&format!(
                    "Warning: Keys with collection values will be stringified due to JS Object restrictions: {}. Set mapAsMap: true to use object keys.",
                    js::s(&json)
                ));
            }
            self.map_key_warned = true;
        }
        Ok(str_key)
    }

    /// The last node with the anchor before this alias, in document order.
    fn find_source(&mut self, alias: &Node, source: &str) -> Option<&'d Node> {
        let doc = self.doc;
        let nodes = self.alias_nodes.get_or_insert_with(|| {
            let mut nodes = Vec::new();
            doc.contents.visit(&mut |node| {
                if matches!(node, Node::Alias(_)) || node.anchor().is_some() {
                    nodes.push(node);
                }
                Visit::Continue
            });
            nodes
        });
        nodes.iter().take_while(|n| !std::ptr::eq(**n, alias)).filter(|n| n.base().and_then(|b| b.anchor()) == Some(source)).last().copied()
    }
    /// `alias.resolve(doc, ctx)`
    fn resolve(&mut self, alias: &'d Node, source: &str) -> Result<Option<&'d Node>> {
        if self.max_alias_count == 0 {
            return Err(reference_error("Alias resolution is disabled"));
        }
        let Some(found) = self.find_source(alias, source) else { return Ok(None) };
        let id = std::ptr::from_ref(found);
        if !self.anchors.contains_key(&id) {
            self.value_of(found)?;
        }
        if self.max_alias_count >= 0 {
            let needs_count = match self.anchors.get_mut(&id) {
                Some(data) => {
                    data.count += 1;
                    data.alias_count == 0
                }
                None => false,
            };
            let counted = if needs_count { Some(self.alias_count(found)) } else { None };
            if let Some(data) = self.anchors.get_mut(&id) {
                data.alias_count = counted.unwrap_or(data.alias_count);
                if data.count.saturating_mul(data.alias_count) > self.max_alias_count {
                    return Err(reference_error("Excessive alias count indicates a resource exhaustion attack"));
                }
            }
        }
        Ok(Some(found))
    }
    /// `getAliasCount`
    fn alias_count(&mut self, node: &'d Node) -> i64 {
        js::grow(|| match node {
            Node::Alias(a) => {
                let source = self.find_source(node, &a.source);
                source.and_then(|n| self.anchors.get(&std::ptr::from_ref(n))).map_or(0, |a| a.count.saturating_mul(a.alias_count))
            }
            Node::Collection(c) => c.items.iter().map(|it| self.alias_count(it)).max().unwrap_or(0),
            Node::Pair(p) => self.alias_count(&p.key).max(self.alias_count(&p.value)),
            _ => 1,
        })
    }
}
/// A `Map` or `Set` stores the key `-0` as `0`.
fn map_key(key: Value) -> Value {
    if matches!(key, Value::Number(n) if n == 0.0) { Value::Number(0.0) } else { key }
}
fn add_to_set(set: &mut Vec<Value>, key: Value) {
    if !set.iter().any(|k| k.same_value_zero(&key)) {
        set.push(map_key(key));
    }
}
impl Target {
    fn finish(self) -> Value {
        match self {
            Target::Object(mut o) => {
                js::order_keys(&mut o);
                Value::object(o)
            }
            Target::Map(m) => Value::Map(Arc::new(m)),
            Target::Set(s) => Value::Set(Arc::new(s)),
        }
    }
}
