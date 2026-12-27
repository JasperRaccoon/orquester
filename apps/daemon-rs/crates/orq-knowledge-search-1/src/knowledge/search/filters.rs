//! Port of apps/daemon/src/knowledge/search/filters.ts
//!
//! Metadata filters (retrieval spec docs/superpowers/specs/2026-10-27-knowledge-retrieval-phase0-1-design.md, "Search", "Entries list
//! filters", "Facets"): validated once per request, then evaluated per entry inside the same predicate as visibility, so filtering happens
//! while ranking, never after it.
use indexmap::IndexSet;
use orq_api_5::api_pkg::{KNOWLEDGE_FILTER_MAX_VALUES, KnowledgeEntryMeta, KnowledgeErrorCode, KnowledgeSearchFilters};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeError;
use rt::json::{self, Value};
use rt::{Error, Result, date, intl, re, sort, str16};
use std::cmp::Ordering;

/// A validated, normalized filter set; `None` fields are not filtered on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeEntryFilter {
    pub kinds: Option<IndexSet<String>>,
    /// Normalized author names and handles (lowercase, whitespace collapsed, no leading "@").
    pub authors: Option<IndexSet<String>>,
    pub years: Option<IndexSet<String>>,
    pub posted_after: Option<String>,
    pub posted_before: Option<String>,
    pub saved_after: Option<String>,
    pub saved_before: Option<String>,
}

pub const NO_FILTER: KnowledgeEntryFilter = KnowledgeEntryFilter {
    kinds: None,
    authors: None,
    years: None,
    posted_after: None,
    posted_before: None,
    saved_after: None,
    saved_before: None,
};

/// An author display name or a handle, as compared: lowercase, whitespace collapsed, leading "@"s dropped.
pub fn normalize_author(value: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(value, " ")).trim_start_matches('@').to_lowercase()
}

fn normalize_kind(value: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(value, " ")).to_lowercase()
}

fn invalid(message: String) -> Error {
    KnowledgeError::new(KnowledgeErrorCode::Invalid, message).into()
}

fn list(values: Option<&Value>, what: &str, normalize: fn(&str) -> String, check: Option<fn(&str) -> bool>) -> Result<Option<IndexSet<String>>> {
    let Some(values) = values else { return Ok(None) };
    let Value::Array(values) = values else { return Err(invalid(format!("{what} must be a list."))) };
    if values.len() > KNOWLEDGE_FILTER_MAX_VALUES {
        return Err(invalid(format!("At most {KNOWLEDGE_FILTER_MAX_VALUES} {what}.")));
    }
    let mut out = IndexSet::new();
    for raw in values {
        let Value::String(raw) = raw else { return Err(invalid(format!("{what} must be strings."))) };
        let value = normalize(raw);
        if value.is_empty() {
            continue;
        }
        if check.is_some_and(|check| !check(&value)) {
            return Err(invalid(format!("\"{}\" is not a valid {}.", str16::slice(raw, 0, 40), what.strip_suffix('s').unwrap_or(what))));
        }
        out.insert(value);
    }
    Ok((!out.is_empty()).then_some(out))
}

