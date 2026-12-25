//! `path.win32`: Windows paths, computed anywhere.
use super::{IsSep, Parsed, base_in, cwd, dir_end, ext_in, format_with, name_in, normalize_string, parse_name, units};

/// `path.win32.sep`.
pub const SEP: char = '\\';
/// `path.win32.delimiter`.
pub const DELIMITER: char = ';';

const RESERVED: [&str; 28] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4",
    "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "COM\u{b9}", "COM\u{b2}", "COM\u{b3}", "LPT\u{b9}", "LPT\u{b2}", "LPT\u{b3}",
];
const SEPS: IsSep = |c| c == b'/' || c == b'\\';

fn is_sep_at(path: &str, i: usize) -> bool {
    path.as_bytes().get(i).is_some_and(|c| SEPS(*c))
}
fn has_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 1 && b[0].is_ascii_alphabetic() && b[1] == b':'
}
/// Whether what comes before the colon is `CON`, `COM1`, …; without a colon Node looks at all but the last character.
fn is_reserved(path: &str, colon: Option<usize>) -> bool {
    let end = colon.or_else(|| path.char_indices().next_back().map(|(at, _)| at)).unwrap_or(0);
    let name = path[..end].to_uppercase();
    RESERVED.contains(&name.as_str())
}
/// The host and share of `\\host\share…`: both ranges, the second one possibly empty at the end of the path.
fn unc(path: &str) -> Option<(&str, usize, usize)> {
    if !(is_sep_at(path, 0) && is_sep_at(path, 1)) {
        return None;
    }
    let run = |from: usize, sep: bool| (from..path.len()).find(|i| is_sep_at(path, *i) != sep).unwrap_or(path.len());
    let host_end = run(2, false);
    let share = run(host_end, true);
    (host_end > 2 && host_end < path.len() && share < path.len()).then(|| (&path[2..host_end], share, run(share, false)))
}
struct Root {
    device: Option<String>,
    end: usize,
    absolute: bool,
}
fn root(path: &str) -> Root {
    let (mut device, mut end, mut absolute) = (None, 0, false);
    if is_sep_at(path, 0) {
        absolute = true;
        if let Some((host, share, share_end)) = unc(path) {
            if host == "." || host == "?" {
                device = Some(format!("\\\\{host}"));
                end = 4;
            } else {
                device = Some(format!("\\\\{host}\\{}", &path[share..share_end]));
                end = share_end;
            }
        } else if path.len() == 1 || !is_sep_at(path, 1) {
            end = 1;
        }
    } else if has_drive(path) {
        device = Some(path[..2].to_owned());
        absolute = is_sep_at(path, 2);
        end = 2 + usize::from(absolute);
    }
    Root { device, end, absolute }
}

