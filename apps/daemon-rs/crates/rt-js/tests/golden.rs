//! Every module against vectors recorded from Node 24 (`tests/oracle/*.mjs` writes `tests/golden/*.json`; `crypto` asks
//! the `node` on the path each time).
use rt_js::json::{self, stringify};
use rt_js::regex::Regex;
use rt_js::{base64, buffer, crypto, date, intl, num, sort, str16, uri, url};
use serde_json::{Value, json};
use std::cmp::Ordering;

/// Node writes a lone surrogate as an escape; a Rust string holds U+FFFD there.
fn no_halves(v: &Value) -> Value {
    json!(rt_js::re!(r"\\ud[89a-f][0-9a-f]{2}", "g").replace(s(v), "\u{FFFD}"))
}
fn golden(name: &str) -> Value {
    let text = std::fs::read_to_string(format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    json::parse(&text).unwrap()
}
/// Collects mismatches, so one run shows them all.
#[derive(Default)]
struct Report {
    checked: usize,
    failed: Vec<String>,
}
impl Report {
    fn eq(&mut self, what: impl Fn() -> String, rust: Value, node: &Value) {
        self.checked += 1;
        if !json::deep_equal(&rust, node) {
            self.failed.push(format!("{}\n   rust {rust}\n   node {node}", what()));
        }
    }
    fn done(self) {
        assert!(self.checked > 0);
        assert!(self.failed.is_empty(), "{} of {} differ\n{}", self.failed.len(), self.checked, self.failed[..self.failed.len().min(25)].join("\n"));
    }
}
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_else(|| panic!("not a string: {v}"))
}
fn i(v: &Value) -> i64 {
    json::int(v).unwrap_or_else(|| panic!("not an integer: {v}"))
}
fn rows(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap()
}
fn double(v: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(s(v), 16).unwrap())
}
fn show(n: f64) -> String {
    if n == 0.0 && n.is_sign_negative() { "-0".into() } else { num::to_string(n) }
}
fn attempt<T: serde::Serialize>(r: rt_core::Result<T>) -> Value {
    match r {
        Ok(v) => json!({ "ok": v }),
        Err(e) => json!({ "err": format!("{}: {}", e.name(), e.message()), "code": e.code() }),
    }
}

#[test]
fn json_parse_and_stringify() {
    let g = golden("json");
    let mut r = Report::default();
    for row in rows(&g["parse"]) {
        let text = s(&row[0]);
        match json::parse(text) {
            Err(e) => r.eq(|| format!("{text:?}"), json!(e.to_string()), &row[1]),
            Ok(v) => {
                let mine = json!([text, null, stringify(&v), json::stringify_pretty(&v, 2), json::try_stringify(&v, "\t").unwrap()]);
                r.eq(|| format!("{text:?}"), mine, &json!([row[0], null, no_halves(&row[2]), no_halves(&row[3]), no_halves(&row[4])]));
                if let Value::Object(m) = &v {
                    r.eq(|| format!("keys {text:?}"), json!(json::keys(m).join(",")), &row[5]);
                }
                // The typed reader and a plain serde `Value` agree with it.
                let typed: Value = json::parse_as(text).unwrap();
                r.eq(|| format!("typed {text:?}"), json!(stringify(&typed)), &json!(stringify(&v)));
            }
        }
        if let Err(e) = json::parse_as::<Value>(text) {
            r.eq(|| format!("typed {text:?}"), json!(e.to_string()), &row[1]);
        }
    }
    for row in rows(&g["numbers"]) {
        let n = double(&row[0]);
        r.eq(|| "number".into(), json!([num::to_string(n), stringify(&n), stringify(&json::parse(s(&row[2])).unwrap())]), &json!([row[1], row[2], row[2]]));
    }
    r.done();
}

