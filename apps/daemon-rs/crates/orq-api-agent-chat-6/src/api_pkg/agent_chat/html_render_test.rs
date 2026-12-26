//! Port of packages/api/src/agent-chat/html-render.test.ts: every test that needs this module alone. The one that goes
//! through `slimActivityPayload` ("the reference is found in every provider's bounded html_render row, slimmed once or
//! twice") belongs to the crate that has `slim.rs`; its unslimmed half is here.
use super::*;
use indexmap::IndexSet;
use orq_api_1::api_pkg::agent_chat::session_tools::{bound_session_tool_data, session_tool_marked_data};

const ID: &str = "thread-1-0f8fad5b-d9cb-469f-a165-70867728950e-html";

fn reference_value() -> Value {
    json!({ "attachmentId": ID, "title": "Chart", "height": 420 })
}
/// `{ ...REF, ...changes }`.
fn with(changes: Value) -> Value {
    let mut value = reference_value();
    rt::json::spread(value.as_object_mut().unwrap(), &changes);
    value
}
fn read(changes: Value) -> Option<HtmlRenderReference> {
    read_html_render_reference(&with(changes))
}
fn reference(height: i64, heights: Option<&[(i64, i64)]>) -> HtmlRenderReference {
    HtmlRenderReference { attachment_id: ID.into(), title: "t".into(), height, heights: heights.map(<[_]>::to_vec) }
}
fn result_json() -> String {
    rt::json::stringify(&json!({ "htmlRender": reference_value(), "message": "Shown to the reader above your reply." }))
}

/// a reference is validated, trimmed and clamped
#[test]
fn a_reference_is_validated_trimmed_and_clamped() {
    assert_eq!(
        rt::json::to_value(&read(json!({ "title": "  Chart  ", "height": 5 })).unwrap()),
        json!({ "attachmentId": ID, "title": "Chart", "height": 80 })
    );
    assert_eq!(read(json!({ "height": 99_999 })).unwrap().height, 2000);
    assert_eq!(read(json!({ "title": "   " })).unwrap().title, "HTML");
    // Only a published page's id: an image attachment, a traversal, junk.
    assert_eq!(read(json!({ "attachmentId": ID.replace("-html", "-png") })), None);
    assert_eq!(read(json!({ "attachmentId": "../../etc/passwd" })), None);
    // JSON has no `NaN`: it reads as null.
    assert_eq!(read(json!({ "height": f64::NAN })), None);
    assert_eq!(read_html_render_reference(&Value::Null), None);
}

/// measured heights are sorted, clamped, and all-or-nothing
#[test]
fn measured_heights_are_sorted_clamped_and_all_or_nothing() {
    assert_eq!(read(json!({ "heights": [[728, 300], [320, 9000]] })).unwrap().heights, Some(vec![(320, 2000), (728, 300)]));
    assert_eq!(read(json!({ "heights": [[728, 300], ["x", 1]] })).unwrap().heights, None);
    assert_eq!(read(json!({ "heights": [] })).unwrap().heights, None);
}

/// references compare by page and sizes
#[test]
fn references_compare_by_page_and_sizes() {
    let a = read(json!({ "heights": [[320, 500]] })).unwrap();
    assert!(html_render_references_equal(&a, &HtmlRenderReference { heights: Some(vec![(320, 500)]), ..a.clone() }));
    assert!(!html_render_references_equal(&a, &HtmlRenderReference { heights: Some(vec![(320, 501)]), ..a.clone() }));
    assert!(!html_render_references_equal(&a, &HtmlRenderReference { title: "Other".into(), ..a.clone() }));
}

/// frame height: unmeasured pages take the smaller of the agent's height and the page's
#[test]
fn frame_height_of_an_unmeasured_page() {
    let page = reference(400, None);
    assert_eq!(html_render_frame_height(&page, 728.0, None), 400);
    assert_eq!(html_render_frame_height(&page, 728.0, Some(250.0)), 250);
    assert_eq!(html_render_frame_height(&page, 728.0, Some(900.0)), 400);
    assert_eq!(html_render_frame_height(&page, 728.0, Some(10.0)), 80);
}

