//! Port of apps/daemon/src/search.test.ts. (The TS file loads a second module instance to run without ripgrep; here the probe is
//! reset. Like it, the rg cases need rg on PATH and the gitignore ones git, and pass without them where the TS ones are skipped.)
use super::*;
use rt::abort::AbortController;
use rt::fs::RmOptions;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Engine {
    Node,
    Rg,
}
use Engine::{Node, Rg};
fn engines() -> Vec<Engine> {
    if on_path("rg") { vec![Node, Rg] } else { vec![Node] }
}

/// Run `call` with ripgrep off PATH (git stays reachable) until it settles, for the node engine.
async fn on_engine<T>(engine: Engine, call: impl Future<Output = T>) -> T {
    RESOLVED_RG.set(None);
    if engine == Rg {
        return call.await;
    }
    let path = rt::env::get("PATH");
    let git_only = temp_dir("orq-gitonly-");
    let mut candidates = path.iter().flat_map(|path| path.split(':')).map(|dir| path::join(&[dir, "git"]));
    if let Some(git) = candidates.find(|candidate| sync::exists(candidate)) {
        sync::symlink(&git, &git_only.join("git")).unwrap();
    }
    rt::env::set("PATH", git_only.path());
    let result = call.await;
    match path {
        Some(path) => rt::env::set("PATH", &path),
        None => rt::env::delete("PATH"),
    }
    result
}
type Search = rt::Result<FsSearchResponse>;
async fn search_in(fs_root: &str, root: &str, engine: Engine, options: SearchProjectFilesOptions) -> Search {
    on_engine(engine, search_project_files(fs_root, root, options)).await
}
fn query(query: &str) -> SearchProjectFilesOptions {
    SearchProjectFilesOptions { query: query.to_owned(), ..Default::default() }
}
fn list(root: &str, engine: Engine, options: ListProjectFilesOptions) -> impl Future<Output = rt::Result<FsFilesResponse>> {
    on_engine(engine, list_project_files(root, options))
}