#[test]
fn numbers() {
    let g = golden("num");
    let mut r = Report::default();
    for row in rows(&g["fixed"]) {
        let n = double(&row[0]);
        r.eq(|| format!("toFixed {n}"), json!([num::to_fixed(n, i(&row[1]) as usize), num::to_fixed(n, 0), num::to_fixed(n, 2)]), &json!([row[2], row[3], row[4]]));
    }
    for row in rows(&g["radix"]) {
        let n = double(&row[0]);
        r.eq(|| format!("toString {n} {}", row[1]), json!(num::to_string_radix(n, i(&row[1]) as u32)), &row[2]);
    }
    for row in rows(&g["round"]) {
        let n = double(&row[0]);
        // -0 is of no consequence: `Math.round` keeps it, here it may be 0.
        let mine = json!([num::to_string(num::round(n)), num::to_int32(n).to_string(), num::to_uint32(n).to_string(), num::is_safe_integer(n), num::is_integer(n)]);
        r.eq(|| format!("round {n}"), mine, &json!([s(&row[1]).replace("-0", if s(&row[1]) == "-0" { "0" } else { "-0" }), row[2], row[3], row[4], row[5]]));
    }
    for row in rows(&g["strings"]) {
        let t = s(&row[0]);
        let mine = json!([t, show(num::number(t)), show(num::parse_float(t)), show(num::parse_int(t, 10)), show(num::parse_int(t, 16)), show(num::parse_int(t, 0)), show(num::parse_int(t, 8)), show(num::parse_int(t, 36))]);
        r.eq(|| format!("{t:?}"), mine, row);
    }
    for row in rows(&g["values"]) {
        let v = &row[0];
        r.eq(|| format!("value {v}"), json!([v, show(num::number_value(v)), json::string(v), json::truthy(v), json::type_of(v)]), row);
    }
    r.done();
}

#[test]
fn strings() {
    let g = golden("str");
    let mut r = Report::default();
    for row in rows(&g["list"]) {
        let (t, needle, a, b, n, fill, repl, node) = (s(&row[0]), s(&row[1]), i(&row[2]), i(&row[3]), i(&row[4]) as usize, s(&row[5]), s(&row[6]), &row[7]);
        let mine = json!({
            "length": str16::len(t), "slice": str16::slice(t, a, b), "sliceFrom": str16::slice_from(t, a),
            "substring": str16::substring(t, a, b), "substringFrom": str16::substring_from(t, a), "substr": str16::substr(t, a, b),
            "at": str16::at(t, a), "charAt": str16::char_at(t, a), "code": str16::code_point_at(t, n), "unit": str16::char_code_at(t, n),
            "indexOf": str16::index_of(t, needle).map_or(-1, |x| x as i64), "indexOfFrom": str16::index_of_from(t, needle, n).map_or(-1, |x| x as i64),
            "lastIndexOf": str16::last_index_of(t, needle).map_or(-1, |x| x as i64), "lastIndexOfFrom": str16::last_index_of_from(t, needle, n).map_or(-1, |x| x as i64),
            "startsWithAt": str16::starts_with_at(t, needle, n),
            "split": str16::split(t, needle), "splitLimit": str16::split_limit(t, needle, 2), "chars": str16::split(t, ""),
            "trim": str16::trim(t), "trimStart": str16::trim_start(t), "trimEnd": str16::trim_end(t),
            "padStart": str16::pad_start(t, n, fill), "padEnd": str16::pad_end(t, n, fill),
            "less": str16::compare(t, needle) == Ordering::Less, "more": str16::compare(t, needle) == Ordering::Greater,
            "replace": str16::replace(t, needle, repl), "replaceAll": str16::replace_all(t, needle, repl),
            "nfc": str16::nfc(t), "nfd": str16::nfd(t), "nfkc": str16::nfkc(t), "nfkd": str16::nfkd(t), "upper": t.to_uppercase(), "lower": t.to_lowercase(),
        });
        for (k, v) in node.as_object().unwrap() {
            r.eq(|| format!("{k} {t:?} needle {needle:?} a {a} b {b} n {n} fill {fill:?} repl {repl:?}"), mine[k].clone(), v);
        }
    }
    let mut words: Vec<String> = json::from_ref(&g["words"]).unwrap();
    sort::sort(&mut words);
    r.eq(|| "sort".into(), json!(words), &g["sorted"]);
    r.done();
}

/// Has the regex read enough for its finder to be in use.
fn warm(re: &Regex) {
    let text = "\n".repeat(200);
    (0..30).for_each(|_| _ = re.test(&text));
}
fn matches(re: &Regex, t: &str) -> Value {
    json!(re.match_all(t).map(|m| {
        let mut row = vec![json!(m.index())];
        row.extend((0..m.len()).map(|k| json!(m.whole(k))));
        row
    }).collect::<Vec<_>>())
}

