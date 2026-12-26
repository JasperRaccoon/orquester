//! The TS suite reaches these helpers only through the route and the tools; the bytes a provider reads are pinned here.
use super::*;
use serde_json::json;

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn png() -> SessionToolImage {
    SessionToolImage { data: "iVBORw0KGgo=".into(), mime_type: ChatImageMimeType::Png }
}

/// Each helper's JSON, key for key, as TS stringifies it.
#[test]
fn results_serialise_as_ts_does() {
    let image = r#"{"type":"image","data":"iVBORw0KGgo=","mimeType":"image/png"}"#;
    let cases = [
        (
            json_result(object(json!({ "b": 1, "a": null }))),
            r#"{"content":[{"type":"text","text":"{\"b\":1,\"a\":null}"}],"structuredContent":{"b":1,"a":null}}"#.to_string(),
        ),
        (image_result(png(), None), format!(r#"{{"content":[{image}]}}"#)),
        (
            image_result(png(), Some(object(json!({ "width": 1 })))),
            format!(r#"{{"content":[{image},{{"type":"text","text":"{{\"width\":1}}"}}],"structuredContent":{{"width":1}}}}"#),
        ),
        // An empty object is still a value: only `undefined` leaves the image alone.
        (
            image_result(png(), Some(Map::new())),
            format!(r#"{{"content":[{image},{{"type":"text","text":"{{}}"}}],"structuredContent":{{}}}}"#),
        ),
        (
            daemon_unavailable_result(),
            r#"{"content":[{"type":"text","text":"Orquester is restarting; retry in a few seconds."}],"isError":true}"#.into(),
        ),
        (
            cancelled_result(),
            r#"{"content":[{"type":"text","text":"CANCELLED: The call was cancelled."}],"structuredContent":{"code":"CANCELLED","message":"The call was cancelled."},"isError":true}"#.into(),
        ),
    ];
    for (result, expected) in cases {
        assert_eq!(rt::json::stringify(&result), expected);
    }
}

/// The 60 000-byte cap cuts the JSON beside an image, never the image.
#[test]
fn image_outlives_the_cap_on_its_value() {
    let image = SessionToolImage { data: "A".repeat(80_000), mime_type: ChatImageMimeType::Jpeg };
    let result = image_result(image, Some(object(json!({ "text": "x".repeat(70_000) }))));
    assert_eq!(result.content.len(), 2);
    assert_eq!(result.content.first(), Some(&ContentBlock::image("A".repeat(80_000), "image/jpeg")));
    let text = result.content.get(1).and_then(ContentBlock::as_text).unwrap_or_default();
    assert_eq!(text.len(), 60_000);
    assert!(text.ends_with("… [truncated: 10011 bytes over the 60 000-byte cap]"));
    assert_eq!(result.structured_content.and_then(|value| value.get("truncated").cloned()), Some(Value::Bool(true)));
}