/// The searched tree, and the directory outside it a symlink in it points into.
struct Fixture {
    root: TempDir,
    _outside: TempDir,
}
impl Fixture {
    fn new() -> Self {
        let root = temp_dir("orq-search-");
        let outside = temp_dir("orq-outside-");
        let secret = outside.write("secret.txt", "cat secret cat\n");
        let faces = "\u{1f600}".repeat(200);
        let long = format!("{faces}xNEEDLE{faces}\n");
        let huge = format!("cat here\n{}", "a".repeat(1024 * 1024 + 16));
        for (path, content) in [
            // Several `cat` hits, some as whole words, some not.
            ("src/ascii.txt", "cat category scatter\nmy_cat and cat again\nno match here\n"),
            // İ lowercases to two UTF-16 units; straße/STRASSE; a CJK line.
            ("src/unicode.txt", "prefix İstanbul city\nstraße lane\nSTRASSE road\n日本語 cat\n"),
            // İ folds to "i̇" (i + combining dot), so a folded needle "i" ends INSIDE the expansion.
            ("uni/istanbul.txt", "İstanbul\n"),
            ("src/crlf.txt", "alpha cat\r\nbeta cat\r\n"),
            // A long line (>300 chars) whose window around the match starts and ends inside a surrogate pair.
            ("src/long.txt", long.as_str()),
            // An embedded NUL in the first 8 KiB must skip the whole file.
            ("bin/binary.bin", "cat\0cat\0cat"),
            // Just over 1 MiB: skipped by the size cap even though it contains the query.
            ("big/huge.txt", huge.as_str()),
            // Vendored trees that must never be searched.
            ("node_modules/dep/index.js", "cat in node_modules\n"),
            (".git/config", "cat in git\n"),
            // Byte order (Banana < Zebra < apple < cherry) differs from localeCompare order (apple < Banana < cherry < Zebra), so a
            // small cap picks a DIFFERENT member set unless both engines walk in byte order.
            ("mixed/apple.txt", "cat one\n"),
            ("mixed/Banana.txt", "cat two\n"),
            ("mixed/cherry.txt", "cat three\n"),
            ("mixed/Zebra.txt", "cat four\n"),
            ("keep.ts", "cat typescript\n"),
            ("keep.js", "cat javascript\n"),
            ("keep.md", "cat markdown\n"),
            ("dist/generated.ts", "cat generated\n"),
        ] {
            root.write(path, content);
        }
        sync::symlink(&secret, &root.join("src/escape.txt")).unwrap();
        Self { root, _outside: outside }
    }
    async fn search(&self, engine: Engine, options: SearchProjectFilesOptions) -> Search {
        search_in(self.root.path(), self.root.path(), engine, options).await
    }
}
/// Search the whole fixture with the node engine.
async fn node(options: SearchProjectFilesOptions) -> Search {
    Fixture::new().search(Node, options).await
}
/// Search the whole fixture with ripgrep (callers must gate on it).
async fn rg(options: SearchProjectFilesOptions) -> Search {
    Fixture::new().search(Rg, options).await
}
fn file_of<'a>(answer: &'a FsSearchResponse, path: &str) -> Option<&'a FsSearchFileResult> {
    answer.files.iter().find(|file| file.path == path)
}
fn paths(answer: &FsSearchResponse) -> Vec<&str> {
    answer.files.iter().map(|file| file.path.as_str()).collect()
}
fn listed(answer: &FsFilesResponse) -> Vec<&str> {
    answer.files.iter().map(|file| file.path.as_str()).collect()
}
/// The part of `text` a match marks.
fn marked(found: &FsSearchMatch) -> String {
    str16::slice(&found.text, found.start, found.start + found.match_length).into_owned()
}
#[track_caller]
fn refused<T: std::fmt::Debug>(answer: rt::Result<T>) -> FsSearchError {
    answer.unwrap_err().downcast_ref::<FsSearchError>().unwrap().clone()
}

// --- literal offsets, column vs windowed start ---------------------------------

/// node: literal match reports full-line column and matchLength
#[rt::test]
async fn node_literal_match_reports_the_column() {
    let answer = node(query("category")).await.unwrap();
    let found = &file_of(&answer, "src/ascii.txt").unwrap().matches[0];
    // "cat " is 4 chars; a short line's window starts at 0.
    assert_eq!((found.line, found.column, found.match_length, found.start), (1, 4, 8, 4));
}

/// node: long line windows start/end but keeps true column
#[rt::test]
async fn node_long_line_is_windowed() {
    let answer = node(query("NEEDLE")).await.unwrap();
    let found = &file_of(&answer, "src/long.txt").unwrap().matches[0];
    assert_eq!((found.column, found.match_length), (401, 6));
    assert!(found.start < found.column, "windowed start diverges below the true column on a long line");
    assert_eq!(marked(found), "NEEDLE");
    assert_eq!(found.text, format!("{}xNEEDLE{}", "\u{1f600}".repeat(39), "\u{1f600}".repeat(107)));
}

// --- unicode case-fold offset correctness --------------------------------------

/// node: İ case-fold maps hits back to original offsets
#[rt::test]
async fn node_case_fold_maps_back_to_original_offsets() {
    let answer = node(query("city")).await.unwrap();
    let found = &file_of(&answer, "src/unicode.txt").unwrap().matches[0];
    // İ lowercases to two UTF-16 units: the ORIGINAL column, not the folded one.
    assert_eq!((found.column, found.match_length), (16, 4));
    assert_eq!(marked(found), "city");
}

/// node: İstanbul folds to itself and reports its true length
#[rt::test]
async fn node_istanbul_reports_its_true_length() {
    let answer = node(query("İSTANBUL")).await.unwrap();
    let found = &file_of(&answer, "src/unicode.txt").unwrap().matches[0];
    assert_eq!((found.column, found.match_length), (7, 8));
    assert_eq!(marked(found), "İstanbul");
}