fn bound(value: Option<&Value>, what: &str) -> Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    let Value::String(value) = value else { return Err(invalid(format!("{what} must be an ISO date."))) };
    let trimmed = str16::trim(value);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let iso = re!(r"^\d{4}-\d{2}-\d{2}(?:[T ][\d:.]+(?:Z|[+-]\d{2}:?\d{2})?)?$");
    if !iso.test(trimmed) || date::parse(&str16::slice(trimmed, 0, 10)).is_nan() {
        return Err(invalid(format!("{what} is not an ISO date (YYYY-MM-DD or a date-time): \"{}\".", str16::slice(trimmed, 0, 40))));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Validate and normalize request filters. Fails with `KNOWLEDGE_INVALID` and a readable message.
pub fn parse_knowledge_filters(filters: Option<&KnowledgeSearchFilters>) -> Result<KnowledgeEntryFilter> {
    parse_knowledge_filters_json(filters.map(json::to_value).as_ref())
}

/// [`parse_knowledge_filters`] over a request body's raw `filters`. TS validates the types here too ("kinds must be a list.", "authors must be
/// strings.", "postedAfter must be an ISO date."), so a route that takes unvalidated JSON asks this before it reads the body into
/// [`KnowledgeSearchFilters`]. A present `null` is of the wrong type, an absent key is not filtered on.
pub fn parse_knowledge_filters_json(filters: Option<&Value>) -> Result<KnowledgeEntryFilter> {
    let get = |key: &str| filters.and_then(|filters| filters.get(key));
    Ok(KnowledgeEntryFilter {
        kinds: list(get("kinds"), "kinds", normalize_kind, None)?,
        authors: list(get("authors"), "authors", normalize_author, None)?,
        years: list(get("years"), "years", |value| str16::trim(value).to_owned(), Some(|value| re!(r"^\d{4}$").test(value)))?,
        posted_after: bound(get("postedAfter"), "postedAfter")?,
        posted_before: bound(get("postedBefore"), "postedBefore")?,
        saved_after: bound(get("savedAfter"), "savedAfter")?,
        saved_before: bound(get("savedBefore"), "savedBefore")?,
    })
}

/// A filter list as the entries route's query string carries it (`encode_knowledge_filter_list`): comma-separated, or, when a value holds a
/// comma, a JSON array of strings (a value whose trimmed form starts with "["). Fails with `KNOWLEDGE_INVALID` for a "[" value that is not such
/// an array. `what` names the list in that message ("A filter list" by default).
pub fn split_filter_list(value: Option<&str>, what: Option<&str>) -> Result<Option<Vec<String>>> {
    let Some(value) = value else { return Ok(None) };
    let trimmed = str16::trim(value);
    let parts: Vec<String> = if trimmed.starts_with('[') {
        json::parse_as(trimmed).map_err(|_| {
            let what = what.unwrap_or("A filter list");
            invalid(format!("{what} starting with \"[\" must be a JSON array of strings (or send the values comma-separated)."))
        })?
    } else {
        value.split(',').map(str::to_owned).collect()
    };
    let out: Vec<String> = parts.iter().map(|part| str16::trim(part)).filter(|part| !part.is_empty()).map(str::to_owned).collect();
    Ok((!out.is_empty()).then_some(out))
}

/// Whether nothing is filtered on.
pub fn is_empty_filter(filter: &KnowledgeEntryFilter) -> bool {
    *filter == NO_FILTER
}

/// The year an entry is filed under: `posted_at`, else `saved_at` (the `years` facet's rule).
pub fn entry_year(meta: &KnowledgeEntryMeta) -> String {
    str16::slice(meta.posted_at.as_ref().unwrap_or(&meta.saved_at), 0, 4).into_owned()
}

/// Compare an entry's date with an inclusive bound: on the YYYY-MM-DD prefix when either side is a bare date, else as full ISO strings (`None`:
/// one does not parse, which is on neither side).
fn compare_date(value: &str, bound: &str) -> Option<Ordering> {
    if str16::len(value) <= 10 || str16::len(bound) <= 10 {
        return Some(intl::locale_compare(&str16::slice(value, 0, 10), &str16::slice(bound, 0, 10)));
    }
    date::parse(value).partial_cmp(&date::parse(bound))
}

/// Whether an entry passes the filter (visibility is checked separately).
pub fn entry_matches_filter(meta: &KnowledgeEntryMeta, filter: &KnowledgeEntryFilter) -> bool {
    if filter.kinds.as_ref().is_some_and(|kinds| !kinds.contains(&normalize_kind(&meta.kind))) {
        return false;
    }
    if let Some(authors) = &filter.authors {
        let named = |name: &Option<String>| name.as_ref().is_some_and(|name| authors.contains(&normalize_author(name)));
        if !named(&meta.author) && !named(&meta.handle) {
            return false;
        }
    }
    if filter.years.as_ref().is_some_and(|years| !years.contains(&entry_year(meta))) {
        return false;
    }
    let before = |value: &str, bound: &Option<String>| bound.as_ref().is_some_and(|bound| compare_date(value, bound) == Some(Ordering::Less));
    let after = |value: &str, bound: &Option<String>| bound.as_ref().is_some_and(|bound| compare_date(value, bound) == Some(Ordering::Greater));
    if filter.posted_after.is_some() || filter.posted_before.is_some() {
        let Some(posted_at) = json::non_empty(meta.posted_at.as_deref()) else { return false };
        if before(posted_at, &filter.posted_after) || after(posted_at, &filter.posted_before) {
            return false;
        }
    }
    !before(&meta.saved_at, &filter.saved_after) && !after(&meta.saved_at, &filter.saved_before)
}

/// A stable string for the filter (part of a search cursor's fingerprint).
pub fn filter_key(filter: &KnowledgeEntryFilter) -> String {
    let sorted = |set: &Option<IndexSet<String>>| {
        set.as_ref().map(|set| {
            let mut list: Vec<String> = set.iter().cloned().collect();
            sort::sort(&mut list);
            list
        })
    };
    json::stringify(&(
        sorted(&filter.kinds),
        sorted(&filter.authors),
        sorted(&filter.years),
        &filter.posted_after,
        &filter.posted_before,
        &filter.saved_after,
        &filter.saved_before,
    ))
}

#[cfg(test)]
#[path = "filters_test.rs"]
mod filters_test;
