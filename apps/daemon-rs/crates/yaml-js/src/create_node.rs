//! JS values → nodes.
use crate::date;
use crate::document::{anchor_names, find_new_anchor};
use crate::js;
use crate::node::{Alias, Collection, CollectionKind, Node, Pair, Scalar, Visit};
use crate::options::{Options, SortMapEntries};
use crate::tags::{Kind, PAIRS_TAG, PREFIX, Schema, Tag, TagDefault, map_tag, seq_tag};
use crate::value::Value;
use rt_core::{Error, Result};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub struct Creator<'a> {
    schema: &'a Schema,
    /// The document's current contents, whose anchors are taken.
    contents: &'a Node,
    options: &'a Options,
    /// Objects already seen, with the anchor of those seen again.
    sources: HashMap<usize, Option<String>>,
    prev_anchors: Option<HashSet<String>>,
    /// Keeps the objects of `sources` alive: another one at a freed address would look like the same.
    seen: Vec<Value>,
}

impl<'a> Creator<'a> {
    pub fn new(schema: &'a Schema, contents: &'a Node, options: &'a Options) -> Self {
        Creator { schema, contents, options, sources: HashMap::new(), prev_anchors: None, seen: Vec::new() }
    }
    /// The node, and the tag it was made with (`onTagObj`).
    pub fn create_root(mut self, value: &Value, tag: Option<&str>) -> Result<(Node, Option<Arc<Tag>>)> {
        let (mut node, tag) = self.create(value, tag)?;
        // An object is only known to be repeated after its node was made: anchors are set last.
        if self.prev_anchors.is_some() {
            node.visit_mut(&mut |node| {
                if let Some(base) = node.base_mut()
                    && let Some(anchor) = base.source_id.and_then(|id| self.sources.get(&id))
                    && anchor.is_some()
                {
                    base.anchor.clone_from(anchor);
                }
                Visit::Continue
            });
        }
        Ok((node, tag))
    }
    fn create(&mut self, value: &Value, tag_name: Option<&str>) -> Result<(Node, Option<Arc<Tag>>)> {
        js::grow(|| self.create_inner(value, tag_name))
    }
    fn item(&mut self, value: &Value) -> Result<Node> {
        Ok(self.create(value, None)?.0)
    }
    fn pair(&mut self, key: &Value, value: &Value) -> Result<Node> {
        Ok(Pair { key: self.item(key)?, value: self.item(value)? }.into())
    }
    fn create_inner(&mut self, value: &Value, tag_name: Option<&str>) -> Result<(Node, Option<Arc<Tag>>)> {
        // Duplicate references to the same object become aliases, after the first.
        let id = value.ref_id().filter(|_| self.options.alias_duplicate_objects);
        if let Some(id) = id {
            match self.sources.get_mut(&id) {
                Some(Some(anchor)) => return Ok((Alias { source: anchor.clone(), ..Alias::default() }.into(), None)),
                Some(anchor) => {
                    let prev = self.prev_anchors.get_or_insert_with(|| anchor_names(self.contents));
                    let name = find_new_anchor(&self.options.anchor_prefix, prev);
                    prev.insert(name.clone());
                    *anchor = Some(name.clone());
                    return Ok((Alias { source: name, ..Alias::default() }.into(), None));
                }
                None => {
                    self.sources.insert(id, None);
                    self.seen.push(value.clone());
                }
            }
        }
        let tag_name = tag_name.filter(|t| !t.is_empty()).map(|t| t.strip_prefix("!!").map_or_else(|| t.to_owned(), |t| format!("{PREFIX}{t}")));
        let tags = &self.schema.tags;
        let found = match &tag_name {
            Some(name) => {
                let mut matching = tags.iter().filter(|t| t.tag == *name);
                let first = matching.clone().next();
                Some(matching.find(|t| t.format.is_none()).or(first).ok_or_else(|| Error::new(format!("Tag {name} not found")))?)
            }
            None => tags.iter().find(|t| t.identifies(value) && t.format.is_none()),
        };
        let json;
        let (value, tag) = match found {
            Some(tag) => (value, tag.clone()),
            None => {
                let value = match value {
                    Value::Date(ms) => {
                        json = date::to_iso_string(**ms).map_or(Value::Null, Value::String);
                        &json
                    }
                    Value::Bytes(b) => {
                        let data = b.iter().map(|&b| Value::from(b)).collect::<Vec<_>>();
                        json = Value::object([("type".to_owned(), Value::from("Buffer")), ("data".to_owned(), Value::array(data))].into_iter().collect());
                        &json
                    }
                    v => v,
                };
                let tag = match value {
                    Value::Array(_) | Value::Set(_) => seq_tag().clone(),
                    Value::Object(_) | Value::Map(_) => map_tag().clone(),
                    _ => {
                        let mut node = Scalar::new(value);
                        node.base.source_id = id;
                        return Ok((node.into(), None));
                    }
                };
                (value, tag)
            }
        };
        let mut node = match tag.kind {
            Kind::Map => self.map_from(value)?.into(),
            Kind::Seq => self.seq_from(value)?.into(),
            Kind::Set => {
                let mut set = Collection::new(CollectionKind::Set);
                for item in iterate(value) {
                    let pair = self.pair(&item, &Value::Null)?;
                    set.items.push(pair);
                }
                set.into()
            }
            Kind::OMap | Kind::Pairs => self.pairs_from(value, tag.kind)?.into(),
            Kind::Null | Kind::JsonNull => Node::from(Scalar::new(Value::Null)),
            _ => Node::from(Scalar::new(value)),
        };
        if let Some(base) = node.base_mut() {
            if tag_name.is_some() {
                base.tag = tag_name;
            } else if tag.default == TagDefault::False {
                base.tag = Some(tag.tag.clone());
            }
            base.source_id = id;
        }
        Ok((node, Some(tag)))
    }
    fn map_from(&mut self, value: &Value) -> Result<Collection> {
        let mut map = Collection::new(CollectionKind::Map);
        let mut add = |this: &mut Self, key: &Value, value: &Value| -> Result<()> {
            if !value.is_undefined() || this.options.keep_undefined {
                map.items.push(this.pair(key, value)?);
            }
            Ok(())
        };
        match value {
            Value::Map(entries) => {
                for (k, v) in entries.iter() {
                    add(self, k, v)?;
                }
            }
            Value::Object(o) => {
                for (k, v) in js::ordered_entries(o) {
                    add(self, &Value::from(k), v)?;
                }
            }
            Value::Array(a) => {
                for (i, v) in a.iter().enumerate() {
                    add(self, &Value::String(i.to_string()), v)?;
                }
            }
            _ => {}
        }
        if crate::tags::sorts(self.options) {
            map.items.sort_by(|a, b| match (a.as_pair(), b.as_pair()) {
                (Some(a), Some(b)) => compare_pairs(&self.options.sort_map_entries, a, b),
                _ => Ordering::Equal,
            });
        }
        Ok(map)
    }
    fn seq_from(&mut self, value: &Value) -> Result<Collection> {
        let mut seq = Collection::new(CollectionKind::Seq);
        for item in iterate(value) {
            let item = self.item(&item)?;
            seq.items.push(item);
        }
        Ok(seq)
    }
    fn pairs_from(&mut self, value: &Value, kind: Kind) -> Result<Collection> {
        let mut pairs = Collection::new(if kind == Kind::OMap { CollectionKind::OMap } else { CollectionKind::Seq });
        if kind == Kind::Pairs {
            pairs.base.tag = Some(PAIRS_TAG.into());
        }
        for it in iterate(value) {
            let pair = match &it {
                Value::Array(a) => match &a[..] {
                    [k, v] => self.pair(k, v)?,
                    _ => return Err(Error::type_error(format!("Expected [key, value] tuple: {}", js::to_js_string(&it)))),
                },
                Value::Object(o) if o.len() == 1 => {
                    let (k, v) = &o.iter().next().map(|(k, v)| (Value::from(k), v.clone())).unwrap_or_default();
                    self.pair(k, v)?
                }
                v if v.is_object_type() => {
                    let n = v.as_object().map_or(0, |o| o.len());
                    return Err(Error::type_error(format!("Expected tuple with one key, not {n} keys")));
                }
                v => self.pair(v, &Value::Undefined)?,
            };
            pairs.items.push(pair);
        }
        Ok(pairs)
    }
}