/// node: case-insensitive 'i' against İ yields a non-empty, correctly-sliced match
#[rt::test]
async fn node_i_against_dotted_i_is_not_empty() {
    let answer = node(query("i")).await.unwrap();
    let file = file_of(&answer, "uni/istanbul.txt").expect("istanbul.txt matched");
    let found = file.matches.iter().find(|found| found.column == 0).expect("a match anchored at the İ (column 0)");
    assert!(found.match_length >= 1, "match is non-empty");
    assert_eq!(marked(found), "İ");
}

/// node: case-insensitive folds ASCII case
#[rt::test]
async fn node_folds_ascii_case() {
    let answer = node(query("strasse")).await.unwrap();
    assert!(file_of(&answer, "src/unicode.txt").unwrap().matches.iter().any(|found| found.line == 3));
}

// --- Default text search --------------------------------------------------------

/// node: default search normalizes CRLF and excludes binary, oversized, vendored and symlinked files
#[rt::test]
async fn node_default_search_excludes_what_it_must() {
    let answer = node(query("cat")).await.unwrap();
    let file = file_of(&answer, "src/crlf.txt").unwrap();
    assert!(file.matches.iter().all(|found| !found.text.ends_with('\r')), "trailing \\r stripped");
    assert_eq!(file.matches[0].text, "alpha cat");
    for path in ["bin/binary.bin", "big/huge.txt", "node_modules/dep/index.js", ".git/config", "src/escape.txt"] {
        assert_eq!(file_of(&answer, path), None, "{path}");
    }
    assert!(!json::stringify(&answer.files).contains("cat secret cat"), "an escaping symlink cannot leak its target's matches");
}

// --- whole-word boundaries -----------------------------------------------------

async fn ascii_columns(whole_word: bool) -> Vec<(i64, i64)> {
    let answer = node(SearchProjectFilesOptions { whole_word, ..query("cat") }).await.unwrap();
    file_of(&answer, "src/ascii.txt").unwrap().matches.iter().map(|found| (found.line, found.column)).collect()
}

/// node: whole-word excludes category/scatter but keeps cat and my_cat-adjacent
#[rt::test]
async fn node_whole_word_excludes_longer_words() {
    // "cat category scatter": only the leading standalone "cat".
    let mut columns = ascii_columns(true).await;
    columns.retain(|(line, _)| *line == 1);
    assert_eq!(columns, [(1, 0)]);
}

/// node: underscore counts as a word char (my_cat is not a whole-word cat)
#[rt::test]
async fn node_underscore_is_a_word_char() {
    // "my_cat and cat again": only the standalone one, after "my_cat and ".
    let mut columns = ascii_columns(true).await;
    columns.retain(|(line, _)| *line == 2);
    assert_eq!(columns, [(2, 11)]);
}

/// node: without whole-word every occurrence matches
#[rt::test]
async fn node_without_whole_word_every_occurrence_matches() {
    // cat, category, scatter, my_cat, cat.
    assert_eq!(ascii_columns(false).await.iter().filter(|(line, _)| *line <= 2).count(), 5);
}

// --- include / exclude globs ---------------------------------------------------

/// node: include limits the searched files
#[rt::test]
async fn node_include_limits_the_files() {
    let answer = node(SearchProjectFilesOptions { include: Some("*.ts".into()), ..query("cat") }).await.unwrap();
    assert_eq!(paths(&answer), ["dist/generated.ts", "keep.ts"]);
}

/// node: exclude removes matched files
#[rt::test]
async fn node_exclude_removes_files() {
    let options = SearchProjectFilesOptions { include: Some("*.ts".into()), exclude: Some("dist".into()), ..query("cat") };
    assert_eq!(paths(&node(options).await.unwrap()), ["keep.ts"]);
}

