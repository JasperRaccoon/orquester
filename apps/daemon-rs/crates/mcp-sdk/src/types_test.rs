use crate::testing::golden;
use crate::types::*;
use crate::zod4::{Schema, ZodError, names};
use rt::json::{self, Value, stringify};
use serde_json::json;

#[test]
fn every_schema_is_here_by_its_name() {
    let mut ours: Vec<&str> = TYPED.iter().chain(UNTYPED).map(|s| s.name()).collect();
    let mut theirs = names();
    ours.sort_unstable();
    theirs.sort_unstable();
    assert_eq!(ours, theirs);
    assert!(theirs.len() > 100);
}

#[test]
fn values_are_read_as_the_sdk_reads_them() {
    let cases = golden("parse");
    let mut wrong = vec![];
    for case in cases.as_array().unwrap() {
        let [name, input, ok, want] = case.as_array().unwrap().as_slice() else { panic!("{case}") };
        let schema = TYPED.iter().chain(UNTYPED).find(|s| s.name() == name).unwrap();
        let got = schema.safe_parse(input);
        assert_eq!(schema.accepts(input), got.is_ok());
        let text = match &got {
            Ok(v) => stringify(v),
            Err(ZodError { issues, .. }) => stringify(issues),
        };
        let same = json!(got.is_ok()) == *ok
            && match want {
                Value::String(s) if s == "same" => text == stringify(input),
                Value::String(s) if s.len() == 64 => rt::crypto::sha256_hex(&text) == *s,
                want => text == stringify(want),
            };
        if !same {
            wrong.push(format!("{name} {input}\n  got  {text}\n  want {want}"));
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong[..wrong.len().min(8)].join("\n"));
}

#[test]
fn errors_read_as_the_sdks() {
    let g = golden("errors");
    let is = |name: &str, error: rt::Error| {
        let want = &g[name];
        assert_eq!(error.name(), want["name"], "{name}");
        assert_eq!(error.message(), want["message"], "{name}");
        assert_eq!(error.to_string(), want["string"], "{name}");
        assert_eq!((error.prop("code"), error.prop("data")), (want.get("code"), want.get("data")), "{name}");
    };
    is("parse", JSONRPCMessageSchema.parse(&json!({ "jsonrpc": "2.0" })).unwrap_err());
    is("parseOne", CursorSchema.parse(&json!(1)).unwrap_err());
    is("mcp", McpError::new(ErrorCode::InvalidParams, "no").with_data(json!({ "a": 1 })).into());
    is("bare", McpError::new(-32000, "").into());
    is("from", McpError::url_elicitation_required(vec![json!({ "mode": "url" })], Some("go")).into());
    let two = McpError::url_elicitation_required(vec![json!({ "mode": "url" }); 2], None);
    assert_eq!(two.elicitations().len(), 2);
    is("url", two.into());
    use ErrorCode as E;
    let codes = json!([
        ["ConnectionClosed", E::ConnectionClosed],
        ["RequestTimeout", E::RequestTimeout],
        ["ParseError", E::ParseError],
        ["InvalidRequest", E::InvalidRequest],
        ["MethodNotFound", E::MethodNotFound],
        ["InvalidParams", E::InvalidParams],
        ["InternalError", E::InternalError],
        ["UrlElicitationRequired", E::UrlElicitationRequired]
    ]);
    assert_eq!(codes, g["codes"]);
    let versions = json!([LATEST_PROTOCOL_VERSION, DEFAULT_NEGOTIATED_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS, RELATED_TASK_META_KEY, JSONRPC_VERSION]);
    assert_eq!(versions, g["versions"]);
}

/// What a typed schema reads goes into its struct and comes out of it the same.
#[test]
fn typed_values_round_trip() {
    fn check<S: SchemaOf>(schema: S, cases: &Value) -> usize
    where
        S::Type: serde::Serialize,
    {
        let mut n = 0;
        for case in cases.as_array().unwrap().iter().filter(|c| c[0] == schema.schema().name() && c[2] == true) {
            let read = schema.schema().parse(&case[1]).unwrap();
            let typed: S::Type = json::from_ref(&read).unwrap();
            assert_eq!(stringify(&json::to_value(&typed)), stringify(&read), "{case}");
            n += 1;
        }
        n
    }
    let g = golden("parse");
    let counts = [
        check(InitializeRequestSchema, &g),
        check(PingRequestSchema, &g),
        check(ListToolsRequestSchema, &g),
        check(CallToolRequestSchema, &g),
        check(SetLevelRequestSchema, &g),
        check(CancelledNotificationSchema, &g),
        check(ProgressNotificationSchema, &g),
        check(LoggingMessageNotificationSchema, &g),
        check(ToolListChangedNotificationSchema, &g),
        check(InitializeResultSchema, &g),
        check(ListToolsResultSchema, &g),
        check(CallToolResultSchema, &g),
        check(ToolSchema, &g),
        check(ImplementationSchema, &g),
        check(ContentBlockSchema, &g),
    ];
    assert!(counts.iter().all(|n| *n > 2), "{counts:?}");
}

#[test]
fn methods_and_ids() {
    assert_eq!(CallToolRequestSchema.method(), Some("tools/call"));
    assert_eq!(ElicitationCompleteNotificationSchema.method(), Some("notifications/elicitation/complete"));
    assert_eq!((RequestSchema.method(), CursorSchema.method()), (None, None));
    let id = |v: Value| RequestId::of(&json!({ "id": v }));
    assert_eq!(id(json!(7)), Some(7.into()));
    assert_eq!(id(json!("a")), Some("a".into()));
    assert_eq!(id(Value::Null), None);
    assert_eq!((RequestId::from("12").as_number(), RequestId::from("").as_number(), RequestId::from("x").as_number()), (Some(12), Some(0), None));
    let unused: Schema = RequestIdSchema;
    assert!(unused.accepts(&json!("x")) && !unused.accepts(&json!(1.5)));
}
