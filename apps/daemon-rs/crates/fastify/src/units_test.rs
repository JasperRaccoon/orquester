//! The router and the parsers against what `tests/oracle/units.mjs` recorded of the npm packages.
use crate::find_my_way::{Found, Router, RouterOptions};
use crate::{Params, Query, TrustProxy, parse_content_type, proxy_addr, secure_json_parse, static_files};
use serde_json::{Value, json};

fn golden(part: &str) -> Vec<Value> {
    let mut all: Value = serde_json::from_str(include_str!("../tests/golden/units.json")).unwrap();
    let Value::Array(list) = all[part].take() else { panic!("no {part}") };
    list
}
/// Compares every case before failing, so that one run shows all that differ.
#[track_caller]
fn check(differences: Vec<String>) {
    assert!(differences.is_empty(), "{} differ:\n{}", differences.len(), differences[..differences.len().min(12)].join("\n"));
}
fn differs(what: impl std::fmt::Display, ours: Value, theirs: &Value) -> Option<String> {
    (ours != *theirs).then(|| format!("{what}\n  ours   {ours}\n  theirs {theirs}"))
}
fn error(e: rt::Error) -> Value {
    json!({ "error": format!("{}: {}", e.name(), e.message()) })
}
fn entries(query: Value) -> Value {
    query.as_object().unwrap().iter().map(|(k, v)| json!([k, v])).collect()
}

#[test]
fn router() {
    let mut out = vec![];
    for case in golden("routers") {
        let on = |name: &str| case["options"][name].as_bool();
        let defaults = RouterOptions::default();
        let mut router = Router::new(RouterOptions {
            ignore_trailing_slash: on("ignoreTrailingSlash").unwrap_or(false),
            ignore_duplicate_slashes: on("ignoreDuplicateSlashes").unwrap_or(false),
            case_sensitive: on("caseSensitive").unwrap_or(true),
            // find-my-way's own default, not fastify's.
            use_semicolon_delimiter: on("useSemicolonDelimiter").unwrap_or(true),
            max_param_length: case["options"]["maxParamLength"].as_u64().map_or(defaults.max_param_length, |n| n as usize),
        });
        let routes = case["routes"].as_array().unwrap();
        for (i, path) in routes.iter().enumerate() {
            let added = router.on("GET", path.as_str().unwrap(), i + 1).map_or_else(error, |()| Value::Null);
            out.extend(differs(format!("on {path} {routes:?}"), added, &case["added"][i]));
        }
        for (url, theirs) in case["urls"].as_array().unwrap().iter().zip(case["found"].as_array().unwrap()) {
            let ours = match router.find("GET", url.as_str().unwrap()) {
                Found::NotFound => json!("none"),
                Found::BadUrl(_) => json!("bad"),
                Found::Route { store, params, querystring } => {
                    json!({ "store": store, "params": entries(Params(params).to_value()), "query": entries(Query::parse(&querystring).to_value()) })
                }
            };
            out.extend(differs(format!("{url} {routes:?} {}", case["options"]), ours, theirs));
        }
    }
    check(out);
}

#[test]
fn querystrings() {
    let all = golden("querystrings");
    check(all.iter().filter_map(|c| differs(&c[0], entries(Query::parse(c[0].as_str().unwrap()).to_value()), &c[1])).collect());
}

#[test]
fn content_types() {
    let all = golden("types");
    let ours = |text: &str| {
        let t = parse_content_type(text);
        json!([text, t.kind, t.parameters.iter().collect::<Vec<_>>()])
    };
    check(all.iter().filter_map(|c| differs(&c[0], ours(c[0].as_str().unwrap()), c)).collect());
}

#[test]
fn json_that_would_change_a_prototype() {
    let all = golden("jsons");
    let ours = |text: &str| secure_json_parse(text).map_or_else(error, |value| json!({ "value": value }));
    check(all.iter().filter_map(|c| differs(&c[0], ours(c[0].as_str().unwrap()), &c[1])).collect());
}

#[test]
fn trusted_proxies() {
    let mut out = vec![];
    for case in golden("proxies") {
        let trust = case["trust"].as_str().unwrap();
        if trust.is_empty() {
            continue;
        }
        let compiled = match TrustProxy::from(trust).compile() {
            Ok(t) => t.unwrap(),
            Err(e) => {
                out.extend(differs(trust, error(e)["error"].take(), &case["error"]));
                continue;
            }
        };
        out.extend(case["error"].as_str().map(|e| format!("{trust} was taken\n  theirs {e}")));
        for c in case["all"].as_array().into_iter().flatten() {
            let ours = proxy_addr::all(c[0].as_str().map(str::to_string), c[1].as_str(), &compiled);
            out.extend(differs(format!("{trust} {} {}", c[0], c[1]), json!(ours), &c[2]));
        }
    }
    check(out);
}

#[test]
fn addresses() {
    let all = golden("ips");
    let ours = |text: &str| {
        json!(proxy_addr::parse_ip(text).map(|ip| match ip {
            std::net::IpAddr::V4(ip) => ip.octets().to_vec(),
            std::net::IpAddr::V6(ip) => ip.octets().to_vec(),
        }))
    };
    check(all.iter().filter_map(|c| differs(&c[0], ours(c[0].as_str().unwrap()), &c[1])).collect());
}

#[test]
fn accepted_encodings() {
    let all = golden("accepts");
    let ours = |text: &str| json!(static_files::negotiate(text, &["br", "gzip", "deflate"]));
    check(all.iter().filter_map(|c| differs(&c[0], ours(c[0].as_str().unwrap()), &c[1])).collect());
}