/// node: unbalanced brace is INVALID_GLOB on the include field
#[rt::test]
async fn node_unbalanced_brace_is_invalid_glob() {
    let error = refused(node(SearchProjectFilesOptions { include: Some("*.{ts,tsx".into()), ..query("cat") }).await);
    assert_eq!((error.status, error.code.as_str(), error.field), (400, "INVALID_GLOB", Some(FsSearchField::Include)));
}

/// node: over-cap term count is INVALID_GLOB on the exclude field
#[rt::test]
async fn node_over_cap_terms_is_invalid_glob() {
    let raw = (0..65).map(|i| format!("f{i}.ts")).collect::<Vec<_>>().join(",");
    let error = refused(node(SearchProjectFilesOptions { exclude: Some(raw), ..query("cat") }).await);
    assert_eq!((error.code.as_str(), error.field), ("INVALID_GLOB", Some(FsSearchField::Exclude)));
}

// --- regex mode ----------------------------------------------------------------

/// node: regex mode is refused without ripgrep
#[rt::test]
async fn node_regex_mode_is_refused() {
    let error = refused(node(SearchProjectFilesOptions { regex: true, ..query("c.t") }).await);
    assert_eq!((error.code.as_str(), error.field), ("REGEX_UNSUPPORTED", Some(FsSearchField::Query)));
}

// --- abort ---------------------------------------------------------------------

/// node: a pre-aborted signal rejects with REQUEST_ABORTED
#[rt::test]
async fn node_a_pre_aborted_signal_rejects() {
    let controller = AbortController::new();
    controller.abort();
    let error = refused(node(SearchProjectFilesOptions { signal: Some(controller.signal()), ..query("cat") }).await);
    assert_eq!((error.status, error.code.as_str()), (499, "REQUEST_ABORTED"));
}

/// node: an abort fired mid-search never returns a success payload
#[rt::test]
async fn node_an_abort_mid_search_rejects() {
    // Aborted AFTER the search has launched: a request cancelled mid-flight must reject, never resolve with partial results.
    let controller = AbortController::new();
    let options = SearchProjectFilesOptions { signal: Some(controller.signal()), ..query("cat") };
    let search = rt::spawn(node(options));
    assert!(!search.is_settled());
    controller.abort();
    let error = refused(search.await);
    assert_eq!((error.status, error.code.as_str()), (499, "REQUEST_ABORTED"));
}

/// both engines: no empty file at the cap and totalMatches respects it
#[rt::test]
async fn both_no_empty_file_at_the_cap() {
    let fixture = Fixture::new();
    for cap in [1, 2, 3, 4, 7] {
        for engine in engines() {
            let options = SearchProjectFilesOptions { max_results: Some(cap.into()), ..query("cat") };
            let answer = fixture.search(engine, options).await.unwrap();
            assert!(answer.total_matches <= cap, "{engine:?} total_matches {} <= {cap}", answer.total_matches);
            assert!(answer.files.iter().all(|file| !file.matches.is_empty()), "{engine:?} emitted an empty file");
            let summed: usize = answer.files.iter().map(|file| file.matches.len()).sum();
            assert_eq!(summed as i64, answer.total_matches, "{engine:?}");
        }
    }
}

/// node: empty query is rejected
#[rt::test]
async fn node_empty_query_is_rejected() {
    assert_eq!(refused(node(query("")).await).code, "INVALID_REQUEST");
}

// --- symlink cycles / duplicate traversal --------------------------------------

/// node: a symlink cycle (self -> .) is not followed and terminates fast
#[rt::test]
async fn node_a_symlink_cycle_is_not_followed() {
    let dir = temp_dir("orq-cycle-");
    dir.write("docs/a.txt", "needle here\n");
    sync::symlink(".", &dir.join("self")).unwrap();
    let list = list_project_files(dir.path(), ListProjectFilesOptions::default()).await.unwrap();
    assert_eq!(listed(&list), ["docs/a.txt"]);
    assert!(!list.truncated);
    let answer = search_in(dir.path(), dir.path(), Node, query("needle")).await.unwrap();
    assert_eq!((answer.total_matches, paths(&answer)), (1, vec!["docs/a.txt"]));
}

