//! What a session is called.
use rt::json::{self, Value};
use rt::str16;

/// Of a file, from its two ends: the title given to it, the one a model gave it, or its first prompt.
pub(super) fn of_file(head: &str, tail: &str) -> Option<String> {
    let find = |key| last_field(tail, key).or_else(|| last_field(head, key));
    find("customTitle").or_else(|| find("aiTitle")).or_else(|| first_prompt(head))
}
/// The same, of the entries of a store.
pub(super) fn of_entries(entries: &[Value]) -> Option<String> {
    let last = |key: &str| entries.iter().rev().find_map(|e| e[key].as_str().filter(|t| !t.is_empty()).map(String::from));
    last("customTitle").or_else(|| last("aiTitle")).or_else(|| first_prompt(&entries.iter().map(|e| json::stringify(e)).collect::<Vec<_>>().join("\n")))
}
/// The last `"key":"…"` of a text that may be cut anywhere. An empty one hides those before it.
fn last_field(text: &str, key: &str) -> Option<String> {
    let mut last = None;
    for pattern in [format!("\"{key}\":\""), format!("\"{key}\": \"")] {
        let mut from = 0;
        while let Some(at) = text[from..].find(&pattern) {
            let start = from + at + pattern.len();
            let bytes = text.as_bytes();
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            if end >= bytes.len() {
                break;
            }
            let raw = &text[start..end];
            last = Some(match json::parse(&format!("\"{raw}\"")) {
                Ok(Value::String(s)) => s,
                _ => raw.to_string(),
            });
            from = end + 1;
        }
    }
    last.filter(|t| !t.is_empty())
}
/// The first thing the user said that is not the CLI's own, on one line of at most 200 characters.
fn first_prompt(head: &str) -> Option<String> {
    let mut command = None;
    for line in head.split('\n') {
        let has = |key: &str, value: &str| line.contains(&format!("\"{key}\":{value}")) || line.contains(&format!("\"{key}\": {value}"));
        if !has("type", "\"user\"") || line.contains("\"tool_result\"") || has("isMeta", "true") || has("isCompactSummary", "true") {
            continue;
        }
        let Ok(entry) = json::parse(line) else { continue };
        if entry["type"] != "user" {
            continue;
        }
        let texts: Vec<&str> = match &entry["message"]["content"] {
            Value::String(text) => vec![text],
            Value::Array(blocks) => blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect(),
            _ => vec![],
        };
        for text in texts {
            let text = text.replace('\n', " ");
            let text = str16::trim(&text);
            if text.is_empty() {
                continue;
            }
            if let Some(m) = rt::re!(r"<command-name>(.*?)</command-name>").exec(text) {
                if command.is_none() {
                    command = Some(m.str(1).to_string()).filter(|c| !c.is_empty());
                }
                continue;
            }
            if let Some(m) = rt::re!(r"<bash-input>([\s\S]*?)</bash-input>").exec(text) {
                return Some(format!("! {}", str16::trim(m.str(1))));
            }
            if rt::re!(r"^(?:\s*<[a-z][\w-]*[\s>]|\[Request interrupted by user[^\]]*\])").test(text) {
                continue;
            }
            return Some(match str16::len(text) > 200 {
                true => format!("{}…", str16::trim(&text[..cut(text, 200)])),
                false => text.to_string(),
            });
        }
    }
    command
}
/// Where at most `units` UTF-16 units of a text end, without halving a character.
fn cut(text: &str, units: usize) -> usize {
    let mut left = units;
    text.char_indices().find(|(_, c)| left.checked_sub(c.len_utf16()).map(|n| left = n).is_none()).map_or(text.len(), |(at, _)| at)
}
