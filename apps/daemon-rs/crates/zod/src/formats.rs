//! The string formats: zod/v3's own patterns.
use crate::schema::{Format, IpVersion};
use rt::{Regex, re, url::Url};
use std::cell::RefCell;
use std::collections::HashMap;

/// `validation` of the issue.
pub(crate) fn name(format: &Format) -> &'static str {
    match format {
        Format::Email => "email",
        Format::Url => "url",
        Format::Uuid => "uuid",
        Format::Ip(_) => "ip",
        Format::Datetime { .. } => "datetime",
        Format::Date => "date",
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
        Format::Uuid => re!(r"^[0-9a-fA-F]{8}\b-[0-9a-fA-F]{4}\b-[0-9a-fA-F]{4}\b-[0-9a-fA-F]{4}\b-[0-9a-fA-F]{12}$", "i").test(text),
        Format::Ip(version) => {
            const V4: &str = r"^(?:(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])$";
            const V6: &str = r"^(([0-9a-fA-F]{1,4}:){7,7}[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,7}:|([0-9a-fA-F]{1,4}:){1,6}:[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,5}(:[0-9a-fA-F]{1,4}){1,2}|([0-9a-fA-F]{1,4}:){1,4}(:[0-9a-fA-F]{1,4}){1,3}|([0-9a-fA-F]{1,4}:){1,3}(:[0-9a-fA-F]{1,4}){1,4}|([0-9a-fA-F]{1,4}:){1,2}(:[0-9a-fA-F]{1,4}){1,5}|[0-9a-fA-F]{1,4}:((:[0-9a-fA-F]{1,4}){1,6})|:((:[0-9a-fA-F]{1,4}){1,7}|:)|fe80:(:[0-9a-fA-F]{0,4}){0,4}%[0-9a-zA-Z]{1,}|::(ffff(:0{1,4}){0,1}:){0,1}((25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])\.){3,3}(25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])|([0-9a-fA-F]{1,4}:){1,4}:((25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9])\.){3,3}(25[0-5]|(2[0-4]|1{0,1}[0-9]){0,1}[0-9]))$";
            (*version != Some(IpVersion::V6) && re!(V4).test(text)) || (*version != Some(IpVersion::V4) && re!(V6).test(text))
        }
        Format::Datetime { precision, offset, local } => {
            let offset = if *offset { r"|([+-]\d{2}:?\d{2})" } else { "" };
            compiled(format!("^{DATE}T{}({}{offset})$", time_source(*precision), if *local { "Z?" } else { "Z" }), text)
        }
        Format::Date => compiled(format!("^{DATE}$"), text),
    }
}