/// rg: skips symlink cycles and duplicate directory links
#[rt::test]
async fn rg_skips_symlink_cycles() {
    if !on_path("rg") {
        return;
    }
    let dir = temp_dir("orq-symparity-");
    dir.write("docs/a.txt", "needle here\n");
    sync::symlink(".", &dir.join("self")).unwrap();
    sync::symlink(&dir.join("docs"), &dir.join("docs-link")).unwrap();
    let answer = search_in(dir.path(), dir.path(), Rg, query("needle")).await.unwrap();
    assert_eq!(paths(&answer), ["docs/a.txt"]);
}

// --- deterministic near-cap aggregation ----------------------------------------

/// node: near-cap results select the fixed path-order prefix; rg keeps the budget
#[rt::test]
async fn near_cap_results_are_deterministic() {
    let dir = temp_dir("orq-determ-");
    for i in 0..40 {
        dir.write(&format!("d{i:02}/f{i}.txt"), "alpha marker beta\nmarker again\n");
    }
    let options = || SearchProjectFilesOptions { max_results: Some(15.into()), ..query("marker") };
    let expected: Vec<_> = (0..8).map(|i| (format!("d{i:02}/f{i}.txt"), if i == 7 { 1 } else { 2 })).collect();
    for run in 0..3 {
        let answer = search_in(dir.path(), dir.path(), Node, options()).await.unwrap();
        assert_eq!((answer.limit_hit, answer.total_matches), (true, 15));
        let files: Vec<_> = answer.files.iter().map(|file| (file.path.clone(), file.matches.len())).collect();
        assert_eq!(files, expected, "node run {run}");
    }
    if on_path("rg") {
        // rg walks in parallel, so WHICH files fill the cap may vary; the budget may not.
        let answer = search_in(dir.path(), dir.path(), Rg, options()).await.unwrap();
        assert_eq!((answer.limit_hit, answer.total_matches), (true, 15));
        assert_eq!(answer.files.iter().map(|file| file.matches.len()).sum::<usize>(), 15);
        assert!(answer.files.iter().all(|file| rt::re!(r"^d\d\d/f\d+\.txt$").test(&file.path) && file.matches.len() <= 2));
        // Strictly ascending: sorted by path, and no file twice.
        assert!(paths(&answer).windows(2).all(|pair| rt::intl::locale_compare(pair[0], pair[1]) == Ordering::Less));
    }
}

// --- ripgrep-specific + engine parity ------------------------------------------

/// rg: regex mode matches
#[rt::test]
async fn rg_regex_mode_matches() {
    if on_path("rg") {
        let answer = rg(SearchProjectFilesOptions { regex: true, ..query("c.t") }).await.unwrap();
        assert_eq!(answer.tool, FsSearchTool::Rg);
        assert!(file_of(&answer, "src/ascii.txt").is_some());
    }
}

/// rg: a bad regex is a 400
#[rt::test]
async fn rg_a_bad_regex_is_a_400() {
    if on_path("rg") {
        let error = refused(rg(SearchProjectFilesOptions { regex: true, ..query("(unclosed") }).await);
        assert_eq!((error.status, error.code.as_str()), (400, "INVALID_REQUEST"));
    }
}

