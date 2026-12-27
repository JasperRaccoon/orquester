//! Port of packages/api/src/changed-file-kind.test.ts
use super::*;

#[track_caller]
fn is(path: &str, kind: ChangedFileKind) {
    assert_eq!(classify_changed_file(path), kind, "{path}");
}

/// tests/README.md is tests
// Adapted from T3 Code (MIT): packages/shared/src/changedFileKind.test.ts
#[test]
fn tests_readme_is_tests() {
    is("tests/README.md", ChangedFileKind::Tests);
}

/// reads lockfiles, build output and generated directories as generated
#[test]
fn reads_lockfiles_build_output_and_generated_directories_as_generated() {
    is("apps/web/package-lock.json", ChangedFileKind::Generated);
    is("Cargo.lock", ChangedFileKind::Generated);
    is("dist/app.min.js", ChangedFileKind::Generated);
    is("src/api.pb.go", ChangedFileKind::Generated);
    is("src/__generated__/schema.ts", ChangedFileKind::Generated);
    is("apps/daemon/src/agent-host/adapters/codex/_generated/Generated/x.ts", ChangedFileKind::Generated);
}

/// keeps test support apart from the tests themselves
#[test]
fn keeps_test_support_apart_from_the_tests_themselves() {
    is("src/__snapshots__/view.test.ts.snap", ChangedFileKind::Mocks);
    is("src/__mocks__/fs.ts", ChangedFileKind::Mocks);
    is("src/api.fixture.json", ChangedFileKind::Mocks);
    is("pkg/testdata/input.txt", ChangedFileKind::Mocks);
}

/// finds tests by name and by directory
#[test]
fn finds_tests_by_name_and_by_directory() {
    is("src/git-diff.test.ts", ChangedFileKind::Tests);
    is("pkg/server_test.go", ChangedFileKind::Tests);
    is("tests/test_api.py", ChangedFileKind::Tests);
    is("src/FooTest.java", ChangedFileKind::Tests);
    // The class-name rule is case-sensitive.
    is("src/Latest.java", ChangedFileKind::Code);
    is("e2e/login.ts", ChangedFileKind::Tests);
}

/// reads prose as docs, but not plain-text config
#[test]
fn reads_prose_as_docs_but_not_plain_text_config() {
    is("docs/guide.mdx", ChangedFileKind::Docs);
    is("NOTES.txt", ChangedFileKind::Docs);
    is("requirements-dev.txt", ChangedFileKind::Code);
    is("CMakeLists.txt", ChangedFileKind::Code);
}

/// accepts Windows separators
#[test]
fn accepts_windows_separators() {
    is(r"src\__tests__\a.ts", ChangedFileKind::Tests);
}

fn totals(files: i64, additions: i64, deletions: i64) -> ChangedFileKindTotals {
    ChangedFileKindTotals { files, additions, deletions }
}

/// totals files and lines per kind
#[test]
fn totals_files_and_lines_per_kind() {
    let file = |path, additions, deletions| ChangedFileLines { path, additions: Some(additions), deletions: Some(deletions) };
    let breakdown = summarize_changed_file_kinds([
        file("src/a.ts", 10, 2),
        file("src/b.ts", 1, 1),
        file("src/a.test.ts", 30, 0),
        file("pnpm-lock.yaml", 400, 380),
        file("README.md", 3, 0),
    ]);
    assert_eq!(
        breakdown,
        ChangedFileKindBreakdown {
            code: totals(2, 11, 3),
            tests: totals(1, 30, 0),
            mocks: totals(0, 0, 0),
            generated: totals(1, 400, 380),
            docs: totals(1, 3, 0),
        }
    );
}

/// counts a file without line counts under its kind and adds no lines
#[test]
fn counts_a_file_without_line_counts_and_adds_no_lines() {
    let breakdown = summarize_changed_file_kinds(["docs/a.md", "logo.png"].map(|path| ChangedFileLines { path, ..Default::default() }));
    assert_eq!(breakdown.docs, totals(1, 0, 0));
    assert_eq!(breakdown.code, totals(1, 0, 0));
}
