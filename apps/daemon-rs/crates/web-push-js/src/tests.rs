//! `tests/oracle/details.mjs`: what the package answers with its random bytes, its keys and its clock fixed.
use crate::*;
use rt::crypto::{self, DsaEncoding, EcdhP256};
use rt::http::HttpHeaders;
use rt::{Error, Result, base64, time};
use serde_json::{Map, Value, json};
use std::cell::RefCell;

thread_local!(pub static SAID: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });

const NOW: i64 = 1_800_000_000_789;
/// The salt and the key pair every message is sealed with here.
pub fn fixed() -> (Vec<u8>, EcdhP256) {
    let of = |n: usize, by: usize, from: usize| (0..n).map(|i| (i * by + from) as u8).collect::<Vec<_>>();
    (of(16, 37, 200), EcdhP256::from_private_key(&of(32, 11, 3)).unwrap())
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(Into::into)
}
/// The name, the text and the code of an error; and what `console.warn` was told.
fn told(r: Result<Value>) -> Value {
    let mut out = Map::new();
    match r {
        Ok(v) => out.insert("ok".into(), v),
        Err(e) => out.insert("error".into(), json!([e.name(), e.message(), e.code()])),
    };
    let said = SAID.take();
    if !said.is_empty() {
        out.insert("said".into(), said.into_iter().map(|t| json!(["warn", t])).collect());
    }
    Value::Object(out)
}
/// The headers in order, each token checked against its key and left as the length of its signature.
fn headers(h: &HttpHeaders, key: &str) -> Value {
    let one = |(k, v): (&str, &rt::http::HeaderValue)| {
        let mut v = v.to_string();
        if let Some(at) = v.find("eyJ") {
            let end = v[at..].find(',').map_or(v.len(), |e| at + e);
            let (claims, signature) = v[at..end].rsplit_once('.').unwrap();
            let public = base64::decode(key);
            let bytes = base64::decode(signature);
            if public[0] == 4 {
                let part = |b: &[u8]| base64::encode_url(b);
                let jwk = json!({ "kty": "EC", "crv": "P-256", "x": part(&public[1..33]), "y": part(&public[33..]) });
                let key = crypto::create_public_key_jwk(&jwk).unwrap();
                assert!(crypto::verify_with(Some("sha256"), claims.as_bytes(), &key, &bytes, DsaEncoding::IeeeP1363).unwrap(), "{v}");
            }
            v = format!("{}{claims}.<{}>{}", &v[..at], bytes.len(), &v[end..]);
        }
        json!([k, v])
    };
    h.iter().map(one).collect()
}
fn subscription(v: &Value) -> PushSubscription {
    serde_json::from_value(v.clone()).unwrap()
}
fn payload(v: &Value) -> Payload {
    match v {
        Value::Null => Payload::None,
        Value::String(s) if s.starts_with('*') => "x".repeat(s[1..].parse().unwrap()).into(),
        Value::String(s) => s.into(),
        _ => serde_json::from_value::<Vec<u8>>(v["bytes"].clone()).unwrap().into(),
    }
}
fn options(v: &Value) -> RequestOptions {
    let mut o = RequestOptions::default();
    for (k, v) in v.as_object().unwrap() {
        match k.as_str() {
            "vapidDetails" if v.is_null() => o.no_vapid_details = true,
            "vapidDetails" => o.vapid_details = Some(serde_json::from_value(v.clone()).unwrap()),
            "contentEncoding" => o.content_encoding = Some(v.as_str().unwrap().parse().unwrap()),
            "urgency" => o.urgency = Some(v.as_str().unwrap().parse().unwrap()),
            "TTL" => o.ttl = v.as_f64(),
            "timeout" => o.timeout = v.as_i64(),
            "topic" => o.topic = text(v),
            "gcmAPIKey" => o.gcm_api_key = text(v),
            "proxy" => o.proxy = Some(v.as_str().unwrap().into()),
            "headers" => {
                let h = o.headers.insert(HttpHeaders::new());
                v.as_object().unwrap().iter().for_each(|(k, v)| {
                    h.set(k, v.as_str().unwrap());
                });
            }
            _ => panic!("{k}"),
        }
    }
    o
}
fn details(s: &Value, p: &Value, o: &Value, key: &str) -> Value {
    // Not every row has the two halves of one pair.
    let v = &o["vapidDetails"];
    let key = if v.is_object() && v["privateKey"] != base64::encode_url([7; 32]) { "AAAA".into() } else { text(&v["publicKey"]).unwrap_or_else(|| key.into()) };
    told(generate_request_details(&subscription(s), payload(p), options(o)).map(|d| {
        let body = d.body.map(|b| if b.len() < 5000 { json!(base64::encode(b)) } else { json!([b.len(), crypto::sha256_hex(b)]) });
        let mut out = json!({ "method": d.method, "headers": headers(&d.headers, &key), "body": body, "endpoint": d.endpoint });
        if let Some(Proxy::Url(proxy)) = d.proxy {
            out["proxy"] = proxy.into();
        }
        if let Some(ms) = d.timeout {
            out["timeout"] = ms.into();
        }
        out
    }))
}
fn set(a: &[Value]) -> Value {
    let done = match text(&a[0]) {
        Some(subject) => set_vapid_details(&subject, a[1].as_str().unwrap(), a[2].as_str().unwrap()),
        None => {
            clear_vapid_details();
            Ok(())
        }
    };
    told(done.map(|()| Value::Null))
}

