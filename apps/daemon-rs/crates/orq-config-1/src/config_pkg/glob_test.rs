//! Port of apps/daemon/src/glob.test.ts
use super::*;

fn parse(field: &str, kind: GlobField) -> CompiledGlobList {
    parse_glob_list(field, kind).unwrap()
}
fn include(field: &str) -> CompiledGlobList {
    parse(field, GlobField::Include)
}
/// Parse an include field and test one path.
fn matches_include(field: &str, path: &str) -> bool {
    matches_glob_list(&include(field), path)
}
/// Parse an exclude field and test one path.
fn matches_exclude(field: &str, path: &str) -> bool {
    matches_glob_list(&parse(field, GlobField::Exclude), path)
}
/// `assert.throws(() => parseGlobList(raw, "include"), GlobError)`.
#[track_caller]
fn throws(raw: &str) -> GlobError {
    parse_glob_list(raw, GlobField::Include).unwrap_err().downcast_ref::<GlobError>().expect("a GlobError").clone()
}

/// empty field matches everything
#[test]
fn empty_field_matches_everything() {
    let list = include("");
    assert!(matches_glob_list(&list, "any/file.ts"));
    assert!(matches_glob_list(&list, "deep/nested/path.md"));
}

/// * matches within a segment but not across /
#[test]
fn star_matches_within_a_segment() {
    assert!(matches_include("*.ts", "index.ts"));
    assert!(matches_include("*.ts", "src/index.ts"), "prepended **/");
    assert!(!matches_include("*.ts", "index.tsx"));
    // A single-segment `*.ts` (via **/) must not span a slash inside one segment match.
    assert!(matches_include("src/*.ts", "src/a.ts"));
    assert!(!matches_include("src/*.ts", "src/nested/a.ts"));
}

/// ? matches exactly one non-slash char
#[test]
fn question_mark_matches_exactly_one_char() {
    assert!(matches_include("/a?c.ts", "abc.ts"));
    assert!(!matches_include("/a?c.ts", "ac.ts"));
    assert!(!matches_include("/a?c.ts", "abbc.ts"));
}

/// ** matches any run of segments including zero
#[test]
fn doublestar_matches_any_run_of_segments() {
    assert!(matches_include("/src/**/*.ts", "src/a.ts"), "zero segments");
    assert!(matches_include("/src/**/*.ts", "src/x/y/a.ts"), "many segments");
    assert!(!matches_include("/src/**/*.ts", "other/a.ts"));
}

/// leading / anchors to the root (no **/ wrap)
#[test]
fn leading_slash_anchors_to_the_root() {
    assert!(matches_include("/src/a.ts", "src/a.ts"));
    assert!(!matches_include("/src/a.ts", "pkg/src/a.ts"));
    // Without a leading slash the term is floated with **/.
    assert!(matches_include("src/a.ts", "pkg/src/a.ts"));
}

/// leading ./ is stripped
#[test]
fn leading_dot_slash_is_stripped() {
    assert!(matches_include("./*.ts", "a.ts"));
    assert!(matches_include("./src/a.ts", "x/src/a.ts"));
}

/// folder shorthand matches the dir and everything under it
#[test]
fn folder_shorthand_matches_the_dir_and_its_contents() {
    assert!(matches_include("src", "src"), "the entry itself");
    assert!(matches_include("src", "src/a.ts"), "contents");
    assert!(matches_include("src", "pkg/src/deep/a.ts"), "floated + contents");
    assert!(!matches_include("src", "source/a.ts"), "not a prefix match");
}

/// folder shorthand does NOT apply to terms with a dot or metachar
#[test]
fn folder_shorthand_skips_terms_with_a_dot_or_metachar() {
    assert!(matches_include("a.ts", "a.ts"));
    assert!(!matches_include("a.ts", "a.ts/inner"));
    assert!(matches_include("foo*", "foobar"));
    assert!(!matches_include("foo*", "foobar/deep.ts"));
}

/// anchored folder shorthand
#[test]
fn anchored_folder_shorthand() {
    assert!(matches_include("/dist", "dist/gen.ts"));
    assert!(!matches_include("/dist", "pkg/dist/gen.ts"));
}

/// brace expansion, one level
#[test]
fn brace_expansion_one_level() {
    assert!(matches_include("*.{ts,tsx}", "a.ts"));
    assert!(matches_include("*.{ts,tsx}", "a.tsx"));
    assert!(!matches_include("*.{ts,tsx}", "a.js"));
}

/// multiple brace groups expand as a cartesian product
#[test]
fn multiple_brace_groups_expand_as_a_product() {
    let list = include("{src,test}/*.{ts,js}");
    assert!(matches_glob_list(&list, "src/a.ts"));
    assert!(matches_glob_list(&list, "test/a.js"));
    assert!(!matches_glob_list(&list, "src/a.md"));
    assert!(!matches_glob_list(&list, "lib/a.ts"));
}

/// comma splitting happens at brace-depth 0 only
#[test]
fn comma_splitting_at_brace_depth_0_only() {
    let list = include("*.{ts,tsx}, *.md");
    assert!(matches_glob_list(&list, "a.tsx"));
    assert!(matches_glob_list(&list, "a.md"));
    assert!(!matches_glob_list(&list, "a.js"));
}

