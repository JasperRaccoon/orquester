//! Port of packages/api/src/workflows/triggers-text.ts
//!
//! Automated workflows: a trigger in words, for the rail card and the canvas block summary: "Every 15 min · next 14:45",
//! "Push to main · this project", "New tag v* · AppsStats/Apps-Stats", "PR opened, merged · owner/repo", "Release · owner/repo".
use orq_api_workflows_2::api_pkg::workflows::schedule::describe_schedule;
use orq_api_workflows_2::api_pkg::workflows::types::{GitRepoRef, GitTriggerEvent, WorkflowNode, WorkflowNodeConfig};
use rt::date::Date;
use rt::intl::{DateTimeFormat, DateTimeFormatOptions, part};
use rt::{json, re, str16};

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

/// "owner/repo" from any clone URL a git trigger accepts (`scheme://`, `[user@]host:path`), with every GitLab subgroup
/// ("group/sub/repo"); Bitbucket Server's `/scm/PROJ/repo` and `/projects/PROJ/repos/repo` read "PROJ/repo".
pub fn repo_display_name(url: &str) -> String {
    let trimmed = str16::trim(url);
    let remote = re!(r"^[a-z][a-z0-9+.-]*:\/\/(?:[^/?#]*@)?([^/?#]*?)(?::\d*)?(\/[^?#]*)?(?:[?#].*)?$", "i")
        .exec(trimmed)
        .or_else(|| re!(r"^(?:[^@/:\s]+@)?([^:/\s]+):(.+)$").exec(trimmed));
    let path = remote.as_ref().map_or(trimmed, |remote| remote.str(2));
    // Forges whose repository path is always `owner/repo`; anything after it is a browse suffix.
    let two_segments = re!(r"^(?:(?:www|ssh)\.github\.com|github\.com|(?:(?:www|ssh|altssh)\.)?bitbucket\.org)$", "i");
    let mut segments: Vec<&str> = path.split('/').filter(|segment| !segment.is_empty()).collect();
    let host = remote.as_ref().map_or("", |remote| remote.str(1));
    let two_segments = two_segments.test(host);
    if two_segments {
        segments.truncate(2);
    }
    let name = re!(r"\/?\.git$", "i").replace(&segments.join("/"), "");
    // On GitLab.com, too, a group may be named `scm` or `projects`: Bitbucket Server's markers mean nothing there.
    if two_segments || re!(r"^(?:altssh\.)?gitlab\.com$", "i").test(host) {
        return if name.is_empty() { trimmed.to_owned() } else { name };
    }
    if let Some(scm) = re!(r"(?:^|\/)scm\/([^/]+\/[^/]+)$").exec(&name) {
        return scm.str(1).to_owned();
    }
    if let Some(browsed) = re!(r"(?:^|\/)(projects|users)\/([^/]+)\/repos\/([^/]+)").exec(&name) {
        let personal = if browsed.str(1) == "users" { "~" } else { "" };
        return format!("{personal}{}/{}", browsed.str(2), re!(r"\.git$", "i").replace(browsed.str(3), ""));
    }
    if name.is_empty() { trimmed.to_owned() } else { name }
}

/// "14:45" today, "Tue 14:45" within the week, "Oct 3 14:45" later, in `time_zone` (the runtime's own when absent or unknown).
/// `now` defaults to the present; `None` for an invalid date.
pub fn format_next_run(next_run_at: &str, time_zone: Option<&str>, now: Option<Date>) -> Option<String> {
    let now = now.unwrap_or_else(Date::now);
    let when = Date::parse(next_run_at);
    if !when.is_valid() {
        return None;
    }
    let Ok(format) = DateTimeFormat::new(DateTimeFormatOptions {
        time_zone: time_zone.map(str::to_owned),
        year: "numeric",
        month: "short",
        day: "numeric",
        weekday: "short",
        hour: "2-digit",
        minute: "2-digit",
        hour_cycle: "h23",
        ..Default::default()
    }) else {
        return format_next_run(next_run_at, None, Some(now));
    };
    let at = format.format_to_parts(when.get_time()).ok()?;
    let today = format.format_to_parts(now.get_time()).ok()?;
    let time = format!("{}:{}", part(&at, "hour"), part(&at, "minute"));
    if ["year", "month", "day"].iter().all(|kind| part(&at, kind) == part(&today, kind)) {
        return Some(time);
    }
    let days = (when.get_time() - now.get_time()) / 86_400_000.0;
    if (0.0..6.0).contains(&days) {
        return Some(format!("{} {time}", part(&at, "weekday")));
    }
    Some(format!("{} {} {time}", part(&at, "month"), part(&at, "day")))
}

/// A trigger block in words; "" for a block that is not a trigger.
pub fn trigger_summary_text(node: &WorkflowNode, opts: &TriggerSummaryOptions) -> String {
    match &node.config {
        WorkflowNodeConfig::TriggerManual(_) => "Run manually".into(),
        WorkflowNodeConfig::TriggerSchedule(config) => {
            let text = describe_schedule(&config.preset, &config.cron);
            let next = json::non_empty(opts.next_run_at.as_deref())
                .and_then(|next_run_at| format_next_run(next_run_at, opts.time_zone.as_deref(), opts.now));
            match next {
                None => text,
                Some(next) => format!("{text} · next {next}"),
            }
        }
        WorkflowNodeConfig::TriggerGit(config) => {
            let what = match &config.event {
                GitTriggerEvent::Push { branches, .. } if branches.is_empty() => "Push to the default branch".into(),
                GitTriggerEvent::Push { branches, .. } => format!("Push to {}", branches.join(", ")),
                GitTriggerEvent::Tag { pattern, .. } => match pattern.as_deref().map(str16::trim) {
                    Some(pattern) if !pattern.is_empty() => format!("New tag {pattern}"),
                    _ => "New tag".into(),
                },
                GitTriggerEvent::Release { include_prereleases: true, .. } => "Release (incl. pre-releases)".into(),
                GitTriggerEvent::Release { .. } => "Release".into(),
                GitTriggerEvent::PullRequest { actions, base_branches, .. } => {
                    let actions = actions.iter().map(|action| action.as_str()).collect::<Vec<_>>().join(", ");
                    match base_branches {
                        Some(base) if !base.is_empty() => format!("PR {actions} → {}", base.join(", ")),
                        _ => format!("PR {actions}"),
                    }
                }
                GitTriggerEvent::Other(_) => "Git event".into(),
            };
            let place = match &config.repo {
                GitRepoRef::Project { .. } => {
                    json::non_empty(opts.project_name.as_deref().map(str16::trim)).unwrap_or("this project").to_owned()
                }
                GitRepoRef::Url { url, .. } => repo_display_name(url),
                GitRepoRef::Other(repo) => repo_display_name(repo.get("url").and_then(json::Value::as_str).unwrap_or_default()),
            };
            format!("{what} · {place}")
        }
        _ => String::new(),
    }
}

#[cfg(test)]
#[path = "triggers_text_test.rs"]
mod triggers_text_test;
