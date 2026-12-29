//! Port of packages/api/src/prompt-variables.test.ts
use super::super::{GitFileChange, GitFileStatus};
use super::*;
use rt::abort::AbortController;

fn status() -> GitStatusResponse {
    GitStatusResponse { is_repo: true, branch: Some("main".into()), ..Default::default() }
}
fn working_diff() -> GitWorkingDiffResponse {
    GitWorkingDiffResponse { is_repo: true, ..Default::default() }
}

/// 2026-03-07 23:30 UTC: already the 8th in Tokyo, still the 7th in New York.
fn source_of(status: GitStatusResponse, diff: GitWorkingDiffResponse) -> PromptVariableSource {
    let git_status: PromptGitStatus = Rc::new(move |_, _| Box::pin(std::future::ready(Ok(status.clone()))));
    let git_working_diff: PromptGitWorkingDiff = Rc::new(move |_, _, _| Box::pin(std::future::ready(Ok(diff.clone()))));
    let now = Rc::new(|| Date::parse("2026-03-07T23:30:00Z"));
    PromptVariableSource { time_zone: Some("UTC".into()), ..PromptVariableSource::new("/w/acme/app", git_status, git_working_diff, now) }
}
fn source() -> PromptVariableSource {
    source_of(status(), GitWorkingDiffResponse { diff: "+x\n".into(), ..working_diff() })
}

async fn render(body: &str, source: PromptVariableSource) -> String {
    match resolve_prompt_variables(body, source).await {
        PromptVariablesResult::Ok { text } => text,
        PromptVariablesResult::Failed { reason, .. } => panic!("{reason}"),
    }
}
async fn failure(body: &str, source: PromptVariableSource) -> (PromptVariablesFailure, Vec<PromptVariableName>) {
    match resolve_prompt_variables(body, source).await {
        PromptVariablesResult::Ok { text } => panic!("{text}"),
        PromptVariablesResult::Failed { failure, variables, .. } => (failure, variables),
    }
}

/// renders every variable
#[rt::test]
async fn renders_every_variable() {
    let body = "{project}|{workspace}|{projectPath}|{branch}|{changedFiles}|{diff}|{date}|{time}|{agent}|{model}";
    let labelled = PromptVariableSource { agent_label: Some("Claude Code".into()), model_label: Some("Opus".into()), ..source() };
    assert_eq!(
        render(body, labelled).await,
        "app|acme|/w/acme/app|main|(no uncommitted changes)|+x|2026-03-07|23:30|Claude Code|Opus"
    );
}

/// dates and times follow the given zone
#[rt::test]
async fn dates_and_times_follow_the_given_zone() {
    for (zone, expected) in
        [("Asia/Tokyo", "2026-03-08 08:30"), ("America/New_York", "2026-03-07 18:30"), ("Europe/Madrid", "2026-03-08 00:30")]
    {
        assert_eq!(render("{date} {time}", PromptVariableSource { time_zone: Some(zone.into()), ..source() }).await, expected);
    }
}

/// without a zone, the runtime's local clock (the browser's)
#[rt::test]
async fn without_a_zone_the_runtimes_local_clock() {
    let now: Rc<dyn Fn() -> Date> = Rc::new(|| Date::local(2026, 2, 7, 9, 5, 30, 0));
    for time_zone in [None, Some("Nowhere/Land".to_owned())] {
        assert_eq!(render("{date} {time}", PromptVariableSource { time_zone, now: now.clone(), ..source() }).await, "2026-03-07 09:05");
    }
}

/// names the failed read and the variables that needed it
#[rt::test]
async fn names_the_failed_read_and_the_variables_that_needed_it() {
    let status_fails =
        PromptVariableSource { git_status: Rc::new(|_, _| Box::pin(async { Err(rt::Error::new("status failed")) })), ..source() };
    assert_eq!(
        failure("{changedFiles} {diff} {branch}", status_fails).await,
        (PromptVariablesFailure::GitStatus, vec![PromptVariableName::ChangedFiles, PromptVariableName::Branch])
    );
    let diff_fails =
        PromptVariableSource { git_working_diff: Rc::new(|_, _, _| Box::pin(async { Err(rt::Error::new("diff failed")) })), ..source() };
    assert_eq!(failure("{diff}", diff_fails).await, (PromptVariablesFailure::GitDiff, vec![PromptVariableName::Diff]));
}

/// an aborted resolve is cancelled
#[rt::test]
async fn an_aborted_resolve_is_cancelled() {
    let controller = AbortController::new();
    let signal = controller.signal();
    let git_status = source().git_status;
    let aborting: PromptGitStatus = Rc::new(move |path, signal| {
        controller.abort();
        git_status(path, signal)
    });
    let aborting = PromptVariableSource { signal: Some(signal), git_status: aborting, ..source() };
    assert_eq!(failure("{branch}", aborting).await.0, PromptVariablesFailure::Cancelled);
}

/// no project reads as no repository
#[rt::test]
async fn no_project_reads_as_no_repository() {
    let no_project = PromptVariableSource { project_path: String::new(), ..source() };
    assert_eq!(render("{branch}|{diff}", no_project).await, "(no git repository)|(no git repository)");
}

async fn with_status(body: &str, status: GitStatusResponse) -> String {
    render(body, source_of(status, working_diff())).await
}
async fn with_diff(body: &str, diff: GitWorkingDiffResponse) -> String {
    render(body, source_of(status(), diff)).await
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
