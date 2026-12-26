//! `tests/oracle/headers.mjs`, whose answers these are.
use crate::deflate::{DeflateOptions, Extension, NAME, WindowBits};
use crate::headers::{Param, format_extension, parse_extensions, parse_protocols};
use rt::{Error, Result};
use serde_json::{Value, json};

fn golden() -> Value {
    let text = std::env::var("WS_HEADERS").map_or_else(|_| include_str!("../tests/golden/headers.json").to_string(), |p| std::fs::read_to_string(p).unwrap());
    serde_json::from_str(&text).unwrap()
}
fn shown(r: Result<Value>) -> Value {
    r.map_or_else(|e: Error| json!({"error": format!("{}: {}", e.name(), e.message())}), |v| json!({"ok": v}))
}
#[test]
fn headers_are_read_as_ws_reads_them() {
    let golden = golden();
    for case in golden["extensions"].as_array().unwrap() {
        let parsed = parse_extensions(case[0].as_str().unwrap()).map(|offers| {
            let param = |p: &Param| if let Param::Text(t) = p { json!(t) } else { json!(true) };
            let offer = |o: &indexmap::IndexMap<String, Vec<Param>>| {
                // An object lists its integer keys first.
                let mut entries: Vec<_> = o.iter().collect();
                entries.sort_by_key(|(k, _)| if *k == "0" || !k.starts_with('0') { k.parse::<u32>().unwrap_or(u32::MAX) } else { u32::MAX });
                json!(entries.iter().map(|(k, v)| json!([k, v.iter().map(param).collect::<Vec<_>>()])).collect::<Vec<_>>())
            };
            let mut all: Vec<_> = offers.iter().collect();
            all.sort_by_key(|(k, _)| if *k == "0" || !k.starts_with('0') { k.parse::<u32>().unwrap_or(u32::MAX) } else { u32::MAX });
            json!(all.iter().map(|(k, v)| json!([k, v.iter().map(offer).collect::<Vec<_>>()])).collect::<Vec<_>>())
        });
        assert_eq!(shown(parsed), case[1], "extensions {}", case[0]);
    }
    for case in golden["protocols"].as_array().unwrap() {
        assert_eq!(shown(parse_protocols(case[0].as_str().unwrap()).map(|p| json!(p))), case[1], "protocols {}", case[0]);
    }
}
pub(crate) fn deflate_options(o: &Value) -> DeflateOptions {
    let bits = |v: &Value| v.as_u64().map(|n| WindowBits::Bits(n as u8)).or((*v == json!(false)).then_some(WindowBits::Off));
    DeflateOptions {
        server_no_context_takeover: o["serverNoContextTakeover"].as_bool(),
        client_no_context_takeover: o["clientNoContextTakeover"].as_bool(),
        server_max_window_bits: bits(&o["serverMaxWindowBits"]),
        client_max_window_bits: bits(&o["clientMaxWindowBits"]),
        threshold: o["threshold"].as_u64().map(|n| n as usize),
        ..Default::default()
    }
}
#[test]
fn deflate_is_agreed_on_as_ws_does() {
    for case in golden()["accept"].as_array().unwrap() {
        let extension = Extension::new(deflate_options(&case[0]), case[1] == json!(true), 0);
        assert_eq!(format_extension(NAME, &extension.offer()), case[3].as_str().unwrap(), "offer of {case}");
        let accepted = parse_extensions(case[2].as_str().unwrap()).and_then(|mut offers| {
            extension.accept(offers.swap_remove(NAME).unwrap_or_default())?;
            Ok(json!(format_extension(NAME, &extension.params.borrow())))
        });
        assert_eq!(shown(accepted), case[4], "{case}");
    }
}