/// frame height: a measured page fits itself unless the agent asked for a scrolling frame
#[test]
fn frame_height_of_a_measured_page() {
    let heights = [(320, 900), (728, 500), (1144, 400)];
    // The agent's 600 is above the page's 500 at the column: no cap, exact fit.
    let fits = reference(600, Some(&heights));
    assert_eq!(html_render_frame_height(&fits, 320.0, None), 900);
    assert_eq!(html_render_frame_height(&fits, 728.0, None), 500);
    // Between two measured widths the taller one wins.
    assert_eq!(html_render_frame_height(&fits, 500.0, None), 900);
    // The page's own report wins over the measurement.
    assert_eq!(html_render_frame_height(&fits, 728.0, Some(512.0)), 512);
    // The agent's 300 is below the page's 500 at the column: it caps.
    let scrolls = reference(300, Some(&heights));
    assert_eq!(html_render_frame_height(&scrolls, 320.0, None), 300);
    assert_eq!(html_render_frame_height(&scrolls, 728.0, Some(512.0)), 300);
}

/// download names drop characters file systems reject
#[test]
fn download_names_drop_characters_file_systems_reject() {
    assert_eq!(html_render_file_name(r#"a/b:c*"d""#), "a b c d.html");
    assert_eq!(html_render_file_name("   "), "Page.html");
}

/// A row as the host's ingestion persists it: the provenance marker stamped on a registered tool's call.
fn ingested(mut row: Value) -> Value {
    let registered = IndexSet::from(["html_render".to_owned(), "html_preview".to_owned()]);
    row["data"] = bound_session_tool_data(&session_tool_marked_data(&row["data"], &registered)).into_owned();
    row
}

/// A completed html_render row as each adapter emits it (before ingestion).
fn provider_rows() -> Vec<(&'static str, Value)> {
    let (result, reference) = (result_json(), reference_value());
    let structured = rt::json::stringify(&json!({ "htmlRender": reference }));
    vec![
        (
            "claude",
            json!({
                "itemType": "mcp_tool_call",
                "status": "completed",
                "title": "mcp__orquester__html_render",
                "data": {
                    "toolName": "mcp__orquester__html_render",
                    "input": { "html": format!("<p>{}</p>", "x".repeat(200_000)), "title": "Chart", "height": 420 },
                    "result": { "type": "tool_result", "tool_use_id": "toolu_1", "content": [{ "type": "text", "text": result }] }
                }
            }),
        ),
        (
            "claude (string content)",
            json!({
                "itemType": "mcp_tool_call",
                "status": "completed",
                "data": {
                    "toolName": "mcp__orquester__html_render",
                    "result": { "type": "tool_result", "tool_use_id": "toolu_1", "content": result }
                }
            }),
        ),
        (
            "codex",
            json!({
                "itemType": "mcp_tool_call",
                "status": "completed",
                "title": "orquester: html_render",
                "data": {
                    "server": "orquester",
                    "tool": "html_render",
                    "arguments": { "title": "Chart" },
                    "result": { "content": [{ "type": "text", "text": result }], "structuredContent": { "htmlRender": reference }, "_meta": null }
                }
            }),
        ),
        (
            "codex (structured content only)",
            json!({
                "itemType": "mcp_tool_call",
                "status": "completed",
                "data": {
                    "server": "orquester",
                    "tool": "html_render",
                    "result": { "content": [], "structuredContent": { "htmlRender": reference } }
                }
            }),
        ),
        // OpenCode: one `orquester-<16 hex>` server per thread.
        (
            "opencode",
            json!({
                "itemType": "mcp_tool_call",
                "status": "completed",
                "data": {
                    "tool": "orquester-0123456789abcdef_html_render",
                    "toolUseId": "call_1",
                    "state": { "status": "completed", "input": {}, "output": result, "title": "", "metadata": {} },
                    "result": result
                }
            }),
        ),
        // Grok calls an MCP tool through its `use_tool` meta-tool; the end carries no ACP content, only `OkayOutput`: the
        // result's text blocks and its structuredContent as JSON, one per line (fixture
        // `apps/daemon/test/fixtures/grok/32-mcp-use-tool-call.ndjson`).
        (
            "grok",
            json!({
                "itemType": "mcp_tool_call",
                "status": "completed",
                "title": "orquester__html_render",
                "data": {
                    "toolUseId": "call_1",
                    "kind": "other",
                    "vendorTool": "use_tool",
                    "rawInput": { "variant": "UseTool", "tool_name": "orquester__html_render", "tool_input": { "title": "Chart" } },
                    "rawOutput": {
                        "type": "MCP",
                        "tool_name": "html_render",
                        "server_name": "orquester",
                        "output": { "OkayOutput": format!("{result}\n{result}") }
                    }
                }
            }),
        ),
        (
            "grok (a text block before the structured line)",
            json!({
                "itemType": "mcp_tool_call",
                "status": "completed",
                "data": {
                    "vendorTool": "use_tool",
                    "rawInput": { "variant": "UseTool", "tool_name": "orquester__html_render" },
                    "rawOutput": { "type": "MCP", "output": { "OkayOutput": format!("Published.\n{structured}") } }
                }
            }),
        ),
    ]
}

/// the reference is found in every provider's bounded html_render row (the unslimmed half)
#[test]
fn the_reference_is_found_in_every_providers_bounded_row() {
    for (provider, row) in provider_rows() {
        let found = html_render_reference_of_activity_payload(&ingested(row)).map(|found| rt::json::to_value(&found));
        assert_eq!(found, Some(reference_value()), "{provider}");
    }
}

/// only the ingestion's marker makes a row a page: the spelling alone does not
#[test]
fn only_the_ingestions_marker_makes_a_row_a_page() {
    let rows = provider_rows();
    for (provider, row) in &rows {
        assert_eq!(html_render_reference_of_activity_payload(row), None, "{provider}");
    }
    // A host that registered no html_render (or none at all) marks nothing.
    let mut claude = rows[0].1.clone();
    claude["data"] = session_tool_marked_data(&rows[0].1["data"], &IndexSet::from(["echo".to_owned()])).into_owned();
    assert_eq!(html_render_reference_of_activity_payload(&claude), None);
}

/// another server's tool, another session tool, or a result without a reference, is no visual
#[test]
fn other_tools_and_results_without_a_reference_are_no_visual() {
    let result = result_json();
    for row in [
        json!({ "itemType": "mcp_tool_call", "data": { "toolName": "mcp__other__html_render", "result": { "content": result } } }),
        json!({ "itemType": "mcp_tool_call", "data": { "toolName": "mcp__orquester__html_preview", "result": { "content": result } } }),
        // OpenCode's legacy single-server spelling is no session tool's.
        json!({ "itemType": "mcp_tool_call", "data": { "tool": "orquester_html_render", "result": result } }),
        json!({
            "itemType": "mcp_tool_call",
            "status": "failed",
            "data": { "toolName": "mcp__orquester__html_render", "result": { "content": "Error: image too large", "is_error": true } }
        }),
    ] {
        assert_eq!(html_render_reference_of_activity_payload(&ingested(row.clone())), None, "{row}");
    }
}

/// bridge parsers accept only well-formed JSON-RPC
#[test]
fn bridge_parsers_accept_only_well_formed_json_rpc() {
    let size = |height: i64| json!({ "jsonrpc": "2.0", "method": "ui/notifications/size-changed", "params": { "height": height } });
    assert_eq!(read_html_render_content_height(&size(321)), Some(321.0));
    assert_eq!(read_html_render_content_height(&size(-1)), None);
    assert_eq!(read_html_render_content_height(&json!({ "method": "ui/notifications/size-changed", "params": { "height": 3 } })), None);

    assert_eq!(
        read_html_render_link_request(
            &json!({ "jsonrpc": "2.0", "id": "l1", "method": "ui/open-link", "params": { "url": "https://x.dev/a", "ctrlKey": true } })
        ),
        Some(HtmlRenderLinkRequest { id: json!("l1"), url: "https://x.dev/a".into(), meta_key: false, ctrl_key: true })
    );
    for url in ["javascript:alert(1)", "file:///etc/passwd", "data:text/html,x", "//x.dev"] {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "ui/open-link", "params": { "url": url } });
        assert_eq!(read_html_render_link_request(&request), None, "{url}");
    }
    let without_id = json!({ "jsonrpc": "2.0", "method": "ui/open-link", "params": { "url": "https://x.dev" } });
    assert_eq!(read_html_render_link_request(&without_id), None);

    assert_eq!(
        read_html_render_key_down(
            &json!({ "jsonrpc": "2.0", "method": "orq/notifications/keydown", "params": { "key": "k", "code": "KeyK", "ctrlKey": true } })
        ),
        Some(HtmlRenderKeyDown { key: "k".into(), code: "KeyK".into(), ctrl_key: true, ..Default::default() })
    );
    assert_eq!(
        read_html_render_key_down(&json!({ "jsonrpc": "2.0", "method": "orq/notifications/keydown", "params": { "key": 1 } })),
        None
    );
}