#[rt::test(paused)]
async fn requests_are_those_of_the_package() {
    time::mock_now(NOW);
    let golden: Value = serde_json::from_str(include_str!("../tests/golden/details.json")).unwrap();
    let rows = |what: &str| golden[what].as_array().unwrap().iter().map(|r| r.as_array().unwrap().as_slice()).collect::<Vec<_>>();
    let mine = golden["jwtKeys"]["publicKey"].as_str().unwrap();
    for r in rows("details") {
        let [s, p, o, want] = r else { panic!() };
        assert_eq!(&details(s, p, o, mine), want, "{s} {p} {o}");
    }
    let to = json!({ "endpoint": "https://updates.push.services.mozilla.com/wpush/v2/gAAAA" });
    for r in rows("vapid") {
        let [v, kept, asked] = r else { panic!() };
        assert_eq!(&set(&[v["subject"].clone(), v["publicKey"].clone(), v["privateKey"].clone()]), kept, "{v}");
        clear_vapid_details();
        assert_eq!(&details(&to, &Value::Null, &json!({ "vapidDetails": v }), mine), asked, "{v}");
    }
    for r in rows("jwt") {
        let [aud, sub, encoding, exp, want] = r else { panic!() };
        let private = golden["jwtKeys"]["privateKey"].as_str().unwrap();
        let encoding = encoding.as_str().unwrap().parse().unwrap();
        let got = get_vapid_headers(aud.as_str().unwrap(), sub.as_str().unwrap(), mine, private, encoding, exp.as_i64());
        assert_eq!(&told(got.map(|h| headers(&h, mine))), want, "{aud} {sub} {exp}");
    }
    for r in rows("encrypt") {
        let [key, auth, payload, encoding, want] = r else { panic!() };
        let t = |v: &Value| text(v).unwrap();
        let got = encrypt(&t(key), &t(auth), t(payload), t(encoding).parse().unwrap());
        let got = got.map(|e| json!({ "localPublicKey": base64::encode(e.local_public_key), "salt": e.salt, "cipherText": base64::encode(e.cipher_text) }));
        assert_eq!(&told(got), want, "{key} {auth} {payload} {encoding}");
    }
    for r in rows("global") {
        let (want, asked) = r.split_last().unwrap();
        let got = match asked[0].as_str().unwrap() {
            "vapid" => set(&asked[1..]),
            "gcm" => told(set_gcm_api_key(asked[1].as_str()).map(|()| Value::Null)),
            _ => details(&asked[1], &asked[2], &asked[3], mine),
        };
        assert_eq!(&got, want, "{asked:?}");
    }
}

/// The address and the audience of each endpoint, as [`legacy_url::parse`] sees them.
fn where_to(rows: &Value) {
    let plain = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
    for r in rows.as_array().unwrap() {
        let endpoint = r[0].as_str().unwrap();
        let url = legacy_url::parse(endpoint);
        let failed = |e: &Error| json!({ "error": [e.name(), e.message(), e.code()] });
        let at = match &url {
            Ok(u) => json!({ "hostname": plain(&u.hostname), "port": u.port, "path": u.path }),
            Err(e) => failed(e),
        };
        assert_eq!(at, r[1], "{endpoint:?}");
        let audience = match &url {
            Ok(u) => format!("{}//{}", u.protocol.as_deref().unwrap_or("null"), u.host.as_deref().unwrap_or("null")),
            Err(e) => {
                assert_eq!(failed(e), r[2], "{endpoint:?}");
                continue;
            }
        };
        if let Some(want) = r[2]["ok"].as_str() {
            assert_eq!(audience, want, "{endpoint:?}");
        } else if !endpoint.starts_with("https://android") {
            assert_eq!(r[2]["error"][1], format!("VAPID audience is not a url. {audience}"), "{endpoint:?}");
        }
    }
}
#[test]
fn endpoints_are_read_as_node_did() {
    let golden: Value = serde_json::from_str(include_str!("../tests/golden/details.json")).unwrap();
    where_to(&golden["urls"]);
    // More of them, from a run at hand of `urls.mjs <seed> <file>`.
    if let Ok(file) = std::env::var("WEB_PUSH_URLS") {
        where_to(&serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap());
    }
}