/// The collection `new Map(…)` becomes in the schema.
pub fn map_like(schema: &Schema, options: &Options) -> Result<Collection> {
    let empty = Node::default();
    let value = Value::Map(Arc::new(Vec::new()));
    match Creator::new(schema, &empty, options).create_root(&value, None)?.0 {
        Node::Collection(mut c) => {
            c.base.source_id = None;
            Ok(c)
        }
        _ => Ok(Collection::new(CollectionKind::Map)),
    }
}

/// `for (const it of value)`; nothing for what is not iterable.
fn iterate(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(a) | Value::Set(a) => a.to_vec(),
        Value::Map(m) => m.iter().map(|(k, v)| Value::array(vec![k.clone(), v.clone()])).collect(),
        Value::String(s) => s.chars().map(|c| Value::String(c.into())).collect(),
        Value::Bytes(b) => b.iter().map(|&b| Value::from(b)).collect(),
        _ => Vec::new(),
    }
}

/// `sortMapEntries(a, b)`
pub fn compare_pairs(sort: &SortMapEntries, a: &Pair, b: &Pair) -> Ordering {
    match sort {
        SortMapEntries::By(f) => f(a, b),
        _ => match (&a.key, &b.key) {
            (Node::Value(Value::Number(a)), Node::Value(Value::Number(b))) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (a, b) => a.to_js_string().encode_utf16().cmp(b.to_js_string().encode_utf16()),
        },
    }
}
