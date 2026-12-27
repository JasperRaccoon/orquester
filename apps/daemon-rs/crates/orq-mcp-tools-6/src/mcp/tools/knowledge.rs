//! Port of apps/daemon/src/mcp/tools/knowledge.ts
//!
//! Catalog family `knowledge` (specs 2026-10-23-knowledge-graph-plugin-design, 2026-10-27-knowledge-retrieval-phase0-1-design,
//! 2026-10-27-knowledge-phase2-cross-graph-design, 2026-12-03-knowledge-multiple-graphs-design): the shared knowledge base for in-chat
//! agents (`knowledge_search`, `_get`, `_save`, `_update`, `_delete`, `_merge`, `_collections`, `_insights`) and the two tools of the
//! plugin's own indexing sessions, `knowledge_worker_next_task` and `knowledge_worker_submit`. Chat-only.
//!
//! - **Gating** is the manifest's (`session_tools/manifest.rs`): the family only while the plugin is on; search, get, insights, update,
//!   delete and merge only to a chat that sees a collection; the worker tools only, and alone, to a worker session. The routes enforce
//!   the same on the server (visibility, `KNOWLEDGE_NOT_A_WORKER`), and every refusal they answer comes back here as a clean tool error.
//! - **Visibility** is resolved by the daemon from the calling session: every request names it (`sessionId` in the body or the query)
//!   besides carrying the call's agent principal.
//! - **Graphs**: the tools not addressed by an entry id take `graph` (a name or id), sent as `?graph=`. Left out, the daemon answers from
//!   the one graph the chat can search (else the one it knows), and refuses in one line naming them when it could mean several. A tool
//!   addressed by entry id needs none. A graph the chat does not know answers exactly like one that does not exist.
//! - **Results are compact text**: a few short lines per hit (collections by name, how strongly and by which signals it matched, a
//!   one-line snippet, the entry's ready-made citation) and a paging footer; full text only through `knowledge_get`, in windows of a body.
//! - **Older daemons** answer without the retrieval fields (match, total, cursor, similar entries) or the phase 2 ones (disagreements,
//!   novelty, clusters, merged and similar concepts): whatever is absent is left out of the text, never guessed; a daemon without the
//!   insights route says so.
//! - **No card**: saving, editing, deleting and merging are Act; they change only the knowledge base, and saving must stay fast.
//! - **Worker tasks in parts**: a task whose instructions and input would make a result larger than `KNOWLEDGE_WORKER_RESULT_MAX` (Claude
//!   Code moves a larger one out of the model's sight) is shown in parts; `knowledge_worker_next_task` with `taskId` and `part` reads a
//!   part of the task the chat holds, which the daemon answers without waiting, leasing or counting anything.
//!
//! Everything goes through `DaemonApi` (D-1): this module uses types and pure contracts only.
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{
    KNOWLEDGE_COLLECTION_DESCRIPTION_MAX, KNOWLEDGE_COLLECTION_NAME_MAX, KNOWLEDGE_COLLECTIONS_MAX, KNOWLEDGE_ENTRY_MAX_BYTES, KNOWLEDGE_FILTER_MAX_VALUES,
    KNOWLEDGE_GRAPH_NAME_MAX, KNOWLEDGE_MERGE_MAX_ENTRIES, KNOWLEDGE_SAVE_MAX_ENTRIES, KNOWLEDGE_SEARCH_MAX_LIMIT, KNOWLEDGE_SIMILAR_MAX_EXAMPLES,
    KNOWLEDGE_TITLE_MAX, KNOWLEDGE_WORKER_PART_MAX, KnowledgeCitationEntry, KnowledgeClusterRef, KnowledgeCollectionsResponse, KnowledgeConceptDetail,
    KnowledgeConceptPair, KnowledgeConceptPosition, KnowledgeConceptRef, KnowledgeContradiction, KnowledgeContradictionSource, KnowledgeDisagreement,
    KnowledgeEntryDetail, KnowledgeEntryMeta, KnowledgeEntrySummary, KnowledgeInsightsResponse, KnowledgeInsightsTotals, KnowledgeItem,
    KnowledgeItemResponse, KnowledgeLinkState, KnowledgeMatchBand, KnowledgeMergeRequest, KnowledgeMergeResponse, KnowledgeNewCollection, KnowledgeNovelty,
    KnowledgeRelatedReason, KnowledgeSaveItem, KnowledgeSaveLinking, KnowledgeSaveRequest, KnowledgeSaveResponse, KnowledgeSaveStatus,
    KnowledgeSearchFilters, KnowledgeSearchHit, KnowledgeSearchRequest, KnowledgeSearchResponse, KnowledgeSearchSort, KnowledgeSimilarEntry,
    KnowledgeWorkerNextRequest, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitRequest, KnowledgeWorkerSubmitResponse, KnowledgeWorkerTask, ToolsetId,
    UpdateKnowledgeEntryRequest, knowledge_citation, knowledge_routes, knowledge_worker_text_size,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error, expect_ok};
use orq_mcp_1::mcp::result::{cap_text, clip_text};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, DESTRUCTIVE, MUTATING, OrquesterTool, READ_ONLY, ScopeClaim, ScopeReads, Tier, ToolAnnotations, ToolCaller,
    ToolResultKind, ToolSpec, closed_world, define_tool,
};
use rt::json::{self, Value};
use rt::{Regex, Result, base64, buffer, date, num, promise, str16};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;
use std::sync::LazyLock;
use zod::{Schema, ZodRawShape, z};

// --- Limits of what the tools render ---

/// A snippet is shown on one line, at most this many characters.
const KNOWLEDGE_SNIPPET_CHARS: i64 = 280;
/// A concept description in a search hit or a list.
const DESCRIPTION_CHARS: i64 = 200;
/// A disagreement's note (an LLM checker's sentence of up to 500 characters, or a graph edge's context): long enough for the point of
/// disagreement, cut at a sentence or word end.
const NOTE_CHARS: i64 = 400;
/// A concept's own description in `knowledge_get` (myKG merges descriptions: they can grow).
const CONCEPT_DESCRIPTION_CHARS: i64 = 2_000;
/// A concept, type, edge or attribute name, or an alias, wherever it is shown (myKG's, unbounded).
const NAME_CHARS: i64 = 120;
/// `knowledge_get` shows at most this many UTF-8 bytes of body text, split across the entries it reads.
const KNOWLEDGE_GET_BODY_MAX_BYTES: i64 = 48_000;
/// A whole `knowledge_get` answer stays under this many bytes (text results are not capped by the executor; MAX_RESULT_BYTES is
/// 60 000): with several ids, the body window shrinks to leave room for what is around the bodies.
const KNOWLEDGE_GET_OUTPUT_MAX_BYTES: i64 = 57_000;
/// Room kept for a body window's footer line (its numbers are at most six digits each).
const WINDOW_FOOTER_BYTES: i64 = 100;
/// Ids one `knowledge_get` call reads.
const KNOWLEDGE_GET_MAX_IDS: usize = 5;
/// Lists inside one `knowledge_get` answer: reading one item, and each of several.
const GET_LIST_MAX: usize = 12;
const GET_LIST_MAX_SEVERAL: usize = 4;
/// A concept's summary positions and its family's, reading one item or several (a family's are written for up to 12 entries; a
/// summary's for up to 8): every one, the reader's own first.
const GET_POSITIONS_MAX: usize = 20;
/// Similar entries shown with an entry (the daemon sends up to 8): reading one, and each of several.
const GET_SIMILAR_MAX: usize = 8;
const GET_SIMILAR_MAX_SEVERAL: usize = 4;
/// Entries it disagrees with shown with an entry (the daemon sends up to 20), each with its note: every one, reading one entry or
/// several (with several, compactly).
const GET_DISAGREEMENTS_MAX: usize = 20;
/// A disagreement's note when `knowledge_get` reads several entries (one line each).
const COMPACT_NOTE_CHARS: i64 = 240;
/// A title quoted in a list line (a search hit's own title line uses KNOWLEDGE_TITLE_MAX).
const LIST_TITLE_CHARS: i64 = 100;
/// A paging cursor, in characters (the daemon's is a short base64url token).
const KNOWLEDGE_CURSOR_MAX_CHARS: usize = 1_000;
/// A date bound: an ISO date or date-time (the daemon's filter rule, `knowledge/search/filters.rs`).
static ISO_DATE: LazyLock<&'static Regex> = LazyLock::new(|| rt::re!(r"^\d{4}-\d{2}-\d{2}(?:[T ][\d:.]+(?:Z|[+-]\d{2}:?\d{2})?)?$"));
static YEAR: LazyLock<&'static Regex> = LazyLock::new(|| rt::re!(r"^\d{4}$"));
/// A query, in characters (the search's own `KNOWLEDGE_QUERY_MAX`).
const KNOWLEDGE_QUERY_MAX_CHARS: usize = 1_000;
/// A save item's metadata, in characters: the store's limits (`knowledge/store/validate.rs`), which refuse the whole batch.
const KIND_MAX_CHARS: usize = 40;
const AUTHOR_MAX_CHARS: usize = 120;
const HANDLE_MAX_CHARS: usize = 64;
const URL_MAX_CHARS: usize = 2_048;
/// Collections an agent may create in one save.
const KNOWLEDGE_NEW_COLLECTIONS_MAX: usize = 10;
/// A worker answer, in characters.
const KNOWLEDGE_WORKER_ANSWER_MAX_CHARS: usize = 2_000_000;
/// A collection reference: a name (≤ 60) or an id.
const COLLECTION_REF_MAX: usize = 64;
/// Entries one `knowledge_delete` call removes.
const KNOWLEDGE_DELETE_MAX_IDS: usize = 50;
/// Items per `knowledge_insights` list: at most (the route takes up to 50), and by default.
const KNOWLEDGE_INSIGHTS_MAX_LIMIT: i64 = 20;
const KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT: i64 = 10;
/// Contradicting concept pairs shown for one disagreement; concepts shown for one bridge; an entry's new concepts (the daemon sends up
/// to 8).
const CONTRADICTION_PAIRS_MAX: usize = 3;
const INSIGHT_CONCEPTS_MAX: usize = 5;
const NOVELTY_CONCEPTS_MAX: usize = 8;
/// Entry ids a concept lists beyond the entries it shows in full.
const CONCEPT_ENTRY_IDS_MAX: usize = 200;

// --- Helpers ---

/// Collection id → name.
type Names = IndexMap<String, String>;

fn tool_error(code: &str, message: impl Into<String>) -> rt::Error {
    ToolError::new(code, message).into()
}

/// The calling chat: every knowledge route resolves visibility (and workers) from it.
fn session_id_of(caller: &ToolCaller, tool: &str) -> Result<String> {
    match caller.thread() {
        Some(caller) => Ok(caller.thread_id.clone()),
        None => Err(tool_error("TOOL_NOT_FOUND", format!("{tool} is a chat tool."))),
    }
}

