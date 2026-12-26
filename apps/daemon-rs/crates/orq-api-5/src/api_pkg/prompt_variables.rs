//! Port of packages/api/src/prompt-variables.ts
//!
//! Saved-prompt `{variable}` values, gathered at use time: shared by the right rail (the client renders a saved prompt at Insert /
//! Send) and by workflow agent blocks (the daemon renders the prompt when the block runs, spec §5.3).
//!
//! Only what the body uses is computed: a prompt without `{diff}` never asks for a patch, and one with no git variable never touches
//! git; the two git reads it may need run in parallel and stop with the caller's signal. Which names exist and how a body renders is
//! `saved_prompts`'s (`prompt_variables_used`, `render_prompt_template`).
//!
//! Pure apart from the source it is handed: the caller supplies git, the clock (and the zone the clock is read in: the workflow's on
//! the daemon, the browser's own on the client) and the labels, so every value and every fallback is testable with a fake.

use super::{GitStatusResponse, GitWorkingDiffResponse};
use orq_api_3::api_pkg::saved_prompts::{PromptVariableName, PromptVariableValues, prompt_variables_used, render_prompt_template};
use rt::LocalBoxFuture;
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::intl::{DateTimeFormat, DateTimeFormatOptions, part};
use rt::str16;
use std::cell::OnceCell;
use std::rc::Rc;

/// `GIT_WORKING_DIFF_DEFAULT_MAX_BYTES`.
const PROMPT_DIFF_MAX_BYTES: i64 = super::GIT_WORKING_DIFF_DEFAULT_MAX_BYTES;

const NO_GIT_REPOSITORY: &str = "(no git repository)";
const NO_UNCOMMITTED_CHANGES: &str = "(no uncommitted changes)";
const DETACHED_HEAD: &str = "(detached HEAD)";
/// A repo whose status names no branch and is not detached: a daemon edge case.
const NO_BRANCH: &str = "(no branch)";
/// `{changedFiles}` lists at most this many files, then says how many more.
const CHANGED_FILES_MAX_LINES: usize = 500;
/// What an aborted resolve answers; the caller that aborted it does not show it.
const RESOLVE_CANCELLED: &str = "Cancelled.";

/// `gitStatus(path, signal?)`.
pub type PromptGitStatus = Rc<dyn Fn(String, Option<AbortSignal>) -> LocalBoxFuture<'static, rt::Result<GitStatusResponse>>>;
/// `gitWorkingDiff(path, maxBytes, signal?)`.
pub type PromptGitWorkingDiff = Rc<dyn Fn(String, i64, Option<AbortSignal>) -> LocalBoxFuture<'static, rt::Result<GitWorkingDiffResponse>>>;

/// Where the values come from. [`PromptVariableSource::new`] fills everything optional with `None`.
#[derive(Clone)]
pub struct PromptVariableSource {
    /// The project's directory; "" when none (git variables then read as no repository).
    pub project_path: String,
    pub git_status: PromptGitStatus,
    pub git_working_diff: PromptGitWorkingDiff,
    /// The clock `{date}` / `{time}` read.
    pub now: Rc<dyn Fn() -> Date>,
    /// IANA zone `{date}` / `{time}` are written in; the runtime's local zone when absent.
    pub time_zone: Option<String>,
    /// `{project}`: a display name, else the directory's own name.
    pub project_name: Option<String>,
    /// `{workspace}`: a display name, else the parent directory's name.
    pub workspace_name: Option<String>,
    /// `{agent}`; "" when absent.
    pub agent_label: Option<String>,
    /// `{model}`; "" when absent.
    pub model_label: Option<String>,
    pub signal: Option<AbortSignal>,
}

impl PromptVariableSource {
    /// A source with the required fields.
    pub fn new(project_path: impl Into<String>, git_status: PromptGitStatus, git_working_diff: PromptGitWorkingDiff, now: Rc<dyn Fn() -> Date>) -> Self {
        PromptVariableSource {
            project_path: project_path.into(),
            git_status,
            git_working_diff,
            now,
            time_zone: None,
            project_name: None,
            workspace_name: None,
            agent_label: None,
            model_label: None,
            signal: None,
        }
    }
}

rt::string_enum! {
    /// Which read failed (`cancelled`: the signal aborted).
    pub enum PromptVariablesFailure { GitStatus = "git-status", GitDiff = "git-diff", Cancelled = "cancelled" }
}

/// What [`resolve_prompt_variables`] answers. TS tells the two apart by `ok`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptVariablesResult {
    /// `ok: true`
    Ok { text: String },
    /// `ok: false`
    Failed {
        reason: String,
        failure: PromptVariablesFailure,
        /// The variables that needed the failed read.
        variables: Vec<PromptVariableName>,
    },
}

