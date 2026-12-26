//! Port of apps/daemon/src/agent-profile/infra/frontmatter.test.ts
use super::{Frontmatter, FrontmatterYamlOptions, MarkdownDocument, parse_markdown_document, serialize_markdown_document};
use yaml_js::Value;

fn parse(text: &str) -> MarkdownDocument {
    parse_markdown_document(text, FrontmatterYamlOptions::default()).unwrap()
}

fn serialize(frontmatter: &Frontmatter, body: &str) -> String {
    serialize_markdown_document(frontmatter, body, FrontmatterYamlOptions::default()).unwrap()
}

fn document(entries: &[(&str, &str)], body: &str, had_frontmatter: bool) -> MarkdownDocument {
    let frontmatter = entries.iter().map(|(key, value)| ((*key).to_owned(), Value::from(*value))).collect();
    MarkdownDocument { frontmatter, body: body.to_owned(), had_frontmatter }
}

/// handles CRLF, a BOM, trailing spaces on the fences and a block at end of text
#[rt::test]
async fn handles_crlf_a_bom_trailing_spaces_and_a_block_at_end_of_text() {
    assert_eq!(parse("\u{feff}---\r\nname: x\r\n---\r\nbody\r\n"), document(&[("name", "x")], "body\r\n", true));
    assert_eq!(parse("--- \nname: x\n---  "), document(&[("name", "x")], "", true));
}

/// no frontmatter, an empty one, and an unclosed fence
#[rt::test]
async fn no_frontmatter_an_empty_one_and_an_unclosed_fence() {
    assert_eq!(parse("# Just a body\n---\n"), document(&[], "# Just a body\n---\n", false));
    assert_eq!(parse("---\n---\nbody"), document(&[], "body", true));
    assert_eq!(parse("---\n# comment only\n---\nbody"), document(&[], "body", true));
    assert_eq!(parse("---\nname: x\nno closing fence"), document(&[], "---\nname: x\nno closing fence", false));
    assert_eq!(parse(""), document(&[], "", false));
    // `----` is not a fence.
    assert!(!parse("----\nx\n----\n").had_frontmatter);
}

/// malformed YAML and a non-mapping block throw clear errors
#[rt::test]
async fn malformed_yaml_and_a_non_mapping_block_fail() {
    for text in ["---\nname: [unclosed\n---\nbody", "---\nname: a\nname: b\n---\n", "---\n- a\n- b\n---\n", "---\njust a string\n---\n"] {
        let error = parse_markdown_document(text, FrontmatterYamlOptions::default()).unwrap_err();
        assert!(error.message().starts_with("Invalid YAML frontmatter: "), "{text:?}: {error}");
    }
}

/// serialize omits an empty block, except to protect a body that starts with a fence
#[rt::test]
async fn serialize_omits_an_empty_block_except_to_protect_a_body_that_starts_with_a_fence() {
    assert_eq!(serialize(&Frontmatter::new(), "# Title\n"), "# Title\n");
    assert_eq!(serialize(&Frontmatter::from_iter([("gone".to_owned(), Value::Undefined)]), "x"), "x");
    let tricky = "---\nnot: frontmatter\n---\nbody";
    assert_eq!(parse(&serialize(&Frontmatter::new(), tricky)), document(&[], tricky, true));
}

/// The YAML 1.1 reader (`JS_YAML_BOOL`), which the TS tests only reach through OpenCode's adapter.
#[rt::test]
async fn yaml_1_1_reads_as_js_yaml_3_and_quotes_what_it_would_misread() {
    let text = "---\non: yes\nok: True\nday: 2024-01-01\nn: 1_000\n---\n";
    let parsed = parse_markdown_document(text, FrontmatterYamlOptions::V1_1).unwrap().frontmatter;
    assert_eq!(parsed["on"], "yes");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["day"].as_date(), Some(1_704_067_200_000.0));
    assert_eq!(parsed["n"], 1000);
    let strings = document(&[("day", "2024-01-01"), ("n", "1:30")], "b", true);
    let written = serialize_markdown_document(&strings.frontmatter, "b", FrontmatterYamlOptions::V1_1).unwrap();
    assert_eq!(written, "---\nday: \"2024-01-01\"\n\"n\": \"1:30\"\n---\nb");
    assert_eq!(parse_markdown_document(&written, FrontmatterYamlOptions::V1_1).unwrap(), strings);
}

/// What Node answers for the edges the TS suite leaves out: other line terminators, integer-like keys, a block that is no plain mapping.
#[rt::test]
async fn reads_the_edges_as_node_does() {
    assert_eq!(parse("---\na: x\n---\rrest"), document(&[("a", "x")], "\rrest", true));
    assert_eq!(parse("---\na: |\n ---\n---\u{2028}x"), document(&[("a", "---\n")], "\u{2028}x", true));
    assert_eq!(parse(" ---\na: 1\n---"), document(&[], " ---\na: 1\n---", false));
    assert_eq!(serialize(&parse("---\nb: x\n7: y\n---\n").frontmatter, "q"), "---\n\"7\": y\nb: x\n---\nq");
    let message = |text: &str| parse_markdown_document(text, FrontmatterYamlOptions::default()).unwrap_err().message().to_owned();
    assert_eq!(message("---\na: 1\na: 2\n---\n"), "Invalid YAML frontmatter: Map keys must be unique at line 2, column 1:\n\na: 1\na: 2\n^\n");
    assert_eq!(message("---\n3\n---\n"), "Invalid YAML frontmatter: it must be a mapping of keys to values.");
}
