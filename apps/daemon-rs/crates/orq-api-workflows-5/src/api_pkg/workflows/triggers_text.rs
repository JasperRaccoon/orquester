//! Port of packages/api/src/workflows/triggers-text.ts
//!
//! Automated workflows: a trigger in words, for the rail card and the canvas block summary: "Every 15 min · next 14:45",
//! "Push to main · this project", "New tag v* · AppsStats/Apps-Stats", "PR opened, merged · owner/repo", "Release · owner/repo".
use orq_api_workflows_2::api_pkg::workflows::types::WorkflowNode;
use rt::date::Date;

/// Options of [`trigger_summary_text`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TriggerSummaryOptions {
    /// A project-repo trigger says "· <project_name>"; "· this project" when absent.
    pub project_name: Option<String>,
    /// A schedule's next fire time (ISO): adds "· next 14:45".
    pub next_run_at: Option<String>,
    /// The zone `next_run_at` is shown in (the workflow's); the runtime's own when absent.
    pub time_zone: Option<String>,
    /// "Today" for the next-run text; now by default.
    pub now: Option<Date>,
}

/// "owner/repo" from a clone URL (https, ssh, scp-style; Bitbucket Server's `/scm/PROJ/repo`).
pub fn repo_display_name(url: &str) -> String {
    todo!()
}

/// "14:45" today, "Tue 14:45" within the week, "Oct 3 14:45" later, in `time_zone` (the runtime's own when absent or unknown).
/// `now` defaults to the present; `None` for an invalid date.
pub fn format_next_run(next_run_at: &str, time_zone: Option<&str>, now: Option<Date>) -> Option<String> {
    todo!()
}

/// A trigger block in words; "" for a block that is not a trigger.
pub fn trigger_summary_text(node: &WorkflowNode, opts: &TriggerSummaryOptions) -> String {
    todo!()
}
