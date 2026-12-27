//! Port of packages/config/src/glob.ts
//!
//! A linear-time glob matcher for the file browser's search include/exclude fields. No regex is ever built from user
//! input (ReDoS): a bounded two-pointer match with explicit caps.
//!
//! Supported: `*` (any run except `/`), `?` (one char except `/`), `**` (whole segments only), one level of `{a,b}`.
//! No `[]` classes.
use rt::{ErrorClass, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// Thrown when a glob field or term is malformed or exceeds a safety cap.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobError {
    pub message: String,
    /// The offending term, or the raw field for field-level errors.
    pub pattern: String,
}
impl GlobError {
    /// `new GlobError(message, pattern)`.
    pub fn new(message: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self { message: message.into(), pattern: pattern.into() }
    }
}
impl ErrorClass for GlobError {
    fn name(&self) -> Cow<'static, str> {
        "GlobError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("pattern".to_string(), Value::from(self.pattern.as_str()))])
    }
}

/// One `/`-separated part of a compiled pattern. Opaque: only this module reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobSegment {
    doublestar: bool,
    /// Code points of the segment, for the wildcard two-pointer. Empty for `**`.
    chars: Vec<char>,
    /// The segment itself when it has no `*` or `?`: compared directly.
    literal: Option<String>,
}

rt::string_enum! {
    /// Which of the two search fields a text came from.
    pub enum GlobField {
        Include = "include",
        Exclude = "exclude",
    }
}

/// One compiled term.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledPattern {
    /// The normalized pattern string this compiled from (diagnostics, ripgrep's `-g`).
    pub source: String,
    /// The term had a leading `/`, which `source` drops: a consumer that hands `source` to another engine must put it
    /// back, or the glob would match the basename at any depth.
    pub anchored: bool,
    pub segments: Vec<GlobSegment>,
    /// The RAW field this pattern was parsed from, whatever bucket it landed in (`!term` in an include field lands in
    /// `exclude` and keeps `Include`).
    pub field: Option<GlobField>,
}

/// A parsed include/exclude field. A file passes iff (`include` is empty OR it matches at least one include) AND it
/// matches no exclude. These are buckets, not fields: parsing one field can fill both.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompiledGlobList {
    pub include: Vec<CompiledPattern>,
    pub exclude: Vec<CompiledPattern>,
}

const MAX_FIELD_CHARS: usize = 1024;
const MAX_TERM_CHARS: usize = 256;
const MAX_TERMS: usize = 64;
const MAX_EXPANDED: usize = 128;

/// Splits a field on commas at brace-depth 0 (commas inside `{…}` stay).
fn split_field_terms(raw: &str) -> Vec<String> {
    let mut terms = vec![];
    let mut depth = 0;
    let mut current = String::new();
    for ch in raw.chars() {
        match ch {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            ',' if depth == 0 => {
                terms.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(ch);
    }
    terms.push(current);
    terms
}

/// Expands one level of `{a,b}` alternation into concrete strings. Rejects nesting.
fn expand_braces(term: &str) -> Result<Vec<String>, GlobError> {
    let mut results = vec![String::new()];
    let mut chars = term.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                let mut alts = vec![];
                let mut alt = String::new();
                loop {
                    match chars.next() {
                        None => return Err(GlobError::new("Unbalanced braces", term)),
                        Some('}') => break,
                        Some('{') => return Err(GlobError::new("Nested braces are not supported", term)),
                        Some(',') => alts.push(std::mem::take(&mut alt)),
                        Some(ch) => alt.push(ch),
                    }
                }
                alts.push(alt);
                if results.len() * alts.len() > MAX_EXPANDED {
                    return Err(GlobError::new("Too many brace expansions", term));
                }
                results = results.iter().flat_map(|prefix| alts.iter().map(move |value| format!("{prefix}{value}"))).collect();
            }
            '}' => return Err(GlobError::new("Unbalanced braces", term)),
            ch => results.iter_mut().for_each(|result| result.push(ch)),
        }
    }
    Ok(results)
}

/// Compiles a normalized (post-brace, post-anchor) pattern string into segments.
fn compile_pattern(source: String, term: &str, anchored: bool, field: GlobField) -> Result<CompiledPattern, GlobError> {
    let mut segments: Vec<GlobSegment> = vec![];
    for seg in source.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "**" {
            // Consecutive `**` mean the same as one, which keeps the match loop minimal.
            if !segments.last().is_some_and(|last| last.doublestar) {
                segments.push(GlobSegment { doublestar: true, chars: vec![], literal: None });
            }
            continue;
        }
        if seg.contains("**") {
            return Err(GlobError::new("`**` is only valid as a whole path segment", term));
        }
        let literal = (!seg.contains(['*', '?'])).then(|| seg.to_string());
        segments.push(GlobSegment { doublestar: false, chars: seg.chars().collect(), literal });
    }
    Ok(CompiledPattern { source, anchored, segments, field: Some(field) })
}