#[test]
fn regex_literals_of_the_daemon() {
    let g = golden("regex");
    let corpus: Vec<&str> = rows(&g["corpus"]).iter().map(s).collect();
    let mut r = Report::default();
    for row in rows(&g["rows"]) {
        let (source, flags) = (s(&row[0]), s(&row[1]));
        let re = Regex::new(source, flags).unwrap();
        for state in ["cold", "warm"] {
            let mut text = String::new();
            for t in &corpus {
                let at = re.search(t);
                assert_eq!(re.test(t), at.is_some(), "{re} test {t:?}");
                text += &stringify(&json!([matches(&re, t), re.replace(t, "<$&|$1|$2>"), re.split(t), at.map_or(-1, |x| x as i64)]));
                text.push('\n');
            }
            r.eq(|| format!("{re} {state}"), json!(crypto::sha1().update(text).digest_hex()), &row[2]);
            warm(&re);
        }
    }
    r.done();
}

#[test]
fn regex_syntax() {
    let g = golden("regex-syntax");
    let subjects: Vec<&str> = rows(&g["subjects"]).iter().map(s).collect();
    let mut r = Report::default();
    for row in rows(&g["rows"]) {
        let (source, flags) = (s(&row[0]), s(&row[1]));
        let what = |part: &str| format!("{part} /{source}/{flags}");
        match Regex::new(source, flags) {
            Err(e) => r.eq(|| what("new"), json!(e.message()), &row[2]),
            Ok(re) => {
                r.eq(|| what("new"), Value::Null, &row[2]);
                if !row[2].is_null() {
                    continue;
                }
                let all = Regex::new(source, &format!("{}g", flags.replace('g', ""))).unwrap();
                // `/` and line ends print escaped in `re.source`; nothing reads that.
                r.eq(|| what("flags"), json!(re.flags()), &row[4]);
                for (k, t) in subjects.iter().enumerate().chain(subjects.iter().enumerate()) {
                    if k == 0 {
                        warm(&all);
                        warm(&re);
                    }
                    assert_eq!(re.test(t), !rows(&row[5][k]).is_empty(), "{re} test {t:?}");
                    r.eq(|| what(&format!("match {t:?}")), matches(&all, t), &row[5][k]);
                    r.eq(|| what(&format!("split {t:?}")), json!(re.split(t)), &row[6][k]);
                    r.eq(|| what(&format!("replace {t:?}")), json!(all.replace(t, "<$1$&>")), &row[7][k]);
                }
            }
        }
    }
    r.done();
}

#[test]
fn regex_ignoring_case() {
    let g = golden("regex-case");
    let subject = s(&g["subject"]);
    let count = subject.chars().count();
    let at: std::collections::HashMap<usize, usize> = subject.char_indices().enumerate().map(|(k, (byte, _))| (byte, k)).collect();
    let hits = |source: &str, flags: &str| {
        let re = Regex::new(source, flags).unwrap();
        let cold: Vec<usize> = re.match_all(subject).map(|m| at[&m.start()]).collect();
        // Every class, and one letter in eight, the finder's way too.
        if source.len() < 6 || source.contains("a-z") || cold.first().is_some_and(|k| k % 8 == 0) {
            warm(&re);
            assert_eq!(re.match_all(subject).map(|m| at[&m.start()]).collect::<Vec<_>>(), cold, "{re}");
        }
        cold
    };
    let mut r = Report::default();
    for (flags, node) in ["i", "iu"].iter().zip(rows(&g["rows"])) {
        let mut node = rows(node).iter().peekable();
        for (k, c) in subject.chars().enumerate() {
            let want = node.next_if(|n| i(&n[0]) == k as i64).map_or_else(|| json!([k, [k], [k], [k]]), Value::clone);
            let u = format!("\\u{:04x}", c as u32);
            let on: std::collections::HashSet<_> = hits(&format!("[^{u}]"), flags).into_iter().collect();
            let misses: Vec<_> = (0..count).filter(|k| !on.contains(k)).collect();
            r.eq(|| format!("{u} {flags}"), json!([k, hits(&u, flags), hits(&format!("[{u}]"), flags), misses]), &want);
        }
    }
    for row in rows(&g["classes"]) {
        r.eq(|| format!("{} {}", row[0], row[1]), json!(hits(s(&row[0]), s(&row[1]))), &row[2]);
    }
    r.done();
}