/// both engines: an unreadable file or directory is skipped, the other matches are kept
#[rt::test]
async fn both_an_unreadable_path_is_skipped() {
    // Root reads every file.
    if rt::process::getuid() == 0 {
        return;
    }
    let dir = temp_dir("orq-unreadable-");
    dir.write("a.txt", "needle here\n");
    // rg prints the path in its complaint: "glob" in it must not read as a bad glob.
    dir.write("glob.txt", "needle hidden\n");
    sync::chmod(&dir.join("glob.txt"), 0).unwrap();
    sync::mkdir(&dir.join("locked"), Default::default()).unwrap();
    sync::chmod(&dir.join("locked"), 0).unwrap();
    for engine in engines() {
        let answer = search_in(dir.path(), dir.path(), engine, query("needle")).await.unwrap();
        assert_eq!(paths(&answer), ["a.txt"], "{engine:?}");
        let none = search_in(dir.path(), dir.path(), engine, query("absent")).await.unwrap();
        assert_eq!((none.files.len(), none.total_matches), (0, 0), "{engine:?}");
    }
}

/// rg: whole-word matches the node engine
#[rt::test]
async fn rg_whole_word_matches_the_node_engine() {
    if on_path("rg") {
        let answer = rg(SearchProjectFilesOptions { whole_word: true, ..query("cat") }).await.unwrap();
        let found: Vec<_> = file_of(&answer, "src/ascii.txt").unwrap().matches.iter().map(|found| (found.line, found.column)).collect();
        assert_eq!(found, [(1, 0), (2, 11)]);
    }
}

/// rg: node_modules and .git stay excluded
#[rt::test]
async fn rg_vendored_trees_stay_excluded() {
    if on_path("rg") {
        let answer = rg(query("cat")).await.unwrap();
        assert_eq!(file_of(&answer, "node_modules/dep/index.js"), None);
        assert_eq!(file_of(&answer, ".git/config"), None);
        assert!(file_of(&answer, "keep.ts").is_some_and(|file| file.size == 15));
    }
}

/// rg: include glob limits files like the node engine
#[rt::test]
async fn rg_include_limits_the_files() {
    if on_path("rg") {
        let answer = rg(SearchProjectFilesOptions { include: Some("*.ts".into()), ..query("cat") }).await.unwrap();
        assert_eq!(paths(&answer), ["dist/generated.ts", "keep.ts"]);
    }
}

/// rg: byte offsets become character offsets for a unicode line
#[rt::test]
async fn rg_byte_offsets_become_character_offsets() {
    if on_path("rg") {
        let answer = rg(query("city")).await.unwrap();
        let found = &file_of(&answer, "src/unicode.txt").unwrap().matches[0];
        assert_eq!((found.column, found.match_length), (16, 4));
    }
}

/// node: a capped mixed-case dir selects the byte-order prefix; rg keeps the budget
#[rt::test]
async fn a_capped_mixed_case_dir() {
    let fixture = Fixture::new();
    let mixed = fixture.root.join("mixed");
    let options = || SearchProjectFilesOptions { max_results: Some(2.into()), ..query("cat") };
    let answer = search_in(fixture.root.path(), &mixed, Node, options()).await.unwrap();
    assert!(answer.limit_hit);
    assert_eq!(paths(&answer), ["Banana.txt", "Zebra.txt"], "node caps the byte-order prefix");
    if on_path("rg") {
        // rg searches in parallel: the capped members may differ, the budget may not.
        let answer = search_in(fixture.root.path(), &mixed, Rg, options()).await.unwrap();
        assert_eq!((answer.total_matches, answer.limit_hit), (2, true));
        assert!(paths(&answer).iter().all(|path| ["apple.txt", "Banana.txt", "cherry.txt", "Zebra.txt"].contains(path)));
    }
}

/// both engines: a literal [ ] in an include matches a literal filename, not a class
#[rt::test]
async fn both_a_literal_bracket_is_no_class() {
    let dir = temp_dir("orq-bracket-");
    dir.write("file[1].ts", "cat literal\n");
    dir.write("file1.ts", "cat class-would-match\n");
    dir.write("fileX.ts", "cat other\n");
    for engine in engines() {
        // `include_ignored` hands the include glob to rg itself (escaping); otherwise it is matched here.
        for include_ignored in [false, true] {
            let options = SearchProjectFilesOptions { include: Some("file[1].ts".into()), include_ignored, ..query("cat") };
            let answer = search_in(dir.path(), dir.path(), engine, options).await.unwrap();
            assert_eq!(paths(&answer), ["file[1].ts"], "{engine:?} matched only the literal");
        }
    }
}

