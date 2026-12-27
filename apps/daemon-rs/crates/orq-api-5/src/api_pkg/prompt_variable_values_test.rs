//! Port of packages/api/src/prompt-variable-values.test.ts
use super::super::{GitFileChange, GitFileStatus};
use super::*;

fn status() -> GitStatusResponse {
    GitStatusResponse { is_repo: true, branch: Some("main".into()), ..Default::default() }
}
fn working_diff() -> GitWorkingDiffResponse {
    GitWorkingDiffResponse { is_repo: true, ..Default::default() }
}
async fn render(body: &str, status: GitStatusResponse, diff: GitWorkingDiffResponse) -> String {
    let git_status: PromptGitStatus = Rc::new(move |_, _| Box::pin(std::future::ready(Ok(status.clone()))));
    let git_working_diff: PromptGitWorkingDiff = Rc::new(move |_, _, _| Box::pin(std::future::ready(Ok(diff.clone()))));
    let source = PromptVariableSource::new("/w/acme/app", git_status, git_working_diff, Rc::new(|| Date::parse("2026-09-01T00:00:00Z")));
    match resolve_prompt_variables(body, source).await {
        PromptVariablesResult::Ok { text } => text,
        failed => panic!("{failed:?}"),
    }
}
async fn with_status(body: &str, status: GitStatusResponse) -> String {
    render(body, status, working_diff()).await
}
async fn with_diff(body: &str, diff: GitWorkingDiffResponse) -> String {
    render(body, status(), diff).await
}

/// {branch}: detached or no repository
#[rt::test]
async fn branch_detached_or_no_repository() {
    let detached = GitStatusResponse { branch: None, detached: true, ..status() };
    assert_eq!(with_status("{branch}", detached).await, "(detached HEAD)");
    let no_repo = GitStatusResponse { is_repo: false, branch: None, ..status() };
    assert_eq!(with_status("{branch}", no_repo).await, "(no git repository)");
}

/// {changedFiles}: one line per file, renames with both paths
#[rt::test]
async fn changed_files_one_line_per_file_renames_with_both_paths() {
    let file = |path: &str, status, staged, old_path: Option<&str>| GitFileChange {
        path: path.into(),
        status,
        staged,
        unstaged: !staged,
        old_path: old_path.map(str::to_owned),
    };
    let files = vec![
        file("src/a.ts", GitFileStatus::Modified, false, None),
        file("src/new.ts", GitFileStatus::Renamed, true, Some("src/old.ts")),
        file("notes.md", GitFileStatus::Untracked, false, None),
    ];
    assert_eq!(
        with_status("{changedFiles}", GitStatusResponse { files, ..status() }).await,
        "modified src/a.ts\nrenamed src/old.ts -> src/new.ts\nuntracked notes.md"
    );
}

/// {changedFiles}: not a repo, and capped
#[rt::test]
async fn changed_files_not_a_repo_and_capped() {
    let no_repo = GitStatusResponse { is_repo: false, ..status() };
    assert_eq!(with_status("{changedFiles}", no_repo).await, "(no git repository)");
    let file = |index| GitFileChange {
        path: format!("f{index}"),
        status: GitFileStatus::Modified,
        staged: false,
        unstaged: true,
        old_path: None,
    };
    let text = with_status("{changedFiles}", GitStatusResponse { files: (0..503).map(file).collect(), ..status() }).await;
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines.len(), 501);
    assert_eq!(lines[500], "… 3 more files");
}

/// {diff}: the patch, then the cut, then the untracked files
#[rt::test]
async fn diff_the_patch_then_the_cut_then_the_untracked_files() {
    let diff = GitWorkingDiffResponse {
        diff: "diff --git a/x b/x\n+added\n".into(),
        truncated: true,
        untracked: vec!["new.txt".into(), "docs/todo.md".into()],
        ..working_diff()
    };
    assert_eq!(
        with_diff("{diff}", diff).await,
        "diff --git a/x b/x\n+added\n… diff truncated at 64 KB\n\nUntracked files:\n- new.txt\n- docs/todo.md"
    );
}

/// {diff}: untracked alone, clean, and not a repo
#[rt::test]
async fn diff_untracked_alone_clean_and_not_a_repo() {
    let untracked_only = GitWorkingDiffResponse { untracked: vec!["a".into()], ..working_diff() };
    assert_eq!(with_diff("{diff}", untracked_only).await, "Untracked files:\n- a");
    assert_eq!(with_diff("{diff}", working_diff()).await, "(no uncommitted changes)");
    let no_repo = GitWorkingDiffResponse { is_repo: false, ..working_diff() };
    assert_eq!(with_diff("{diff}", no_repo).await, "(no git repository)");
}