/// Render `body`: compute exactly the variables it uses, then `renderPromptTemplate`. A failed git read resolves nothing:
/// `{ok: false}` with the reason: so no half-rendered prompt goes out.
pub async fn resolve_prompt_variables(body: &str, source: PromptVariableSource) -> PromptVariablesResult {
    let used = prompt_variables_used(body);
    let project_path = normalize_prompt_project_path(&source.project_path).to_owned();
    let of_status = |name: &PromptVariableName| matches!(name, PromptVariableName::Branch | PromptVariableName::ChangedFiles);
    let needs_status = used.iter().any(of_status);
    let needs_diff = used.contains(&PromptVariableName::Diff);
    let aborted = || source.signal.as_ref().is_some_and(AbortSignal::aborted);
    let cancelled =
        || PromptVariablesResult::Failed { reason: RESOLVE_CANCELLED.into(), failure: PromptVariablesFailure::Cancelled, variables: Vec::new() };

    let mut status: Option<GitStatusResponse> = None;
    let mut diff: Option<GitWorkingDiffResponse> = None;
    if !project_path.is_empty() && (needs_status || needs_diff) {
        // Both reads settle before either failure is reported, so the reason can name the one that failed (the status one first,
        // when both did). Both start now, the status read first.
        let status_read = needs_status.then(|| rt::spawn((source.git_status)(project_path.clone(), source.signal.clone())));
        let diff_read =
            needs_diff.then(|| rt::spawn((source.git_working_diff)(project_path.clone(), PROMPT_DIFF_MAX_BYTES, source.signal.clone())));
        let status_read = match status_read {
            Some(read) => Some(read.await),
            None => None,
        };
        let diff_read = match diff_read {
            Some(read) => Some(read.await),
            None => None,
        };
        if aborted() {
            return cancelled();
        }
        status = match status_read.transpose() {
            Ok(status) => status,
            Err(error) => {
                return PromptVariablesResult::Failed {
                    reason: format!("Couldn't read git status: {}", prompt_variable_error_text(&error)),
                    failure: PromptVariablesFailure::GitStatus,
                    variables: used.into_iter().filter(of_status).collect(),
                };
            }
        };
        diff = match diff_read.transpose() {
            Ok(diff) => diff,
            Err(error) => {
                return PromptVariablesResult::Failed {
                    reason: format!("Couldn't read the git diff: {}", prompt_variable_error_text(&error)),
                    failure: PromptVariablesFailure::GitDiff,
                    variables: vec![PromptVariableName::Diff],
                };
            }
        };
    }
    if aborted() {
        return cancelled();
    }

    let names = project_names_from_path(&project_path);
    let mut values = PromptVariableValues::new();
    // Read at most once, and only when a variable needs it.
    let now = OnceCell::new();
    let clock = || *now.get_or_init(|| (source.now)());
    let given = |label: &Option<String>, fallback: &str| label.as_deref().filter(|label| !label.is_empty()).unwrap_or(fallback).to_owned();
    let time_zone = source.time_zone.as_deref();
    for name in used {
        let value = match name {
            PromptVariableName::Project => given(&source.project_name, &names.project),
            PromptVariableName::Workspace => given(&source.workspace_name, &names.workspace),
            PromptVariableName::ProjectPath => project_path.clone(),
            PromptVariableName::Branch => branch_text(status.as_ref()),
            PromptVariableName::ChangedFiles => changed_files_text(status.as_ref()),
            PromptVariableName::Diff => diff_text(diff.as_ref()),
            PromptVariableName::Date => format_prompt_date(clock(), time_zone),
            PromptVariableName::Time => format_prompt_time(clock(), time_zone),
            PromptVariableName::Agent => source.agent_label.clone().unwrap_or_default(),
            PromptVariableName::Model => source.model_label.clone().unwrap_or_default(),
        };
        values.insert(name, value);
    }
    PromptVariablesResult::Ok { text: render_prompt_template(body, &values) }
}

/// The words a failed read is shown with: the server's own message when it sent one (an `ApiError`'s `serverMessage`: git's
/// stderr), else the error's message. Duck-typed.
fn prompt_variable_error_text(error: &rt::Error) -> String {
    let server = error.prop("serverMessage").and_then(|message| message.as_str()).unwrap_or_default();
    let said = [server, error.message()].map(str16::trim).into_iter().find(|text| !text.is_empty());
    said.unwrap_or("Something went wrong.").to_owned()
}

// The values

/// A project path without trailing separators (a bare root stays itself).
fn normalize_prompt_project_path(path: &str) -> &str {
    let stripped = path.trim_end_matches(['\\', '/']);
    // What is stripped whole begins with a separator: one byte.
    if stripped.is_empty() && !path.is_empty() { &path[..1] } else { stripped }
}

/// The directory's name and its parent's: `/w/ws/app` → `{project: "app", workspace: "ws"}`.
pub fn project_names_from_path(project_path: &str) -> ProjectNames {
    let mut segments = normalize_prompt_project_path(project_path).rsplit(['\\', '/']).filter(|segment| !segment.is_empty());
    let mut next = || segments.next().unwrap_or_default().to_owned();
    ProjectNames { project: next(), workspace: next() }
}

/// What [`project_names_from_path`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ProjectNames {
    pub project: String,
    pub workspace: String,
}

