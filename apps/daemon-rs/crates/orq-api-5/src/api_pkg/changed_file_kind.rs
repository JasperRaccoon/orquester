//! Port of packages/api/src/changed-file-kind.ts
//!
//! Changed-file kinds: what a changed path is FOR (logic, tests, test support, generated output or prose), judged by its path alone.
//!
//! Shared on purpose: the UI splits a turn's or a commit's +/- by kind so a reviewer can see how much of a change is logic, and the
//! daemon can make the same call over the same paths without a second rule set drifting from this one. Pure string work; nothing here
//! reads a file.

use rt::Regex;
use serde::{Deserialize, Serialize};

/// Every kind, in display order: logic first, then what supports or describes it.
pub const CHANGED_FILE_KINDS: &[ChangedFileKind] = ChangedFileKind::ALL;

rt::string_enum! {
    pub enum ChangedFileKind { Code = "code", Tests = "tests", Mocks = "mocks", Generated = "generated", Docs = "docs" }
}

// Adapted from T3 Code (MIT): packages/shared/src/changedFileKind.ts
const GENERATED_FILES: &[&str] = &[
    "bun.lock",
    "bun.lockb",
    "cargo.lock",
    "composer.lock",
    "deno.lock",
    "flake.lock",
    "gemfile.lock",
    "go.sum",
    "gradle.lockfile",
    "mix.lock",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "packages.lock.json",
    "pipfile.lock",
    "pnpm-lock.yaml",
    "podfile.lock",
    "poetry.lock",
    "pubspec.lock",
    "uv.lock",
    "yarn.lock",
];
fn generated_name() -> &'static Regex {
    rt::re!(r"(\.generated\.|\.gen\.|\.g\.dart$|\.pb\.go$|_pb2(_grpc)?\.py$|\.pb\.(cc|h)$|\.min\.(js|css)$|\.(js|css)\.map$)")
}
const GENERATED_DIRS: &[&str] = &["__generated__", "generated"];

fn mock_name() -> &'static Regex {
    rt::re!(r"(\.snap$|\.(mocks?|fixtures?|stubs?|fakes?)\.[^.]+$|^(mocks?|fixtures?|stubs?|fakes?)([-_.A-Z]|$))")
}
const MOCK_DIRS: &[&str] =
    &["__fixtures__", "__mocks__", "__snapshots__", "fakes", "fixture", "fixtures", "mock", "mocks", "stubs", "testdata"];

fn test_name() -> &'static Regex {
    rt::re!(r"(\.(test|spec|e2e)\.[^.]+$|_(test|spec)\.[^.]+$|^test_.+\.py$|^conftest\.py$|^(vitest|jest)\.setup\.[^.]+$)", "i")
}
/// Case-sensitive: `FooTest.java` is a test class, `Latest.java` is not.
fn class_test_name() -> &'static Regex {
    rt::re!(r"(Tests?|Spec)\.(java|kt|kts|scala|groovy|cs|php|swift|m)$")
}
const TEST_DIRS: &[&str] = &["__tests__", "__test__", "cypress", "e2e", "spec", "specs", "test", "tests"];

fn docs_name() -> &'static Regex {
    rt::re!(r"\.(md|mdx|markdown|rst|adoc|txt)$", "i")
}
/// Plain-text files that tools read as config or input, not prose.
fn not_docs_name() -> &'static Regex {
    rt::re!(r"^(requirements.*|constraints.*|CMakeLists|robots|llms)\.txt$", "i")
}

/// Sorts a changed file by its path alone, using common naming conventions. Lockfiles and build output count as generated,
/// test support (mocks, fixtures, snapshots) is kept apart from the tests themselves, and prose (Markdown, plain text) is its
/// own kind. Everything else is code.
pub fn classify_changed_file(path: &str) -> ChangedFileKind {
    let path = path.replace('\\', "/");
    let (dirs, name) = path.rsplit_once('/').unwrap_or(("", &path));
    let dirs: Vec<String> = dirs.split('/').map(str::to_lowercase).collect();
    let in_dir = |set: &[&str]| dirs.iter().any(|dir| set.contains(&dir.as_str()));
    if GENERATED_FILES.contains(&name.to_lowercase().as_str()) || generated_name().test(name) || in_dir(GENERATED_DIRS) {
        return ChangedFileKind::Generated;
    }
    if mock_name().test(name) || in_dir(MOCK_DIRS) {
        return ChangedFileKind::Mocks;
    }
    if test_name().test(name) || class_test_name().test(name) || in_dir(TEST_DIRS) {
        return ChangedFileKind::Tests;
    }
    if docs_name().test(name) && !not_docs_name().test(name) {
        return ChangedFileKind::Docs;
    }
    ChangedFileKind::Code
}

/// One kind's share of a change.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChangedFileKindTotals {
    #[serde(with = "rt::serde_ext::int")]
    pub files: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub additions: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub deletions: i64,
}

/// `Record<ChangedFileKind, ChangedFileKindTotals>`: also `breakdown[kind]`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChangedFileKindBreakdown {
    pub code: ChangedFileKindTotals,
    pub tests: ChangedFileKindTotals,
    pub mocks: ChangedFileKindTotals,
    pub generated: ChangedFileKindTotals,
    pub docs: ChangedFileKindTotals,
}

impl std::ops::Index<ChangedFileKind> for ChangedFileKindBreakdown {
    type Output = ChangedFileKindTotals;
    fn index(&self, kind: ChangedFileKind) -> &ChangedFileKindTotals {
        match kind {
            ChangedFileKind::Code => &self.code,
            ChangedFileKind::Tests => &self.tests,
            ChangedFileKind::Mocks => &self.mocks,
            ChangedFileKind::Generated => &self.generated,
            ChangedFileKind::Docs => &self.docs,
        }
    }
}
impl std::ops::IndexMut<ChangedFileKind> for ChangedFileKindBreakdown {
    fn index_mut(&mut self, kind: ChangedFileKind) -> &mut ChangedFileKindTotals {
        match kind {
            ChangedFileKind::Code => &mut self.code,
            ChangedFileKind::Tests => &mut self.tests,
            ChangedFileKind::Mocks => &mut self.mocks,
            ChangedFileKind::Generated => &mut self.generated,
            ChangedFileKind::Docs => &mut self.docs,
        }
    }
}

/// One changed file as [`summarize_changed_file_kinds`] reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChangedFileLines<'a> {
    pub path: &'a str,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
}

/// A change's files and +/- per kind. Line counts are optional: a working-tree status list knows paths only, and a binary
/// file has none: and a missing count adds nothing, while the file is still counted under its kind.
// Adapted from T3 Code (MIT): apps/server/src/pullRequest/pullRequestChangeBreakdown.ts
pub fn summarize_changed_file_kinds<'a>(files: impl IntoIterator<Item = ChangedFileLines<'a>>) -> ChangedFileKindBreakdown {
    let mut breakdown = ChangedFileKindBreakdown::default();
    for file in files {
        let bucket = &mut breakdown[classify_changed_file(file.path)];
        bucket.files += 1;
        bucket.additions += file.additions.unwrap_or(0);
        bucket.deletions += file.deletions.unwrap_or(0);
    }
    breakdown
}

#[cfg(test)]
#[path = "changed_file_kind_test.rs"]
mod changed_file_kind_test;
