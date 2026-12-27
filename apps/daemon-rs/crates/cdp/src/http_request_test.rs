use super::*;

#[test]
fn says_every_status_as_puppeteer_does() {
    let path = format!("{}/tests/golden/statuses.json", env!("CARGO_MANIFEST_DIR"));
    let golden = rt::json::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    for status in 100..600 {
        assert_eq!(status_text(status), golden.get(status.to_string()).and_then(Value::as_str), "{status}");
    }
}