/// Normalizes and compiles one concrete (brace-expanded) term into its patterns.
fn compile_term(term: &str, field: GlobField) -> Result<Vec<CompiledPattern>, GlobError> {
    let mut core = term;
    while let Some(rest) = core.strip_prefix("./") {
        core = rest;
    }
    let anchored = core.starts_with('/');
    core = core.strip_prefix('/').unwrap_or(core);
    if matches!(core, "" | "/") {
        return Ok(vec![]);
    }
    let base = if anchored { core.to_string() } else { format!("**/{core}") };
    let mut patterns = vec![compile_pattern(base.clone(), term, anchored, field)?];
    // Folder shorthand: a term without metachars whose last segment has no `.` (it looks like a directory, e.g. `src`)
    // also matches everything beneath it.
    let last_seg = core.split('/').rfind(|seg| !seg.is_empty()).unwrap_or("");
    if !core.contains(['*', '?']) && !last_seg.contains('.') {
        patterns.push(compile_pattern(format!("{base}/**"), term, anchored, field)?);
    }
    Ok(patterns)
}

/// Parses a raw comma-separated field; a `GlobError` on malformed input or a passed cap. In an include field a leading
/// `!` moves the term to the exclude bucket; in an exclude field it is stripped.
pub fn parse_glob_list(raw: &str, kind: GlobField) -> rt::Result<CompiledGlobList> {
    let mut list = CompiledGlobList::default();
    if raw.contains('\0') {
        return Err(GlobError::new("Glob contains a NUL byte", raw).into());
    }
    if str16::len(raw) > MAX_FIELD_CHARS {
        return Err(GlobError::new(format!("Glob field exceeds {MAX_FIELD_CHARS} characters"), raw).into());
    }
    let all_terms = split_field_terms(raw);
    let terms: Vec<&str> = all_terms.iter().map(|term| str16::trim(term)).filter(|term| !term.is_empty()).collect();
    if terms.len() > MAX_TERMS {
        return Err(GlobError::new(format!("Too many glob terms (limit {MAX_TERMS})"), raw).into());
    }

    let mut expanded = 0;
    for raw_term in terms {
        if str16::len(raw_term) > MAX_TERM_CHARS {
            return Err(GlobError::new(format!("Glob term exceeds {MAX_TERM_CHARS} characters"), raw_term).into());
        }
        let negated = raw_term.strip_prefix('!').map(str16::trim);
        if negated == Some("") {
            continue;
        }
        let concrete = expand_braces(negated.unwrap_or(raw_term))?;
        expanded += concrete.len();
        if expanded > MAX_EXPANDED {
            return Err(GlobError::new(format!("Too many expanded glob patterns (limit {MAX_EXPANDED})"), raw_term).into());
        }
        let bucket = if kind == GlobField::Include && negated.is_none() { &mut list.include } else { &mut list.exclude };
        for value in concrete {
            bucket.extend(compile_term(&value, kind)?);
        }
    }
    Ok(list)
}

/// Merges several parsed lists into one, in order.
pub fn merge_glob_lists(lists: impl IntoIterator<Item = CompiledGlobList>) -> CompiledGlobList {
    let mut merged = CompiledGlobList::default();
    for list in lists {
        merged.include.extend(list.include);
        merged.exclude.extend(list.exclude);
    }
    merged
}

/// The iterative two-pointer match: `is_star(pattern item)` takes any run, `matches` one item for one item.
fn two_pointer<P, S>(pat: &[P], items: &[S], is_star: impl Fn(&P) -> bool, matches: impl Fn(&P, &S) -> bool) -> bool {
    let (mut pi, mut si) = (0, 0);
    // The last star, and where its run ends so far.
    let mut star: Option<(usize, usize)> = None;
    while let Some(item) = items.get(si) {
        match pat.get(pi) {
            Some(p) if is_star(p) => {
                star = Some((pi, si));
                pi += 1;
            }
            Some(p) if matches(p, item) => {
                pi += 1;
                si += 1;
            }
            _ => {
                let Some((star_pi, star_si)) = &mut star else { return false };
                *star_si += 1;
                si = *star_si;
                pi = *star_pi + 1;
            }
        }
    }
    pat[pi..].iter().all(is_star)
}

/// Matches one path segment against a compiled segment (`*` and `?`).
fn match_segment(seg: &GlobSegment, value: &str) -> bool {
    if let Some(literal) = &seg.literal {
        return literal == value;
    }
    let chars: Vec<char> = value.chars().collect();
    two_pointer(&seg.chars, &chars, |p| *p == '*', |p, c| *p == '?' || p == c)
}

/// Matches a path against a compiled pattern (`**`).
fn match_pattern(pattern: &CompiledPattern, path: &[&str]) -> bool {
    two_pointer(&pattern.segments, path, |seg| seg.doublestar, |seg, value| match_segment(seg, value))
}

/// Whether a relative path (forward slashes, no leading `/`) passes a parsed list.
pub fn matches_glob_list(list: &CompiledGlobList, rel_path: &str) -> bool {
    let path: Vec<&str> = rel_path.split('/').filter(|seg| !matches!(*seg, "" | ".")).collect();
    if list.exclude.iter().any(|pattern| match_pattern(pattern, &path)) {
        return false;
    }
    list.include.is_empty() || list.include.iter().any(|pattern| match_pattern(pattern, &path))
}

#[cfg(test)]
#[path = "glob_test.rs"]
mod glob_test;