async fn call<T: DeserializeOwned>(api: &dyn DaemonApi, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<T> {
    expect_ok(api.request(method, path, opts).await?)
}

fn with_query(query: IndexMap<String, String>) -> DaemonRequestOptions {
    DaemonRequestOptions { query: Some(query), ..Default::default() }
}

fn with_body(body: &impl Serialize) -> DaemonRequestOptions {
    DaemonRequestOptions { body: Some(json::to_value(body)), ..Default::default() }
}

/// `?graph=` of a knowledge route: the graph a tool call names; none: the daemon resolves the chat's own.
fn graph_query(graph: Option<&str>) -> IndexMap<String, String> {
    graph.map(|graph| ("graph".to_owned(), graph.to_owned())).into_iter().collect()
}

/// `?sessionId=`, and [`graph_query`]'s.
fn session_query(session_id: &str, graph: Option<&str>) -> IndexMap<String, String> {
    let mut query = IndexMap::from([("sessionId".to_owned(), session_id.to_owned())]);
    query.extend(graph_query(graph));
    query
}

/// A graph as the calling chat knows it.
#[derive(Clone)]
struct KnownGraph {
    id: String,
    name: String,
    description: String,
    searchable: bool,
}

/// The list `key` of a knowledge route's answer; none on a failed read.
async fn listed(api: &dyn DaemonApi, path: &str, opts: DaemonRequestOptions, key: &str) -> Vec<Value> {
    match api.request(DaemonMethod::Get, path, opts).await {
        Ok(res) if res.status < 400 => json::get_array(&res.body, &[key]).cloned().unwrap_or_default(),
        _ => vec![],
    }
}

/// The graphs the calling chat knows (multiple graphs spec, "Who sees what"); none on a failed read.
async fn known_graphs(api: &dyn DaemonApi) -> Vec<KnownGraph> {
    let graphs = listed(api, knowledge_routes::GRAPHS, DaemonRequestOptions::default(), "graphs").await;
    let known = |graph: &Value| {
        Some(KnownGraph {
            id: json::get_str(graph, &["id"])?.to_owned(),
            name: json::get_str(graph, &["name"])?.to_owned(),
            description: json::get_str(graph, &["description"]).unwrap_or_default().to_owned(),
            searchable: json::truthy_opt(graph.get("searchable")),
        })
    };
    graphs.iter().filter_map(known).collect()
}

/// One graph's collections, by id and name.
async fn collections_of(api: Rc<dyn DaemonApi>, graph: Option<String>) -> Vec<(String, String)> {
    let collections = listed(&*api, knowledge_routes::COLLECTIONS, with_query(graph_query(graph.as_deref())), "collections").await;
    let named = |collection: &Value| Some((json::get_str(collection, &["id"])?.to_owned(), json::get_str(collection, &["name"])?.to_owned()));
    collections.iter().filter_map(named).collect()
}

/// id → name of every collection of every graph the chat knows (collection ids are unique across graphs, so an entry read by its id
/// needs no graph); on a failed read the ids stand for themselves (the answer still goes out).
async fn collection_names(api: &Rc<dyn DaemonApi>) -> Names {
    let graphs = known_graphs(&**api).await;
    // One graph (or a daemon answering none): the chat's own, as the daemon resolves it.
    let lists = if graphs.len() > 1 {
        promise::all_settled(graphs.into_iter().map(|graph| collections_of(api.clone(), Some(graph.id)))).await
    } else {
        vec![collections_of(api.clone(), None).await]
    };
    lists.into_iter().flatten().collect()
}

fn one_line(value: &str) -> String {
    str16::trim(&rt::re!(r"\s+", "g").replace(value, " ")).to_owned()
}

/// `one_line` in at most `max` characters.
fn clipped(value: &str, max: i64) -> String {
    clip_text(&one_line(value), max)
}

/// A graph name on one line, clipped: concept, type, edge and attribute names come from myKG unbounded.
fn label(value: &str) -> String {
    clipped(value, NAME_CHARS)
}

/// `: <description>` on one line; "" for none.
fn described(description: Option<&str>) -> String {
    json::non_empty(description).map_or_else(String::new, |description| format!(": {}", clipped(description, DESCRIPTION_CHARS)))
}

fn without_at(handle: &str) -> String {
    rt::re!(r"^@+").replace(handle, "")
}

fn fixed2(value: f64) -> String {
    num::to_fixed(value, 2)
}

/// The plural "s".
const fn s(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// `<lead>+N more` when `total` is over what is `shown`, else "".
fn more_than(total: usize, shown: usize, lead: &str) -> String {
    if total > shown { format!("{lead}+{} more", total - shown) } else { String::new() }
}

/// A note on one line in at most `max` code points ([`NOTE_CHARS`] by default); a longer one is cut after its last sentence that ends
/// past half of that, else at its last word, and ends in "…".
fn note_text(note: &str, max: i64) -> String {
    let text = one_line(note);
    let head = cap_text(&text, max - 1);
    if !head.truncated {
        return text;
    }
    let head = head.text;
    let past_half = |unit: usize| unit >= str16::len(head) / 2;
    if let Some(sentence) = rt::re!(r"[.!?;](?=\s)", "g").match_all(head).last().filter(|sentence| past_half(sentence.index())) {
        return format!("{} …", &head[..sentence.end()]);
    }
    let cut = match head.rfind(' ') {
        Some(space) if past_half(str16::unit_index(head, space)) => &head[..space],
        _ => head,
    };
    format!("{}…", rt::re!(r"[\s,;:—–-]+$", "u").replace(cut, ""))
}

/// "Om Patel (@om_patel5)", "@om_patel5", "Om Patel" or "".
fn author_label(meta: &KnowledgeEntryMeta) -> String {
    let author = json::non_empty(meta.author.as_deref()).map(one_line).unwrap_or_default();
    let handle = json::non_empty(meta.handle.as_deref()).map(|handle| format!("@{}", without_at(&one_line(handle)))).unwrap_or_default();
    match (author.is_empty(), handle.is_empty()) {
        (false, false) => format!("{author} ({handle})"),
        (false, true) => author,
        _ => handle,
    }
}

fn collection_name<'a>(id: &'a str, names: &'a Names) -> &'a str {
    names.get(id).map_or(id, String::as_str)
}

fn in_collections(ids: &[String], names: &Names) -> String {
    if ids.is_empty() {
        return "Unfiled".to_owned();
    }
    format!("in {}", ids.iter().map(|id| collection_name(id, names)).collect::<Vec<_>>().join(", "))
}

/// An entry's head line: id · kind · author · date · collections (· linking state when not linked).
fn entry_head(meta: &KnowledgeEntryMeta, names: &Names) -> String {
    let kind = one_line(&meta.kind);
    let mut parts = vec![meta.id.clone(), if kind.is_empty() { "note".to_owned() } else { kind }];
    let who = author_label(meta);
    if !who.is_empty() {
        parts.push(who);
    }
    if let Some(posted_at) = json::non_empty(meta.posted_at.as_deref()) {
        parts.push(str16::slice(posted_at, 0, 10).into_owned());
    }
    parts.push(in_collections(&meta.collections, names));
    if meta.link_state != KnowledgeLinkState::Linked {
        parts.push(format!("linking {}", meta.link_state));
    }
    parts.join(" · ")
}

/// An entry summary in a listed concept's entries: head, snippet, citation.
fn entry_block(entry: &KnowledgeEntrySummary, names: &Names) -> Vec<String> {
    let mut lines = vec![format!("- {}", entry_head(entry, names))];
    let snippet = clipped(&entry.snippet, KNOWLEDGE_SNIPPET_CHARS);
    if !snippet.is_empty() {
        lines.push(format!("  {snippet}"));
    }
    lines.push(format!("  cite: {}", entry.citation));
    lines
}

/// A title quoted on one line, clipped ([`LIST_TITLE_CHARS`] by default).
fn quoted_title(title: &str, max: i64) -> String {
    format!("\"{}\"", clipped(title, max))
}

/// `ke_… "Title"`, by id and title.
fn titled(id: &str, title: &str) -> String {
    format!("{id} {}", quoted_title(title, LIST_TITLE_CHARS))
}

fn hit_lines(hit: &KnowledgeSearchHit, index: usize, names: &Names) -> Vec<String> {
    let n = index + 1;
    match hit {
        KnowledgeSearchHit::Entry(hit) => {
            let entry = &hit.entry;
            let mut head = vec![entry_head(entry, names)];
            // An older daemon sends no match: the head stays as it was.
            if let Some(found) = &hit.r#match {
                head.push(found.band.to_string());
                if !found.via.is_empty() {
                    head.push(format!("via {}", found.via.iter().map(|signal| signal.as_str()).collect::<Vec<_>>().join("+")));
                }
            }
            let mut lines = vec![format!("{n}. {}", head.join(" · ")), format!("   {}", quoted_title(&entry.title, KNOWLEDGE_TITLE_MAX as i64))];
            let snippet = clipped(&entry.snippet, KNOWLEDGE_SNIPPET_CHARS);
            if !snippet.is_empty() {
                lines.push(format!("   {snippet}"));
            }
            if let Some(passage) = hit.r#match.as_ref().and_then(|found| found.passage) {
                lines.push(format!("   passage: chars {}–{} (chunk {}/{})", passage.start, passage.end, passage.chunk + 1, passage.chunks));
            }
            lines.push(format!("   cite: {}", entry.citation));
            lines
        }
        KnowledgeSearchHit::Concept(hit) => {
            let concept = &hit.concept;
            // An older daemon sends the ids only.
            let listed: Vec<String> = match &hit.entries {
                Some(entries) if !entries.is_empty() => entries.iter().map(|entry| titled(&entry.id, &entry.title)).collect(),
                _ => hit.entry_ids.clone(),
            };
            let entries = if listed.is_empty() { String::new() } else { format!(" · entries {}", listed.join(", ")) };
            let description = described(concept.description.as_deref());
            vec![format!("{n}. concept {} \"{}\" ({}){description}{entries}", concept.id, label(&concept.name), label(&concept.r#type))]
        }
    }
}

/// The offset of the page a cursor asks for (the daemon's base64url `{v, o, h}`), or `None` when it cannot be read.
fn cursor_offset(cursor: &str) -> Option<f64> {
    let value = json::parse(&buffer::to_utf8(&base64::decode(cursor))).ok()?;
    json::get_num(&value, &["o"]).filter(|offset| num::is_integer(*offset) && *offset >= 0.0)
}

/// Where this page's entries sit among every matching entry (`total` counts entries only: concept hits come on top of them), the next
/// page's cursor, and a hint to narrow a long list.
fn paging_footer(total: i64, shown: usize, concepts: usize, next_cursor: Option<&str>, cursor: Option<&str>) -> Vec<String> {
    let next_cursor = json::non_empty(next_cursor);
    let mut lines = vec![];
    if shown > 0 {
        // The last page ends at the total even when its cursor cannot be read.
        let start = match cursor {
            None => Some(0.0),
            Some(cursor) => cursor_offset(cursor).or_else(|| next_cursor.is_none().then(|| (total - shown as i64).max(0) as f64)),
        };
        let range = match start {
            None => shown.to_string(),
            Some(start) => format!("{}–{}", num::to_string(start + 1.0), num::to_string(start + shown as f64)),
        };
        let not_counted = if concepts > 0 { format!(" (the {concepts} concept{} not counted)", s(concepts)) } else { String::new() };
        lines.push(format!("Showing entries {range} of {total} matching{not_counted}."));
    }
    if let Some(next_cursor) = next_cursor {
        lines.push(format!("Next page: cursor \"{next_cursor}\"."));
    }
    if total > shown as i64 {
        lines.push("Too many to read? Narrow it: a more specific query, collections, kinds, authors, years or dates.".to_owned());
    }
    lines
}

/// What the call asked beyond its words: the cursor it paged with, and whether filters narrowed it.
struct KnowledgeSearchAsked<'a> {
    cursor: Option<&'a str>,
    filtered: bool,
}

/// The search answer as the agent reads it.
fn render_search(response: &KnowledgeSearchResponse, names: &Names, asked: &KnowledgeSearchAsked<'_>) -> String {
    let searched: Vec<&str> = response.searched.iter().map(|id| collection_name(id, names)).collect();
    let over = if searched.is_empty() { "over no collection".to_owned() } else { format!("over {}", searched.join(", ")) };
    if response.hits.is_empty() {
        let filters = if asked.filtered { ", with these filters" } else { "" };
        return format!("No knowledge found ({over}{filters}). Don't answer as if it came from the knowledge base.");
    }
    let entries = response.hits.iter().filter(|hit| matches!(hit, KnowledgeSearchHit::Entry(_))).count();
    let concepts = response.hits.len() - entries;
    let mut counted = vec![];
    if entries > 0 || concepts == 0 {
        counted.push(entries_count(entries as i64));
    }
    if concepts > 0 {
        counted.push(format!("{concepts} concept{}", s(concepts)));
    }
    let mut lines =
        vec![format!("{} ({over}). Read one whole with knowledge_get; cite each entry you use with its cite link, verbatim.", counted.join(" and "))];
    let weak = |hit: &KnowledgeSearchHit| matches!(hit, KnowledgeSearchHit::Entry(hit) if hit.r#match.as_ref().is_some_and(|found| found.band == KnowledgeMatchBand::Weak));
    if response.hits.iter().any(weak) {
        lines.push("Weak hits may be unrelated: never cite one as evidence.".to_owned());
    }
    for (index, hit) in response.hits.iter().enumerate() {
        lines.extend(hit_lines(hit, index, names));
    }
    // An older daemon sends no total: no footer.
    if let Some(total) = response.total {
        lines.extend(paging_footer(total, entries, concepts, response.next_cursor.as_ref().and_then(Option::as_deref), asked.cursor));
    }
    lines.join("\n")
}

/// A place in a body: its offset in characters (UTF-16 units, as the daemon's passage offsets are) and in bytes.
#[derive(Clone, Copy)]
struct Place {
    unit: usize,
    byte: usize,
}

/// Where a window asked to start at `from` starts: within the body, and never between the halves of a surrogate pair (it moves back).
fn window_start(body: &str, from: i64) -> Place {
    let from = usize::try_from(from).unwrap_or(0);
    let mut unit = 0;
    for (byte, c) in body.char_indices() {
        if unit + c.len_utf16() > from {
            return Place { unit, byte };
        }
        unit += c.len_utf16();
    }
    Place { unit, byte: body.len() }
}

/// The window of `body` from `start` holding at most `max_bytes` UTF-8 bytes, never splitting a character; and the character offset it
/// ends at.
fn body_window(body: &str, start: Place, max_bytes: i64) -> (&str, usize) {
    let rest = &body[start.byte..];
    let mut unit = start.unit;
    for (byte, c) in rest.char_indices() {
        if (byte + c.len_utf8()) as i64 > max_bytes {
            return (&rest[..byte], unit);
        }
        unit += c.len_utf16();
    }
    (rest, unit)
}

/// Split `budget` bytes across bodies that need `needs` bytes: none gets more than it needs; what is left is shared evenly.
fn split_budget(needs: &[i64], budget: i64) -> Vec<i64> {
    let mut shares = vec![0; needs.len()];
    let mut order: Vec<(i64, usize)> = needs.iter().copied().enumerate().map(|(index, need)| (need, index)).collect();
    order.sort();
    let mut left = budget.max(0);
    let count = order.len();
    for (position, (need, index)) in order.into_iter().enumerate() {
        let share = need.min(left / (count - position) as i64);
        shares[index] = share;
        left -= share;
    }
    shares
}

/// A body window's footer: where it sits, and the offset to continue from when it is cut.
fn window_footer(start: usize, end: usize, length: usize, from: i64) -> Option<String> {
    if from > length as i64 {
        return Some(format!("[from={from} is past the end: the body has {length} chars]"));
    }
    if end < length {
        return Some(format!("[chars {start}–{end} of {length} — continue with from={end}]"));
    }
    (start > 0).then(|| format!("[chars {start}–{end} of {length}, the end]"))
}

/// Concept names as one list shows them: a name that repeats in it (compared without case) carries its type, so "TikTok, TikTok" reads
/// "TikTok (Channel), TikTok (Organization)".
fn concept_labels(concepts: &[KnowledgeConceptRef]) -> Vec<String> {
    let key = |concept: &KnowledgeConceptRef| one_line(&concept.name).to_lowercase();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for concept in concepts {
        *counts.entry(key(concept)).or_default() += 1;
    }
    concepts.iter().map(|concept| if counts[&key(concept)] > 1 { concept_name(concept) } else { label(&concept.name) }).collect()
}

/// "meaning 0.91", "shares concepts A (distinctive), B +2 more", "same author".
fn reason_text(reason: &KnowledgeRelatedReason) -> String {
    match reason {
        KnowledgeRelatedReason::Meaning { similarity } => format!("meaning {}", fixed2(*similarity)),
        KnowledgeRelatedReason::Author { .. } => "same author".to_owned(),
        KnowledgeRelatedReason::Contradicts { note, .. } => match json::non_empty(note.as_deref()) {
            Some(note) => format!("disagrees: {}", note_text(note, NOTE_CHARS)),
            None => "disagrees".to_owned(),
        },
        KnowledgeRelatedReason::Concepts { concepts, shared, distinctive } => {
            // Few entries have a distinctive concept (absent from an older daemon): it says more than a common one.
            let distinctive: HashSet<&str> = distinctive.iter().flatten().map(|concept| concept.id.as_str()).collect();
            let shown = &concepts[..concepts.len().min(3)];
            let marked = |(concept, name): (&KnowledgeConceptRef, String)| {
                if distinctive.contains(concept.id.as_str()) { format!("{name} (distinctive)") } else { name }
            };
            let named: Vec<String> = shown.iter().zip(concept_labels(shown)).map(marked).collect();
            let shared = usize::try_from(*shared).unwrap_or(0);
            if named.is_empty() {
                return format!("shares {shared} concept{}", s(shared));
            }
            format!("shares concept{} {}{}", s(shared), named.join(", "), more_than(shared, named.len(), " "))
        }
    }
}

/// One similar entry: id, title and every reason on one line, its citation on the next.
fn similar_lines(item: &KnowledgeSimilarEntry) -> Vec<String> {
    let mut head = vec![format!("- {}", entry_ref(&item.entry))];
    head.extend(item.reasons.iter().map(reason_text));
    vec![head.join(" · "), format!("  cite: {}", item.entry.citation)]
}

/// "Alternatives pages (Tactic)".
fn concept_name(concept: &KnowledgeConceptRef) -> String {
    format!("{} ({})", label(&concept.name), label(&concept.r#type))
}

/// "Alternatives pages (Tactic) [tactic-alternatives]".
fn concept_with_id(concept: &KnowledgeConceptRef) -> String {
    format!("{} [{}]", concept_name(concept), concept.id)
}

/// `ke_… "Title"`.
fn entry_ref(entry: &KnowledgeEntryMeta) -> String {
    titled(&entry.id, &entry.title)
}

fn entries_count(size: i64) -> String {
    format!("{size} entr{}", if size == 1 { "y" } else { "ies" })
}

/// `cluster "Paid ads" (12 entries)`, or `an unlabelled cluster (3 entries)`.
fn cluster_text(cluster: &KnowledgeClusterRef) -> String {
    let name = match json::non_empty(cluster.label.as_deref()) {
        Some(name) => format!("cluster \"{}\"", label(name)),
        None => "an unlabelled cluster".to_owned(),
    };
    format!("{name} ({})", entries_count(cluster.size))
}

/// Where a disagreement comes from: the concept graph's `contradicts` edges, or an LLM pair check.
const fn contradiction_source(source: KnowledgeContradictionSource) -> &'static str {
    match source {
        KnowledgeContradictionSource::Graph => "concept graph",
        KnowledgeContradictionSource::Checked => "LLM-checked",
    }
}

/// "A (Tactic) vs B (Tactic); C (Rule) vs D (Rule) +1 more", or `None` when there is none.
fn contradiction_pairs(pairs: &[KnowledgeConceptPair]) -> Option<String> {
    if pairs.is_empty() {
        return None;
    }
    let shown: Vec<String> =
        pairs.iter().take(CONTRADICTION_PAIRS_MAX).map(|pair| format!("{} vs {}", concept_name(&pair.from), concept_name(&pair.to))).collect();
    Some(format!("{}{}", shown.join("; "), more_than(pairs.len(), shown.len(), " ")))
}

/// A disagreement's note, its concept pairs, indented under its head line.
fn contradiction_detail(note: Option<&str>, pairs: &[KnowledgeConceptPair], indent: &str) -> Vec<String> {
    let mut lines = vec![];
    if let Some(note) = json::non_empty(note) {
        lines.push(format!("{indent}note: {}", note_text(note, NOTE_CHARS)));
    }
    if let Some(concepts) = contradiction_pairs(pairs) {
        lines.push(format!("{indent}concepts: {concepts}"));
    }
    lines
}

/// One entry this one disagrees with: id, title, source and its other reasons; the note, concept pairs and citation below.
fn disagree_lines(item: &KnowledgeSimilarEntry) -> Vec<String> {
    let mut sources = IndexSet::new();
    let mut others = vec![];
    let mut details = vec![];
    for reason in &item.reasons {
        if let KnowledgeRelatedReason::Contradicts { source, pairs, note } = reason {
            sources.insert(contradiction_source(*source).to_owned());
            details.extend(contradiction_detail(note.as_deref(), pairs, "  "));
        } else {
            others.push(reason_text(reason));
        }
    }
    let mut head = vec![format!("- {}", entry_ref(&item.entry))];
    head.extend(sources);
    head.extend(others);
    let mut lines = vec![head.join(" · ")];
    lines.extend(details);
    lines.push(format!("  cite: {}", item.entry.citation));
    lines
}

fn disagrees(item: &KnowledgeSimilarEntry) -> bool {
    item.reasons.iter().any(|reason| matches!(reason, KnowledgeRelatedReason::Contradicts { .. }))
}

/// One entry of `disagreements`: id, title, source and closeness; the note, concept pairs and citation below.
fn disagreement_lines(item: &KnowledgeDisagreement) -> Vec<String> {
    let meaning = item.similarity.map_or_else(String::new, |similarity| format!(" · meaning {}", fixed2(similarity)));
    let mut lines = vec![format!("- {} · {}{meaning}", entry_ref(&item.entry), contradiction_source(item.source))];
    lines.extend(contradiction_detail(item.note.as_deref(), &item.pairs, "  "));
    lines.push(format!("  cite: {}", item.entry.citation));
    lines
}

/// One entry of `disagreements` when several entries are read: its head and its note (cut shorter), else its concept pairs; no citation
/// (reading that entry gives it).
fn compact_disagreement_lines(item: &KnowledgeDisagreement) -> Vec<String> {
    let mut lines = vec![format!("- {} · {}", entry_ref(&item.entry), contradiction_source(item.source))];
    if let Some(note) = json::non_empty(item.note.as_deref()) {
        lines.push(format!("  note: {}", note_text(note, COMPACT_NOTE_CHARS)));
    } else if let Some(concepts) = contradiction_pairs(&item.pairs) {
        lines.push(format!("  concepts: {concepts}"));
    }
    lines
}

/// `New here: A (Tactic), B (Rule) · in cluster "Paid ads" (12 entries)`.
fn novelty_line(novelty: &KnowledgeNovelty) -> String {
    let shown: Vec<String> = novelty.new_concepts.iter().take(NOVELTY_CONCEPTS_MAX).map(concept_name).collect();
    let mut line = "New here: ".to_owned();
    if shown.is_empty() {
        line += "no concept of its own";
    } else {
        line += &shown.join(", ");
        line += &more_than(novelty.new_concepts.len(), shown.len(), " ");
    }
    if let Some(cluster) = &novelty.cluster {
        line += &format!(" · in {}", cluster_text(cluster));
    }
    line
}

/// An entry's lines down to its body's separator. Reading on (`from` > 0) shows only the head: the concepts and neighbours came with the
/// first window.
fn entry_lines(detail: &KnowledgeEntryDetail, names: &Names, from: i64, several: bool) -> Vec<String> {
    let entry = &detail.entry;
    let mut lines =
        vec![format!("cite: {}", detail.citation), format!("entry {}", entry_head(entry, names)), format!("Title: {}", one_line(&entry.title))];
    if let Some(url) = json::non_empty(entry.url.as_deref()) {
        lines.push(format!("URL: {url}"));
    }
    if from == 0 {
        lines.extend(neighbour_lines(detail, names, several));
    }
    lines.push("---".to_owned());
    lines
}

/// What surrounds an entry: its concepts, what it adds, the entries it disagrees with or is similar to, possible duplicates.
fn neighbour_lines(detail: &KnowledgeEntryDetail, names: &Names, several: bool) -> Vec<String> {
    let mut lines = vec![];
    let list_max = if several { GET_LIST_MAX_SEVERAL } else { GET_LIST_MAX };
    if !detail.concepts.is_empty() {
        let shown: Vec<String> = detail.concepts.iter().take(list_max).map(concept_with_id).collect();
        lines.push(format!("Concepts: {}{}", shown.join(", "), more_than(detail.concepts.len(), shown.len(), ", ")));
    }
    // Absent from an older daemon.
    if let Some(novelty) = &detail.novelty {
        lines.push(novelty_line(novelty));
    }
    let duplicates = detail.possible_duplicates.as_deref().unwrap_or_default();
    if let Some(all_similar) = &detail.similar {
        let similar_max = if several { GET_SIMILAR_MAX_SEVERAL } else { GET_SIMILAR_MAX };
        // An entry it disagrees with is listed first, and only there: every one the daemon lists (`disagreements`), else (an older
        // daemon) the similar entries with a `contradicts` reason.
        let mut listed_elsewhere: HashSet<&str> = HashSet::new();
        if let Some(disagreements) = &detail.disagreements {
            let shown = &disagreements[..disagreements.len().min(GET_DISAGREEMENTS_MAX)];
            let total = usize::try_from(detail.disagreements_total.unwrap_or(0)).unwrap_or(0).max(disagreements.len());
            listed_elsewhere.extend(disagreements.iter().map(|item| item.entry.id.as_str()));
            if !shown.is_empty() {
                lines.push("Disagrees with:".to_owned());
                lines.extend(shown.iter().flat_map(if several { compact_disagreement_lines } else { disagreement_lines }));
                if total > shown.len() {
                    lines.push(format!("+{} more (knowledge_insights lists every contradiction)", total - shown.len()));
                }
            }
        } else {
            let disagreeing: Vec<&KnowledgeSimilarEntry> = all_similar.iter().filter(|item| disagrees(item)).take(similar_max).collect();
            listed_elsewhere.extend(disagreeing.iter().map(|item| item.entry.id.as_str()));
            if !disagreeing.is_empty() {
                lines.push("Disagrees with:".to_owned());
                lines.extend(disagreeing.into_iter().flat_map(disagree_lines));
            }
        }
        // A possible duplicate is listed once, below.
        listed_elsewhere.extend(duplicates.iter().map(|duplicate| duplicate.entry.id.as_str()));
        let similar: Vec<&KnowledgeSimilarEntry> =
            all_similar.iter().filter(|item| !listed_elsewhere.contains(item.entry.id.as_str()) && !disagrees(item)).take(similar_max).collect();
        if !similar.is_empty() {
            lines.push("Similar:".to_owned());
            lines.extend(similar.into_iter().flat_map(similar_lines));
        }
    } else if !detail.related.is_empty() {
        // An older daemon: the concept-related entries only.
        lines.push("Related:".to_owned());
        for related in detail.related.iter().take(list_max) {
            lines.push(format!("- {}", entry_head(related, names)));
            lines.push(format!("  cite: {}", related.citation));
        }
    }
    if !duplicates.is_empty() {
        lines.push("Possible duplicates (if one is the same content, knowledge_merge them):".to_owned());
        for duplicate in duplicates.iter().take(3) {
            let similarity = duplicate.similarity.map_or_else(String::new, |similarity| format!(" ({})", fixed2(similarity)));
            lines.push(format!("- {}{similarity}", entry_ref(&duplicate.entry)));
            lines.push(format!("  cite: {}", duplicate.entry.citation));
        }
    }
    lines
}

fn render_concept_detail(detail: &KnowledgeConceptDetail, names: &Names, list_max: usize) -> String {
    let concept = &detail.concept;
    let mut lines = vec![format!(
        "concept {} \"{}\" ({}) · confidence {} · {}",
        concept.id,
        label(&concept.name),
        label(&concept.r#type),
        fixed2(concept.confidence),
        in_collections(&detail.collections, names)
    )];
    // `A, B, +2 more`, at most `list_max` shown.
    let listing = |items: Vec<String>| format!("{}{}", items[..items.len().min(list_max)].join(", "), more_than(items.len(), list_max, ", "));
    if !concept.aliases.is_empty() {
        lines.push(format!("Aliases: {}", listing(concept.aliases.iter().map(|alias| label(alias)).collect())));
    }
    // Both absent from an older daemon.
    if let Some(merged) = detail.merged_from.as_ref().filter(|merged| !merged.is_empty()) {
        lines.push(format!("Merged from: {}", listing(merged.iter().map(concept_with_id).collect())));
    }
    if let Some(similar) = detail.similar_concepts.as_ref().filter(|similar| !similar.is_empty()) {
        let shown: Vec<String> = similar.iter().take(5).map(|other| format!("{} {}", concept_with_id(&other.concept), fixed2(other.similarity))).collect();
        lines.push(format!("Similar concepts: {}", shown.join(", ")));
    }
    // The neutral summary and each entry's own position (absent from an older daemon, or before it is written). With one, myKG's
    // description is left out: it is often one entry's claim stated as the concept's (that entry's position says it, attributed), and a
    // reader here would take it as fact.
    let citations: HashMap<&str, &str> = detail.entries.iter().map(|entry| (entry.id.as_str(), entry.citation.as_str())).collect();
    // Every position (up to GET_POSITIONS_MAX), one line each, in the daemon's order (a family's: the entries behind this concept
    // first). Reading several items: by entry id, the claim cut shorter.
    let compact = list_max < GET_LIST_MAX;
    let position_line = |position: &KnowledgeConceptPosition| {
        let who = label(position.author.as_deref().unwrap_or("unknown author"));
        let id = position.entry_id.as_str();
        if compact {
            return format!("- {who} [{id}]: {}", note_text(&position.claim, COMPACT_NOTE_CHARS));
        }
        let cite = citations.get(id).map_or_else(
            || knowledge_citation(KnowledgeCitationEntry { id, title: &position.title, author: position.author.as_deref(), handle: None }),
            |citation| (*citation).to_owned(),
        );
        format!("- {who}: {} {cite}", clipped(&position.claim, NOTE_CHARS))
    };
    let position_lines = |positions: &[KnowledgeConceptPosition]| {
        let mut out: Vec<String> = positions.iter().take(GET_POSITIONS_MAX).map(position_line).collect();
        if positions.len() > out.len() {
            out.push(format!("+{} more", positions.len() - out.len()));
        }
        out
    };
    if let Some(summary) = &detail.summary {
        lines.push(format!("Summary: {}", clipped(&summary.text, CONCEPT_DESCRIPTION_CHARS)));
        if !summary.positions.is_empty() {
            lines.push("Positions:".to_owned());
            lines.extend(position_lines(&summary.positions));
        }
    } else if let Some(description) = json::non_empty(concept.description.as_deref()) {
        lines.push(clip_text(str16::trim(description), CONCEPT_DESCRIPTION_CHARS));
    }
    // Its family: other concepts answering the same question, with every member entry's position (absent from an older daemon).
    if let Some(family) = &detail.family {
        let summary = family.summary.as_ref().map(|summary| format!(" — {}", clipped(&summary.text, CONCEPT_DESCRIPTION_CHARS)));
        lines.push(format!("Family: {}{}", label(&family.name), summary.unwrap_or_default()));
        let others: Vec<String> = family.concepts.iter().filter(|member| member.id != concept.id).map(concept_with_id).collect();
        if !others.is_empty() {
            lines.push(format!("Family members: {}", listing(others)));
        }
        if let Some(summary) = family.summary.as_ref().filter(|summary| !summary.positions.is_empty()) {
            lines.push("Family positions:".to_owned());
            lines.extend(position_lines(&summary.positions));
        }
    }
    let attribute = |(key, value): (&String, &str)| format!("{}: {}", label(key), clipped(value, DESCRIPTION_CHARS));
    let attributes: Vec<String> = concept.attributes.iter().take(list_max).map(|(key, held)| attribute((key, &held.value))).collect();
    if !attributes.is_empty() {
        lines.push(format!("Attributes: {}", attributes.join("; ")));
    }
    if !detail.entries.is_empty() {
        // Every visible entry counts (`entry_ids`; absent from an older daemon): the first (the newest; a Person's own entries first)
        // are shown in full, the others by id, so none goes missing from the list.
        let all: Vec<&str> = match &detail.entry_ids {
            Some(ids) => ids.iter().map(String::as_str).collect(),
            None => detail.entries.iter().map(|entry| entry.id.as_str()).collect(),
        };
        let shown = &detail.entries[..detail.entries.len().min(list_max)];
        let first = if concept.r#type.to_lowercase() == "person" { "their own first, the first" } else { "the newest" };
        lines.push(if all.len() > shown.len() { format!("Entries ({}; {first} {} in full):", all.len(), shown.len()) } else { "Entries:".to_owned() });
        lines.extend(shown.iter().flat_map(|entry| entry_block(entry, names)));
        let shown_ids: HashSet<&str> = shown.iter().map(|entry| entry.id.as_str()).collect();
        let others: Vec<&str> = all.into_iter().filter(|id| !shown_ids.contains(id)).collect();
        if !others.is_empty() {
            let listed = &others[..others.len().min(CONCEPT_ENTRY_IDS_MAX)];
            lines.push(format!("- also: {}{}", listed.join(", "), more_than(others.len(), listed.len(), ", ")));
        }
    }
    if !detail.neighbors.is_empty() {
        lines.push("Links:".to_owned());
        for neighbor in detail.neighbors.iter().take(list_max * 2) {
            let kind = label(&neighbor.edge.r#type);
            let arrow = if neighbor.edge.from == concept.id { format!("{kind} →") } else { format!("← {kind}") };
            lines.push(format!("- {arrow} {}", concept_with_id(&neighbor.concept)));
        }
    }
    lines.join("\n")
}

/// One id of a get call, and what the daemon answered, or its refusal.
type KnowledgeGetOutcome = (String, std::result::Result<KnowledgeItem, ToolError>);

/// The get answer as the agent reads it: each item (with several, under a numbered separator), an entry's body in a window from `from`.
/// The windows share [`KNOWLEDGE_GET_BODY_MAX_BYTES`], less when the text around them needs the room to stay under
/// [`KNOWLEDGE_GET_OUTPUT_MAX_BYTES`].
fn render_items(outcomes: &[KnowledgeGetOutcome], names: &Names, from: i64) -> String {
    let several = outcomes.len() > 1;
    let count = outcomes.len();
    let pieces: Vec<(String, Option<(&str, Place)>)> = outcomes
        .iter()
        .enumerate()
        .map(|(index, (id, outcome))| {
            let mut head = if several { vec![format!("=== {}/{count} {id} ===", index + 1)] } else { vec![] };
            let mut body = None;
            match outcome {
                Err(error) => head.push(format!("Not read: {} ({})", clipped(&error.message, DESCRIPTION_CHARS), error.code)),
                Ok(KnowledgeItem::Concept { concept }) => {
                    head.push(render_concept_detail(concept, names, if several { GET_LIST_MAX_SEVERAL } else { GET_LIST_MAX }));
                }
                Ok(KnowledgeItem::Entry { entry }) => {
                    head.extend(entry_lines(entry, names, from, several));
                    body = Some((entry.entry.body.as_str(), window_start(&entry.entry.body, from)));
                }
            }
            (head.join("\n"), body)
        })
        .collect();
    let around: i64 = pieces.iter().map(|(head, body)| head.len() as i64 + 2 + if body.is_some() { WINDOW_FOOTER_BYTES } else { 0 }).sum();
    let budget = KNOWLEDGE_GET_BODY_MAX_BYTES.min(KNOWLEDGE_GET_OUTPUT_MAX_BYTES - around);
    let needs: Vec<i64> = pieces.iter().filter_map(|(_, body)| *body).map(|(text, start)| (text.len() - start.byte) as i64).collect();
    let mut shares = split_budget(&needs, budget).into_iter();
    let out: Vec<String> = pieces
        .iter()
        .map(|(head, body)| {
            let Some((text, start)) = *body else { return head.clone() };
            let (shown, end) = body_window(text, start, shares.next().unwrap_or(0));
            let footer = window_footer(start.unit, end, str16::len(text), from);
            format!("{head}\n{shown}{}", footer.map(|footer| format!("\n{footer}")).unwrap_or_default())
        })
        .collect();
    let out = out.join(if several { "\n\n" } else { "\n" });
    // Only the text around the bodies can still be too long (several large concepts): cut it, and say so.
    if out.len() as i64 <= KNOWLEDGE_GET_OUTPUT_MAX_BYTES {
        return out;
    }
    let (kept, _) = body_window(&out, Place { unit: 0, byte: 0 }, KNOWLEDGE_GET_OUTPUT_MAX_BYTES - 100);
    format!("{kept}\n[… the rest is cut at the result limit: read fewer ids at once]")
}

/// The save answer: what was saved, what was already there (or may be: close in meaning), what was created.
fn render_save(response: &KnowledgeSaveResponse, names: Names) -> String {
    let mut all = names;
    all.extend(response.created_collections.iter().map(|created| (created.id.clone(), created.name.clone())));
    let saved = response.results.iter().filter(|result| result.status == KnowledgeSaveStatus::Saved).count();
    let duplicates = response.results.len() - saved;
    let already = if duplicates > 0 { format!(", {duplicates} already saved") } else { String::new() };
    let linking = match response.linking {
        KnowledgeSaveLinking::NotNeeded => "nothing to link".to_owned(),
        linking => format!("linking {linking}"),
    };
    let mut lines = vec![format!("Saved {}{already}; {linking}.", entries_count(saved as i64))];
    if !response.created_collections.is_empty() {
        let created: Vec<String> = response.created_collections.iter().map(|collection| format!("\"{}\"", collection.name)).collect();
        lines.push(format!("Created collection{} {}: tell the user.", s(created.len()), created.join(", ")));
    }
    for result in &response.results {
        let place = in_collections(&result.collections, &all);
        let (id, citation) = (&result.entry_id, &result.citation);
        if result.status != KnowledgeSaveStatus::Saved {
            lines.push(format!("- already saved as {id} (not saved again; the collections it is in now) · {place} · cite: {citation}"));
            continue;
        }
        lines.push(format!("- saved {id} · {place} · cite: {citation}"));
        // The similarity cluster it joins (absent from an older daemon; null when none yet).
        if let Some(Some(cluster)) = &result.cluster {
            lines.push(format!("  joins {}", cluster_text(cluster)));
        }
        // Close in meaning to an entry already there (absent from an older daemon).
        for similar in result.similar.iter().flatten() {
            lines.push(format!(
                "  possible duplicate of {} ({}) — if it is the same content, knowledge_merge the two",
                titled(&similar.entry_id, &similar.title),
                fixed2(similar.similarity)
            ));
        }
    }
    lines.join("\n")
}

/// The edit answer: what changed, the entry as it is now, its citation (relinking shows in the head).
fn render_update(detail: &KnowledgeEntryDetail, changed: &[String], names: &Names) -> String {
    let entry = &detail.entry;
    format!("Updated {}.\nentry {}\nTitle: {}\ncite: {}", changed.join(", "), entry_head(entry, names), one_line(&entry.title), detail.citation)
}

/// One id of a delete call: deleted (with the title it had), or refused (with the daemon's words).
type KnowledgeDeleteOutcome = (String, std::result::Result<String, String>);

/// The delete answer: what was deleted, what was not and why.
fn render_delete(outcomes: &[KnowledgeDeleteOutcome]) -> String {
    let deleted = outcomes.iter().filter(|(_, outcome)| outcome.is_ok()).count();
    let failed = outcomes.len() - deleted;
    let not_deleted = if failed > 0 { format!("; {failed} not deleted") } else { String::new() };
    let mut lines = vec![format!("Deleted {}{not_deleted}. Their cite links no longer resolve.", entries_count(deleted as i64))];
    lines.extend(outcomes.iter().map(|(id, outcome)| match outcome {
        Ok(title) => format!("- deleted {id} {}", quoted_title(title, NAME_CHARS)),
        Err(message) => format!("- not deleted {id}: {}", clipped(message, DESCRIPTION_CHARS)),
    }));
    lines.join("\n")
}

/// The merge answer: the entry kept as it is now, its citation, and what was deleted.
fn render_merge(response: &KnowledgeMergeResponse, names: &Names) -> String {
    let entry = &response.kept.entry;
    let (count, deleted) = (response.deleted.len(), response.deleted.join(", "));
    format!(
        "Merged {} entries into {}; deleted {deleted}. Their cite links no longer resolve: cite the kept one.\nentry {}\nTitle: {}\ncite: {}",
        count + 1,
        entry.id,
        entry_head(entry, names),
        one_line(&entry.title),
        response.kept.citation
    )
}

/// The collections of every graph the chat knows, graph by graph: where `graph` on knowledge_search and knowledge_save can point, and
/// which of them the chat only saves into.
fn render_graph_collections(sections: &[(KnownGraph, KnowledgeCollectionsResponse)]) -> String {
    let mut lines = vec![format!("{} knowledge graphs: pass graph (a name) to knowledge_search, knowledge_save and knowledge_insights.", sections.len())];
    for (graph, response) in sections {
        let save_only = if graph.searchable { "" } else { " (save only: this chat does not search it)" };
        lines.push(String::new());
        lines.push(format!("Graph \"{}\"{save_only}{}", one_line(&graph.name), described(Some(&graph.description))));
        lines.push(render_collections(response));
    }
    lines.join("\n")
}

/// Every collection, one line each.
fn render_collections(response: &KnowledgeCollectionsResponse) -> String {
    let count = response.collections.len();
    let mut lines = vec![format!("{count} collection{}, {} entries ({} unfiled).", s(count), response.total_entries, response.unfiled_count)];
    for collection in &response.collections {
        lines.push(format!("- {} ({}){}", one_line(&collection.name), collection.entry_count, described(Some(&collection.description))));
    }
    if count == 0 {
        lines.push("None yet: knowledge_save can create one (newCollections).".to_owned());
    }
    lines.join("\n")
}

/// One insights list: a head with what it is and how many (of how many before the limit), its items numbered; "none" when empty.
/// `render` gives an item's head line and the lines under it.
fn insights_section<T>(name: &str, gloss: &str, items: &[T], total: i64, render: impl Fn(&T) -> (String, Vec<String>)) -> Vec<String> {
    let all = usize::try_from(total).unwrap_or(0).max(items.len());
    if all == 0 {
        return vec![format!("{name}: none.")];
    }
    let count = if items.len() == all { all.to_string() } else { format!("{} of {all}", items.len()) };
    let mut lines = vec![format!("{name}, {gloss} ({count}):")];
    for (index, item) in items.iter().enumerate() {
        let (head, rest) = render(item);
        lines.push(format!("{}. {head}", index + 1));
        lines.extend(rest);
    }
    lines
}

/// How a contradiction's side is named: its author, else its handle, else its title (as a note names it).
fn side_name(entry: &KnowledgeEntrySummary) -> String {
    let author = one_line(entry.author.as_deref().unwrap_or_default());
    if !author.is_empty() {
        return label(&author);
    }
    let handle = without_at(str16::trim(entry.handle.as_deref().unwrap_or_default()));
    if handle.is_empty() { quoted_title(&entry.title, 60) } else { format!("@{}", label(&handle)) }
}

fn entry_refs<'a>(entries: impl IntoIterator<Item = &'a KnowledgeEntrySummary>) -> String {
    entries.into_iter().map(|entry| entry_ref(entry)).collect::<Vec<_>>().join("; ")
}

/// A contradiction's `also`, each entry once per side it joins: `also with jason (against Alex Nguyen): ke_… "…"`; an older daemon's
/// list without sides as `also: … (the same point)`.
fn also_lines(item: &KnowledgeContradiction) -> Vec<String> {
    if let Some(joins) = item.also_joins.as_ref().filter(|joins| !joins.a.is_empty() || !joins.b.is_empty()) {
        let (a, b) = (side_name(&item.a), side_name(&item.b));
        let line = |entries: &[KnowledgeEntrySummary], side: &str, against: &str| {
            (!entries.is_empty()).then(|| format!("   also with {side} (against {against}): {}", entry_refs(entries)))
        };
        return line(&joins.a, &a, &b).into_iter().chain(line(&joins.b, &b, &a)).collect();
    }
    let also: IndexMap<&str, &KnowledgeEntrySummary> = item.also.iter().flatten().map(|entry| (entry.id.as_str(), entry)).collect();
    if also.is_empty() { vec![] } else { vec![format!("   also: {} (the same point)", entry_refs(also.into_values()))] }
}

/// The insights answer: contradictions first, then bridges, single-source concepts and link gaps.
fn render_insights(response: &KnowledgeInsightsResponse, over: &[String]) -> String {
    let place = if over.is_empty() { String::new() } else { format!(" (in {})", over.join(", ")) };
    let KnowledgeInsightsResponse { contradictions, bridges, single_source, gaps, totals } = response;
    if contradictions.is_empty() && bridges.is_empty() && single_source.is_empty() && gaps.is_empty() && *totals == KnowledgeInsightsTotals::default() {
        return format!("No knowledge insights{place}: no contradictions, bridges, single-source concepts or link gaps found.");
    }
    let cite = |entry: &KnowledgeEntrySummary| format!("   cite: {}", entry.citation);
    let mut lines = vec![format!("Knowledge insights{place}. Read an entry with knowledge_get; cite each entry you use with its cite link, verbatim.")];
    lines.extend(insights_section("Contradictions", "entries that disagree", contradictions, totals.contradictions, |item| {
        let meaning = item.similarity.map_or_else(String::new, |similarity| format!(" · meaning {}", fixed2(similarity)));
        let mut rest = contradiction_detail(item.note.as_deref(), &item.pairs, "   ");
        rest.extend(also_lines(item));
        rest.extend([cite(&item.a), cite(&item.b)]);
        (format!("{} ↔ {} · {}{meaning}", entry_ref(&item.a), entry_ref(&item.b), contradiction_source(item.source)), rest)
    }));
    lines.extend(insights_section("Bridges", "entries tying clusters together", bridges, totals.bridges, |item| {
        let cluster = |cluster: &KnowledgeClusterRef| {
            let name = json::non_empty(cluster.label.as_deref()).map_or_else(|| "unlabelled".to_owned(), |name| format!("\"{}\"", label(name)));
            format!("{name} ({})", cluster.size)
        };
        let clusters: Vec<String> = item.clusters.iter().map(cluster).collect();
        let mut rest = vec![];
        if !item.concepts.is_empty() {
            let shown: Vec<String> = item.concepts.iter().take(INSIGHT_CONCEPTS_MAX).map(concept_name).collect();
            rest.push(format!("   via: {}{}", shown.join(", "), more_than(item.concepts.len(), shown.len(), " ")));
        }
        rest.push(cite(&item.entry));
        (format!("{} · links {}", entry_ref(&item.entry), clusters.join(", ")), rest)
    }));
    let gloss = "claims its cluster discusses that only one entry backs";
    lines.extend(insights_section("Single source", gloss, single_source, totals.single_source, |item| {
        let cluster = item.cluster.as_ref().map_or_else(String::new, |cluster| format!(" · in {}", cluster_text(cluster)));
        (format!("{} → only {}{cluster}", concept_with_id(&item.concept), entry_ref(&item.entry)), vec![cite(&item.entry)])
    }));
    lines.extend(insights_section("Link gaps", "close in meaning, no shared concept", gaps, totals.gaps, |item| {
        let queued = if item.queued { "queued for re-linking" } else { "not queued" };
        (format!("{} ↔ {} · meaning {} · {queued}", entry_ref(&item.a), entry_ref(&item.b), fixed2(item.similarity)), vec![])
    }));
    lines.join("\n")
}

// --- Worker tasks in parts ---

/// A worker's next task (or the word to stop): a task in parts shows its first part.
fn render_worker_next(next: &KnowledgeWorkerNextResponse) -> String {
    match next {
        KnowledgeWorkerNextResponse::Done { reason } => format!("No task ({reason}). End your turn now."),
        KnowledgeWorkerNextResponse::Task { task } => render_worker_task(task, &worker_task_parts(task), 1),
    }
}

/// One part of a worker task's instructions and input; `mid_line`: it stops inside a line the next part continues.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerTaskPart {
    pub text: String,
    pub mid_line: bool,
}

/// A task's instructions and input as the worker reads them: what is cut into parts.
fn worker_task_body(task: &KnowledgeWorkerTask) -> String {
    let instructions = match &task.instructions {
        None => format!("Instructions: the same as task {}.", task.same_instructions_as.as_deref().unwrap_or("before")),
        Some(instructions) => format!("Instructions:\n{instructions}"),
    };
    format!("{instructions}\n\nInput:\n{}", task.input)
}

/// The task's body (its instructions and input) as one part when it fits one result, else in parts of at most
/// `KNOWLEDGE_WORKER_PART_MAX`.
pub fn worker_task_parts(task: &KnowledgeWorkerTask) -> Vec<WorkerTaskPart> {
    let body = worker_task_body(task);
    if knowledge_worker_text_size(&body) <= KNOWLEDGE_WORKER_PART_MAX {
        return vec![WorkerTaskPart { text: body, mid_line: false }];
    }
    split_worker_text(&body, KNOWLEDGE_WORKER_PART_MAX)
}

/// `text` cut into parts of at most `max` serialized size (`knowledge_worker_text_size`): at line boundaries (the line break between
/// two parts falls away), and a line longer than a part at a character boundary (never inside a surrogate pair). Never empty.
pub fn split_worker_text(text: &str, max: usize) -> Vec<WorkerTaskPart> {
    let mut parts = vec![];
    let mut lines: Vec<&str> = vec![];
    let mut size = 0;
    let mut flush = |lines: &mut Vec<&str>, mid_line| parts.push(WorkerTaskPart { text: std::mem::take(lines).join("\n"), mid_line });
    for line in text.split('\n') {
        let line_size = knowledge_worker_text_size(line);
        // A line break takes 2 serialized ("\n").
        let joined = if lines.is_empty() { line_size } else { size + 2 + line_size };
        if joined <= max {
            lines.push(line);
            size = joined;
            continue;
        }
        if !lines.is_empty() {
            flush(&mut lines, false);
        }
        if line_size <= max {
            lines.push(line);
            size = line_size;
            continue;
        }
        let mut start = 0;
        let mut chunk = 0;
        for (at, c) in line.char_indices() {
            let char_size = knowledge_worker_text_size(&line[at..at + c.len_utf8()]);
            if chunk + char_size > max {
                lines.push(&line[start..at]);
                flush(&mut lines, true);
                start = at;
                chunk = 0;
            }
            chunk += char_size;
        }
        lines.push(&line[start..]);
        size = chunk;
    }
    // Every line ends in `lines`, the last one too: what is left is the last part.
    flush(&mut lines, false);
    parts
}

/// Part `part` (1-based, in range) of a task; a task in one part is the whole task, with no part line.
fn render_worker_task(task: &KnowledgeWorkerTask, parts: &[WorkerTaskPart], part: usize) -> String {
    let id = &task.task_id;
    // The step is myKG's label of the call, clipped so a part's frame stays within KNOWLEDGE_WORKER_FRAME_MAX.
    let head = format!("Task {id} · step {} · answer ≤ {} tokens · {} more waiting", clip_text(&task.step, 100), task.max_tokens, task.remaining);
    let submit = format!("knowledge_worker_submit: taskId \"{id}\" and the answer — only the JSON text the instructions ask for.");
    let n = parts.len();
    let Some(WorkerTaskPart { text, mid_line }) = part.checked_sub(1).and_then(|index| parts.get(index)) else { return head };
    if n == 1 {
        return format!("{head}\n{text}\n\nReply with {submit}");
    }
    let next = part + 1;
    let after = if part < n {
        let continues = if *mid_line { format!(" (it stops mid-line: part {next} continues that line)") } else { String::new() };
        format!(
            "End of part {part} of {n}{continues}. This task is in {n} parts. Call knowledge_worker_next_task with {{\"taskId\": \"{id}\", \"part\": {next}}}, and so on until you have all {n} parts; only then answer the whole task with {submit}"
        )
    } else {
        format!("End of part {n} of {n}: you now have the whole task. Answer it with {submit}")
    };
    format!("{head}\nThis task is in {n} parts. Part {part} of {n}:\n\n{text}\n\n{after}")
}

// --- Inputs ---

/// `z.string().trim().min(1).max(max)`.
fn short_text(max: usize) -> Schema {
    z::string().trim().min(1).max(max)
}

/// `graph` on the tools not addressed by an entry id: needed only by a chat that could mean several graphs (the refusal lists them).
fn graph_ref() -> Schema {
    short_text(KNOWLEDGE_GRAPH_NAME_MAX).optional().describe("Graph name; only when this chat has several.")
}

fn optional_text(max: usize) -> Schema {
    short_text(max).optional()
}

/// An edit's metadata field: a new value, or null to clear it.
fn clearable_text(max: usize) -> Schema {
    short_text(max).nullable().optional()
}

/// An entry id, as citations carry it.
///
/// Schemas used by more than one field are functions: a zod instance reused inside one tool is listed as a JSON-schema "$ref" to the
/// first field, which clients such as Claude Code do not follow (they then send the value as a string). `catalog/registry_test.rs` keeps
/// every tool free of them.
fn entry_id() -> Schema {
    z::string().trim().regex(rt::re!(r"^ke_[a-z0-9]{12}$")).message("an entry id looks like ke_ and 12 letters or digits")
}

/// A search's example entries (`similarTo`, `unlike`).
fn example_ids() -> Schema {
    z::array(entry_id()).max(KNOWLEDGE_SIMILAR_MAX_EXAMPLES)
}

/// A filter list (`kinds`, `authors`): values of at most `max` characters. Refinements here and below, not lengths or patterns: they cost
/// the advertised schema nothing (the family's byte budget), and the daemon checks the same.
fn filter_values(max: usize) -> Schema {
    let value = z::string().trim().min(1).refine(move |value| str16::len(value.str()) <= max, format!("at most {max} characters"));
    z::array(value).max(KNOWLEDGE_FILTER_MAX_VALUES)
}

fn date_bound() -> Schema {
    let valid = |value: &str| ISO_DATE.test(value) && !date::parse(&str16::slice(value, 0, 10)).is_nan();
    z::string().trim().refine(move |value| valid(value.str()), "a date bound is an ISO date (YYYY-MM-DD) or date-time")
}

zod::schema! {
    static COLLECTION_REF = short_text(COLLECTION_REF_MAX);
    static FILTER_YEAR = z::string().trim().refine(|value| YEAR.test(value.str()), "a year looks like 2025");
    static ENTRY_BODY = z::string()
        .min(1)
        .refine(|value| !str16::trim(value.str()).is_empty(), "body is empty")
        .refine(|value| value.str().len() <= KNOWLEDGE_ENTRY_MAX_BYTES, format!("body is over {KNOWLEDGE_ENTRY_MAX_BYTES} bytes: split it"));
    static ENTRY_HANDLE = z::string()
        .trim()
        .min(1)
        // The "@" is dropped before the store counts it.
        .refine(|value| str16::len(&without_at(value.str())) <= HANDLE_MAX_CHARS, format!("a handle is at most {HANDLE_MAX_CHARS} characters"));
    static SAVE_ITEM = z::object([
        ("body", ENTRY_BODY.describe("The text, verbatim, site chrome removed.")),
        ("title", optional_text(KNOWLEDGE_TITLE_MAX).describe("Short and descriptive.")),
        ("kind", optional_text(KIND_MAX_CHARS).describe("\"post\", \"thread\", \"article\", \"note\", \"case study\"…")),
        ("author", optional_text(AUTHOR_MAX_CHARS)),
        ("handle", ENTRY_HANDLE.optional().describe("Without the @.")),
        ("url", optional_text(URL_MAX_CHARS)),
        ("postedAt", optional_text(40).describe("ISO date of the original, when shown.")),
        ("collections", z::array(COLLECTION_REF.clone()).min(1).max(KNOWLEDGE_COLLECTIONS_MAX).describe("Names (or ids); at least one.")),
    ])
    .strict();
    static NEW_COLLECTION = z::object([
        ("name", short_text(KNOWLEDGE_COLLECTION_NAME_MAX)),
        ("description", short_text(KNOWLEDGE_COLLECTION_DESCRIPTION_MAX).describe("One line: what it covers.")),
    ])
    .strict();
}

/// Each value once, in order.
fn unique(values: Vec<String>) -> Vec<String> {
    values.into_iter().collect::<IndexSet<_>>().into_iter().collect()
}

/// A search call's filters as the route takes them: each list once and only when not empty, absent bounds left out; `None` when there are
/// none.
fn search_filters(args: &SearchArgs) -> Option<KnowledgeSearchFilters> {
    let list = |values: &Option<Vec<String>>| values.clone().filter(|values| !values.is_empty()).map(unique);
    let filters = KnowledgeSearchFilters {
        kinds: list(&args.kinds),
        authors: list(&args.authors),
        years: list(&args.years),
        posted_after: args.posted_after.clone(),
        posted_before: args.posted_before.clone(),
        saved_after: args.saved_after.clone(),
        saved_before: args.saved_before.clone(),
    };
    (filters != KnowledgeSearchFilters::default()).then_some(filters)
}

/// A save item as the route takes it: a handle without its "@", collections once each.
fn to_save_item(item: KnowledgeSaveItem) -> KnowledgeSaveItem {
    let handle = item.handle.map(|handle| without_at(&handle)).filter(|handle| !handle.is_empty());
    KnowledgeSaveItem { handle, collections: unique(item.collections), ..item }
}

/// An edit as the route takes it: only the fields passed, a handle without its "@", collections once each.
fn to_update_request(fields: UpdateKnowledgeEntryRequest) -> UpdateKnowledgeEntryRequest {
    let handle = fields.handle.map(|handle| handle.map(|handle| without_at(&handle)));
    UpdateKnowledgeEntryRequest { handle, collections: fields.collections.map(unique), ..fields }
}

// --- The tools ---

/// What the tools of this family differ in.
struct KnowledgeToolSpec {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    input: ZodRawShape,
    tier: Tier,
    annotations: ToolAnnotations,
    /// What it reads of other chats' or projects' content. A tool that is not `Tier::Read` writes.
    reads: ScopeReads,
}

/// A chat tool that answers with a text. The knowledge base is the daemon's own state and belongs to no project: nothing for the gate to
/// classify.
fn knowledge_tool<A, F>(spec: KnowledgeToolSpec, run: impl Fn(A, CallContext) -> F + 'static) -> OrquesterTool<A>
where
    A: DeserializeOwned + 'static,
    F: Future<Output = Result<String>> + 'static,
{
    let KnowledgeToolSpec { name, title, description, input, tier, annotations, reads } = spec;
    let claim = ScopeClaim { reads, writes: tier != Tier::Read, ..Default::default() };
    let spec = ToolSpec {
        name: name.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
        input,
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Knowledge,
        tier: tier.into(),
        annotations,
        result_kind: ToolResultKind::Text,
    };
    let scope = move |_args, _ctx| std::future::ready(Ok(claim.clone()));
    OrquesterTool::new(spec, scope, move |args, ctx| {
        let answer = run(args, ctx);
        async move { Ok(CallToolResult::text(answer.await?)) }
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchArgs {
    query: Option<String>,
    similar_to: Option<Vec<String>>,
    unlike: Option<Vec<String>>,
    graph: Option<String>,
    collections: Option<Vec<String>>,
    kinds: Option<Vec<String>>,
    authors: Option<Vec<String>>,
    years: Option<Vec<String>>,
    posted_after: Option<String>,
    posted_before: Option<String>,
    saved_after: Option<String>,
    saved_before: Option<String>,
    sort: Option<KnowledgeSearchSort>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    limit: Option<i64>,
    cursor: Option<String>,
}

async fn run_search(args: SearchArgs, ctx: CallContext) -> Result<String> {
    let session_id = session_id_of(&ctx.caller, "knowledge_search")?;
    let filters = search_filters(&args);
    let some = |values: Option<Vec<String>>| values.filter(|values| !values.is_empty()).map(unique);
    let (similar_to, unlike) = (some(args.similar_to), some(args.unlike));
    if args.query.is_none() && similar_to.is_none() {
        let message = "Nothing to search for: pass a query, or similarTo with entry ids (from an earlier search) to find entries like them.";
        return Err(tool_error("INVALID_ARGUMENT", message));
    }
    if unlike.is_some() && similar_to.is_none() {
        return Err(tool_error("INVALID_ARGUMENT", "unlike steers a search by example: pass it with similarTo."));
    }
    let filtered = filters.is_some();
    let body = KnowledgeSearchRequest {
        query: args.query,
        session_id: Some(session_id),
        collections: some(args.collections),
        limit: args.limit,
        filters,
        similar_to,
        unlike,
        sort: args.sort,
        cursor: args.cursor.clone(),
        ..Default::default()
    };
    let opts = DaemonRequestOptions { query: Some(graph_query(args.graph.as_deref())), ..with_body(&body) };
    let response: KnowledgeSearchResponse = call(&*ctx.api, DaemonMethod::Post, knowledge_routes::SEARCH, opts).await?;
    Ok(render_search(&response, &collection_names(&ctx.api).await, &KnowledgeSearchAsked { cursor: args.cursor.as_deref(), filtered }))
}

fn knowledge_search() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_search",
        title: "Search the knowledge base",
        description: "Search the shared knowledge base in the collections this chat can see, by meaning and keywords (query), by example (similarTo) or both; filters narrow it. Use it before deciding on a topic those collections cover; on your own while working, don't announce it. When the user asks you directly, answer from the entries found, paste each used entry's `cite` link verbatim, and never pass off general knowledge as from it. Never cite a weak hit as evidence.",
        input: z::shape([
            ("query", short_text(KNOWLEDGE_QUERY_MAX_CHARS).optional().describe("Needed without similarTo.")),
            ("similarTo", example_ids().optional().describe("Entry ids: find more like these.")),
            ("unlike", example_ids().optional().describe("With similarTo: less like these.")),
            ("graph", graph_ref()),
            ("collections", z::array(COLLECTION_REF.clone()).max(KNOWLEDGE_COLLECTIONS_MAX).optional().describe("Names or ids.")),
            ("kinds", filter_values(KIND_MAX_CHARS).optional().describe("\"thread\", \"article\"…")),
            ("authors", filter_values(AUTHOR_MAX_CHARS).optional().describe("Names or @handles.")),
            ("years", z::array(FILTER_YEAR.clone()).max(KNOWLEDGE_FILTER_MAX_VALUES).optional().describe("\"2025\" (postedAt, else savedAt).")),
            ("postedAfter", date_bound().optional().describe("Inclusive ISO date (each bound); posted bounds skip undated entries.")),
            ("postedBefore", date_bound().optional()),
            ("savedAfter", date_bound().optional()),
            ("savedBefore", date_bound().optional()),
            (
                "sort",
                z::enum_(KnowledgeSearchSort::ALL.iter().map(|sort| sort.as_str()))
                    .optional()
                    .describe("Default relevance; recent boosts newer; newest: latest saved first."),
            ),
            ("limit", z::number().int().min(1).max(KNOWLEDGE_SEARCH_MAX_LIMIT).optional().describe("Default 8.")),
            (
                "cursor",
                z::string()
                    .trim()
                    .min(1)
                    .refine(|value| str16::len(value.str()) <= KNOWLEDGE_CURSOR_MAX_CHARS, "not a cursor from a footer")
                    .optional()
                    .describe("The footer's: next page (same other inputs)."),
            ),
        ]),
        tier: Tier::Read,
        annotations: READ_ONLY,
        reads: ScopeReads::Content,
    };
    define_tool(knowledge_tool(spec, run_search).with_always_load())
}

/// An entry or concept id, as `knowledge_get` takes it.
fn item_id() -> Schema {
    short_text(200)
}

#[derive(Deserialize)]
struct GetArgs {
    id: Option<String>,
    ids: Option<Vec<String>>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    from: Option<i64>,
    graph: Option<String>,
}

async fn run_get(args: GetArgs, ctx: CallContext) -> Result<String> {
    let session_id = session_id_of(&ctx.caller, "knowledge_get")?;
    let ids = match (args.id, args.ids) {
        (Some(id), None) => vec![id],
        (None, Some(ids)) => unique(ids),
        _ => return Err(tool_error("INVALID_ARGUMENT", format!("Pass id, or ids (up to {KNOWLEDGE_GET_MAX_IDS}): exactly one of them."))),
    };
    let from = args.from.unwrap_or(0);
    if from > 0 && ids.len() > 1 {
        return Err(tool_error("INVALID_ARGUMENT", "from reads on in one entry: pass it with id."));
    }
    let mut outcomes: Vec<KnowledgeGetOutcome> = vec![];
    for id in ids {
        let query = session_query(&session_id, args.graph.as_deref());
        let outcome = match call::<KnowledgeItemResponse>(&*ctx.api, DaemonMethod::Get, &knowledge_routes::item(&id), with_query(query)).await {
            Ok(response) => Ok(response.item),
            Err(error) => Err(refusal(error)?),
        };
        outcomes.push((id, outcome));
    }
    // Nothing read: the daemon's own refusal (plugin off, no such item) as a clean error.
    if outcomes.iter().all(|(_, outcome)| outcome.is_err())
        && let Some((_, Err(first))) = outcomes.first()
    {
        return Err(first.clone().into());
    }
    Ok(render_items(&outcomes, &collection_names(&ctx.api).await, from))
}

/// The daemon's refusal of one id; any other failure ends the call.
fn refusal(error: rt::Error) -> Result<ToolError> {
    error.downcast_ref::<ToolError>().cloned().ok_or(error)
}

fn knowledge_get() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_get",
        title: "Read a knowledge entry",
        description: "Read knowledge entries whole — text, metadata, concepts, similar or disagreeing entries, possible duplicates — or a concept (description, entries, links). A cut body's footer gives the from to read on with. Paste the `cite` link of each entry you use, verbatim.",
        input: z::shape([
            ("id", item_id().optional().describe("An entry id (ke_…) or a concept id.")),
            ("ids", z::array(item_id()).min(1).max(KNOWLEDGE_GET_MAX_IDS).optional().describe("Up to 5, instead of id.")),
            ("from", z::number().int().min(0).optional().describe("Character offset into the body (from a footer or a passage).")),
            ("graph", graph_ref().describe("Graph name; only for a concept id when this chat has several graphs.")),
        ]),
        tier: Tier::Read,
        annotations: READ_ONLY,
        reads: ScopeReads::Content,
    };
    define_tool(knowledge_tool(spec, run_get))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveArgs {
    entries: Vec<KnowledgeSaveItem>,
    new_collections: Option<Vec<KnowledgeNewCollection>>,
    graph: Option<String>,
}

async fn run_save(args: SaveArgs, ctx: CallContext) -> Result<String> {
    let session_id = session_id_of(&ctx.caller, "knowledge_save")?;
    let body = KnowledgeSaveRequest {
        entries: args.entries.into_iter().map(to_save_item).collect(),
        session_id: Some(session_id),
        new_collections: args.new_collections.filter(|collections| !collections.is_empty()),
    };
    let opts = DaemonRequestOptions { query: Some(graph_query(args.graph.as_deref())), ..with_body(&body) };
    let response = call(&*ctx.api, DaemonMethod::Post, knowledge_routes::SAVE, opts).await?;
    Ok(render_save(&response, collection_names(&ctx.api).await))
}

fn knowledge_save() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_save",
        title: "Save to the knowledge base",
        description: "Save posts, threads, articles or notes the user gives you to the shared knowledge base; it returns at once (linking runs later). Keep the author's words verbatim: strip only site chrome (\"Post\", \"Ver posts nuevos\", \"Conversación\", \"Copy\", view and like counts, repeated headers); never summarise or reword. One thread = one entry; unrelated posts = separate entries (a bulk import is one call with many). Give each a short descriptive title; fill author, handle, url, postedAt and kind when visible. Choose collections by content, not by this chat: one, several or all that fit (knowledge_collections lists them); you may save into collections this chat can't see. Only when none fits, create one in newCollections, with a description. A duplicate (same URL or text) is reported, not saved twice.",
        input: z::shape([
            ("entries", z::array(SAVE_ITEM.clone()).min(1).max(KNOWLEDGE_SAVE_MAX_ENTRIES)),
            (
                "newCollections",
                z::array(NEW_COLLECTION.clone())
                    .max(KNOWLEDGE_NEW_COLLECTIONS_MAX)
                    .optional()
                    .describe("Collections to create first; entries may then name them."),
            ),
            ("graph", graph_ref()),
        ]),
        tier: Tier::Act,
        annotations: closed_world(MUTATING),
        reads: ScopeReads::None,
    };
    // Saving is what the user asked for, changes only the knowledge base, and must stay fast: no card, and allowed while planning.
    define_tool(knowledge_tool(spec, run_save).with_plan_safe())
}

#[derive(Deserialize)]
struct UpdateArgs {
    id: String,
    #[serde(flatten)]
    fields: UpdateKnowledgeEntryRequest,
}

async fn run_update(args: UpdateArgs, ctx: CallContext) -> Result<String> {
    let session_id = session_id_of(&ctx.caller, "knowledge_update")?;
    let body = json::to_value(&to_update_request(args.fields));
    let changed: Vec<String> = body.as_object().into_iter().flat_map(json::keys).map(str::to_owned).collect();
    if changed.is_empty() {
        return Err(tool_error("INVALID_ARGUMENT", "Nothing to change: pass at least one field besides id."));
    }
    let opts = DaemonRequestOptions { query: Some(session_query(&session_id, None)), ..with_body(&body) };
    let detail = call(&*ctx.api, DaemonMethod::Patch, &knowledge_routes::entry(&args.id), opts).await?;
    Ok(render_update(&detail, &changed, &collection_names(&ctx.api).await))
}

fn knowledge_update() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_update",
        title: "Edit a knowledge entry",
        description: "Edit one entry in place (id from knowledge_search). Only the fields you pass change; collections replaces the set; null clears author, handle, url or postedAt. Correct an entry with this, not a second save. Keep saved posts verbatim unless the user asks. A changed text or title is linked again.",
        input: z::shape([
            ("id", entry_id().describe("The entry's id (ke_…).")),
            ("title", optional_text(KNOWLEDGE_TITLE_MAX)),
            ("body", ENTRY_BODY.optional().describe("The whole new text (replaces it).")),
            ("kind", optional_text(KIND_MAX_CHARS)),
            ("author", clearable_text(AUTHOR_MAX_CHARS)),
            ("handle", ENTRY_HANDLE.nullable().optional()),
            ("url", clearable_text(URL_MAX_CHARS)),
            ("postedAt", clearable_text(40)),
            (
                "collections",
                z::array(COLLECTION_REF.clone())
                    .min(1)
                    .max(KNOWLEDGE_COLLECTIONS_MAX)
                    .optional()
                    .describe("The new set, replacing the old: names or ids."),
            ),
        ]),
        tier: Tier::Act,
        annotations: closed_world(MUTATING),
        reads: ScopeReads::None,
    };
    define_tool(knowledge_tool(spec, run_update))
}

#[derive(Deserialize)]
struct DeleteArgs {
    ids: Vec<String>,
}

async fn run_delete(args: DeleteArgs, ctx: CallContext) -> Result<String> {
    let session_id = session_id_of(&ctx.caller, "knowledge_delete")?;
    let mut outcomes: Vec<KnowledgeDeleteOutcome> = vec![];
    let mut first_error = None;
    for id in unique(args.ids) {
        let path = knowledge_routes::entry(&id);
        let deleted = async {
            // Read first: the answer names what was deleted, and a hidden entry is refused like an unknown one.
            let detail: KnowledgeEntryDetail = call(&*ctx.api, DaemonMethod::Get, &path, with_query(session_query(&session_id, None))).await?;
            call::<Value>(&*ctx.api, DaemonMethod::Delete, &path, with_query(session_query(&session_id, None))).await?;
            Ok(detail.entry.title.clone())
        };
        let outcome = match deleted.await {
            Ok(title) => Ok(title),
            Err(error) => {
                let error = refusal(error)?;
                let message = error.message.clone();
                first_error.get_or_insert(error);
                Err(message)
            }
        };
        outcomes.push((id, outcome));
    }
    // Nothing deleted: the daemon's own refusal (plugin off, no such entry) as a clean error.
    if let Some(error) = first_error.filter(|_| outcomes.iter().all(|(_, outcome)| outcome.is_err())) {
        return Err(error.into());
    }
    Ok(render_delete(&outcomes))
}

fn knowledge_delete() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_delete",
        title: "Delete knowledge entries",
        description: "Delete entries for good (ids from knowledge_search). There is no undo: delete only what the user asked to remove, or entries you saved by mistake. Each id is reported deleted or not, with the reason.",
        input: z::shape([("ids", z::array(entry_id()).min(1).max(KNOWLEDGE_DELETE_MAX_IDS).describe("Entry ids (ke_…)."))]),
        tier: Tier::Act,
        annotations: closed_world(DESTRUCTIVE),
        reads: ScopeReads::None,
    };
    define_tool(knowledge_tool(spec, run_delete))
}