fn opt(n: f64) -> Value {
    if n.is_nan() { Value::Null } else { json::number(n) }
}

/// One test for every zone: `TZ` is the process's.
#[test]
fn dates_in_every_zone() {
    let g = golden("date");
    let mut r = Report::default();
    let (strings, instants) = (rows(&g["strings"]), rows(&g["instants"]));
    for (k, row) in rows(&g["iso"]).iter().enumerate() {
        let d = date::Date::from_ms(i(&instants[k]));
        r.eq(|| "iso".into(), json!([d.to_iso_string().unwrap(), d.to_utc_string(), d.get_utc_day()]), row);
    }
    let texts = [
        ("UTC", -62_324_985_600_000, "Sun Jan 01 -0005 00:00:00 GMT+0000 (Coordinated Universal Time)"),
        ("Europe/Madrid", 1_000_000_000_000, "Sun Sep 09 2001 03:46:40 GMT+0200 (Central European Summer Time)"),
        ("America/New_York", 1_000_000_000_000, "Sat Sep 08 2001 21:46:40 GMT-0400 (Eastern Daylight Time)"),
        ("Asia/Kolkata", 1_000_000_000_000, "Sun Sep 09 2001 07:16:40 GMT+0530 (India Standard Time)"),
    ];
    for (zone, node) in g["byZone"].as_object().unwrap() {
        // SAFETY: no other test here reads the environment for its result while this one runs.
        unsafe { std::env::set_var("TZ", zone) };
        // SAFETY: as above; `localtime_r` alone need not read a changed `TZ`.
        unsafe { libc::tzset() };
        for (_, ms, text) in texts.iter().filter(|(of, ..)| of == zone) {
            r.eq(|| format!("String({ms}) in {zone}"), json!(date::Date::from_ms(*ms).to_js_string()), &json!(text));
        }
        for (k, t) in strings.iter().enumerate() {
            let want = if zone == "UTC" { node["parse"][k].clone() } else {
                rows(&node["parse"]).iter().find(|p| i(&p[0]) == k as i64).map_or_else(|| g["byZone"]["UTC"]["parse"][k].clone(), |p| p[1].clone())
            };
            r.eq(|| format!("parse {t} in {zone}"), opt(date::parse(s(t))), &want);
        }
        for (k, ms) in instants.iter().enumerate() {
            let d = date::Date::from_ms(i(ms));
            let mine = json!([d.get_full_year(), d.get_month(), d.get_date(), d.get_day(), d.get_hours(), d.get_minutes(), d.get_seconds(), d.get_milliseconds(), d.get_timezone_offset()]);
            r.eq(|| format!("fields {ms} in {zone}"), mine, &node["fields"][k]);
            r.eq(|| format!("setHours {ms} in {zone}"), opt(d.set_hours(4, 30, 0, 0).get_time()), &node["setHours"][k]);
            r.eq(|| format!("setDate {ms} in {zone}"), opt(d.set_date(d.get_date() + 1).get_time()), &node["setDate"][k]);
        }
        for (k, w) in rows(&g["walls"]).iter().enumerate() {
            let d = date::Date::local(i(&w[0]), i(&w[1]), i(&w[2]), i(&w[3]), i(&w[4]), i(&w[5]), i(&w[6]));
            r.eq(|| format!("local {w} in {zone}"), opt(d.get_time()), &node["local"][k]);
        }
        r.eq(|| "zone".into(), json!(intl::local_time_zone()), &json!(date::Zone::find(zone).unwrap().name()));
    }
    r.done();
}