/// `{branch}`: the branch, "(detached HEAD)", or "(no git repository)". `None`: no project to read.
fn branch_text(status: Option<&GitStatusResponse>) -> String {
    let text = match status {
        Some(status) if status.is_repo => match status.branch.as_deref() {
            _ if status.detached => DETACHED_HEAD,
            Some(branch) if !branch.is_empty() => branch,
            _ => NO_BRANCH,
        },
        _ => NO_GIT_REPOSITORY,
    };
    text.to_owned()
}

/// `{changedFiles}`: `"<status> <path>"` per file (`"<status> <old> -> <new>"` for a rename or copy).
fn changed_files_text(status: Option<&GitStatusResponse>) -> String {
    let Some(status) = status.filter(|status| status.is_repo) else { return NO_GIT_REPOSITORY.into() };
    let files = &status.files;
    if files.is_empty() {
        return NO_UNCOMMITTED_CHANGES.into();
    }
    let line = |file: &super::GitFileChange| match file.old_path.as_deref().filter(|old| !old.is_empty()) {
        Some(old) => format!("{} {old} -> {}", file.status, file.path),
        None => format!("{} {}", file.status, file.path),
    };
    let mut lines: Vec<String> = files.iter().take(CHANGED_FILES_MAX_LINES).map(line).collect();
    if files.len() > CHANGED_FILES_MAX_LINES {
        lines.push(format!("… {} more files", files.len() - CHANGED_FILES_MAX_LINES));
    }
    lines.join("\n")
}

/// `{diff}`: the patch; then, when the daemon cut it, a line saying so; then the untracked files, which a patch against HEAD
/// cannot show.
fn diff_text(diff: Option<&GitWorkingDiffResponse>) -> String {
    let Some(diff) = diff.filter(|diff| diff.is_repo) else { return NO_GIT_REPOSITORY.into() };
    let patch = diff.diff.trim_end_matches('\n');
    let untracked: Vec<&str> = diff.untracked.iter().map(String::as_str).filter(|path| !path.is_empty()).collect();
    if patch.is_empty() && untracked.is_empty() {
        return NO_UNCOMMITTED_CHANGES.into();
    }
    let mut head = Vec::new();
    if !patch.is_empty() {
        head.push(patch.to_owned());
    }
    if diff.truncated {
        head.push(format!("… diff truncated at {} KB", PROMPT_DIFF_MAX_BYTES / 1024));
    }
    let mut blocks = Vec::new();
    if !head.is_empty() {
        blocks.push(head.join("\n"));
    }
    if !untracked.is_empty() {
        let list: Vec<String> = untracked.iter().map(|path| format!("- {path}")).collect();
        blocks.push(format!("Untracked files:\n{}", list.join("\n")));
    }
    blocks.join("\n\n")
}

/// Calendar fields of `now` in `time_zone`.
struct ZonedFields {
    year: String,
    month: String,
    day: String,
    hour: String,
    minute: String,
}

/// Null: the zone is unknown to this runtime.
fn zoned_fields(now: Date, time_zone: &str) -> Option<ZonedFields> {
    let options = DateTimeFormatOptions {
        time_zone: Some(time_zone.to_owned()),
        year: "numeric",
        month: "2-digit",
        day: "2-digit",
        hour: "2-digit",
        minute: "2-digit",
        hour_cycle: "h23",
        ..Default::default()
    };
    let parts = DateTimeFormat::new(options).and_then(|format| format.format_to_parts(now.get_time())).ok()?;
    let get = |kind: &str| part(&parts, kind).to_owned();
    Some(ZonedFields { year: get("year"), month: get("month"), day: get("day"), hour: get("hour"), minute: get("minute") })
}

/// `{date}`: `YYYY-MM-DD` in `time_zone`, else in the runtime's local zone.
fn format_prompt_date(now: Date, time_zone: Option<&str>) -> String {
    if let Some(zoned) = time_zone.filter(|zone| !zone.is_empty()).and_then(|zone| zoned_fields(now, zone)) {
        return format!("{}-{}-{}", zoned.year, zoned.month, zoned.day);
    }
    match now.local_fields() {
        Some(local) => format!("{}-{:02}-{:02}", local.year, local.month + 1, local.day),
        None => "NaN-NaN-NaN".into(),
    }
}

/// `{time}`: `HH:MM` (24 h) in `time_zone`, else in the runtime's local zone.
fn format_prompt_time(now: Date, time_zone: Option<&str>) -> String {
    if let Some(zoned) = time_zone.filter(|zone| !zone.is_empty()).and_then(|zone| zoned_fields(now, zone)) {
        return format!("{}:{}", zoned.hour, zoned.minute);
    }
    match now.local_fields() {
        Some(local) => format!("{:02}:{:02}", local.hours, local.minutes),
        None => "NaN:NaN".into(),
    }
}

#[cfg(test)]
#[path = "prompt_variable_values_test.rs"]
mod prompt_variable_values_test;
#[cfg(test)]
#[path = "prompt_variables_test.rs"]
mod prompt_variables_test;