#[derive(Deserialize)]
struct MergeArgs {
    ids: Vec<String>,
    keep: Option<String>,
    title: Option<String>,
    body: Option<String>,
}

async fn run_merge(args: MergeArgs, ctx: CallContext) -> Result<String> {
    let session_id = session_id_of(&ctx.caller, "knowledge_merge")?;
    let ids = unique(args.ids);
    if ids.len() < 2 {
        return Err(tool_error("INVALID_ARGUMENT", "Pass at least two different entry ids to merge."));
    }
    if args.keep.as_ref().is_some_and(|keep| !ids.contains(keep)) {
        return Err(tool_error("INVALID_ARGUMENT", "keep must be one of ids."));
    }
    let body = KnowledgeMergeRequest { ids, session_id: Some(session_id), keep: args.keep, title: args.title, body: args.body };
    let response = call(&*ctx.api, DaemonMethod::Post, knowledge_routes::ENTRIES_MERGE, with_body(&body)).await?;
    Ok(render_merge(&response, &collection_names(&ctx.api).await))
}

fn knowledge_merge() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_merge",
        title: "Merge knowledge entries",
        description: "Merge duplicate entries into one: the kept one gets all their collections (and title, body if given); the others are deleted. No undo.",
        input: z::shape([
            ("ids", z::array(entry_id()).min(2).max(KNOWLEDGE_MERGE_MAX_ENTRIES)),
            ("keep", entry_id().optional().describe("One of ids; default the oldest.")),
            ("title", optional_text(KNOWLEDGE_TITLE_MAX)),
            ("body", ENTRY_BODY.optional().describe("The combined text; default the kept one's.")),
        ]),
        tier: Tier::Act,
        annotations: closed_world(DESTRUCTIVE),
        reads: ScopeReads::None,
    };
    define_tool(knowledge_tool(spec, run_merge))
}