/// `path.win32.resolve(...parts)`.
pub fn resolve(parts: &[&str]) -> String {
    let (mut device, mut tail, mut absolute) = (String::new(), String::new(), false);
    let mut all: Vec<Option<&str>> = parts.iter().map(|p| Some(*p)).collect();
    all.insert(0, None);
    for part in all.into_iter().rev() {
        let path = match part {
            Some("") => continue,
            Some(p) => p.to_owned(),
            None if device.is_empty() => {
                let cwd = cwd();
                if matches!(parts, [] | ["" | "."]) && is_sep_at(&cwd, 0) {
                    return cwd.replace('/', "\\");
                }
                cwd
            }
            // A drive has its own current directory; its root when it is not known.
            None => {
                let path = rt_core::env::truthy(&format!("={device}")).unwrap_or_else(cwd);
                let head: String = path.chars().take(2).collect();
                let other = head.to_lowercase() != device.to_lowercase() && path.encode_utf16().nth(2) == Some(u16::from(b'\\'));
                if other { format!("{device}\\") } else { path }
            }
        };
        let root = root(&path);
        if let Some(d) = root.device {
            if device.is_empty() {
                device = d;
            } else if d.to_lowercase() != device.to_lowercase() {
                continue;
            }
        }
        if absolute {
            if !device.is_empty() {
                break;
            }
        } else {
            tail = format!("{}\\{tail}", &path[root.end..]);
            absolute = root.absolute;
            if absolute && !device.is_empty() {
                break;
            }
        }
    }
    let tail = normalize_string(&tail, !absolute, '\\', SEPS);
    let slash = if absolute { "\\" } else { "" };
    let all = format!("{device}{slash}{tail}");
    if all.is_empty() { ".".into() } else { all }
}
/// `path.win32.normalize(p)`.
pub fn normalize(path: &str) -> String {
    if units(path) < 2 {
        return match path {
            "" => ".".into(),
            "/" => "\\".into(),
            _ => path.to_owned(),
        };
    }
    let colon = path.find(':');
    let Root { mut device, end: mut root_end, absolute } = root(path);
    if let Some((host, share, share_end)) = unc(path) {
        if host == "." || host == "?" {
            // `\\?\COM1:` and the like.
            let possible = colon.map_or("", |c| path.get(4..=c).unwrap_or(""));
            if is_reserved(possible, possible.len().checked_sub(1)) {
                device = Some(format!("\\\\?\\{possible}"));
                root_end = 4 + possible.len();
            }
        } else if share_end == path.len() {
            return format!("\\\\{host}\\{}\\", &path[share..]);
        }
    } else if !absolute
        && device.is_none()
        && let Some(colon) = colon.filter(|c| *c > 0)
        && is_reserved(path, Some(colon))
    {
        device = Some(path[..=colon].to_owned());
        root_end = colon + 1;
    }
    let mut tail = if root_end < path.len() { normalize_string(&path[root_end..], !absolute, '\\', SEPS) } else { String::new() };
    if tail.is_empty() && !absolute {
        tail.push('.');
    }
    if !tail.is_empty() && is_sep_at(path, path.len() - 1) {
        tail.push('\\');
    }
    // The tail must not turn into something Windows reads as an absolute path (CVE-2024-36139).
    if !absolute && device.is_none() && colon.is_some() {
        let ends_drive = |(i, _): (usize, &str)| i == path.len() - 1 || is_sep_at(path, i + 1);
        if has_drive(&tail) || path.match_indices(':').any(ends_drive) {
            return format!(".\\{tail}");
        }
    }
    let device_text = device.as_deref().unwrap_or("");
    if is_reserved(path, colon) {
        return format!(".\\{device_text}{tail}");
    }
    let slash = if absolute { "\\" } else { "" };
    format!("{device_text}{slash}{tail}")
}
/// `path.win32.isAbsolute(p)`.
pub fn is_absolute(path: &str) -> bool {
    is_sep_at(path, 0) || (has_drive(path) && is_sep_at(path, 2))
}
/// `path.win32.join(...parts)`.
pub fn join(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    let Some(first) = parts.first() else { return ".".into() };
    let mut joined = parts.join("\\");
    // Two separators at the start would read as a UNC path, unless the first part really is one.
    let is_unc = is_sep_at(first, 0) && is_sep_at(first, 1) && first.len() > 2 && !is_sep_at(first, 2);
    if !is_unc {
        let mut slashes = (0..3).take_while(|i| is_sep_at(first, *i)).count();
        while is_sep_at(&joined, slashes) {
            slashes += 1;
        }
        if slashes >= 2 {
            joined = format!("\\{}", &joined[slashes..]);
        }
    }
    let reserved = |p: &str| p.find(':').is_some_and(|colon| is_reserved(p, Some(colon)));
    if joined.split('\\').any(reserved) {
        return joined.replace('/', "\\");
    }
    normalize(&joined)
}
/// `path.win32.relative(from, to)`.
pub fn relative(from: &str, to: &str) -> String {
    if from == to {
        return String::new();
    }
    let (from_orig, to_orig) = (resolve(&[from]), resolve(&[to]));
    let (from, to) = (from_orig.to_lowercase(), to_orig.to_lowercase());
    if from == to {
        return String::new();
    }
    if units(&from_orig) != units(&from) || units(&to_orig) != units(&to) {
        fn split(p: &str) -> Vec<&str> {
            p.strip_suffix('\\').unwrap_or(p).split('\\').collect()
        }
        let (from, to) = (split(&from_orig), split(&to_orig));
        let common = from.iter().zip(&to).take_while(|(a, b)| a.to_lowercase() == b.to_lowercase()).count();
        if common == 0 {
            return to_orig;
        }
        let mut out = vec![".."; from.len() - common];
        out.extend(&to[common..]);
        return if common == to.len() || common == from.len() {
            out.join("\\")
        } else {
            format!("{}{}", "..\\".repeat(from.len() - common), to[common..].join("\\"))
        };
    }
    // UTF-16, as the offsets below mean characters of the original and of the lower-case text alike.
    let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    let (from, to, to_orig_w) = (wide(&from), wide(&to), wide(&to_orig));
    const BS: u16 = b'\\' as u16;
    let bounds = |p: &[u16]| {
        let start = p.iter().take_while(|c| **c == BS).count();
        let mut end = p.len();
        while end > start + 1 && p[end - 1] == BS {
            end -= 1;
        }
        (start, end.max(start))
    };
    let ((from_start, from_end), (mut to_start, to_end)) = (bounds(&from), bounds(&to));
    let (from_len, to_len) = (from_end - from_start, to_end - to_start);
    let text = |from: usize, to: usize| String::from_utf16_lossy(&to_orig_w[from.min(to)..to]);
    let length = from_len.min(to_len);
    let i = (0..length).find(|i| from[from_start + i] != to[to_start + i]).unwrap_or(length);
    let mut last_sep = (0..i).rev().find(|i| from[from_start + i] == BS);
    if i != length {
        if last_sep.is_none() {
            return to_orig;
        }
    } else {
        if to_len > length {
            if to[to_start + i] == BS {
                return text(to_start + i + 1, to_orig_w.len());
            }
            if i == 2 {
                return text(to_start + i, to_orig_w.len());
            }
        }
        if from_len > length {
            if from[from_start + i] == BS {
                last_sep = Some(i);
            } else if i == 2 {
                last_sep = Some(3);
            }
        }
    }
    let last_sep = last_sep.unwrap_or(0);
    let ups = (from_start + last_sep + 1..=from_end).filter(|i| *i == from_end || from[*i] == BS).count();
    to_start += last_sep;
    if ups > 0 {
        return format!("{}{}", vec![".."; ups].join("\\"), text(to_start, to_end));
    }
    if to_orig_w.get(to_start) == Some(&BS) {
        to_start += 1;
    }
    text(to_start, to_end)
}
/// `path.win32.toNamespacedPath(p)`: `C:\x` as `\\?\C:\x`.
pub fn to_namespaced_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let resolved = resolve(&[path]);
    if units(&resolved) <= 2 {
        return path.to_owned();
    }
    if let Some(rest) = resolved.strip_prefix("\\\\") {
        if !rest.starts_with(['?', '.']) {
            return format!("\\\\?\\UNC\\{rest}");
        }
    } else if has_drive(&resolved) && resolved[2..].starts_with('\\') {
        return format!("\\\\?\\{resolved}");
    }
    resolved
}
/// `path.win32.dirname(p)`.
pub fn dirname(path: &str) -> String {
    if units(path) < 2 {
        return if is_sep_at(path, 0) { path.to_owned() } else { ".".into() };
    }
    let mut root_end = None;
    if is_sep_at(path, 0) {
        root_end = Some(1);
        if let Some((_, _, share_end)) = unc(path) {
            if share_end == path.len() {
                return path.to_owned();
            }
            root_end = Some(share_end + 1);
        }
    } else if has_drive(path) {
        root_end = Some(if is_sep_at(path, 2) { 3 } else { 2 });
    }
    match dir_end(path, root_end.unwrap_or(0), SEPS).or(root_end) {
        Some(end) => path[..end].to_owned(),
        None => ".".into(),
    }
}
/// `path.win32.basename(p)`.
pub fn basename(path: &str) -> String {
    basename_ext(path, "")
}
/// `path.win32.basename(p, suffix)`.
pub fn basename_ext(path: &str, suffix: &str) -> String {
    base_in(path, if has_drive(path) { 2 } else { 0 }, suffix, SEPS)
}
/// `path.win32.extname(p)`.
pub fn extname(path: &str) -> String {
    ext_in(path, if has_drive(path) { 2 } else { 0 }, SEPS)
}
/// `path.win32.parse(p)`.
pub fn parse(path: &str) -> Parsed {
    let mut out = Parsed::default();
    let mut root_end = 0;
    if is_sep_at(path, 0) {
        root_end = match unc(path) {
            Some((_, _, end)) if end == path.len() => end,
            Some((_, _, end)) => end + 1,
            None => 1,
        };
    } else if has_drive(path) {
        root_end = if is_sep_at(path, 2) { 3 } else { 2 };
    }
    out.root = path[..root_end].to_owned();
    let n = name_in(path, root_end, root_end, SEPS);
    parse_name(path, &n, &mut out);
    out.dir = if n.start > 0 && n.start != root_end { path[..n.start - 1].to_owned() } else { out.root.clone() };
    out
}
/// `path.win32.format(parsed)`.
pub fn format(parsed: &Parsed) -> String {
    format_with('\\', parsed)
}