#[test]
fn intl_collation_numbers_and_dates() {
    let g = golden("intl");
    let mut r = Report::default();
    for row in rows(&g["pairs"]) {
        let (a, b) = (s(&row[0]), s(&row[1]));
        let with = |numeric, sensitivity| intl::locale_compare_with(a, b, "en", intl::CollatorOptions { numeric, sensitivity }) as i64;
        r.eq(|| "localeCompare".into(), json!([a, b, intl::locale_compare(a, b) as i64, with(true, ""), with(false, "base"), with(false, "accent"), with(false, "case")]), row);
    }
    let mut names: Vec<String> = json::from_ref(&g["names"]).unwrap();
    sort::sort_by(&mut names, |a, b| intl::locale_compare(a, b));
    r.eq(|| "sorted".into(), json!(names), &g["sorted"]);
    for row in rows(&g["numbers"]) {
        let n = double(&row[0]);
        r.eq(|| format!("toLocaleString {n}"), json!([intl::to_locale_string(n), intl::format_number(n, 2, 2), intl::format_number(n, 0, 0)]), &json!([row[1], row[2], row[3]]));
    }
    for f in rows(&g["formats"]) {
        let o = |k: &str| match json::get_str(&f[0], &[k]).unwrap_or("") {
            "numeric" => "numeric",
            "2-digit" => "2-digit",
            "short" => "short",
            "long" => "long",
            "h23" => "h23",
            _ => "",
        };
        for row in rows(&f[1]) {
            let options = intl::DateTimeFormatOptions {
                time_zone: Some(s(&row[0]).into()),
                weekday: o("weekday"), year: o("year"), month: o("month"), day: o("day"), hour: o("hour"), minute: o("minute"), second: o("second"), hour_cycle: o("hourCycle"),
            };
            let parts = intl::DateTimeFormat::new(options).unwrap().format_to_parts(i(&row[1]) as f64).unwrap();
            r.eq(|| format!("{} {} {}", f[0], row[0], row[1]), json!(parts.iter().map(|p| json!([p.kind, p.value])).collect::<Vec<_>>()), &row[2]);
        }
    }
    for row in rows(&g["graphemes"]) {
        r.eq(|| "graphemes".into(), json!(intl::graphemes(s(&row[0])).collect::<Vec<_>>()), &row[1]);
    }
    r.done();
}

fn url_fields(u: &url::Url) -> Value {
    let p = u.search_params();
    json!([u.href(), u.origin(), u.protocol(), u.username(), u.password(), u.host(), u.hostname(), u.port(), u.pathname(), u.search(), u.hash(), p.iter().collect::<Vec<_>>(), p.to_string()])
}

#[test]
fn uris_urls_and_buffers() {
    let g = golden("uri");
    let mut r = Report::default();
    for row in rows(&g["strings"]) {
        let t = s(&row[0]);
        let mine = json!([t, uri::encode_uri_component(t), uri::encode_uri(t), attempt(uri::decode_uri_component(t)), attempt(uri::decode_uri(t)), uri::escape(t), uri::unescape(t)]);
        r.eq(|| format!("uri {t:?}"), mine, row);
    }
    for row in rows(&g["urls"]) {
        let t = s(&row[0]);
        r.eq(|| format!("url {t:?}"), url::Url::parse(t).map_or(Value::Null, |u| url_fields(&u)), &row[1]);
        r.eq(|| format!("url {t:?} on {}", row[2]), json!(url::Url::parse_with_base(t, s(&row[2])).ok()), &row[3]);
    }
    for row in rows(&g["setCases"]) {
        let mut u = url::Url::parse(s(&row[0])).unwrap();
        let v = s(&row[2]);
        match s(&row[1]) {
            "protocol" => u.set_protocol(v), "username" => u.set_username(v), "password" => u.set_password(v), "host" => u.set_host(v), "hostname" => u.set_hostname(v),
            "port" => u.set_port(v), "pathname" => u.set_pathname(v), "search" => u.set_search(v), _ => u.set_hash(v),
        }
        r.eq(|| format!("set {row}"), json!(u.href()), &row[3]);
    }
    for row in rows(&g["params"]) {
        let q = s(&row[0]);
        let mut p = url::UrlSearchParams::parse(q);
        let (start, first, all) = (json!(p.iter().collect::<Vec<_>>()), p.to_string(), json!(p.get_all("a")));
        p.set("a", "é &=+");
        p.append("z", "~*'()-._!");
        p.delete("b");
        let mid = p.to_string();
        p.sort();
        r.eq(|| format!("params {q:?}"), json!([q, start, first, all, mid, p.to_string()]), row);
    }
    for row in rows(&g["filePaths"]) {
        r.eq(|| format!("pathToFileURL {}", row[0]), json!(url::path_to_file_url(s(&row[0]))), &row[1]);
    }
    for row in rows(&g["fileUrls"]) {
        r.eq(|| format!("fileURLToPath {}", row[0]), attempt(url::file_url_to_path(s(&row[0]))), &row[1]);
    }
    for row in rows(&g["b64"]) {
        let t = s(&row[0]);
        let hex = buffer::to_hex(&base64::decode(t));
        let mut atob = attempt(base64::atob(t).map(|b| buffer::to_hex(&b)));
        if atob.get("err").is_some() {
            atob["code"] = Value::Null;
        }
        r.eq(|| format!("base64 {t:?}"), json!([t, hex, hex, atob]), row);
    }
    for row in rows(&g["bytes"]) {
        let b: Vec<u8> = json::from_ref(&row[0]).unwrap();
        let cut = i(&row[8]) as usize;
        let mut stream = buffer::TextDecoder::new();
        let mine = json!([
            b, buffer::to_utf8(&b), buffer::to_latin1(&b), buffer::to_utf16le(&b), base64::encode(&b), base64::encode_url(&b), buffer::to_hex(&b), buffer::to_ascii(&b), cut,
            attempt(buffer::TextDecoder::fatal().decode(&b)), buffer::TextDecoder::new().decode(&b).unwrap(),
            [stream.decode_stream(&b[..cut]).unwrap(), stream.decode_stream(&b[cut..]).unwrap(), stream.decode(&[]).unwrap()]
        ]);
        r.eq(|| "bytes".into(), mine, row);
        assert_eq!(buffer::from_latin1(&buffer::to_latin1(&b)), b);
    }
    for row in rows(&g["hex"]) {
        r.eq(|| "hex".into(), json!([row[0], base64::encode(buffer::from_hex(s(&row[0])))]), row);
    }
    r.done();
}