/// a reported key matches only an allowed chord exactly
#[test]
fn a_reported_key_matches_only_an_allowed_chord_exactly() {
    let palette = HtmlRenderShortcut { key: "k".into(), code: Some("KeyK".into()), ctrl_key: true, ..Default::default() };
    let press = HtmlRenderKeyDown { key: "k".into(), code: "KeyK".into(), ctrl_key: true, ..Default::default() };
    assert!(matches_html_render_shortcut(&press, &palette));
    let other_layout = HtmlRenderKeyDown { key: "л".into(), ..press.clone() };
    assert!(matches_html_render_shortcut(&other_layout, &palette), "the physical key survives a layout");
    assert!(!matches_html_render_shortcut(&HtmlRenderKeyDown { shift_key: true, ..press.clone() }, &palette));
    assert!(!matches_html_render_shortcut(&HtmlRenderKeyDown { ctrl_key: false, ..press }, &palette));
    assert_eq!(
        html_render_shortcuts_message(&[palette])["params"]["shortcuts"],
        json!([{ "key": "k", "code": "KeyK", "metaKey": false, "ctrlKey": true, "shiftKey": false, "altKey": false }])
    );
}

/// theme variables from a host message are sanitised as the bootstrap does
#[test]
fn theme_variables_from_a_host_message_are_sanitised() {
    let clean = sanitize_html_render_theme_variables(&json!({ "--ok": "#fff;}body{x:y", "--Bad": "1", "not-var": "2", "--n": "<x>" }));
    assert_eq!(rt::json::to_value(&clean), json!({ "--ok": "#fffbodyx:y", "--n": "x" }));
}

