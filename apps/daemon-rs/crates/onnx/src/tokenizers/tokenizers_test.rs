//! Against the npm package's own output (`tests/oracle/tokenizers.mjs`).
use super::unicode::{Form, is_js_space, is_punctuation, normalize, remove_marks};
use super::*;
use sha2::{Digest, Sha256};
use std::io::Read;

fn golden(name: &str) -> Value {
    let path = format!("{}/tests/golden/{name}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut text = String::new();
    match name.ends_with(".gz") {
        true => flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut text).map(drop).unwrap(),
        false => text = String::from_utf8(bytes).unwrap(),
    }
    serde_json::from_str(&text).unwrap()
}
/// `None` for an error, and for a list with `undefined` in it, which this port refuses.
fn ids(v: &Value) -> Option<Vec<i64>> {
    v.as_array()?.iter().map(Value::as_i64).collect()
}
fn texts(v: &Value) -> Vec<&str> {
    v.as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect()
}

/// Every component, over the whole corpus.
#[test]
fn small_tokenizers_match_the_package() {
    let g = golden("tokenizers.json.gz");
    let corpus = texts(&g["corpus"]);
    let mut wrong = Vec::new();
    for case in g["definitions"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut definition = case["tokenizer"].clone();
        if definition["model"]["vocab"] == "@vocab" {
            definition["model"]["vocab"] = g["vocab"].clone();
        }
        let t = Tokenizer::new(&definition, &case["config"]).unwrap_or_else(|e| panic!("{name}: {e}"));
        let bare = EncodeOptions { add_special_tokens: false, ..Default::default() };
        for (i, text) in corpus.iter().enumerate() {
            let (got, want) = (t.encode_with(text, &bare).ok().map(|e| e.ids), ids(&case["bare"][i]));
            if got != want {
                wrong.push(format!("{name}: {text:?}\n  want {want:?}\n  got  {got:?}"));
            }
            if case["tokens"].is_array() {
                let got: Vec<String> = t.tokenize(text).iter().map(|t| t.to_string()).collect();
                assert_eq!(got, texts(&case["tokens"][i]), "{name}: {text:?}");
            }
        }
        for (key, text, pair) in [("pair", "hello world", Some("Hello ab")), ("framed", "hello [MASK] world", None)] {
            let got = t.encode_with(text, &EncodeOptions { text_pair: pair, return_token_type_ids: true, ..Default::default() }).ok();
            let want = &case[key];
            assert_eq!(got.as_ref().map(|e| e.ids.clone()), ids(&want["ids"]), "{name} {key}");
            let Some(got) = got else { continue };
            assert_eq!(Some(got.attention_mask), ids(&want["attention_mask"]), "{name} {key}");
            assert_eq!(got.token_type_ids, ids(&want["token_type_ids"]), "{name} {key}");
        }
    }
    assert!(wrong.is_empty(), "{} differ\n{}", wrong.len(), wrong.iter().take(20).cloned().collect::<Vec<_>>().join("\n"));
}

#[test]
fn constructor_errors_have_the_packages_text() {
    let g = golden("tokenizers.json.gz");
    for case in g["errors"].as_array().unwrap() {
        let got = Tokenizer::new(&case["tokenizer"], &case["config"]).err().map(|e| e.to_string());
        assert_eq!(got.as_deref(), case["error"].as_str(), "{}", case["tokenizer"]);
    }
}

/// Every code point, so another Unicode version in a dependency or the toolchain shows here.
#[test]
fn character_data_is_nodes() {
    let g = golden("tokenizers.json.gz");
    let without = |s: &str, f: fn(char) -> bool| s.chars().filter(|c| !f(*c)).collect::<String>();
    let check = |name: &str, f: &dyn Fn(&str) -> String| {
        for (block, want) in texts(&g["digests"][name]).into_iter().enumerate() {
            let mut hash = Sha256::new();
            for c in (block as u32 * 4096..(block as u32 + 1) * 4096).filter_map(char::from_u32) {
                hash.update(f(&format!("a{c}\u{301}")) + "\n");
            }
            let got: String = hash.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
            assert_eq!(got, want, "{name} U+{:x}", block * 4096);
        }
    };
    check("nfc", &|s| normalize(s, Form::Nfc));
    check("nfd", &|s| normalize(s, Form::Nfd));
    check("nfkc", &|s| normalize(s, Form::Nfkc));
    check("nfkd", &|s| normalize(s, Form::Nfkd));
    check("lower", &str::to_lowercase);
    check("marks", &remove_marks);
    check("space", &|s| without(s, is_js_space));
    check("punctuation", &|s| without(s, is_punctuation));
}

/// The two models the daemon has shipped, with the part of their vocabulary the corpus reaches.
#[test]
fn shipped_models_match_the_package() {
    for model in ["multilingual-e5-small", "all-MiniLM-L6-v2"] {
        let g = golden(&format!("{model}.mini.json.gz"));
        let t = Tokenizer::new(&g["tokenizer"], &g["config"]).unwrap();
        for (i, text) in texts(&g["corpus"]).into_iter().enumerate() {
            assert_eq!(Some(t.encode(text).unwrap().ids), ids(&g["ids"][i]), "{model}: {text:?}");
        }
    }
}

/// With `ORQUESTER_KG_MODEL_DIR` (as the TS suite's model tests): the models' own files.
#[test]
fn real_model_files_match_the_package() {
    let Some(dir) = std::env::var_os("ORQUESTER_KG_MODEL_DIR") else { return };
    let corpus = golden("tokenizers.json.gz");
    for model in ["multilingual-e5-small", "all-MiniLM-L6-v2"] {
        let at = std::path::Path::new(&dir).join("Xenova").join(model);
        let read = |f: &str| Some(serde_json::from_str::<Value>(&std::fs::read_to_string(at.join(f)).ok()?).unwrap());
        let (Some(tokenizer), Some(config)) = (read("tokenizer.json"), read("tokenizer_config.json")) else { continue };
        let t = Tokenizer::new(&tokenizer, &config).unwrap();
        let want = golden(&format!("{model}.ids.json"));
        for (i, text) in texts(&corpus["corpus"]).into_iter().enumerate() {
            assert_eq!(Some(t.encode(text).unwrap().ids), ids(&want[i]), "{model}: {text:?}");
        }
    }
}

#[test]
fn ids_and_tokens_look_up_both_ways() {
    let g = golden("multilingual-e5-small.mini.json.gz");
    let t = Tokenizer::new(&g["tokenizer"], &g["config"]).unwrap();
    assert_eq!(t.token_to_id("<pad>"), Some(1));
    assert_eq!(t.id_to_token(1), Some("<pad>"));
    assert_eq!(t.token_to_id("no such token"), None);
    assert_eq!(t.id_to_token(-1), None);
}