/// rg: a glob the node parser accepts but rg rejects is INVALID_GLOB carrying the field
#[rt::test]
async fn rg_a_glob_it_rejects_carries_the_field() {
    if !on_path("rg") {
        return;
    }
    // A trailing backslash is a literal path char to our grammar but a dangling escape to rg.
    let include = refused(rg(SearchProjectFilesOptions { include: Some("foo\\".into()), ..query("cat") }).await);
    assert_eq!((include.status, include.code.as_str(), include.field), (400, "INVALID_GLOB", Some(FsSearchField::Include)));
    let exclude = refused(rg(SearchProjectFilesOptions { exclude: Some("bar\\".into()), ..query("cat") }).await);
    assert_eq!((exclude.code.as_str(), exclude.field), ("INVALID_GLOB", Some(FsSearchField::Exclude)));
}

// --- gitignore: hidden by default, included on request -------------------------

/// A git work tree with ignored files, a non-ignored node_modules, and a tracked directory later swapped for a symlink that leads
/// outside the root. `None` without git.
async fn git_fixture() -> Option<(TempDir, TempDir)> {
    if !on_path("git") {
        return None;
    }
    let dir = temp_dir("orq-gitignore-");
    let outside = temp_dir("orq-gitignore-out-");
    dir.write(".gitignore", "ignored.txt\nbuild/\n");
    dir.write("kept.txt", "needle kept\n");
    dir.write("sub/deep.txt", "needle deep\n");
    dir.write("ignored.txt", "needle ignored\n");
    dir.write("build/out.txt", "needle build\n");
    dir.write("node_modules/dep/index.txt", "needle vendored\n");
    dir.write("swapped/a.txt", "needle swapped\n");
    outside.write("a.txt", "needle outside\n");
    for args in [["init", "-q"], ["add", "-A"]] {
        exec_file("git", &args, ExecFileOptions { cwd: Some(dir.path().to_owned()), ..Default::default() }).await.unwrap();
    }
    // The index still lists swapped/a.txt, but the directory now leads outside the root.
    sync::rm(&dir.join("swapped"), RmOptions::RECURSIVE_FORCE).unwrap();
    sync::symlink(outside.path(), &dir.join("swapped")).unwrap();
    Some((dir, outside))
}

/// both engines: gitignored files are hidden by default and searched with includeIgnored
#[rt::test]
async fn both_gitignored_files_are_hidden_by_default() {
    let Some((dir, _outside)) = git_fixture().await else { return };
    for engine in engines() {
        let hidden = search_in(dir.path(), dir.path(), engine, query("needle")).await.unwrap();
        assert_eq!(paths(&hidden), ["kept.txt", "sub/deep.txt"], "{engine:?} hides ignored");
        let all = SearchProjectFilesOptions { include_ignored: true, ..query("needle") };
        let all = search_in(dir.path(), dir.path(), engine, all).await.unwrap();
        // Never node_modules or the symlinked directory.
        assert_eq!(paths(&all), ["build/out.txt", "ignored.txt", "kept.txt", "sub/deep.txt"], "{engine:?} includes ignored");
    }
}

