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
use orq_api_3::api_pkg::saved_prompts::PromptVariableName;
use rt::LocalBoxFuture;
use rt::abort::AbortSignal;
use rt::date::Date;
use std::rc::Rc;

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
    todo!()
}

/// The directory's name and its parent's: `/w/ws/app` → `{project: "app", workspace: "ws"}`.
pub fn project_names_from_path(project_path: &str) -> ProjectNames {
    todo!()
}

/// What [`project_names_from_path`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ProjectNames {
    pub project: String,
    pub workspace: String,
}
