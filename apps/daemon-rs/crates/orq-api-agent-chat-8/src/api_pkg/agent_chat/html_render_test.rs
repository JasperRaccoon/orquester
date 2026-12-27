//! Port of packages/api/src/agent-chat/html-render.test.ts (spec 2026-10-14 §2): the reference, sizing, the per-provider
//! tool-row reader, the bridge parsers, theme tokens and the bootstrap. Here rather than beside `html_render.rs` because the
//! row reader is also checked on slimmed rows. Sizing and bootstrap cases derived from T3 Code (MIT):
//! `packages/shared/src/htmlRender.test.ts`.
use super::*;
use orq_api_1::api_pkg::agent_chat::session_tools::{bound_session_tool_data, session_tool_marked_data};
use orq_api_agent_chat_6::api_pkg::agent_chat::html_render::*;
use serde_json::json;

const ID: &str = "thread-1-0f8fad5b-d9cb-469f-a165-70867728950e-html";

fn reference() -> Value {
    json!({ "attachmentId": ID, "title": "Chart", "height": 420 })
}
fn result_json() -> String {
    rt::json::stringify(&json!({ "htmlRender": reference(), "message": "Shown to the reader above your reply." }))
}
/// `{ ...value, ...changes }`.
fn with(value: &Value, changes: Value) -> Value {
    let mut out = value.clone();
    rt::json::spread(out.as_object_mut().unwrap(), &changes);
    out
}
/// The reader over the reference with `changes`.
fn read(changes: Value) -> Option<HtmlRenderReference> {
    read_html_render_reference(&with(&reference(), changes))
}

/// a reference is validated, trimmed and clamped
#[test]
fn a_reference_is_validated_trimmed_and_clamped() {
    let trimmed = read(json!({ "title": "  Chart  ", "height": 5 })).unwrap();
    assert_eq!(rt::json::to_value(&trimmed), json!({ "attachmentId": ID, "title": "Chart", "height": 80 }));
    assert_eq!(read(json!({ "height": 99_999 })).unwrap().height, 2000);
    assert_eq!(read(json!({ "title": "   " })).unwrap().title, "HTML");
    // Only a published page's id: an image attachment, a traversal, junk.
    assert_eq!(read(json!({ "attachmentId": ID.replace("-html", "-png") })), None);
    assert_eq!(read(json!({ "attachmentId": "../../etc/passwd" })), None);
    // TS: `NaN`, which JSON has not.
    assert_eq!(read(json!({ "height": null })), None);
    assert_eq!(read_html_render_reference(&Value::Null), None);
}

/// measured heights are sorted, clamped, and all-or-nothing
#[test]
fn measured_heights_are_sorted_clamped_and_all_or_nothing() {
    let heights = |heights: Value| read(json!({ "heights": heights })).unwrap().heights;
    assert_eq!(heights(json!([[728, 300], [320, 9000]])), Some(vec![(320, 2000), (728, 300)]));
    assert_eq!(heights(json!([[728, 300], ["x", 1]])), None);
    assert_eq!(heights(json!([])), None);
}

/// references compare by page and sizes
#[test]
fn references_compare_by_page_and_sizes() {
    let a = read(json!({ "heights": [[320, 500]] })).unwrap();
    assert!(html_render_references_equal(&a, &HtmlRenderReference { heights: Some(vec![(320, 500)]), ..a.clone() }));
    assert!(!html_render_references_equal(&a, &HtmlRenderReference { heights: Some(vec![(320, 501)]), ..a.clone() }));
    assert!(!html_render_references_equal(&a, &HtmlRenderReference { title: "Other".to_owned(), ..a.clone() }));
}

fn sized(height: i64, heights: Option<Vec<(i64, i64)>>) -> HtmlRenderReference {
    HtmlRenderReference { attachment_id: ID.to_owned(), title: "t".to_owned(), height, heights }
}

/// frame height: unmeasured pages take the smaller of the agent's height and the page's
#[test]
fn frame_height_of_an_unmeasured_page() {
    let page = sized(400, None);
    assert_eq!(html_render_frame_height(&page, 728.0, None), 400);
    assert_eq!(html_render_frame_height(&page, 728.0, Some(250.0)), 250);
    assert_eq!(html_render_frame_height(&page, 728.0, Some(900.0)), 400);
    assert_eq!(html_render_frame_height(&page, 728.0, Some(10.0)), 80);
}

