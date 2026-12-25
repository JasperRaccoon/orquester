//! The string formats: zod/v3's own patterns.
use crate::schema::{Format, IpVersion};
use rt::json::{self, Value};
use rt::{Regex, base64, re, url::Url};
use std::cell::RefCell;
use std::collections::HashMap;

/// `validation` of the issue.
pub(crate) fn name(format: &Format) -> &'static str {
    match format {
        Format::Email => "email",
        Format::Url => "url",
        Format::Emoji => "emoji",
        Format::Uuid => "uuid",
        Format::Nanoid => "nanoid",
        Format::Cuid => "cuid",
        Format::Cuid2 => "cuid2",
        Format::Ulid => "ulid",
        Format::Base64 => "base64",
        Format::Base64url => "base64url",
        Format::Jwt(_) => "jwt",
        Format::Ip(_) => "ip",
        Format::Cidr(_) => "cidr",
        Format::Datetime { .. } => "datetime",
        Format::Date => "date",
        Format::Time { .. } => "time",
        Format::Duration => "duration",
    }
}

const DATE: &str = r"((\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-((0[13578]|1[02])-(0[1-9]|[12]\d|3[01])|(0[469]|11)-(0[1-9]|[12]\d|30)|(02)-(0[1-9]|1\d|2[0-8])))";

fn time_source(precision: Option<u32>) -> String {
    let (seconds, quantifier) = match precision {
        // Seconds are required if the precision is not zero.
        Some(n) if n > 0 => (format!(r"[0-5]\d\.\d{{{n}}}"), "+"),
        Some(_) => (r"[0-5]\d".into(), "?"),
        None => (r"[0-5]\d(\.\d+)?".into(), "?"),
    };
    format!(r"([01]\d|2[0-3]):[0-5]\d(:{seconds}){quantifier}")
}
fn compiled(source: String, text: &str) -> bool {
    thread_local! { static CACHE: RefCell<HashMap<String, Option<Regex>>> = RefCell::default(); }
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let re = cache.entry(source).or_insert_with_key(|source| Regex::new(source, "").ok());
        re.as_ref().is_some_and(|re| re.test(text))
    })
}

