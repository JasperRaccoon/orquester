//! `data:` URLs (`lib/web/fetch/data-url.js`).
use super::response::without_fragment;
use rt_js::base64;
use rt_js::url::Url;

const BLANK: [char; 4] = ['\n', '\r', '\t', ' '];

/// `dataURLProcessor(url)`: the content type and the bytes.
pub(super) fn read(url: &Url) -> Option<(String, Vec<u8>)> {
    let text = without_fragment(url);
    let (kind, body) = text.strip_prefix("data:")?.split_once(',')?;
    let kind = kind.trim_matches([' ', '\t', '\n', '\r', '\u{c}']);
    let mut body = percent_decode(body.as_bytes());
    let mut kind = kind.to_string();
    let coded = kind.len().checked_sub(6).filter(|at| kind.is_char_boundary(*at) && kind[*at..].eq_ignore_ascii_case("base64"));
    if let Some(before) = coded.and_then(|at| kind[..at].trim_end_matches(' ').strip_suffix(';')).map(str::to_string) {
        body = forgiving_base64(&body)?;
        kind = before;
    }
    if kind.starts_with(';') {
        kind = format!("text/plain{kind}");
    }
    Some((mime_type(&kind).unwrap_or_else(|| "text/plain;charset=US-ASCII".into()), body))
}
fn percent_decode(text: &[u8]) -> Vec<u8> {
    let digit = |at: usize| text.get(at).and_then(|b| char::from(*b).to_digit(16));
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        match (text[i], digit(i + 1), digit(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high << 4 | low) as u8);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}
fn forgiving_base64(data: &[u8]) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = data.iter().copied().filter(|b| !matches!(b, b'\t' | b'\n' | 0xc | b'\r' | b' ')).collect();
    if data.len().is_multiple_of(4) {
        let padding = data.iter().rev().take(2).take_while(|b| **b == b'=').count();
        data.truncate(data.len() - padding);
    }
    if data.len() % 4 == 1 || !data.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')) {
        return None;
    }
    Some(base64::decode(&data))
}
fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-!#$%&'*+.^_|~".contains(&b))
}
/// `serializeAMimeType(parseMIMEType(input))`.
fn mime_type(input: &str) -> Option<String> {
    let input = input.trim_matches(BLANK);
    let (kind, rest) = input.split_once('/')?;
    let (sub, mut rest) = rest.split_once(';').unwrap_or((rest, ""));
    let sub = sub.trim_end_matches(BLANK);
    if !is_token(kind) || !is_token(sub) {
        return None;
    }
    let mut names: Vec<String> = vec![];
    let mut out = format!("{}/{}", kind.to_lowercase(), sub.to_lowercase());
    while !rest.is_empty() {
        rest = rest.trim_start_matches(BLANK);
        let end = rest.find([';', '=']).unwrap_or(rest.len());
        let name = rest[..end].to_lowercase();
        let had_value = rest[end..].starts_with('=');
        rest = rest.get(end + 1..).unwrap_or("");
        if !had_value {
            continue;
        }
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            let mut value = String::new();
            let mut chars = quoted.chars();
            loop {
                match chars.next() {
                    None | Some('"') => break,
                    Some('\\') => value.push(chars.next().unwrap_or('\\')),
                    Some(c) => value.push(c),
                }
            }
            rest = chars.as_str().split_once(';').map_or("", |(_, rest)| rest);
            value
        } else {
            let value;
            (value, rest) = rest.split_once(';').unwrap_or((rest, ""));
            let value = value.trim_end_matches(BLANK);
            if value.is_empty() {
                continue;
            }
            value.to_string()
        };
        if is_token(&name) && value.chars().all(|c| matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{ff}')) && !names.contains(&name) {
            let quoted = !is_token(&value);
            let value = if quoted { format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")) } else { value };
            out.push_str(&format!(";{name}={value}"));
            names.push(name);
        }
    }
    Some(out)
}
