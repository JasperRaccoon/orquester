//! Port of packages/api/src/prompt-variables.test.ts
use super::*;
use rt::abort::AbortController;

/// 2026-03-07 23:30 UTC: already the 8th in Tokyo, still the 7th in New York.
fn source() -> PromptVariableSource {
    let status = GitStatusResponse { is_repo: true, branch: Some("main".into()), ..Default::default() };
    let diff = GitWorkingDiffResponse { is_repo: true, diff: "+x\n".into(), ..Default::default() };
    let git_status: PromptGitStatus = Rc::new(move |_, _| Box::pin(std::future::ready(Ok(status.clone()))));
    let git_working_diff: PromptGitWorkingDiff = Rc::new(move |_, _, _| Box::pin(std::future::ready(Ok(diff.clone()))));
    let now = Rc::new(|| Date::parse("2026-03-07T23:30:00Z"));
    PromptVariableSource { time_zone: Some("UTC".into()), ..PromptVariableSource::new("/w/acme/app", git_status, git_working_diff, now) }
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
