//! The `Sec-WebSocket-Extensions` and `Sec-WebSocket-Protocol` headers.
use indexmap::IndexMap;
use rt::http::is_http_token;
use rt::{Error, Result};

/// A parameter of an extension: there without a value (`true`), or with one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Param {
    True,
    Text(String),
    Bits(u8),
}
impl Param {
    pub fn bits(&self) -> Option<u8> {
        if let Self::Bits(n) = self { Some(*n) } else { None }
    }
}
/// The parameters of one offer, each with every value it was given.
pub(crate) type Offer = IndexMap<String, Vec<Param>>;

fn syntax(message: impl Into<String>) -> Error {
    Error::named("SyntaxError", message)
}
fn is_token(c: u8) -> bool {
    is_http_token(char::from(c).encode_utf8(&mut [0; 2]))
}
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t')
}

/// `extension.parse(header)`: every offer of every extension.
pub(crate) fn parse_extensions(header: &str) -> Result<IndexMap<String, Vec<Offer>>> {
    // A header is latin1 text: anything else is no token wherever it is, so bytes will do.
    let text = header.as_bytes();
    let mut offers: IndexMap<String, Vec<Offer>> = IndexMap::new();
    let mut params = Offer::new();
    let (mut must_unescape, mut escaping, mut in_quotes) = (false, false, false);
    let (mut name, mut param): (Option<String>, Option<String>) = (None, None);
    let (mut start, mut end): (Option<usize>, Option<usize>) = (None, None);
    let slice = |from: usize, to: usize| header.get(from..to).unwrap_or_default().to_string();
    let index = |i: usize| header.get(..i).map_or(i, |t| t.chars().count());
    let unexpected = |i: usize| Err(syntax(format!("Unexpected character at index {}", index(i))));

    for (i, &c) in text.iter().enumerate() {
        let token = is_token(c);
        let separator = matches!(c, b';' | b',');
        if param.is_none() {
            if end.is_none() && token {
                start = start.or(Some(i));
            } else if is_space(c) && (i != 0 || name.is_some()) {
                if end.is_none() && start.is_some() {
                    end = Some(i);
                }
            } else if separator {
                let Some(from) = start else { return unexpected(i) };
                let found = slice(from, end.unwrap_or(i));
                match &name {
                    None if c == b',' => offers.entry(found).or_default().push(std::mem::take(&mut params)),
                    None => name = Some(found),
                    Some(_) => {
                        params.entry(found).or_default().push(Param::True);
                        if c == b',' {
                            offers.entry(name.take().unwrap_or_default()).or_default().push(std::mem::take(&mut params));
                        }
                    }
                }
                (start, end) = (None, None);
            } else if let (true, b'=', Some(from), None) = (name.is_some(), c, start, end) {
                param = Some(slice(from, i));
                start = None;
            } else {
                return unexpected(i);
            }
        } else if escaping {
            if !token {
                return unexpected(i);
            }
            if start.is_none() {
                start = Some(i);
            } else {
                must_unescape = true;
            }
            escaping = false;
        } else if in_quotes {
            if token {
                start = start.or(Some(i));
            } else if c == b'"' && start.is_some() {
                in_quotes = false;
                end = Some(i);
            } else if c == b'\\' {
                escaping = true;
            } else {
                return unexpected(i);
            }
        } else if c == b'"' && text[i - 1] == b'=' {
            in_quotes = true;
        } else if end.is_none() && token {
            start = start.or(Some(i));
        } else if start.is_some() && is_space(c) {
            end = end.or(Some(i));
        } else if separator {
            let Some(from) = start else { return unexpected(i) };
            let mut value = slice(from, end.unwrap_or(i));
            if std::mem::take(&mut must_unescape) {
                value = value.replace('\\', "");
            }
            params.entry(param.take().unwrap_or_default()).or_default().push(Param::Text(value));
            if c == b',' {
                offers.entry(name.take().unwrap_or_default()).or_default().push(std::mem::take(&mut params));
            }
            (start, end) = (None, None);
        } else {
            return unexpected(i);
        }
    }
    let Some(from) = start.filter(|_| !in_quotes && !text.last().is_some_and(|c| is_space(*c))) else {
        return Err(syntax("Unexpected end of input"));
    };
    let token = slice(from, end.unwrap_or(text.len()));
    match (name, param) {
        (None, _) => offers.entry(token).or_default().push(params),
        (Some(name), param) => {
            let (key, value) = match param {
                None => (token, Param::True),
                Some(p) => (p, Param::Text(if must_unescape { token.replace('\\', "") } else { token })),
            };
            params.entry(key).or_default().push(value);
            offers.entry(name).or_default().push(params);
        }
    }
    Ok(offers)
}

/// `extension.format({ [name]: params })`.
pub(crate) fn format_extension(name: &str, params: &IndexMap<String, Param>) -> String {
    params.iter().fold(name.to_string(), |mut text, (key, value)| {
        text.push_str("; ");
        text.push_str(key);
        match value {
            Param::True => {}
            Param::Text(v) => text.push_str(&format!("={v}")),
            Param::Bits(n) => text.push_str(&format!("={n}")),
        }
        text
    })
}

/// `subprotocol.parse(header)`.
pub(crate) fn parse_protocols(header: &str) -> Result<Vec<String>> {
    let mut protocols: Vec<String> = Vec::new();
    let (mut start, mut end): (Option<usize>, Option<usize>) = (None, None);
    let mut add = |from: usize, to: usize| {
        let protocol = header.get(from..to).unwrap_or_default().to_string();
        if protocols.contains(&protocol) {
            return Err(syntax(format!("The \"{protocol}\" subprotocol is duplicated")));
        }
        protocols.push(protocol);
        Ok(())
    };
    let unexpected = |i: usize| Err(syntax(format!("Unexpected character at index {}", header.get(..i).map_or(i, |t| t.chars().count()))));
    for (i, c) in header.bytes().enumerate() {
        if end.is_none() && is_token(c) {
            start = start.or(Some(i));
        } else if i != 0 && is_space(c) {
            if end.is_none() && start.is_some() {
                end = Some(i);
            }
        } else if c == b',' {
            let Some(from) = start else { return unexpected(i) };
            add(from, end.unwrap_or(i))?;
            (start, end) = (None, None);
        } else {
            return unexpected(i);
        }
    }
    match (start, end) {
        (Some(from), None) => add(from, header.len())?,
        _ => return Err(syntax("Unexpected end of input")),
    }
    Ok(protocols)
}