pub(crate) fn matches(format: &Format, text: &str) -> bool {
    match format {
        Format::Email => re!(r"^(?!\.)(?!.*\.\.)([A-Z0-9_'+\-\.]*)[A-Z0-9_+-]@([A-Z0-9][A-Z0-9\-]*\.)+[A-Z]{2,}$", "i").test(text),
        Format::Url => Url::can_parse(text),
        Format::Emoji => re!(r"^(\p{Extended_Pictographic}|\p{Emoji_Component})+$", "u").test(text),
        Format::Uuid => re!(r"^[0-9a-fA-F]{8}\b-[0-9a-fA-F]{4}\b-[0-9a-fA-F]{4}\b-[0-9a-fA-F]{4}\b-[0-9a-fA-F]{12}$", "i").test(text),
        Format::Nanoid => re!(r"^[a-z0-9_-]{21}$", "i").test(text),
        Format::Cuid => re!(r"^c[^\s-]{8,}$", "i").test(text),
        Format::Cuid2 => re!(r"^[0-9a-z]+$").test(text),
        Format::Ulid => re!(r"^[0-9A-HJKMNP-TV-Z]{26}$", "i").test(text),
        Format::Base64 => re!(r"^([0-9a-zA-Z+/]{4})*(([0-9a-zA-Z+/]{2}==)|([0-9a-zA-Z+/]{3}=))?$").test(text),
        Format::Base64url => re!(r"^([0-9a-zA-Z-_]{4})*(([0-9a-zA-Z-_]{2}(==)?)|([0-9a-zA-Z-_]{3}(=)?))?$").test(text),
        Format::Jwt(alg) => is_jwt(text, alg.as_deref()),
        Format::Ip(version) => {
            const V4: &str = r"^(?:(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])$";
            const V6: &str = r"^(([0-9a-fA-F]{1,4}:){7,7}[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,7}:|([0-9a-fA-F]{1,4}:){1,6}:[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,5}(:[0-9a-fA-F]{1,4}){1,2}|([0-9a-fA-F]{1,4}:){1,4}(:[0-9a-fA-F]{1,4}){1,3}|([0-9a-fA-F]{1,4}:){1,3}(:[0-9a-fA-F]{1,4}){1,4}|([0-9a-fA-F]{1,4}:){1,2}(:[0-9a-fA-F]{1,4}){1,5}|[0-9a-fA-F]{1,4}:((:[0-9a-fA-F]{1,4}){1,6})|:((:[0-9a-fA-F]{1,4}){1,7}|:)|fe80:(:[0-9a-fA-F]{0,4}){0,4}%[0-9a-zA-Z]{1,}|::(ffff(:0{1,4}){0,1}:){0,1}((25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])\.){3,3}(25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])|([0-9a-fA-F]{1,4}:){1,4}:((25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])\.){3,3}(25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9]))$";
            (*version != Some(IpVersion::V6) && re!(V4).test(text)) || (*version != Some(IpVersion::V4) && re!(V6).test(text))
        }
        Format::Cidr(version) => (*version != Some(IpVersion::V6) && re!(CIDR_V4).test(text)) || (*version != Some(IpVersion::V4) && re!(CIDR_V6).test(text)),
        Format::Datetime { precision, offset, local } => {
            let offset = if *offset { r"|([+-]\d{2}:?\d{2})" } else { "" };
            compiled(format!("^{DATE}T{}({}{offset})$", time_source(*precision), if *local { "Z?" } else { "Z" }), text)
        }
        Format::Date => compiled(format!("^{DATE}$"), text),
        Format::Time { precision } => compiled(format!("^{}$", time_source(*precision)), text),
        Format::Duration => re!(r"^[-+]?P(?!$)(?:(?:[-+]?\d+Y)|(?:[-+]?\d+[.,]\d+Y$))?(?:(?:[-+]?\d+M)|(?:[-+]?\d+[.,]\d+M$))?(?:(?:[-+]?\d+W)|(?:[-+]?\d+[.,]\d+W$))?(?:(?:[-+]?\d+D)|(?:[-+]?\d+[.,]\d+D$))?(?:T(?=[\d+-])(?:(?:[-+]?\d+H)|(?:[-+]?\d+[.,]\d+H$))?(?:(?:[-+]?\d+M)|(?:[-+]?\d+[.,]\d+M$))?(?:[-+]?\d+(?:[.,]\d+)?S)?)??$").test(text),
    }
}
/// Also the `pattern` zod-to-json-schema gives.
pub(crate) const CIDR_V4: &str = r"^(?:(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])\/(3[0-2]|[12]?[0-9])$";
pub(crate) const CIDR_V6: &str = r"^(([0-9a-fA-F]{1,4}:){7,7}[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,7}:|([0-9a-fA-F]{1,4}:){1,6}:[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,5}(:[0-9a-fA-F]{1,4}){1,2}|([0-9a-fA-F]{1,4}:){1,4}(:[0-9a-fA-F]{1,4}){1,3}|([0-9a-fA-F]{1,4}:){1,3}(:[0-9a-fA-F]{1,4}){1,4}|([0-9a-fA-F]{1,4}:){1,2}(:[0-9a-fA-F]{1,4}){1,5}|[0-9a-fA-F]{1,4}:((:[0-9a-fA-F]{1,4}){1,6})|:((:[0-9a-fA-F]{1,4}){1,7}|:)|fe80:(:[0-9a-fA-F]{0,4}){0,4}%[0-9a-zA-Z]{1,}|::(ffff(:0{1,4}){0,1}:){0,1}((25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])\.){3,3}(25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])|([0-9a-fA-F]{1,4}:){1,4}:((25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])\.){3,3}(25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9]))\/(12[0-8]|1[01][0-9]|[1-9]?[0-9])$";
pub(crate) const JWT: &str = r"^[A-Za-z0-9-_]+\.[A-Za-z0-9-_]+\.[A-Za-z0-9-_]*$";

fn is_jwt(text: &str, alg: Option<&str>) -> bool {
    if !re!(JWT).test(text) {
        return false;
    }
    let header = text.split('.').next().unwrap_or("").replace('-', "+").replace('_', "/");
    let padded = format!("{header}{}", "=".repeat((4 - header.len() % 4) % 4));
    let Ok(bytes) = base64::atob(&padded) else { return false };
    // `atob` gives one character per byte.
    let header = json::parse(&bytes.iter().map(|b| *b as char).collect::<String>());
    let Ok(header @ (Value::Object(_) | Value::Array(_))) = header else { return false };
    let is = |key: &str, text: &str| header.get(key).and_then(Value::as_str) == Some(text);
    (header.get("typ").is_none() || is("typ", "JWT")) && json::truthy_opt(header.get("alg")) && alg.is_none_or(|alg| is("alg", alg))
}
