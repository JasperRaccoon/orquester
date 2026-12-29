//! Port of packages/api/src/agent-chat/mcp-app.test.ts: CSP building, the snapshot's document, the reference, the
//! per-provider tool-row readers and the ownership check. CSP and reference cases derived from T3 Code (MIT):
//! `packages/shared/src/mcpApp.test.ts`. The injected scripts are browser code: their three tests run them in Node.
use super::*;
use crate::api_pkg::agent_chat::slim::slim_activity_payload;

const ATTACHMENT: &str = "thread_1-0f8fad5b-d9cb-469f-a165-70867728950e-html";

fn reference() -> Value {
    json!({ "attachmentId": ATTACHMENT, "server": "charts", "tool": "show_chart", "resourceUri": "ui://charts/view.html" })
}
/// `{ ...value, ...changes }`.
fn with(value: &Value, changes: Value) -> Value {
    let mut out = value.clone();
    rt::json::spread(out.as_object_mut().unwrap(), &changes);
    out
}
fn json_of<T: Serialize>(value: Option<T>) -> Option<Value> {
    value.map(|value| rt::json::to_value(&value))
}
fn read(value: &Value) -> Option<Value> {
    json_of(read_mcp_app_reference(value))
}
fn of_payload(payload: &Value) -> Option<Value> {
    json_of(mcp_app_reference_of_activity_payload(payload))
}
fn slim(payload: &Value) -> Value {
    slim_activity_payload(payload).into_owned()
}
fn csp(value: Value) -> McpAppCsp {
    rt::json::from_value(value).unwrap()
}
fn html_document(contents: Value, uri: &str) -> String {
    match read_mcp_app_document(&contents, uri) {
        McpAppDocument::Document { html, .. } => html,
        other => panic!("{other:?}"),
    }
}

/// the CSP blocks every undeclared origin and never names 'self'
#[test]
fn the_csp_blocks_every_undeclared_origin() {
    let policy = mcp_app_content_security_policy(None);
    assert!(policy.starts_with("default-src 'none'; "));
    for directive in ["connect-src 'none'", "frame-src 'none'", "base-uri 'none'", "form-action 'none'", "object-src 'none'"] {
        assert!(policy.contains(directive), "{directive}");
    }
    assert!(!policy.contains("'self'"));
    assert!(rt::re!(r"script-src 'unsafe-inline'(;|$)").test(&policy));
}

/// declared domains widen only their own directive
#[test]
fn declared_domains_widen_only_their_directive() {
    let policy = mcp_app_content_security_policy(Some(&csp(json!({
        "connectDomains": ["https://api.example.com", "wss://live.example.com"],
        "resourceDomains": ["https://cdn.example.com"],
        "frameDomains": ["https://*.embed.example.com"],
        "baseUriDomains": ["https://base.example.com"]
    }))));
    for directive in [
        "connect-src https://api.example.com wss://live.example.com",
        "script-src 'unsafe-inline' https://cdn.example.com",
        "img-src data: blob: https://cdn.example.com",
        "frame-src https://*.embed.example.com",
        "base-uri https://base.example.com",
    ] {
        assert!(policy.contains(directive), "{directive}");
    }
}

/// only scheme-qualified origins survive a declared CSP
#[test]
fn only_scheme_qualified_origins_survive() {
    let read = read_mcp_app_csp(&json!({
        "connectDomains": [
            "https://ok.example.com",
            "'self'",
            "*",
            "https://evil.example.com; script-src *",
            "javascript:alert(1)",
            "https://ok.example.com/path",
            "http://localhost:8080",
            42
        ],
        "resourceDomains": "https://not-a-list.example.com",
        "frameDomains": []
    }));
    assert_eq!(json_of(read), Some(json!({ "connectDomains": ["https://ok.example.com"] })));
    assert_eq!(read_mcp_app_csp(&json!({ "connectDomains": ["'unsafe-eval'"] })), None);
    assert_eq!(read_mcp_app_csp(&json!("https://x.example.com")), None);
}

