//! `node:path`. The functions here are the POSIX ones, as on Linux; `win32` holds the others.
//! Parts are slices of `&str`: `path::join(&[&root, "a", &name])`.
#[cfg(test)]
mod path_test;
pub mod win32;

/// `path.sep`.
pub const SEP: char = '/';
/// `path.delimiter`.
pub const DELIMITER: char = ':';

/// `path.posix`: this very module.
pub mod posix {
    pub use super::{
        DELIMITER, Parsed, SEP, basename, basename_ext, dirname, extname, format, is_absolute, join, normalize, parse, relative, resolve,
        to_namespaced_path,
    };
}

/// `path.parse(p)`, and what `path.format` takes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub root: String,
    pub dir: String,
    pub base: String,
    pub name: String,
    pub ext: String,
}

type IsSep = fn(u8) -> bool;
fn is_slash(c: u8) -> bool {
    c == b'/'
}
/// `s.length`.
fn units(s: &str) -> usize {
    s.encode_utf16().count()
}
/// `process.cwd()`; Node throws `ENOENT: … uv_cwd` once it is gone, here it reads as the root.
pub(crate) fn cwd() -> String {
    std::env::current_dir().map_or_else(|_| "/".into(), |p| p.to_string_lossy().into_owned())
}

/// Resolves `.` and `..` elements.
fn normalize_string(path: &str, above_root: bool, sep: char, is_sep: IsSep) -> String {
    let mut res = String::new();
    // The length of the last element of `res`, the byte after the last separator, and how many dots this element is
    // made of (`None`: other characters too).
    let (mut last_len, mut start, mut dots) = (0, 0, Some(0));
    let bytes = path.as_bytes();
    let ends_with_sep = bytes.last().is_some_and(|c| is_sep(*c));
    for i in 0..=bytes.len() {
        let c = match bytes.get(i) {
            Some(c) => *c,
            None if ends_with_sep => break,
            None => b'/',
        };
        if !is_sep(c) {
            dots = if c == b'.' { dots.map(|n| n + 1) } else { None };
            continue;
        }
        if start == i || dots == Some(1) {
        } else if dots == Some(2) {
            if !(last_len == 2 && res.ends_with("..")) && !res.is_empty() {
                match res.rfind(sep) {
                    Some(at) => {
                        res.truncate(at);
                        last_len = res.len() - res.rfind(sep).map_or(0, |n| n + 1);
                    }
                    None => {
                        res.clear();
                        last_len = 0;
                    }
                }
            } else if above_root {
                if !res.is_empty() {
                    res.push(sep);
                }
                res.push_str("..");
                last_len = 2;
            }
        } else {
            if !res.is_empty() {
                res.push(sep);
            }
            res.push_str(&path[start..i]);
            last_len = i - start;
        }
        start = i + 1;
        dots = Some(0);
    }
    res
}

/// The end of the directory part of `path[from..]`, if it has one.
fn dir_end(path: &str, from: usize, is_sep: IsSep) -> Option<usize> {
    let mut in_name = false;
    for (i, c) in path.bytes().enumerate().skip(from).rev() {
        if !is_sep(c) {
            in_name = true;
        } else if in_name {
            return Some(i);
        }
    }
    None
}
fn base_in(path: &str, mut start: usize, suffix: &str, is_sep: IsSep) -> String {
    let bytes = path.as_bytes();
    let mut end = None;
    if !suffix.is_empty() && units(suffix) <= units(path) {
        if suffix == path {
            return String::new();
        }
        // What is left of the suffix to match, from its end.
        let mut left = suffix.as_bytes();
        let mut matching = true;
        let mut name_end = None;
        for i in (start..bytes.len()).rev() {
            if is_sep(bytes[i]) {
                if name_end.is_some() {
                    start = i + 1;
                    break;
                }
                continue;
            }
            let name_end = *name_end.get_or_insert(i + 1);
            if let (true, Some((last, rest))) = (matching, left.split_last()) {
                if *last == bytes[i] {
                    left = rest;
                    if rest.is_empty() {
                        end = Some(i);
                    }
                } else {
                    matching = false;
                    end = Some(name_end);
                }
            }
        }
        let end = match end {
            Some(end) if end == start => name_end.unwrap_or(end),
            Some(end) => end,
            // The whole name matched the end of the suffix: Node takes everything, trailing separators included.
            None => bytes.len(),
        };
        return path[start..end].to_owned();
    }
    for i in (start..bytes.len()).rev() {
        if !is_sep(bytes[i]) {
            end.get_or_insert(i + 1);
        } else if end.is_some() {
            start = i + 1;
            break;
        }
    }
    end.map_or(String::new(), |end| path[start..end].to_owned())
}
/// Where the last element of `path[from..]` starts (`start` when no separator comes before it), where its extension starts, and where it ends.
struct Name {
    start: usize,
    dot: Option<usize>,
    end: Option<usize>,
}
fn name_in(path: &str, from: usize, mut start: usize, is_sep: IsSep) -> Name {
    let bytes = path.as_bytes();
    let (mut dot, mut end) = (None, None);
    // After the last dot: nothing yet (0), only another dot (1), something else (-1).
    let mut before_dot = 0;
    for i in (from..bytes.len()).rev() {
        if is_sep(bytes[i]) {
            if end.is_some() {
                start = i + 1;
                break;
            }
            continue;
        }
        end.get_or_insert(i + 1);
        if bytes[i] == b'.' {
            if dot.is_none() {
                dot = Some(i);
            } else {
                before_dot = 1;
            }
        } else if dot.is_some() {
            before_dot = -1;
        }
    }
    let dots_only = |dot: usize| before_dot == 1 && Some(dot + 1) == end && dot == start + 1;
    let dot = dot.filter(|d| before_dot != 0 && !dots_only(*d));
    Name { start, dot, end }
}
fn ext_in(path: &str, from: usize, is_sep: IsSep) -> String {
    let n = name_in(path, from, from, is_sep);
    n.dot.zip(n.end).map_or(String::new(), |(dot, end)| path[dot..end].to_owned())
}
fn parse_name(path: &str, n: &Name, out: &mut Parsed) {
    let Some(end) = n.end else { return };
    out.base = path[n.start..end].to_owned();
    out.name = path[n.start..n.dot.unwrap_or(end)].to_owned();
    out.ext = path[n.dot.unwrap_or(end)..end].to_owned();
}
fn format_with(sep: char, p: &Parsed) -> String {
    let dir = if p.dir.is_empty() { &p.root } else { &p.dir };
    let dot = if p.ext.is_empty() || p.ext.starts_with('.') { "" } else { "." };
    let base = if p.base.is_empty() { format!("{}{dot}{}", p.name, p.ext) } else { p.base.clone() };
    if dir.is_empty() {
        base
    } else if *dir == p.root {
        format!("{dir}{base}")
    } else {
        format!("{dir}{sep}{base}")
    }
}

