//! From the entries of a transcript, which make a tree, to one conversation.
use super::SessionMessage;
use indexmap::{IndexMap, IndexSet};
use rt::json::{self, Value};
use rt::{Error, Result};
use std::collections::{HashMap, HashSet};

/// The entries by their uuid: the last one of each, at the place of the first.
struct Tree {
    entries: IndexMap<String, Value>,
    /// Where each one is in the file.
    lines: Vec<usize>,
}
type Index = usize;

impl Tree {
    fn new(entries: Vec<Value>) -> Self {
        let mut tree = Self { entries: IndexMap::new(), lines: vec![] };
        for (line, entry) in entries.into_iter().enumerate() {
            let Some(uuid) = entry["uuid"].as_str().map(String::from) else { continue };
            match tree.entries.insert_full(uuid, entry) {
                (i, Some(_)) => tree.lines[i] = line,
                (_, None) => tree.lines.push(line),
            }
        }
        tree
    }
    fn at(&self, i: Index) -> &Value {
        &self.entries[i]
    }
    fn parent(&self, i: Index) -> Option<Index> {
        self.at(i)["parentUuid"].as_str().filter(|p| !p.is_empty()).and_then(|p| self.entries.get_index_of(p))
    }
    fn is(&self, i: Index, kind: &str) -> bool {
        self.at(i)["type"] == kind
    }
    fn flag(&self, i: Index, key: &str) -> bool {
        json::truthy(&self.at(i)[key])
    }
    fn hang(&mut self, uuid: &Value, parent: &Value) {
        if let Some(Value::Object(e)) = uuid.as_str().and_then(|u| self.entries.get_mut(u)) {
            match parent {
                Value::Null => e.shift_remove("parentUuid"),
                parent => e.insert("parentUuid".into(), parent.clone()),
            };
        }
    }

    /// The messages a compaction kept go after its anchor (the summary, or the boundary itself), and what hung from the
    /// anchor after them.
    fn relink(&mut self) -> Result<()> {
        let boundaries: Vec<Value> = self.entries.values().filter(|e| e["type"] == "system" && e["subtype"] == "compact_boundary").map(|e| e["compactMetadata"].clone()).collect();
        for meta in boundaries {
            let (messages, segment) = (&meta["preservedMessages"], &meta["preservedSegment"]);
            let (anchor, head, tail) = if json::truthy(messages) {
                let uuids = match &messages["uuids"] {
                    Value::Array(uuids) => uuids,
                    Value::Null => return Err(Error::type_error("Cannot read properties of undefined (reading 'length')")),
                    _ => return Err(Error::type_error("h.uuids.some is not a function")),
                };
                let (Some(head), Some(tail)) = (uuids.first(), uuids.last()) else { continue };
                if !uuids.iter().all(|u| u.as_str().is_some_and(|u| self.entries.contains_key(u))) {
                    continue;
                }
                let anchor = &messages["anchorUuid"];
                for (i, uuid) in uuids.iter().enumerate() {
                    self.hang(uuid, i.checked_sub(1).map_or(anchor, |i| &uuids[i]));
                }
                (anchor, head, tail)
            } else if json::truthy(segment) {
                self.hang(&segment["headUuid"], &segment["anchorUuid"]);
                (&segment["anchorUuid"], &segment["headUuid"], &segment["tailUuid"])
            } else {
                continue;
            };
            let after: Vec<Value> = self.entries.iter().filter(|(uuid, e)| *anchor != Value::Null && e["parentUuid"] == *anchor && head != uuid.as_str()).map(|(uuid, _)| uuid.as_str().into()).collect();
            for uuid in after {
                self.hang(&uuid, tail);
            }
        }
        Ok(())
    }