/// frame height: a measured page fits itself unless the agent asked for a scrolling frame
#[test]
fn frame_height_of_a_measured_page() {
    let heights = Some(vec![(320, 900), (728, 500), (1144, 400)]);
    // The agent's 600 is above the page's 500 at the column: no cap, exact fit.
    let fits = sized(600, heights.clone());
    assert_eq!(html_render_frame_height(&fits, 320.0, None), 900);
    assert_eq!(html_render_frame_height(&fits, 728.0, None), 500);
    // Between two measured widths the taller one wins.
    assert_eq!(html_render_frame_height(&fits, 500.0, None), 900);
    // The page's own report wins over the measurement.
    assert_eq!(html_render_frame_height(&fits, 728.0, Some(512.0)), 512);
    // The agent's 300 is below the page's 500 at the column: it caps.
    let scrolls = sized(300, heights);
    assert_eq!(html_render_frame_height(&scrolls, 320.0, None), 300);
    assert_eq!(html_render_frame_height(&scrolls, 728.0, Some(512.0)), 300);
}

/// download names drop characters file systems reject
#[test]
fn download_names_drop_rejected_characters() {
    assert_eq!(html_render_file_name("a/b:c*\"d\""), "a b c d.html");
    assert_eq!(html_render_file_name("   "), "Page.html");
}

fn names(names: &[&str]) -> IndexSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// A row as the host's ingestion persists it: the provenance marker stamped on a registered tool's call.
fn ingested(row: &Value) -> Value {
    // The session tools the host registered, as its ingestion is handed them.
    let registered = names(&["html_render", "html_preview"]);
    with(row, json!({ "data": bound_session_tool_data(&session_tool_marked_data(&row["data"], &registered)) }))
}

fn page_of(payload: &Value) -> Option<Value> {
    html_render_reference_of_activity_payload(payload).map(|found| rt::json::to_value(&found))
}

/// A completed html_render row as each adapter emits it (before ingestion).
fn provider_rows() -> Vec<(&'static str, Value)> {
    let result = result_json();
    vec![
        (
            "claude",
            json!({
                "itemType": "mcp_tool_call", "status": "completed", "title": "mcp__orquester__html_render",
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
                "itemType": "mcp_tool_call", "status": "completed",
                "data": {
                    "toolName": "mcp__orquester__html_render",
                    "result": { "type": "tool_result", "tool_use_id": "toolu_1", "content": result }
                }
            }),
        ),
        (
            "codex",
            json!({
                "itemType": "mcp_tool_call", "status": "completed", "title": "orquester: html_render",
                "data": {
                    "server": "orquester", "tool": "html_render", "arguments": { "title": "Chart" },
                    "result": { "content": [{ "type": "text", "text": result }], "structuredContent": { "htmlRender": reference() }, "_meta": null }
                }
            }),
        ),
        (
            "codex (structured content only)",
            json!({
                "itemType": "mcp_tool_call", "status": "completed",
                "data": { "server": "orquester", "tool": "html_render", "result": { "content": [], "structuredContent": { "htmlRender": reference() } } }
            }),
        ),
        // OpenCode: one `orquester-<16 hex>` server per thread.
        (
            "opencode",
            json!({
                "itemType": "mcp_tool_call", "status": "completed",
                "data": {
                    "tool": "orquester-0123456789abcdef_html_render", "toolUseId": "call_1",
                    "state": { "status": "completed", "input": {}, "output": result, "title": "", "metadata": {} },
                    "result": result
                }
            }),
        ),
        // Grok calls an MCP tool through its `use_tool` meta-tool; the end carries no ACP content, only `OkayOutput`: the
        // result's text blocks and its structuredContent as JSON, one per line (fixture
        // `apps/daemon/test/fixtures/grok/32-mcp-use-tool-call.ndjson`). A session tool's `jsonResult` is a JSON text block
        // and the same structuredContent.
        (
            "grok",
            json!({
                "itemType": "mcp_tool_call", "status": "completed", "title": "orquester__html_render",
                "data": {
                    "toolUseId": "call_1", "kind": "other", "vendorTool": "use_tool",
                    "rawInput": { "variant": "UseTool", "tool_name": "orquester__html_render", "tool_input": { "title": "Chart" } },
                    "rawOutput": { "type": "MCP", "tool_name": "html_render", "server_name": "orquester", "output": { "OkayOutput": format!("{result}\n{result}") } }
                }
            }),
        ),
        (
            "grok (a text block before the structured line)",
            json!({
                "itemType": "mcp_tool_call", "status": "completed",
                "data": {
                    "vendorTool": "use_tool",
                    "rawInput": { "variant": "UseTool", "tool_name": "orquester__html_render" },
                    "rawOutput": { "type": "MCP", "output": { "OkayOutput": format!("Published.\n{}", rt::json::stringify(&json!({ "htmlRender": reference() }))) } }
                }
            }),
        ),
    ]
}