/// empty terms are dropped
#[test]
fn empty_terms_are_dropped() {
    let list = include("  , *.ts ,, ");
    assert!(matches_glob_list(&list, "a.ts"));
    assert!(!matches_glob_list(&list, "a.js"));
}

/// include vs exclude combine: pass iff any include and no exclude
#[test]
fn include_and_exclude_combine() {
    let list = merge_glob_lists([include("*.ts"), parse("*.test.ts", GlobField::Exclude)]);
    assert!(matches_glob_list(&list, "a.ts"));
    assert!(!matches_glob_list(&list, "a.test.ts"), "exclude wins");
    assert!(!matches_glob_list(&list, "a.js"), "not in include");
}

/// ! in an include field moves the term to the exclude bucket
#[test]
fn bang_in_an_include_field_excludes() {
    let list = include("!*.test.ts");
    // With no positive includes, everything except the negated term passes.
    assert!(matches_glob_list(&list, "a.ts"));
    assert!(!matches_glob_list(&list, "a.test.ts"));
}

/// ! mixed with positives in one include field
#[test]
fn bang_mixed_with_positives() {
    let list = include("*.ts, !*.test.ts");
    assert!(matches_glob_list(&list, "a.ts"));
    assert!(!matches_glob_list(&list, "a.test.ts"));
    assert!(!matches_glob_list(&list, "a.js"));
}

/// ! in an exclude field is stripped (still excludes)
#[test]
fn bang_in_an_exclude_field_is_stripped() {
    assert!(!matches_exclude("!node_modules", "node_modules/x.js"));
    assert!(!matches_exclude("node_modules", "node_modules/x.js"));
    assert!(matches_exclude("!node_modules", "src/x.js"));
}

/// glob matching is case-sensitive
#[test]
fn matching_is_case_sensitive() {
    assert!(!matches_include("*.TS", "a.ts"));
    assert!(matches_include("*.TS", "a.TS"));
}

/// relPath with leading ./ or . segments is tolerated
#[test]
fn dot_segments_of_the_path_are_tolerated() {
    let list = include("*.ts");
    assert!(matches_glob_list(&list, "./a.ts"));
    assert!(matches_glob_list(&list, "src/./a.ts"));
}

/// NUL byte is rejected
#[test]
fn nul_byte_is_rejected() {
    throws("a\0b");
}

/// field over 1024 chars is rejected
#[test]
fn field_over_1024_chars_is_rejected() {
    throws(&vec!["a".repeat(205); 5].join(","));
}

/// term over 256 chars is rejected
#[test]
fn term_over_256_chars_is_rejected() {
    throws(&"a".repeat(257));
}

/// more than 64 terms is rejected
#[test]
fn more_than_64_terms_is_rejected() {
    throws(&(0..65).map(|i| format!("f{i}.ts")).collect::<Vec<_>>().join(","));
}

/// too many brace expansions is rejected
#[test]
fn too_many_brace_expansions_is_rejected() {
    // 8 groups of 3: 3^8 = 6561 > 128.
    throws(&"{a,b,c}".repeat(8));
}

/// unbalanced braces are rejected
#[test]
fn unbalanced_braces_are_rejected() {
    throws("*.{ts,tsx");
    throws("*.ts}");
}

/// nested braces are rejected
#[test]
fn nested_braces_are_rejected() {
    throws("{a,{b,c}}");
}

/// ** inside a segment is rejected
#[test]
fn doublestar_inside_a_segment_is_rejected() {
    for raw in ["/a**b", "/**b", "/a**", "/***"] {
        throws(raw);
    }
}

/// GlobError carries the offending pattern
#[test]
fn glob_error_carries_the_offending_pattern() {
    assert_eq!(throws("/a**b").pattern, "/a**b");
}

/// a bare ** term matches everything
#[test]
fn a_bare_doublestar_matches_everything() {
    assert!(matches_include("**", "a"));
    assert!(matches_include("**", "deep/nested/a.ts"));
}

/// consecutive ** segments collapse and still match
#[test]
fn consecutive_doublestars_collapse() {
    assert!(matches_include("/**/**/a.ts", "a.ts"));
    assert!(matches_include("/**/**/a.ts", "x/y/a.ts"));
}

/// pathological many-star pattern stays linear
#[test]
fn pathological_many_star_pattern_stays_linear() {
    // A pattern that would blow up exponentially under a naive recursive matcher. Compares CPU time against a single-star
    // pattern over the same path, so host scheduling does not count against the matcher. This thread's: the other tests of
    // this process run beside it.
    let list = include(&format!("/{}x", "*a".repeat(50)));
    let linear = include("/*x");
    let path = format!("{}b", "a".repeat(4000)); // long single segment, no trailing x: no match
    let cpu = || std::time::Duration::from(nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).unwrap());
    let time = |compiled: &CompiledGlobList| {
        let start = cpu();
        for _ in 0..200 {
            assert!(!matches_glob_list(compiled, &path));
        }
        (cpu() - start).as_secs_f64() * 1000.0
    };
    // The best of three runs, to reduce noise.
    let best = |compiled: &CompiledGlobList| time(compiled).min(time(compiled)).min(time(compiled));
    let baseline = best(&linear).max(1.0);
    let elapsed = best(&list);
    assert!(elapsed < baseline * 25.0, "expected <{:.1}ms (25x the {baseline:.1}ms linear baseline), took {elapsed:.1}ms", baseline * 25.0);
}
