//! Nesting up to the limit has to fit the 2 MB stack of a test or worker thread, and fail cleanly past it.
use toml_patch::*;

fn nested(open: &str, close: &str, depth: usize) -> String {
    format!("a = {}1{}\n", open.repeat(depth), close.repeat(depth))
}

#[test]
fn deep_containers_survive_every_operation() {
    for text in [nested("[", "]", 256), nested("{b = ", "}", 256)] {
        let mut value = parse(&text).unwrap();
        value.insert("c", 2);
        assert_eq!(parse(patch(&text, &value).unwrap()).unwrap(), value);
        assert_eq!(parse(stringify(&value).unwrap()).unwrap(), value);
        let mut doc = parse_document(&text).unwrap();
        doc.patch(&value).unwrap();
        assert_eq!(doc.to_js_object().unwrap(), value);
        value.insert("a", 1);
        assert_eq!(patch(&text, &value).unwrap(), "a = 1\nc = 2\n");
    }
}

#[test]
fn deeper_ones_fail_like_a_js_stack() {
    for text in [nested("[", "]", 100_000), nested("{b = ", "}", 100_000), format!("a{} = 1\n", ".b".repeat(100_000))] {
        assert_eq!(parse(&text).unwrap_err().message(), "Maximum call stack size exceeded");
    }
    let value = (0..300).fold(TomlValue::from(1), |inner, _| TomlValue::Array(vec![inner]));
    let table: TomlTable = [("a", value)].into_iter().collect();
    assert_eq!(stringify(&table).unwrap_err().message(), "Maximum call stack size exceeded");
    assert_eq!(patch("a = 1\n", &table).unwrap_err().message(), "Maximum call stack size exceeded");
}

#[test]
fn a_long_dotted_path_counts_as_nesting() {
    let path = |keys: usize| vec!["b"; keys].join(".");
    // The longest path, over the deepest value.
    let deepest = format!("[{}]\n{}", path(399), nested("[", "]", 256));
    assert!(parse(&deepest).unwrap().clone().to_json().is_ok());
    let text = format!("[{}]\nx = 1\n", path(200));
    let mut value = parse(&text).unwrap();
    value.insert("a", 1);
    assert_eq!(parse(patch(&text, &value).unwrap()).unwrap(), value);
    let inline = format!("a = {}1{}\n", format!("{{{} = ", path(100)).repeat(200), "}".repeat(200));
    for text in [format!("[{}]\n", path(100_000)), format!("[[{}]]\n", path(100_000)), inline] {
        let error = parse(&text).unwrap_err();
        assert!(error.message().contains("Maximum call stack size exceeded"), "{}", error.message().len());
    }
}