/// the reference is found in every provider's bounded html_render row, slimmed once or twice
#[test]
fn the_reference_is_found_in_every_providers_row() {
    for (provider, row) in provider_rows() {
        let payload = ingested(&row);
        assert_eq!(page_of(&payload), Some(reference()), "{provider}");
        let once = slim_activity_payload(&payload);
        assert_eq!(page_of(&once), Some(reference()), "{provider} slimmed");
        assert_eq!(page_of(&slim_activity_payload(&once)), Some(reference()), "{provider} slimmed twice");
    }
}

/// only the ingestion's marker makes a row a page: the spelling alone does not
#[test]
fn only_the_marker_makes_a_row_a_page() {
    let rows = provider_rows();
    for (provider, row) in &rows {
        assert_eq!(page_of(row), None, "{provider}");
    }
    // A host that registered no html_render (or none at all) marks nothing.
    let claude = &rows[0].1;
    let marked = with(claude, json!({ "data": session_tool_marked_data(&claude["data"], &names(&["echo"])) }));
    assert_eq!(page_of(&marked), None);
}

/// another server's tool, another session tool, or a result without a reference, is no visual
#[test]
fn another_tool_or_no_reference_is_no_visual() {
    let result = result_json();
    for (status, data) in [
        ("completed", json!({ "toolName": "mcp__other__html_render", "result": { "content": result } })),
        ("completed", json!({ "toolName": "mcp__orquester__html_preview", "result": { "content": result } })),
        // OpenCode's legacy single-server spelling is no session tool's.
        ("completed", json!({ "tool": "orquester_html_render", "result": result })),
        ("failed", json!({ "toolName": "mcp__orquester__html_render", "result": { "content": "Error: image too large", "is_error": true } })),
    ] {
        assert_eq!(page_of(&ingested(&json!({ "itemType": "mcp_tool_call", "status": status, "data": data }))), None, "{data}");
    }
}

