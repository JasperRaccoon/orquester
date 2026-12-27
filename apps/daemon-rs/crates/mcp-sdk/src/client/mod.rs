//! `@modelcontextprotocol/sdk/client/*`.
mod index;
pub mod sse;
pub mod streamable_http;

pub use index::{Client, ClientOptions, ListChangedHandlers, ListChangedOptions, OnListChanged};

use rt::Result;
use rt::fetch::Headers;
use rt::http::{HeaderValue, HeadersInit};
use indexmap::IndexMap;

/// `_commonHeaders`: the transport's own under those of `requestInit`.
fn common_headers(own: &[(&str, Option<String>)], extra: &HeadersInit) -> Result<Headers> {
    let mut all: IndexMap<String, String> = own.iter().filter_map(|(k, v)| Some((k.to_string(), v.clone().filter(|v| !v.is_empty())?))).collect();
    let mut put = |name: &str, value: &HeaderValue| {
        all.insert(
            name.into(),
            match value {
                HeaderValue::One(v) => v.clone(),
                HeaderValue::Many(list) => list.join(","),
            },
        );
    };
    match extra {
        HeadersInit::Object(map) => map.iter().for_each(|(k, v)| put(k, v)),
        HeadersInit::List(list) => list.iter().for_each(|(k, v)| put(k, v)),
    }
    Headers::new(HeadersInit::List(all.into_iter().map(|(k, v)| (k, v.into())).collect()))
}