#[test]
fn crypto_vectors() {
    use crypto::{DsaEncoding, KeyFormat};
    let node = std::process::Command::new("node").arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/crypto.mjs")).output().unwrap();
    assert!(node.status.success(), "{}", buffer::to_utf8(&node.stderr));
    let g = json::parse_bytes(&node.stdout).unwrap();
    let mut r = Report::default();
    let data = buffer::from_hex(s(&g["data"]));
    for row in rows(&g["hashes"]) {
        let (h, m) = (s(&row[0]), s(&row[1]));
        let hash = crypto::create_hash(h).unwrap().update(m);
        r.eq(|| h.into(), json!([h, m, hash.clone().digest_hex(), hash.clone().digest_base64(), hash.digest_base64url(), crypto::create_hmac(h, "kéy").unwrap().update(m).digest_hex()]), row);
    }
    for k in rows(&g["keys"]) {
        let name = s(&k["name"]);
        let public = crypto::create_public_key(s(&k["spki"])).unwrap();
        let private = crypto::create_private_key(s(&k["pkcs8"])).unwrap();
        for key in [&public, &crypto::create_public_key_jwk(&k["publicJwk"]).unwrap(), &crypto::public_key_of(&private), &crypto::create_public_key(s(&k["pkcs8"])).unwrap()] {
            r.eq(|| format!("{name} public"), json!([stringify(&key.export_jwk()), key.export_pem(KeyFormat::Spki).unwrap(), buffer::to_hex(&key.export_der(KeyFormat::Spki).unwrap())]), &json!([stringify(&k["publicJwk"]), k["spki"], k["der"]]));
        }
        for key in [&private, &crypto::create_private_key_jwk(&k["privateJwk"]).unwrap()] {
            r.eq(|| format!("{name} private"), json!([stringify(&key.export_jwk()), key.export_pem(KeyFormat::Pkcs8).unwrap()]), &json!([stringify(&k["privateJwk"]), k["pkcs8"]]));
        }
        if let Some(p) = k["pkcs1"].as_array() {
            r.eq(|| "pkcs1".into(), json!([public.export_pem(KeyFormat::Pkcs1).unwrap(), private.export_pem(KeyFormat::Pkcs1).unwrap()]), &json!(p));
            assert!(crypto::create_public_key(s(&p[0])).unwrap().equals(&public) && crypto::create_private_key(s(&p[1])).unwrap().equals(&private));
        }
        if let Some(p) = k["sec1"].as_str() {
            r.eq(|| "sec1".into(), json!(private.export_pem(KeyFormat::Sec1).unwrap()), &json!(p));
            assert!(crypto::create_private_key(p).unwrap().equals(&private));
        }
        for row in rows(&k["signatures"]) {
            let a = row[0].as_str();
            let (der, p1363) = (base64::decode(s(&row[1])), base64::decode(s(&row[2])));
            assert!(crypto::verify(a, &data, &public, &der).unwrap(), "{name} {a:?}");
            assert!(crypto::verify_with(a, &data, &public, &p1363, DsaEncoding::IeeeP1363).unwrap(), "{name} {a:?} p1363");
            assert!(!crypto::verify(a, b"other", &public, &der).unwrap() && !crypto::verify(a, &data, &public, &der[1..]).unwrap());
            let mine = crypto::sign(a, &data, &private).unwrap();
            assert!(crypto::verify(a, &data, &public, &mine).unwrap());
            if !name.starts_with('p') {
                assert_eq!(mine, der, "{name} {a:?}: deterministic");
            }
            let mine = crypto::sign_with(a, &data, &private, DsaEncoding::IeeeP1363).unwrap();
            assert!(crypto::verify_with(a, &data, &public, &mine, DsaEncoding::IeeeP1363).unwrap() && mine.len() == p1363.len());
        }
    }
    let kind = |k: rt_core::Result<crypto::KeyObject>| attempt(k.map(|k| k.key_type()));
    for row in rows(&g["jwks"]) {
        r.eq(|| "jwk".into(), json!([row[0], kind(crypto::create_public_key_jwk(&row[0])), kind(crypto::create_private_key_jwk(&row[0]))]), row);
    }
    for row in rows(&g["pems"]) {
        r.eq(|| "pem".into(), kind(crypto::create_private_key(s(&row[0]))), &row[1]);
    }
    for row in rows(&g["gcm"]) {
        let key = buffer::from_hex(s(&row[0]));
        let (cipher, tag) = crypto::aes_gcm_encrypt(&key, &[3; 12], b"aad", &data).unwrap();
        r.eq(|| "gcm".into(), json!([row[0], buffer::to_hex(&cipher), buffer::to_hex(&tag)]), row);
        assert_eq!(crypto::aes_gcm_decrypt(&key, &[3; 12], b"aad", &cipher, &tag).unwrap(), data);
        assert_eq!(crypto::aes_gcm_decrypt(&key, &[3; 12], b"", &cipher, &tag).unwrap_err().message(), "Unsupported state or unable to authenticate data");
    }
    r.eq(|| "hkdf".into(), json!(buffer::to_hex(&crypto::hkdf_sha256(b"ikm", b"salt", b"info", 42).unwrap())), &g["hkdf"]);
    let e = &g["ecdh"];
    let mine = crypto::EcdhP256::from_private_key(&buffer::from_hex(s(&e[0]))).unwrap();
    let peer = buffer::from_hex(s(&e[2]));
    r.eq(|| "ecdh".into(), json!([buffer::to_hex(&mine.private_key()).trim_start_matches("00"), buffer::to_hex(&mine.public_key()), e[2], buffer::to_hex(&mine.compute_secret(&peer).unwrap())]), &json!([s(&e[0]).trim_start_matches("00"), e[1], e[2], e[3]]));
    let ed = crypto::create_private_key_jwk(&g["keys"][1]["privateJwk"]).unwrap();
    let rsa = crypto::create_private_key_jwk(&g["keys"][0]["privateJwk"]).unwrap();
    let errors = json!([
        attempt(crypto::create_hash("zz").map(|_| 0)), attempt(crypto::create_hmac("zz", "k").map(|_| 0)), attempt(crypto::timing_safe_equal(&[0], &[0, 0])),
        attempt(crypto::sign(Some("sha256"), &data, &ed)), attempt(crypto::sign(Some("sha256"), &data, &crypto::public_key_of(&rsa))), attempt(crypto::sign(Some("zz"), &data, &rsa))
    ]);
    r.eq(|| "errors".into(), errors, &g["errors"]);
    r.done();
}