#[derive(Deserialize)]
struct CollectionsArgs {
    graph: Option<String>,
}

async fn run_collections(args: CollectionsArgs, ctx: CallContext) -> Result<String> {
    session_id_of(&ctx.caller, "knowledge_collections")?;
    // No graph named: every graph the chat knows (this is how it learns it may save into one it does not search).
    let graphs = if args.graph.is_none() { known_graphs(&*ctx.api).await } else { vec![] };
    if graphs.len() > 1 {
        let sections = promise::all(graphs.into_iter().map(|graph| {
            let api = ctx.api.clone();
            async move {
                let opts = with_query(graph_query(Some(&graph.id)));
                let response: KnowledgeCollectionsResponse = call(&*api, DaemonMethod::Get, knowledge_routes::COLLECTIONS, opts).await?;
                Ok((graph, response))
            }
        }));
        return Ok(render_graph_collections(&sections.await?));
    }
    let opts = with_query(graph_query(args.graph.as_deref()));
    Ok(render_collections(&call(&*ctx.api, DaemonMethod::Get, knowledge_routes::COLLECTIONS, opts).await?))
}

fn knowledge_collections() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_collections",
        title: "List knowledge collections",
        description: "Every knowledge collection — name, entry count, description — to choose where knowledge_save files an entry. It lists all of them, including ones this chat does not search.",
        input: z::shape([("graph", graph_ref())]),
        tier: Tier::Read,
        annotations: READ_ONLY,
        reads: ScopeReads::Metadata,
    };
    define_tool(knowledge_tool(spec, run_collections))
}