/// bridge parsers accept only well-formed JSON-RPC
#[test]
fn bridge_parsers_accept_only_json_rpc() {
    let size = |height: Value| json!({ "jsonrpc": "2.0", "method": "ui/notifications/size-changed", "params": { "height": height } });
    assert_eq!(read_html_render_content_height(&size(json!(321))), Some(321.0));
    assert_eq!(read_html_render_content_height(&size(json!(-1))), None);
    assert_eq!(read_html_render_content_height(&json!({ "method": "ui/notifications/size-changed", "params": { "height": 3 } })), None);

    let link = read_html_render_link_request(&json!({ "jsonrpc": "2.0", "id": "l1", "method": "ui/open-link", "params": { "url": "https://x.dev/a", "ctrlKey": true } }));
    assert_eq!(link, Some(HtmlRenderLinkRequest { id: json!("l1"), url: "https://x.dev/a".to_owned(), meta_key: false, ctrl_key: true }));
    for url in ["javascript:alert(1)", "file:///etc/passwd", "data:text/html,x", "//x.dev"] {
        assert_eq!(read_html_render_link_request(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ui/open-link", "params": { "url": url } })), None, "{url}");
    }
    assert_eq!(read_html_render_link_request(&json!({ "jsonrpc": "2.0", "method": "ui/open-link", "params": { "url": "https://x.dev" } })), None);

    let key = |params: Value| read_html_render_key_down(&json!({ "jsonrpc": "2.0", "method": "orq/notifications/keydown", "params": params }));
    let pressed = HtmlRenderKeyDown { key: "k".to_owned(), code: "KeyK".to_owned(), ctrl_key: true, ..Default::default() };
    assert_eq!(key(json!({ "key": "k", "code": "KeyK", "ctrlKey": true })), Some(pressed));
    assert_eq!(key(json!({ "key": 1 })), None);
}

/// a reported key matches only an allowed chord exactly
#[test]
fn a_reported_key_matches_only_its_chord() {
    let palette = HtmlRenderShortcut { key: "k".to_owned(), code: Some("KeyK".to_owned()), ctrl_key: true, ..Default::default() };
    let press = HtmlRenderKeyDown { key: "k".to_owned(), code: "KeyK".to_owned(), ctrl_key: true, ..Default::default() };
    assert!(matches_html_render_shortcut(&press, &palette));
    assert!(matches_html_render_shortcut(&HtmlRenderKeyDown { key: "л".to_owned(), ..press.clone() }, &palette), "the physical key survives a layout");
    assert!(!matches_html_render_shortcut(&HtmlRenderKeyDown { shift_key: true, ..press.clone() }, &palette));
    assert!(!matches_html_render_shortcut(&HtmlRenderKeyDown { ctrl_key: false, ..press }, &palette));
    let message = html_render_shortcuts_message(std::slice::from_ref(&palette));
    assert_eq!(
        message["params"]["shortcuts"],
        json!([{ "key": "k", "code": "KeyK", "metaKey": false, "ctrlKey": true, "shiftKey": false, "altKey": false }])
    );
}

/// theme variables from a host message are sanitised as the bootstrap does
#[test]
fn theme_variables_are_sanitised() {
    let clean = sanitize_html_render_theme_variables(&json!({ "--ok": "#fff;}body{x:y", "--Bad": "1", "not-var": "2", "--n": "<x>" }));
    assert_eq!(rt::json::to_value(&clean), json!({ "--ok": "#fffbodyx:y", "--n": "x" }));
}

/// the stock theme gives every token, colours as hex
#[test]
fn the_stock_theme_gives_every_token() {
    // Public theme-token names from agent visuals §2.3, independent of the exporter's list.
    let required_tokens = "--background --foreground --muted --muted-foreground --card --card-foreground --popover \
        --popover-foreground --secondary --secondary-foreground --border --input --ring --primary \
        --primary-foreground --accent --accent-foreground --accent-surface --accent-surface-foreground \
        --destructive --destructive-foreground --destructive-surface --warning --warning-foreground \
        --warning-surface --success --success-foreground --info --info-foreground --code-background \
        --code-foreground --chart-1 --chart-2 --chart-3 --chart-4 --chart-5 --chart-6 --radius --font-sans --font-mono";
    for appearance in [HtmlRenderAppearance::Dark, HtmlRenderAppearance::Light] {
        let theme = html_render_stock_theme(appearance, None);
        for token in required_tokens.split(' ') {
            let value = theme.variables.get(token).map(String::as_str).unwrap_or_default();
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
fn palette_colors_map_to_tokens() {
    use HtmlRenderPaletteVariable::{N100, N950};
    let palette = |variable| match variable {
        N950 => Some("17 34 51"),
        N100 => Some("170 187 204"),
        _ => None,
    };
    let mapped = html_render_theme_from_palette(palette, HtmlRenderAppearance::Dark, None);
    assert_eq!(mapped.variables["--background"], "#112233");
    assert_eq!(mapped.variables["--foreground"], "#aabbcc");
    let fallback = html_render_theme_from_palette(|variable| (variable == N950).then_some("garbage"), HtmlRenderAppearance::Dark, None);
    assert!(rt::re!(r"^#[0-9a-f]{6}$").test(&fallback.variables["--background"]));
}

/// the theme fragment and message round-trip the theme
#[test]
fn the_theme_fragment_and_message_round_trip() {
    let theme = html_render_stock_theme(HtmlRenderAppearance::Light, None);
    let fragment = html_render_theme_fragment(&theme);
    let encoded = fragment.strip_prefix("#orq-theme=").expect("the fragment's key");
    let decoded = rt::json::parse(&rt::uri::decode_uri_component(encoded).unwrap()).unwrap();
    assert_eq!(decoded, rt::json::to_value(&theme));
    let message = html_render_theme_message(&theme);
    assert_eq!(message["method"], json!("ui/notifications/host-context-changed"));
    assert_eq!(message["params"]["theme"], json!("light"));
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
fn the_bootstrap_skips_inert_markup() {
    let page = "<!-- <head> --><script>var s='<head>'</script><template><head></template><p>x</p>";
    let out = inject_html_render_bootstrap(page);
    assert!(rt::re!(r"^<!doctype html>\s*<head\b", "i").test(&out));
    assert!(out.ends_with(page));
}

/// a page with only <html> or a doctype gets a head of its own
#[test]
fn a_page_without_a_head_gets_one() {
    assert!(rt::re!(r"^<html lang=en><head\b", "i").test(&inject_html_render_bootstrap("<html lang=en><p>x</p></html>")));
    assert!(rt::re!(r"^<!doctype html><head\b", "i").test(&inject_html_render_bootstrap("<!DOCTYPE html><p>x</p>")));
}