/// the stock theme gives every token, colours as hex
#[test]
fn the_stock_theme_gives_every_token() {
    // Public theme-token names from agent visuals §2.3, independent of the exporter's list.
    let required = "--background --foreground --muted --muted-foreground --card --card-foreground --popover \
        --popover-foreground --secondary --secondary-foreground --border --input --ring --primary \
        --primary-foreground --accent --accent-foreground --accent-surface --accent-surface-foreground \
        --destructive --destructive-foreground --destructive-surface --warning --warning-foreground \
        --warning-surface --success --success-foreground --info --info-foreground --code-background \
        --code-foreground --chart-1 --chart-2 --chart-3 --chart-4 --chart-5 --chart-6 --radius --font-sans --font-mono";
    for appearance in [HtmlRenderAppearance::Dark, HtmlRenderAppearance::Light] {
        let theme = html_render_stock_theme(appearance, None);
        for token in required.split_whitespace() {
            let value = theme.variables.get(token).map_or("", String::as_str);
            assert!(!value.is_empty(), "{appearance} {token}");
            if token == "--radius" || token.starts_with("--font-") {
                continue;
            }
            assert!(rt::re!(r"^#[0-9a-f]{6}(?:[0-9a-f]{2})?$").test(value), "{appearance} {token}: {value}");
        }
    }
}

/// palette RGB colors map to page tokens; an invalid triple falls back to stock
#[test]
fn palette_colors_map_to_page_tokens() {
    let mapped = html_render_theme_from_palette(
        |variable| match variable.as_str() {
            "--n-950" => Some("17 34 51"),
            "--n-100" => Some("170 187 204"),
            _ => None,
        },
        HtmlRenderAppearance::Dark,
        None,
    );
    assert_eq!(mapped.variables["--background"], "#112233");
    assert_eq!(mapped.variables["--foreground"], "#aabbcc");
    let fallback = html_render_theme_from_palette(
        |variable| (variable == HtmlRenderPaletteVariable::N950).then_some("garbage"),
        HtmlRenderAppearance::Dark,
        None,
    );
    assert!(rt::re!(r"^#[0-9a-f]{6}$").test(&fallback.variables["--background"]));
}