/// the CSP meta goes right after a doctype, escaped
#[test]
fn the_csp_meta_goes_right_after_a_doctype() {
    let with_doctype = inject_mcp_app_csp("<!DOCTYPE html><html><head></head></html>", None);
    assert!(with_doctype.starts_with(r#"<!DOCTYPE html><meta http-equiv="Content-Security-Policy" content="default-src 'none';"#));
    let without = inject_mcp_app_csp("<p>hi</p>", Some(&csp(json!({ "connectDomains": ["https://a.example.com"] }))));
    assert!(without.starts_with(r#"<!doctype html><meta http-equiv="Content-Security-Policy""#));
    assert!(without.ends_with("<p>hi</p>"));
}

/// a resource's document is selected with its policy before scripts
#[test]
fn a_resources_document_is_selected_with_its_policy_first() {
    let document = read_mcp_app_document(
        &json!([
            { "uri": "ui://other", "mimeType": "text/html;profile=mcp-app", "text": "<p>wrong uri</p>" },
            { "uri": "ui://charts/view.html", "mimeType": "text/plain", "text": "not an app" },
            {
                "uri": "ui://charts/view.html",
                "mimeType": "text/html; profile=mcp-app",
                "text": "<!doctype html><script>app()</script>",
                "_meta": {
                    "ui": {
                        "csp": { "connectDomains": ["https://api.example.com", "'self'"] },
                        "permissions": { "clipboardWrite": {}, "camera": true },
                        "prefersBorder": true
                    }
                }
            }
        ]),
        "ui://charts/view.html",
    );
    let McpAppDocument::Document { html, csp, permissions, prefers_border } = document else { panic!("{document:?}") };
    assert_eq!(json_of(csp), Some(json!({ "connectDomains": ["https://api.example.com"] })));
    assert_eq!(json_of(permissions), Some(json!({ "clipboardWrite": {} })));
    assert_eq!(prefers_border, Some(true));
    let meta_at = rt::re!(r#"<meta\b[^>]*\bhttp-equiv\s*=\s*["']?Content-Security-Policy\b"#, "i").search(&html).expect("a policy");
    let first_script = rt::re!(r"<script\b", "i").search(&html).expect("a script");
    assert!(meta_at < first_script, "the policy precedes every script");
    assert!(is_mcp_app_unload_notice(&json!({ "jsonrpc": "2.0", "method": "orq/notifications/document-unloaded" })));
    assert!(!is_mcp_app_unload_notice(&json!({ "jsonrpc": "2.0", "method": "ui/notifications/size-changed" })));
}

/// a base64 blob is decoded and oversized documents are refused before decoding
#[test]
fn a_blob_is_decoded_and_oversized_documents_are_refused() {
    let entry = |key: &str, body: String| json!([{ "mimeType": "text/html;profile=mcp-app", key: body }]);
    let blob = rt::base64::encode("<!doctype html><h1>blob app</h1>");
    assert!(html_document(entry("blob", blob), "ui://x").contains("<h1>blob app</h1>"));

    let read = |text: String| read_mcp_app_document(&entry("text", text), "ui://x");
    assert_eq!(read("x".repeat(MCP_APP_MAX_HTML_BYTES + 1)), McpAppDocument::TooLarge);
    // Multi-byte text under the length cap but over the byte cap.
    assert_eq!(read("é".repeat(MCP_APP_MAX_HTML_BYTES / 2 + 1)), McpAppDocument::TooLarge);
    assert_eq!(read("  ".to_owned()), McpAppDocument::None);
    assert_eq!(read_mcp_app_document(&json!("nope"), "ui://x"), McpAppDocument::None);
    assert_eq!(rt::json::to_value(&McpAppDocument::TooLarge), json!({ "kind": "too-large" }));
}

/// a reference is read whole or not at all
#[test]
fn a_reference_is_read_whole_or_not_at_all() {
    let reference = reference();
    assert_eq!(read(&with(&reference, json!({ "prefersBorder": false, "extra": 1 }))), Some(with(&reference, json!({ "prefersBorder": false }))));
    for broken in [
        json!({ "attachmentId": "thread_1-file.txt" }),
        json!({ "resourceUri": "https://x.example.com" }),
        json!({ "server": "" }),
        json!({ "tool": "x".repeat(300) }),
        json!({ "csp": { "connectDomains": ["http://*.0.0.1:47831"] } }),
    ] {
        assert_eq!(read(&with(&reference, broken.clone())), None, "{broken}");
    }
    assert_eq!(read(&Value::Null), None);
    let left = read_mcp_app_reference(&reference).unwrap();
    assert!(mcp_app_references_equal(&left, &left.clone()));
    assert!(!mcp_app_references_equal(&left, &McpAppReference { prefers_border: Some(true), ..left.clone() }));
}

/// the resource URI and visibility are read from a tool's `_meta`
#[test]
fn the_resource_uri_and_visibility_are_read() {
    assert_eq!(read_mcp_app_resource_uri(&json!({ "ui": { "resourceUri": "ui://a/b" } })), Some("ui://a/b"));
    assert_eq!(read_mcp_app_resource_uri(&json!({ "ui/resourceUri": "ui://flat" })), Some("ui://flat"));
    assert_eq!(read_mcp_app_resource_uri(&json!({ "ui": { "resourceUri": "https://a" } })), None);
    assert_eq!(read_mcp_app_resource_uri(&Value::Null), None);
    assert!(mcp_app_tool_callable_by_app(&Value::Null));
    assert!(mcp_app_tool_callable_by_app(&json!({ "ui": { "visibility": ["model", "app"] } })));
    assert!(!mcp_app_tool_callable_by_app(&json!({ "ui": { "visibility": ["model"] } })));
}

// The rows each exposing provider's adapter writes (Codex `items.ts`, Grok `tool-calls.ts`).
fn codex_row_of(mcp_app: Value, server: &str, tool: &str) -> Value {
    json!({
        "itemType": "mcp_tool_call",
        "status": "completed",
        "title": format!("{server}: {tool}"),
        "data": {
            "server": server,
            "tool": tool,
            "arguments": { "range": "7d" },
            "result": { "content": [{ "type": "text", "text": "ok" }], "structuredContent": { "points": 3 }, "_meta": null },
            "mcpApp": mcp_app
        }
    })
}
fn codex_row(mcp_app: Value) -> Value {
    codex_row_of(mcp_app, "charts", "show_chart")
}
fn grok_row(mcp_app: Value) -> Value {
    let (server, tool) = ("charts", "show_chart");
    json!({
        "itemType": "dynamic_tool_call",
        "status": "completed",
        "title": format!("{server}__{tool}"),
        "data": {
            "toolUseId": "call-1",
            "vendorTool": "use_tool",
            "rawInput": { "variant": "UseTool", "tool_name": format!("{server}__{tool}"), "tool_input": { "range": "7d" } },
            "rawOutput": { "type": "MCP", "tool_name": tool, "server_name": server, "output": { "OkayOutput": "ok\n{\"points\":3}" } },
            "mcpApp": mcp_app
        }
    })
}
/// `{ ...row, data: { ...row.data, ...changes } }`.
fn with_data(row: &Value, changes: Value) -> Value {
    with(row, json!({ "data": with(&row["data"], changes) }))
}

/// a row's app counts only when it names the row's own server and tool
#[test]
fn a_rows_app_must_name_its_own_server_and_tool() {
    let reference = reference();
    assert_eq!(of_payload(&codex_row(reference.clone())), Some(reference.clone()));
    assert_eq!(of_payload(&grok_row(reference.clone())), Some(reference.clone()));
    // Another server's or another tool's app on this row is refused.
    assert_eq!(of_payload(&codex_row(with(&reference, json!({ "server": "other" })))), None);
    assert_eq!(of_payload(&grok_row(with(&reference, json!({ "tool": "other_tool" })))), None);
    assert_eq!(of_payload(&codex_row_of(reference.clone(), "other", "show_chart")), None);
    // No reference, or a malformed one.
    assert_eq!(of_payload(&json!({ "data": { "server": "charts", "tool": "show_chart" } })), None);
    assert_eq!(of_payload(&codex_row(with(&reference, json!({ "attachmentId": "x" })))), None);
    let call = mcp_call_of_activity_payload(&grok_row(reference));
    assert_eq!(call, Some(McpCallIdentity { server: "charts".to_owned(), tool: "show_chart".to_owned() }));
    assert_eq!(mcp_call_of_activity_payload(&json!({ "data": { "rawOutput": { "type": "Bash" } } })), None);
}

/// the slimmed row keeps a checked reference and never a foreign one
#[test]
fn the_slimmed_row_keeps_a_checked_reference() {
    let reference = reference();
    for row in [codex_row(reference.clone()), grok_row(reference.clone())] {
        let once = slim(&row);
        assert_eq!(once["data"]["mcpApp"], reference);
        // Read from the slim row alone, and slimmed twice.
        assert_eq!(of_payload(&once), Some(reference.clone()));
        assert_eq!(slim(&once)["data"]["mcpApp"], reference);
    }
    let foreign = slim(&codex_row(with(&reference, json!({ "server": "other" }))));
    assert_eq!(foreign["data"].get("mcpApp"), None);
}

/// a session tool's row is never an app: the ingestion's marker or a session-tools server refuses it
#[test]
fn a_session_tools_row_is_never_an_app() {
    let reference = reference();
    // Orquester's own `html_render` row (Codex layout), marked by the ingestion.
    let own = codex_row_of(with(&reference, json!({ "server": "orquester", "tool": "html_render" })), "orquester", "html_render");
    let marked = with_data(&own, json!({ "sessionTool": { "name": "html_render" } }));
    assert_eq!(of_payload(&marked), None);
    let slimmed = slim(&marked);
    assert_eq!(slimmed["data"].get("mcpApp"), None);
    assert_eq!(slimmed["data"]["sessionTool"], json!({ "name": "html_render" }));
    // Unmarked, the server name alone refuses it, OpenCode's per-thread spelling too.
    assert_eq!(of_payload(&codex_row_of(with(&reference, json!({ "server": "orquester", "tool": "x" })), "orquester", "x")), None);
    let per_thread = "orquester-0123456789abcdef";
    assert_eq!(of_payload(&codex_row_of(with(&reference, json!({ "server": per_thread })), per_thread, "show_chart")), None);
    // A third-party app's row stays an app, the marker absent.
    assert_eq!(of_payload(&codex_row(reference.clone())), Some(reference));
}

/// a user's own `orquester` MCP App renders where the adapter says it is not Orquester's
#[test]
fn a_users_own_orquester_app_renders_on_the_adapters_word() {
    let app = with(&reference(), json!({ "server": "orquester", "tool": "show" }));
    let row = codex_row_of(app.clone(), "orquester", "show");
    // The adapter's word wins over the spelling.
    assert_eq!(of_payload(&with_data(&row, json!({ "sessionToolsServer": false }))), Some(app.clone()));
    assert_eq!(of_payload(&with_data(&row, json!({ "sessionToolsServer": true }))), None);
    // An old row without it: the spelling decides, as before.
    assert_eq!(of_payload(&row), None);
    // Slimming keeps the adapter's word: the slim row still renders the user's app.
    let slimmed = slim(&with_data(&row, json!({ "sessionToolsServer": false })));
    assert_eq!(slimmed["data"]["sessionToolsServer"], json!(false));
    assert_eq!(of_payload(&slimmed), Some(app));
    // Codex's alternate name for ours, said to be ours.
    let alt = codex_row_of(with(&reference(), json!({ "server": "orquester_session", "tool": "show" })), "orquester_session", "show");
    assert_eq!(of_payload(&with_data(&alt, json!({ "sessionToolsServer": true }))), None);
}

/// the original call is read in each provider's layout
#[test]
fn the_original_call_is_read_in_each_layout() {
    let call = |payload: Value| rt::json::to_value(&mcp_app_tool_call_of_activity_payload(&payload));
    assert_eq!(
        call(codex_row(reference())),
        json!({ "arguments": { "range": "7d" }, "result": { "content": [{ "type": "text", "text": "ok" }], "structuredContent": { "points": 3 } } })
    );
    assert_eq!(
        call(grok_row(reference())),
        json!({ "arguments": { "range": "7d" }, "result": { "content": [{ "type": "text", "text": "ok\n{\"points\":3}" }] } })
    );
    assert_eq!(
        call(json!({ "data": { "rawInput": { "tool_input": {} }, "content": [{ "type": "content", "content": { "type": "text", "text": "acp" } }] } })),
        json!({ "arguments": {}, "result": { "content": [{ "type": "text", "text": "acp" }] } })
    );
    assert_eq!(call(json!({ "data": {} })), json!({ "arguments": {} }));
}

/// a result is normalised to what the MCP Apps SDK accepts
#[test]
fn a_result_is_normalised() {
    let normalized = |value: Value| rt::json::to_value(&normalize_mcp_app_tool_result(&value));
    assert_eq!(normalized(json!({ "content": null, "structuredContent": null, "_meta": null, "isError": false })), json!({ "content": [] }));
    let whole = json!({ "content": [1], "isError": true, "_meta": { "a": 1 } });
    assert_eq!(normalized(whole.clone()), whole);
}

/// the allow attribute names only declared permissions, and heights clamp
#[test]
fn the_allow_attribute_and_heights() {
    assert_eq!(mcp_app_allow_attribute(None), "");
    let permissions = read_mcp_app_permissions(&json!({ "camera": {}, "clipboardWrite": {} }));
    assert_eq!(mcp_app_allow_attribute(permissions.as_ref()), "camera; clipboard-write");
    assert_eq!(clamp_mcp_app_height(10.0), 80);
    assert_eq!(clamp_mcp_app_height(5000.0), 2000);
    assert_eq!(clamp_mcp_app_height(f64::NAN), 320);
}

/// loopback, private and bare-TLD wildcard domains are dropped
#[test]
fn private_domains_are_dropped() {
    let read = read_mcp_app_csp(&json!({
        "connectDomains": [
            "http://localhost:47831",
            "https://dev.localhost",
            "http://printer.local",
            "http://127.0.0.1:47831",
            "http://10.0.0.5",
            "https://172.20.1.1",
            "https://192.168.1.10",
            "http://169.254.169.254",
            "http://100.64.0.1",
            "http://0.0.0.0",
            "https://*.com",
            "wss://*.io",
            "http://*.0.0.1:47831",
            "http://*.168.1.10",
            "https://*.example.com",
            "https://8.8.8.8",
            "https://172.32.0.1"
        ]
    }));
    assert_eq!(json_of(read), Some(json!({ "connectDomains": ["https://*.example.com", "https://8.8.8.8", "https://172.32.0.1"] })));
}

/// an app whose domains reach Orquester's own origin is recognised
#[test]
fn an_app_reaching_our_origin_is_recognised() {
    let csp = csp(json!({ "connectDomains": ["https://api.example.com"], "resourceDomains": ["https://*.orq.example.net"] }));
    for (origin, reaches) in [
        ("https://api.example.com", true),
        ("wss://api.example.com:8443", true),
        ("https://box.orq.example.net", true),
        // A wildcard never covers its own apex.
        ("https://orq.example.net", false),
        ("https://other.example.com", false),
        ("unix:///run/daemon.sock", false),
        ("not a url", false),
    ] {
        assert_eq!(mcp_app_csp_reaches_origin(Some(&csp), origin), reaches, "{origin}");
    }
    assert!(!mcp_app_csp_reaches_origin(None, "https://api.example.com"));
}

/// Runs `scenario` in Node with the document's text as `html`; what it returns, as JSON.
fn in_node(scenario: &str, html: &str) -> Value {
    let script = format!("const html=require('node:fs').readFileSync(0,'utf8');process.stdout.write(JSON.stringify((()=>{{{scenario}}})()));");
    let options = rt::process::SpawnSyncOptions { input: Some(html.as_bytes().to_vec()), ..Default::default() };
    rt::json::parse(&rt::process::exec_file_sync(&rt::process::node_path(), &["-e", &script], options).unwrap()).unwrap()
}

/// the prepared scripts handle opaque cookies, host theme and unload after the parent changes
#[test]
fn the_prepared_scripts_handle_cookies_theme_and_unload() {
    let app = "<script>document.cookie;window.parent=window.impostor;</script><p>app</p>";
    let html = html_document(json!([{ "mimeType": "text/html;profile=mcp-app", "text": app }]), "ui://x");
    let seen = in_node(
        r#"
        const posted = [];
        const parent = { postMessage: (message) => posted.push({ to: "parent", message }) };
        const listeners = new Map();
        const fakeWindow = {
          parent,
          impostor: { postMessage: (message) => posted.push({ to: "impostor", message }) },
          addEventListener: (type, listener) => listeners.set(type, [...(listeners.get(type) ?? []), listener])
        };
        const pageDocument = { documentElement: { style: {} } };
        Object.defineProperty(pageDocument, "cookie", {
          configurable: true,
          get: () => { throw Object.assign(new Error("opaque origin"), { name: "SecurityError" }); }
        });
        for (const script of html.matchAll(/<script\b[^>]*>([\s\S]*?)<\/script>/gi)) {
          new Function("window", "document", script[1])(fakeWindow, pageDocument);
        }
        const cookie = Reflect.get(pageDocument, "cookie");
        for (const listener of listeners.get("message") ?? []) {
          listener({ source: parent, data: { jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { theme: "light" } } });
        }
        const colorScheme = pageDocument.documentElement.style.colorScheme;
        for (const listener of listeners.get("pagehide") ?? []) listener({ persisted: true });
        const cached = [...posted];
        for (const listener of listeners.get("pagehide") ?? []) listener({ persisted: false });
        return { cookie, colorScheme, cached, posted };
        "#,
        &html,
    );
    assert_eq!(seen["cookie"], json!(""));
    assert_eq!(seen["colorScheme"], json!("light"));
    assert_eq!(seen["cached"], json!([]), "a page kept in the back-forward cache says nothing");
    assert_eq!(seen["posted"], json!([{ "to": "parent", "message": { "jsonrpc": "2.0", "method": "orq/notifications/document-unloaded" } }]));
}

/// The document bootstrap run against a minimal window: listeners by type and phase, a parent that records what it is sent,
/// and timers run on demand; `scenario` then drives it. Returns what `scenario` returns.
fn bootstrap_window(scenario: &str) -> Value {
    let harness = r#"
        const listeners = [];
        const sent = [];
        const timers = [];
        const parent = { postMessage: (message) => sent.push(message) };
        const window = {
          parent,
          addEventListener: (type, listener, capture) => listeners.push({ type, listener, capture: capture === true }),
          removeEventListener: (type, listener) => {
            const index = listeners.findIndex((entry) => entry.type === type && entry.listener === listener);
            if (index >= 0) listeners.splice(index, 1);
          }
        };
        const script = /<script\b[^>]*>([\s\S]*?)<\/script>/i.exec(html)[1];
        require("node:vm").runInNewContext(script, {
          window,
          document: { documentElement: { style: {} } },
          setTimeout: (run) => timers.push(run)
        });
        const dispatch = (type, event) => {
          // Capture listeners first, then bubbling ones (the app's own, and the bootstrap's late check).
          for (const capture of [true, false]) {
            for (const entry of listeners.filter((candidate) => candidate.type === type && candidate.capture === capture)) {
              entry.listener(event);
            }
          }
        };
        const key = (init) => {
          const event = {
            isTrusted: true, isComposing: false, metaKey: false, ctrlKey: false, shiftKey: false, altKey: false, repeat: false,
            code: "", target: { tagName: "DIV", isContentEditable: false }, defaultPrevented: false, ...init
          };
          event.composedPath = () => [event.target];
          event.preventDefault = () => { event.defaultPrevented = true; };
          return event;
        };
        const palette = { key: "k", code: "KeyK", ctrlKey: true, metaKey: false, shiftKey: false, altKey: false };
        const shortcuts = { jsonrpc: "2.0", method: "orq/notifications/shortcuts", params: { shortcuts: [palette] } };
    "#;
    in_node(&format!("{harness}{scenario}"), &inject_mcp_app_theme_bootstrap("<!doctype html><p>app</p>"))
}

/// an app document passes on only the shortcuts its host names
#[test]
fn an_app_document_passes_on_only_named_shortcuts() {
    let seen = bootstrap_window(
        r#"
        dispatch("keydown", key({ key: "k", code: "KeyK", ctrlKey: true }));
        const unnamed = sent.length;
        // A stranger cannot name shortcuts; the parent can.
        dispatch("message", { source: {}, data: shortcuts });
        dispatch("keydown", key({ key: "k", code: "KeyK", ctrlKey: true }));
        const stranger = sent.length;
        dispatch("message", { source: parent, data: shortcuts });
        dispatch("keydown", key({ key: "k", code: "KeyK", ctrlKey: true }));
        return { unnamed, stranger, sent };
        "#,
    );
    assert_eq!(seen["unnamed"], json!(0), "nothing named yet");
    assert_eq!(seen["stranger"], json!(0));
    assert_eq!(
        seen["sent"],
        json!([{
            "jsonrpc": "2.0",
            "method": "orq/notifications/keydown",
            "params": { "key": "k", "code": "KeyK", "metaKey": false, "ctrlKey": true, "shiftKey": false, "altKey": false, "repeat": false }
        }])
    );
}

/// an app document keeps keys typed into its fields, ones it handled, and untrusted ones
#[test]
fn an_app_document_keeps_its_own_keys() {
    let sent = bootstrap_window(
        r#"
        dispatch("message", { source: parent, data: shortcuts });
        dispatch("keydown", key({ key: "k", code: "KeyK", ctrlKey: true, target: { tagName: "INPUT" } }));
        dispatch("keydown", key({ key: "k", code: "KeyK", ctrlKey: true, isTrusted: false }));
        dispatch("keydown", key({ key: "j", code: "KeyJ", ctrlKey: true }));
        dispatch("keydown", key({ key: "k", code: "KeyK", ctrlKey: true, defaultPrevented: true }));
        return sent;
        "#,
    );
    assert_eq!(sent, json!([]));
}

/// Not in the TS suite: a `call-tool` answer is only cast in TS, so an odd field costs itself and a `null` stays.
#[test]
fn a_peers_tool_result_survives_odd_fields() {
    let read = |value: Value| rt::json::to_value(&rt::json::from_value::<McpAppCallToolResult>(value).unwrap());
    assert_eq!(
        read(json!({ "content": null, "structuredContent": null, "isError": "yes", "_meta": { "a": 1 } })),
        json!({ "content": [], "structuredContent": null, "_meta": { "a": 1 } })
    );
    assert_eq!(read(json!({ "content": [1], "isError": true })), json!({ "content": [1], "isError": true }));
}