    /// From an entry to the root.
    fn up(&self, from: Index) -> IndexSet<Index> {
        let mut seen = IndexSet::new();
        let mut at = Some(from);
        while let Some(i) = at
            && seen.insert(i)
        {
            at = self.parent(i);
        }
        seen
    }
    fn nearest_message(&self, from: Index) -> Option<Index> {
        let mut seen = HashSet::new();
        let mut at = from;
        while !self.is(at, "user") && !self.is(at, "assistant") {
            if !seen.insert(at) {
                return None;
            }
            at = self.parent(at)?;
        }
        Some(at)
    }
    /// The last of the main conversation's ends; of all the ends when it has none.
    fn leaf(&self) -> Option<Index> {
        let parents: HashSet<&str> = self.entries.values().filter_map(|e| e["parentUuid"].as_str()).collect();
        let ends = (0..self.entries.len()).filter(|i| self.entries.get_index(*i).is_some_and(|(uuid, _)| !parents.contains(uuid.as_str())));
        let leaves: Vec<Index> = ends.filter_map(|end| self.nearest_message(end)).collect();
        let last = |list: &mut dyn Iterator<Item = &Index>| list.max_by_key(|i| self.lines[**i]).copied();
        let mut main = leaves.iter().filter(|i| !["isSidechain", "teamName", "isMeta"].iter().any(|key| self.flag(**i, key)));
        last(&mut main).or_else(|| last(&mut leaves.iter()))
    }

    fn message_id(&self, i: Index) -> Option<&str> {
        self.at(i)["message"]["id"].as_str().filter(|id| !id.is_empty() && self.is(i, "assistant"))
    }
    /// Puts back what a turn with parallel tools left off the chain. The CLI writes one entry for each block of a response,
    /// one hanging from the other, and each result hangs from its own call: the way up from the last message meets only one
    /// result, and none of the calls after the one it answers. They go after the response's last entry on the chain.
    fn with_parallel_tools(&self, chain: Vec<Index>) -> Vec<Index> {
        let mut seen: HashSet<Index> = chain.iter().copied().collect();
        let anchors: IndexMap<&str, Index> = chain.iter().filter_map(|i| Some((self.message_id(*i)?, *i))).collect();
        let mut responses: HashMap<&str, Vec<Index>> = HashMap::new();
        let mut results: HashMap<Index, Vec<Index>> = HashMap::new();
        for i in 0..self.entries.len() {
            if let Some(id) = self.message_id(i) {
                responses.entry(id).or_default().push(i);
            } else if self.is(i, "user") && self.has_result(i) && let Some(call) = self.parent(i) {
                results.entry(call).or_default().push(i);
            }
        }
        let mut inserts: HashMap<Index, Vec<Index>> = HashMap::new();
        for (id, anchor) in &anchors {
            let group = responses.get(id).map(Vec::as_slice).unwrap_or_default();
            let left = |of: &mut dyn Iterator<Item = &Index>| {
                let mut left: Vec<Index> = of.copied().filter(|i| !seen.contains(i)).collect();
                left.sort_by_key(|i| self.at(*i)["timestamp"].as_str().unwrap_or_default());
                left
            };
            let mut calls = left(&mut group.iter());
            calls.extend(left(&mut group.iter().filter_map(|i| results.get(i)).flatten()));
            seen.extend(&calls);
            inserts.insert(*anchor, calls);
        }
        chain.into_iter().flat_map(|i| std::iter::once(i).chain(inserts.remove(&i).unwrap_or_default())).collect()
    }
    fn has_result(&self, i: Index) -> bool {
        self.at(i)["message"]["content"].as_array().is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"))
    }
}

/// The conversation the last message ends, without what the user does not see.
pub(super) fn messages(entries: Vec<Value>, system: bool) -> Result<Vec<SessionMessage>> {
    let mut tree = Tree::new(entries);
    tree.relink()?;
    let Some(leaf) = tree.leaf() else { return Ok(vec![]) };
    let chain: Vec<Index> = tree.up(leaf).into_iter().rev().collect();
    let shown = |i: &Index| (tree.is(*i, "user") || tree.is(*i, "assistant") || system && tree.is(*i, "system")) && !["isMeta", "isSidechain", "teamName"].iter().any(|key| tree.flag(*i, key));
    Ok(tree.with_parallel_tools(chain).into_iter().filter(shown).map(|i| message(tree.at(i))).collect())
}
fn message(entry: &Value) -> SessionMessage {
    let text = |key: &str| entry[key].as_str().unwrap_or_default().to_string();
    let summary = (entry["isCompactSummary"] == true).then_some(true);
    SessionMessage {
        type_: text("type"),
        uuid: text("uuid"),
        session_id: entry.get("sessionId").cloned(),
        message: entry.get("message").cloned(),
        parent_tool_use_id: None,
        parent_agent_id: None,
        is_compact_summary: summary,
        is_meta: summary,
        timestamp: entry.get("timestamp").cloned(),
        origin: entry.get("origin").filter(|o| json::truthy(o)).cloned(),
    }
}
