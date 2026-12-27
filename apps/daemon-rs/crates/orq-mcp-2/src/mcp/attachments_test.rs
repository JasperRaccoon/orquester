//! What `attachments.ts` does and its suite does not say. The suite itself (`attachments.test.ts`) needs `FakeDaemonApi`: it is
//! ported beside that, in `orq-mcp-3`.
use super::{attachment_ref, prepare_inline};
use serde_json::json;

/// The host's answer is only cast: any object with a string `id` is a reference, whatever its other fields hold.
#[test]
fn an_answer_with_an_id_is_a_reference_whatever_else_it_holds() {
    for (answer, kind) in [
        (json!({ "type": "image", "id": "a", "name": "x.png", "mimeType": "image/png", "sizeBytes": 1, "newer": [1] }), "image"),
        (json!({ "type": "image", "id": "a", "name": "x.png" }), "image"),
        (json!({ "type": "video", "id": "a", "name": 7, "mimeType": null, "sizeBytes": "1" }), "video"),
        (json!({ "id": "a" }), "unknown"),
        (json!({ "id": "", "type": 3, "sizeBytes": 1.5 }), "unknown"),
    ] {
        let read = attachment_ref(answer.clone()).unwrap_or_else(|| panic!("{answer}"));
        assert_eq!((read.id(), read.attachment_type()), (answer["id"].as_str().unwrap(), kind), "{answer}");
    }
    for answer in [json!(null), json!("a"), json!(["a"]), json!({}), json!({ "id": 1 }), json!({ "id": null })] {
        assert!(attachment_ref(answer.clone()).is_none(), "{answer}");
    }
}

/// The name's extension makes an image whatever its MIME type, and the cap is a refusal's exact words.
#[test]
fn an_image_by_name_alone_is_capped_as_one() {
    let base64 = rt::base64::encode(vec![0; 10 * 1024 * 1024 + 1]);
    let refusal = prepare_inline("Shot.PNG", &base64, Some("text/plain"), 2).err().unwrap();
    assert_eq!(refusal.code, "INVALID_ARGUMENT");
    assert_eq!(refusal.message, "attachments[2] \"Shot.PNG\" is 10485761 bytes; images are capped at 10 MiB.");
    let file = prepare_inline("shot", &base64, None, 2).unwrap();
    assert_eq!((file.meta.name.as_str(), file.meta.r#type), ("shot", None));
}