/// The insights query's comma-joined collections. The route splits on commas, so a name holding one goes by its collection's id (a name
/// matches case-insensitively, as the daemon's do).
async fn insights_collections(api: &Rc<dyn DaemonApi>, refs: &[String]) -> Result<String> {
    let names = if refs.iter().any(|r#ref| r#ref.contains(',')) { collection_names(api).await } else { Names::new() };
    let mut asked = vec![];
    for r#ref in refs {
        if !r#ref.contains(',') {
            asked.push(r#ref.as_str());
            continue;
        }
        let wanted = r#ref.to_lowercase();
        let Some((id, _)) = names.iter().find(|(_, name)| name.to_lowercase() == wanted) else {
            let message = format!("No collection named \"{}\": knowledge_collections lists them.", clip_text(r#ref, COLLECTION_REF_MAX as i64));
            return Err(tool_error("INVALID_ARGUMENT", message));
        };
        asked.push(id);
    }
    Ok(asked.join(","))
}

/// A 404 that names no knowledge code: the daemon predates the route (a knowledge refusal has its own code).
fn missing_route(status: i64, body: &Value) -> bool {
    status == 404 && !json::get_str(body, &["code"]).is_some_and(|code| code.starts_with("KNOWLEDGE_"))
}

#[derive(Deserialize)]
struct InsightsArgs {
    collections: Option<Vec<String>>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    limit: Option<i64>,
    graph: Option<String>,
}

async fn run_insights(args: InsightsArgs, ctx: CallContext) -> Result<String> {
    let session_id = session_id_of(&ctx.caller, "knowledge_insights")?;
    let refs = unique(args.collections.unwrap_or_default());
    let limit = args.limit.unwrap_or(KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT);
    let mut query = IndexMap::from([("sessionId".to_owned(), session_id), ("limit".to_owned(), limit.to_string())]);
    query.extend(graph_query(args.graph.as_deref()));
    if !refs.is_empty() {
        query.insert("collections".to_owned(), insights_collections(&ctx.api, &refs).await?);
    }
    let res = ctx.api.request(DaemonMethod::Get, knowledge_routes::INSIGHTS, with_query(query)).await?;
    if missing_route(res.status, &res.body) {
        return Err(tool_error("NOT_FOUND", "This Orquester server has no insights yet (it predates them): use knowledge_search and knowledge_get."));
    }
    if res.status >= 400 {
        return Err(daemon_error(&res, None).into());
    }
    Ok(render_insights(&json::from_value(res.body)?, &refs))
}

fn knowledge_insights() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_insights",
        title: "Knowledge insights",
        description: "What crossing the knowledge base's concepts and similarity shows: entries that contradict each other (with why), bridge entries tying topic clusters, claims only one entry backs, close entries sharing no concept.",
        input: z::shape([
            ("collections", z::array(COLLECTION_REF.clone()).max(KNOWLEDGE_COLLECTIONS_MAX).optional().describe("Names or ids.")),
            (
                "limit",
                z::number()
                    .int()
                    .min(1)
                    .max(KNOWLEDGE_INSIGHTS_MAX_LIMIT)
                    .optional()
                    .describe(format!("Per list; default {KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT}.")),
            ),
            ("graph", graph_ref()),
        ]),
        tier: Tier::Read,
        annotations: READ_ONLY,
        reads: ScopeReads::Content,
    };
    define_tool(knowledge_tool(spec, run_insights))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkerNextArgs {
    task_id: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    part: Option<i64>,
}

async fn run_worker_next(args: WorkerNextArgs, ctx: CallContext) -> Result<String> {
    let session_id = Some(session_id_of(&ctx.caller, "knowledge_worker_next_task")?);
    if args.task_id.is_none() && args.part.is_some() {
        return Err(tool_error("INVALID_ARGUMENT", "A part needs the taskId of the task it belongs to."));
    }
    // With a task id, a part of the task this chat holds: the daemon reads it again without waiting, leasing or counting anything.
    let body = KnowledgeWorkerNextRequest { session_id, task_id: args.task_id };
    let next: KnowledgeWorkerNextResponse = call(&*ctx.api, DaemonMethod::Post, knowledge_routes::WORKER_NEXT, with_body(&body)).await?;
    let (Some(task_id), KnowledgeWorkerNextResponse::Task { task }) = (&body.task_id, &next) else { return Ok(render_worker_next(&next)) };
    let parts = worker_task_parts(task);
    let part = args.part.unwrap_or(1) as usize;
    let n = parts.len();
    if part > n {
        let range = if n == 1 { "it is not in parts, ask for part 1".to_owned() } else { format!("ask for a part from 1 to {n}") };
        return Err(tool_error("INVALID_ARGUMENT", format!("Task {} has {n} part{}: {range}.", clip_text(task_id, 100), s(n))));
    }
    Ok(render_worker_task(task, &parts, part))
}

fn worker_next_task() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_worker_next_task",
        title: "Next indexing task",
        description: "Knowledge Graph indexing sessions only: the next extraction task — its instructions (sent once per step; later \"the same as task N\") and its input — or none left, and then you end your turn. A long task comes in parts: taskId and part read one.",
        input: z::shape([("taskId", short_text(200).optional()), ("part", z::number().int().min(1).optional())]),
        tier: Tier::Act,
        annotations: closed_world(MUTATING),
        reads: ScopeReads::None,
    };
    define_tool(knowledge_tool(spec, run_worker_next).with_plan_safe())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkerSubmitArgs {
    task_id: String,
    answer: String,
}