/// the theme fragment and message round-trip the theme
#[test]
fn the_theme_fragment_and_message_round_trip_the_theme() {
    let theme = html_render_stock_theme(HtmlRenderAppearance::Light, None);
    let fragment = html_render_theme_fragment(&theme);
    let encoded = fragment.strip_prefix("#orq-theme=").unwrap();
    assert_eq!(rt::json::parse_as::<HtmlRenderTheme>(&rt::uri::decode_uri_component(encoded).unwrap()).unwrap(), theme);
    let message = html_render_theme_message(&theme);
    assert_eq!(message["method"], "ui/notifications/host-context-changed");
    assert_eq!(message["params"]["theme"], "light");
    assert_eq!(message["params"]["styles"]["variables"], rt::json::to_value(&theme.variables));
}

/// the bootstrap lands at the start of the head, before the page's own markup
#[test]
fn the_bootstrap_lands_at_the_start_of_the_head() {
    let page = r#"<!doctype html><html><head><meta charset="utf-8"><style>p{}</style></head><body><p>x</p></body></html>"#;
    let out = inject_html_render_bootstrap(page);
    let at = out.find("<style").unwrap();
    assert!(at > out.find("<head>").unwrap() && at < out.find("<style>p{}").unwrap());
    assert_eq!(rt::re!(r"<meta\b[^>]*\bcharset\s*=", "gi").match_strs(&out).len(), 1);
    assert!(out.ends_with("<body><p>x</p></body></html>"));
}

/// the bootstrap is never injected into a comment, script or template
#[test]
fn the_bootstrap_is_never_injected_into_inert_markup() {
    let page = "<!-- <head> --><script>var s='<head>'</script><template><head></template><p>x</p>";
    let out = inject_html_render_bootstrap(page);
    assert!(rt::re!(r"^<!doctype html>\s*<head\b", "i").test(&out));
    assert!(out.ends_with(page));
}

/// a page with only <html> or a doctype gets a head of its own
#[test]
fn a_page_with_only_html_or_a_doctype_gets_a_head() {
    assert!(rt::re!(r"^<html lang=en><head\b", "i").test(&inject_html_render_bootstrap("<html lang=en><p>x</p></html>")));
    assert!(rt::re!(r"^<!doctype html><head\b", "i").test(&inject_html_render_bootstrap("<!DOCTYPE html><p>x</p>")));
}

/// The injected markup is TS's byte for byte: the stock theme, the base CSS and the script are pinned by the hash of what
/// `injectHtmlRenderBootstrap("")` returns there.
#[test]
fn the_injected_markup_is_the_same_bytes_as_in_ts() {
    assert_eq!(rt::crypto::sha256_hex(inject_html_render_bootstrap("")), "c4ff561283a3009a4465de1d61a30103a116569990a9c43bfac2d10f46113004");
}

/// Inert markup before the head is blanked in UTF-16 units: the insertion point does not drift on text outside ASCII, an end
/// tag matches in any case, and an element or comment left open swallows the rest of the page.
#[test]
fn the_insertion_point_survives_text_outside_ascii_and_open_elements() {
    let out = inject_html_render_bootstrap("");
    let markup = out.strip_prefix("<!doctype html><head>").and_then(|out| out.strip_suffix("</head>")).unwrap();
    for (before, after) in [
        ("<!-- 😀é <head> --><html><HEAD lang=\"ñ😀\">", "x😀</head>"),
        ("<SCRIPT>'😀<head>'</ScRiPt\n ><head>", "a"),
        ("<template>é<template><head></template><head></template><head>", "ok"),
    ] {
        assert_eq!(inject_html_render_bootstrap(&format!("{before}{after}")), format!("{before}{markup}{after}"));
    }
    for page in ["<script>'<head>'", "<!-- open <head>", "<plaintext><head>", "<template><head>"] {
        assert_eq!(inject_html_render_bootstrap(page), format!("<!doctype html><head>{markup}</head>{page}"));
    }
}
