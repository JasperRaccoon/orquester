//! `%YAML` and `%TAG` directives and the document markers.
use crate::js;
use crate::node::{Node, Visit, truthy};
use crate::tags::PREFIX;
use indexmap::IndexMap;

/// `doc.directives`.
#[derive(Clone, Debug)]
pub struct Directives {
    /// `yaml.explicit`: whether a `%YAML` line is written.
    pub yaml_explicit: bool,
    /// `yaml.version`
    pub yaml_version: String,
    /// Tag handles (`!!`) and their prefixes.
    pub tags: IndexMap<String, String>,
    /// The document starts with a `---` marker.
    pub doc_start: Option<bool>,
    /// The document ends with a `...` marker.
    pub doc_end: bool,
    at_next_document: bool,
}

fn default_tags() -> IndexMap<String, String> {
    [("!!".to_owned(), PREFIX.to_owned())].into_iter().collect()
}

impl Directives {
    pub fn new(version: &str) -> Self {
        Directives { yaml_explicit: false, yaml_version: version.into(), tags: default_tags(), doc_start: None, doc_end: false, at_next_document: false }
    }
    /// The directives of the current document; the stream's state moves on as the version's spec says.
    pub(crate) fn at_document(&mut self) -> Directives {
        let res = Directives { doc_start: None, doc_end: false, at_next_document: false, ..self.clone() };
        match self.yaml_version.as_str() {
            "1.1" => self.at_next_document = true,
            "1.2" => {
                self.at_next_document = false;
                self.yaml_explicit = false;
                self.tags = default_tags();
            }
            _ => {}
        }
        res
    }
    /// Reads a directive line; `on_error(offset, message, warning)`.
    pub(crate) fn add(&mut self, line: &str, on_error: &mut dyn FnMut(i64, String, bool)) {
        if self.at_next_document {
            self.yaml_explicit = false;
            self.yaml_version = "1.1".into();
            self.tags = default_tags();
            self.at_next_document = false;
        }
        let line = js::trim(line);
        let mut parts: Vec<&str> = Vec::new();
        let mut rest = line;
        while let Some(i) = rest.find([' ', '\t']) {
            parts.push(&rest[..i]);
            rest = rest[i..].trim_start_matches([' ', '\t']);
        }
        parts.push(rest);
        let name = parts.remove(0);
        match name {
            "%TAG" => {
                if parts.len() != 2 {
                    on_error(0, "%TAG directive should contain exactly two parts".into(), false);
                }
                if let [handle, prefix, ..] = parts[..] {
                    self.tags.insert(handle.into(), prefix.into());
                }
            }
            "%YAML" => {
                self.yaml_explicit = true;
                let [version] = parts[..] else {
                    on_error(0, "%YAML directive should contain exactly one part".into(), false);
                    return;
                };
                if version == "1.1" || version == "1.2" {
                    self.yaml_version = version.into();
                } else {
                    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                    let valid = version.split_once('.').is_some_and(|(a, b)| number(a) && number(b));
                    on_error(6, format!("Unsupported YAML version {version}"), valid);
                }
            }
            _ => on_error(0, format!("Unknown directive {name}"), true),
        }
    }
    /// Resolves a tag as written to its full name (`!`, `!local` or a URI); `None` when it cannot.
    pub(crate) fn tag_name(&self, source: &str, on_error: &mut dyn FnMut(String)) -> Option<String> {
        if source == "!" {
            return Some("!".into());
        }
        if !source.starts_with('!') {
            on_error(format!("Not a valid tag: {source}"));
            return None;
        }
        if let Some(verbatim) = source.strip_prefix("!<") {
            let mut chars = verbatim.chars();
            let last = chars.next_back();
            let verbatim = chars.as_str();
            if verbatim == "!" || verbatim == "!!" {
                on_error(format!("Verbatim tags aren't resolved, so {source} is invalid."));
                return None;
            }
            if last != Some('>') {
                on_error("Verbatim tags must end with a >".into());
            }
            return Some(verbatim.into());
        }
        let split = source.rfind('!').map_or(0, |i| i + 1);
        let (handle, suffix) = source.split_at(split);
        if suffix.is_empty() {
            on_error(format!("The {source} tag has no suffix"));
        }
        if let Some(prefix) = self.tags.get(handle).filter(|p| !p.is_empty()) {
            let decoded = rt_js::uri::decode_uri_component(suffix).ok();
            if decoded.is_none() {
                on_error("URIError: URI malformed".into());
            }
            return decoded.map(|d| format!("{prefix}{d}"));
        }
        if handle == "!" {
            return Some(source.into());
        }
        on_error(format!("Could not resolve tag: {source}"));
        None
    }
    /// The way a resolved tag is written with these handles.
    pub(crate) fn tag_string(&self, tag: &str) -> String {
        for (handle, prefix) in &self.tags {
            if let Some(rest) = tag.strip_prefix(prefix.as_str()) {
                let mut out = handle.clone();
                for c in rest.chars() {
                    match c {
                        '!' => out.push_str("%21"),
                        ',' => out.push_str("%2C"),
                        '[' => out.push_str("%5B"),
                        ']' => out.push_str("%5D"),
                        '{' => out.push_str("%7B"),
                        '}' => out.push_str("%7D"),
                        c => out.push(c),
                    }
                }
                return out;
            }
        }
        if tag.starts_with('!') { tag.into() } else { format!("!<{tag}>") }
    }
    /// The directive lines a document with these contents needs.
    pub(crate) fn to_lines(&self, contents: &Node) -> String {
        let mut lines = Vec::new();
        if self.yaml_explicit {
            lines.push(format!("%YAML {}", if self.yaml_version.is_empty() { "1.2" } else { &self.yaml_version }));
        }
        let custom: Vec<_> = self.tags.iter().filter(|(h, p)| !(h.as_str() == "!!" && p.as_str() == PREFIX)).collect();
        if !custom.is_empty() {
            let mut names: Vec<&str> = Vec::new();
            contents.visit(&mut |node| {
                if let Some(tag) = node.base().and_then(|b| truthy(&b.tag)) {
                    names.push(tag);
                }
                Visit::Continue
            });
            for (handle, prefix) in custom {
                if names.iter().any(|n| n.starts_with(prefix.as_str())) {
                    lines.push(format!("%TAG {handle} {prefix}"));
                }
            }
        }
        lines.join("\n")
    }
}
