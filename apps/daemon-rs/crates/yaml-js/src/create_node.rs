//! JS values → nodes.
use crate::date;
use crate::document::{anchor_names, find_new_anchor};
use crate::js;
use crate::node::{Alias, Collection, CollectionKind, Node, Pair, Scalar, Visit};
use crate::tags::{Kind, Schema, Tag, TagDefault, map_tag, seq_tag};
use crate::value::Value;
use rt_core::Result;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub struct Creator<'a> {
    schema: &'a Schema,
    /// The document's current contents, whose anchors are taken.
    contents: &'a Node,
    /// Objects already seen, with the anchor of those seen again.
    sources: HashMap<usize, Option<String>>,
    prev_anchors: Option<HashSet<String>>,
    /// Keeps the objects of `sources` alive: another one at a freed address would look like the same.
    seen: Vec<Value>,
}

impl<'a> Creator<'a> {
    pub fn new(schema: &'a Schema, contents: &'a Node) -> Self {
        Creator { schema, contents, sources: HashMap::new(), prev_anchors: None, seen: Vec::new() }
    }
    /// The node, and the tag it was made with (`onTagObj`).
    pub fn create_root(mut self, value: &Value) -> Result<(Node, Option<Arc<Tag>>)> {
        let (mut node, tag) = self.create(value)?;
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
    fn create(&mut self, value: &Value) -> Result<(Node, Option<Arc<Tag>>)> {
        js::grow(|| self.create_inner(value))
    }
    fn item(&mut self, value: &Value) -> Result<Node> {
        Ok(self.create(value)?.0)
    }
    fn pair(&mut self, key: &Value, value: &Value) -> Result<Node> {
        Ok(Pair { key: self.item(key)?, value: self.item(value)? }.into())
    }
    fn create_inner(&mut self, value: &Value) -> Result<(Node, Option<Arc<Tag>>)> {
        // Duplicate references to the same object become aliases, after the first.
        let id = value.ref_id();
        if let Some(id) = id {
            match self.sources.get_mut(&id) {
                Some(Some(anchor)) => return Ok((Alias { source: anchor.clone(), ..Alias::default() }.into(), None)),
                Some(anchor) => {
                    let prev = self.prev_anchors.get_or_insert_with(|| anchor_names(self.contents));
                    let name = find_new_anchor(prev);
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
        let found = self.schema.tags.iter().find(|t| t.identifies(value) && t.format.is_none());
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
        let mut node = match (tag.kind, value) {
            (Kind::Map, Value::Object(o)) => {
                let entries: Vec<_> = js::ordered_entries(o).into_iter().map(|(k, v)| (Value::from(k), v.clone())).collect();
                self.map_from(&entries)?
            }
            (Kind::Map, Value::Map(entries)) => self.map_from(entries)?,
            (Kind::OMap, Value::Map(entries)) => {
                let items = entries.iter().map(|(k, v)| self.pair(k, v)).collect::<Result<_>>()?;
                collection(CollectionKind::OMap, items)
            }
            (Kind::Seq, Value::Array(a) | Value::Set(a)) => {
                let items = a.iter().map(|v| self.item(v)).collect::<Result<_>>()?;
                collection(CollectionKind::Seq, items)
            }
            (Kind::Set, Value::Set(a)) => {
                let items = a.iter().map(|v| self.pair(v, &Value::Null)).collect::<Result<_>>()?;
                collection(CollectionKind::Set, items)
            }
            (Kind::Null, _) => Scalar::new(Value::Null).into(),
            _ => Scalar::new(value).into(),
        };
        if let Some(base) = node.base_mut() {
            if tag.default == TagDefault::False {
                base.tag = Some(tag.tag.clone());
            }
            base.source_id = id;
        }
        Ok((node, Some(tag)))
    }
    /// The entries whose value is `undefined` are left out.
    fn map_from(&mut self, entries: &[(Value, Value)]) -> Result<Node> {
        let items = entries.iter().filter(|(_, v)| !v.is_undefined()).map(|(k, v)| self.pair(k, v)).collect::<Result<_>>()?;
        Ok(collection(CollectionKind::Map, items))
    }
}

fn collection(kind: CollectionKind, items: Vec<Node>) -> Node {
    Collection { items, ..Collection::new(kind) }.into()
}
