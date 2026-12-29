//! The string formats: zod/v3's own patterns.
use crate::schema::Format;
use rt::{Regex, url::Url};
use std::cell::RefCell;
use std::collections::HashMap;

/// `validation` of the issue.
pub(crate) fn name(format: &Format) -> &'static str {
    match format {
        Format::Url => "url",
        Format::Datetime { .. } => "datetime",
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
        Format::Url => Url::can_parse(text),
        Format::Datetime { precision, offset, local } => {
            let offset = if *offset { r"|([+-]\d{2}:?\d{2})" } else { "" };
            compiled(format!("^{DATE}T{}({}{offset})$", time_source(*precision), if *local { "Z?" } else { "Z" }), text)
        }
    }
}