/// `path.join(...parts)`.
pub fn join(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    normalize(&parts.join("/"))
}
/// `path.resolve(...parts)`.
pub fn resolve(parts: &[&str]) -> String {
    let mut path = String::new();
    for part in parts.iter().rev().filter(|p| !p.is_empty()) {
        path = format!("{part}/{path}");
        if part.starts_with('/') {
            break;
        }
    }
    if !path.starts_with('/') {
        path = format!("{}/{path}", cwd());
    }
    format!("/{}", normalize_string(&path, false, '/', is_slash))
}
/// `path.normalize(p)`.
pub fn normalize(path: &str) -> String {
    let absolute = is_absolute(path);
    let slash = if path.ends_with('/') { "/" } else { "" };
    let inner = normalize_string(path, !absolute, '/', is_slash);
    match (inner.is_empty(), absolute) {
        (true, true) => "/".into(),
        (true, false) => format!(".{slash}"),
        (false, true) => format!("/{inner}{slash}"),
        (false, false) => format!("{inner}{slash}"),
    }
}
/// `path.isAbsolute(p)`.
pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}
/// `path.relative(from, to)`.
pub fn relative(from: &str, to: &str) -> String {
    if from == to {
        return String::new();
    }
    let (from, to) = (resolve(&[from]), resolve(&[to]));
    fn elements(p: &str) -> Vec<&str> {
        p.split('/').filter(|e| !e.is_empty()).collect()
    }
    let (from, to) = (elements(&from), elements(&to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut out = vec![".."; from.len() - common];
    out.extend(&to[common..]);
    out.join("/")
}
/// `path.toNamespacedPath(p)`: only win32 changes anything.
pub fn to_namespaced_path(path: &str) -> String {
    path.to_owned()
}
/// `path.dirname(p)`.
pub fn dirname(path: &str) -> String {
    let root = path.starts_with('/');
    match dir_end(path, 1, is_slash) {
        None => if root { "/" } else { "." }.into(),
        Some(1) if root => "//".into(),
        Some(end) => path[..end].to_owned(),
    }
}
/// `path.basename(p)`.
pub fn basename(path: &str) -> String {
    base_in(path, 0, "", is_slash)
}
/// `path.basename(p, suffix)`.
pub fn basename_ext(path: &str, suffix: &str) -> String {
    base_in(path, 0, suffix, is_slash)
}
/// `path.extname(p)`.
pub fn extname(path: &str) -> String {
    ext_in(path, 0, is_slash)
}
/// `path.parse(p)`.
pub fn parse(path: &str) -> Parsed {
    let mut out = Parsed::default();
    let absolute = is_absolute(path);
    if absolute {
        out.root = "/".into();
    }
    // Node starts looking from 0 even after a root, so `/..` gets an extension.
    let mut n = name_in(path, usize::from(absolute), 0, is_slash);
    let found = n.start > 0;
    if absolute && !found {
        n.start = 1;
    }
    parse_name(path, &n, &mut out);
    if found {
        out.dir = path[..n.start - 1].to_owned();
    } else if absolute {
        out.dir = "/".into();
    }
    out
}
/// `path.format(parsed)`.
pub fn format(parsed: &Parsed) -> String {
    format_with('/', parsed)
}
