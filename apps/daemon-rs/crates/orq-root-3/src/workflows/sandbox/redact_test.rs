use super::*;
use serde_json::json;

fn secrets(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
    pairs.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}
fn redactor() -> Rc<dyn SecretRedactor> {
    create_redactor(&secrets(&[("API_TOKEN", "tok-12345"), ("SHORT", "abc"), ("LONG", "tok-12345-extended"), ("PIN", "9876")]))
}

/// text: every value ≥ 4 chars, longest first
#[test]
fn text_longest_first() {
    assert_eq!(
        redactor().text("a tok-12345 b tok-12345-extended c abc 9876"),
        "a «secret:API_TOKEN» b «secret:LONG» c abc «secret:PIN»",
        "a value containing another is replaced whole; a 3-char value is left alone"
    );
}

/// value: deep through arrays and objects, values only
#[test]
fn value_deep() {
    let input = json!({
        "tok-12345": "key stays",
        "nested": [{ "v": "x tok-12345 y" }, 42, null, true, "9876"],
        "deeper": { "list": ["tok-12345-extended"] }
    });
    let expected = json!({
        "tok-12345": "key stays",
        "nested": [{ "v": "x «secret:API_TOKEN» y" }, 42, null, true, "«secret:PIN»"],
        "deeper": { "list": ["«secret:LONG»"] }
    });
    assert_eq!(redactor().value(input), expected, "strings are redacted wherever they sit; keys and non-strings are untouched");
}

/// special regex characters in a value are literal
#[test]
fn special_characters_are_literal() {
    let special = create_redactor(&secrets(&[("P", "a.b*c(d)")]));
    assert_eq!(special.text("a.b*c(d) axbbc(d)"), "«secret:P» axbbc(d)", "the value is matched literally");
}