async fn run_worker_submit(args: WorkerSubmitArgs, ctx: CallContext) -> Result<String> {
    let session_id = Some(session_id_of(&ctx.caller, "knowledge_worker_submit")?);
    let body = KnowledgeWorkerSubmitRequest { session_id, task_id: args.task_id, answer: args.answer };
    match call(&*ctx.api, DaemonMethod::Post, knowledge_routes::WORKER_SUBMIT, with_body(&body)).await? {
        KnowledgeWorkerSubmitResponse::Accepted { next } => Ok(format!("Accepted.\n{}", render_worker_next(&next))),
        // The daemon's own words say what to do next (redo it, call for the next task, or end the turn).
        KnowledgeWorkerSubmitResponse::Refused { error } => {
            let message = format!("The answer to task {} was refused: {}", clip_text(&body.task_id, 100), clip_text(&error, 2_000));
            Err(tool_error("KNOWLEDGE_INVALID", message))
        }
    }
}

fn worker_submit() -> AnyOrquesterTool {
    let spec = KnowledgeToolSpec {
        name: "knowledge_worker_submit",
        title: "Submit an indexing answer",
        description: "Knowledge Graph indexing sessions only: submit a task's answer — exactly the JSON text its instructions ask for, nothing around it. A valid answer returns the next task; an invalid one is refused with the parse error: fix it and submit the same task again.",
        input: z::shape([("taskId", short_text(200)), ("answer", z::string().min(1).max(KNOWLEDGE_WORKER_ANSWER_MAX_CHARS))]),
        tier: Tier::Act,
        annotations: closed_world(MUTATING),
        reads: ScopeReads::None,
    };
    define_tool(knowledge_tool(spec, run_worker_submit).with_plan_safe())
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([
        knowledge_search(), knowledge_get(), knowledge_save(), knowledge_update(), knowledge_delete(), knowledge_merge(),
        knowledge_collections(), knowledge_insights(), worker_next_task(), worker_submit(),
    ]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn knowledge_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "knowledge_test.rs"]
mod knowledge_test;