/// both engines: an include glob never re-includes a gitignored file
#[rt::test]
async fn both_an_include_never_re_includes_an_ignored_file() {
    let Some((dir, _outside)) = git_fixture().await else { return };
    // rg treats a positive -g as an override of ignore rules.
    for engine in engines() {
        let search = |include: &str, exclude: Option<&str>, include_ignored: bool| {
            let (include, exclude) = (Some(include.to_owned()), exclude.map(str::to_owned));
            search_in(dir.path(), dir.path(), engine, SearchProjectFilesOptions { include, exclude, include_ignored, ..query("needle") })
        };
        assert_eq!(paths(&search("*.txt", None, false).await.unwrap()), ["kept.txt", "sub/deep.txt"], "{engine:?}");
        assert_eq!(paths(&search("sub", Some("kept.txt"), false).await.unwrap()), ["sub/deep.txt"], "{engine:?}");
        let all = search("*.txt", None, true).await.unwrap();
        assert_eq!(paths(&all), ["build/out.txt", "ignored.txt", "kept.txt", "sub/deep.txt"], "{engine:?}");
    }
}

/// both engines: the file listing hides gitignored files unless includeIgnored
#[rt::test]
async fn both_the_listing_hides_gitignored_files() {
    let Some((dir, _outside)) = git_fixture().await else { return };
    for engine in engines() {
        let hidden = list(dir.path(), engine, ListProjectFilesOptions::default()).await.unwrap();
        assert_eq!(listed(&hidden), [".gitignore", "kept.txt", "sub/deep.txt"], "{engine:?} hides ignored");
        assert!(!hidden.truncated);
        assert_eq!(hidden.files[1].size, 12);
        let all = list(dir.path(), engine, ListProjectFilesOptions { include_ignored: true, ..Default::default() }).await.unwrap();
        // Never .git, node_modules or the symlinked directory.
        assert_eq!(listed(&all), [".gitignore", "build/out.txt", "ignored.txt", "kept.txt", "sub/deep.txt"], "{engine:?} lists ignored");
    }
}

/// both engines: a capped listing keeps the shallowest files
#[rt::test]
async fn both_a_capped_listing_keeps_the_shallowest() {
    let dir = temp_dir("orq-listcap-");
    for path in ["z-top.txt", "a/b/c/deep1.txt", "a/b/c/deep2.txt", "mid/m.txt", "b-top.txt", "a/b/two.txt"] {
        dir.write(path, "x\n");
    }
    for engine in engines() {
        let capped = |max: i64| list(dir.path(), engine, ListProjectFilesOptions { max_files: Some(json!(max)), ..Default::default() });
        let answer = capped(3).await.unwrap();
        assert_eq!(listed(&answer), ["b-top.txt", "mid/m.txt", "z-top.txt"], "{engine:?}");
        assert!(answer.truncated, "{engine:?}");
        let exact = capped(6).await.unwrap();
        assert_eq!((exact.files.len(), exact.truncated), (6, false), "{engine:?}");
    }
}

/// both engines: listing skips symlinks, .git and node_modules outside a git repo
#[rt::test]
async fn both_the_listing_skips_links_and_vendored_trees() {
    let dir = temp_dir("orq-listplain-");
    for (path, text) in [("src/a.ts", "a\n"), (".hidden", "h\n"), (".git/config", "c\n"), ("node_modules/dep/i.js", "i\n")] {
        dir.write(path, text);
    }
    sync::symlink(&dir.join("src/a.ts"), &dir.join("link.ts")).unwrap();
    for engine in engines() {
        let answer = list(dir.path(), engine, ListProjectFilesOptions::default()).await.unwrap();
        assert_eq!(listed(&answer), [".hidden", "src/a.ts"], "{engine:?}");
    }
}

/// listing: a pre-aborted signal rejects with REQUEST_ABORTED
#[rt::test]
async fn listing_a_pre_aborted_signal_rejects() {
    let dir = temp_dir("orq-list-");
    let controller = AbortController::new();
    controller.abort();
    for engine in engines() {
        let options = ListProjectFilesOptions { signal: Some(controller.signal()), ..Default::default() };
        let error = refused(list(dir.path(), engine, options).await);
        assert_eq!((error.status, error.code.as_str()), (499, "REQUEST_ABORTED"));
    }
}
