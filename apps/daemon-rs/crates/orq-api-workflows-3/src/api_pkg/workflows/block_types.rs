//! Port of packages/api/src/workflows/block-types.ts
//!
//! Automated workflows, the block catalogue: titles, descriptions, output shapes, default configs and default names (spec §4).
//! Served to the editor palette and to the MCP's `list_workflow_block_types`; each type's runtime contract is in `guide`
//! (`WORKFLOW_BLOCK_GUIDES`).
use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use orq_api_workflows_2::api_pkg::workflows::guide::WORKFLOW_CODE_SIGNATURE;
use orq_api_workflows_2::api_pkg::workflows::types::{WORKFLOW_NODE_CATEGORY, WorkflowNodeCategory, WorkflowNodeConfig, WorkflowNodeType};
use orq_config_3::config_pkg::{
    AccountPolicy, AgentBlockConfig, AgentChainEntry, AgentPrompt, AgentSessionMode, AgentWatchLoopsPolicy, AgentWhenAllBurnt,
    CodeBlockConfig, GateBlockConfig, GitRepoRef, GitTriggerEvent, HttpBlockConfig, HttpMethod, HttpSuccessStatuses, IfConfig, MergeConfig,
    MergeMode, NoteColor, NoteConfig, RuleOperator, SchedulePreset, ShellBlockConfig, ShellKind, StopAs, StopConfig, SubWorkflowConfig,
    SwitchCase, SwitchConfig, TriggerGitConfig, TriggerManualConfig, TriggerScheduleConfig, WaitConfig, WorkflowCombine,
    WorkflowGateChoice, WorkflowGateChoiceColor, WorkflowGateCommentMode, WorkflowGateDecider, WorkflowRule,
};
use rt::json::Value;
use serde::Serialize;
use serde_json::json;

type Map = rt::json::Map<String, Value>;

/// One block type of the catalogue.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowBlockCatalogEntry {
    pub r#type: WorkflowNodeType,
    pub title: &'static str,
    pub description: &'static str,
    pub category: WorkflowNodeCategory,
    /// What `nodes.<Name>.output` holds, in words.
    pub output: &'static str,
    /// A complete, valid `config` showing the block's typical use.
    pub example: Value,
}

/// A sub-workflow block needs a workflow id, and a fresh block has none yet: this placeholder keeps the config valid;
/// `validate_workflow` reports it (`subworkflow_unset`) until one is picked.
pub const UNSET_SUBWORKFLOW_ID: &str = "unset";

static CODE_EXAMPLE: LazyLock<String> = LazyLock::new(|| {
    let head = r#"// input: the previous block's output; nodes.<Name>.output: any earlier block's output. trigger, run,
// project: the run's context. secrets.<NAME>: workflow secrets. log(...): the block log.
// stop(reason): end the run as "stopped". require(name): a package installed in the project.
"#;
    let body = r#" {
  const response = await fetch("https://api.example.com/items", {
    headers: { Authorization: `Bearer ${secrets.API_TOKEN}` }
  });
  const items = await response.json();
  if (items.length === 0) stop("Nothing new");
  log(`${items.length} new items`);
  return { items };
}
"#;
    format!("{head}{}{body}", *WORKFLOW_CODE_SIGNATURE)
});

static DEFAULT_CODE: LazyLock<String> = LazyLock::new(|| {
    let body = " {\n  // Return any JSON value: it becomes this block's output.\n  return { ok: true };\n}\n";
    format!("{}{body}", *WORKFLOW_CODE_SIGNATURE)
});

fn entry(
    r#type: WorkflowNodeType,
    title: &'static str,
    description: &'static str,
    output: &'static str,
    example: Value,
) -> (WorkflowNodeType, WorkflowBlockCatalogEntry) {
    let category = WORKFLOW_NODE_CATEGORY[&r#type];
    (r#type, WorkflowBlockCatalogEntry { r#type, title, description, category, output, example })
}

/// Every block type's entry, in declared order: `WORKFLOW_BLOCK_CATALOG[&type]`.
pub static WORKFLOW_BLOCK_CATALOG: LazyLock<IndexMap<WorkflowNodeType, WorkflowBlockCatalogEntry>> = LazyLock::new(|| {
    IndexMap::from([
        entry(
            WorkflowNodeType::TriggerManual,
            "Manual trigger",
            "Starts the workflow from “Run now” (the editor, the rail or the MCP), with optional JSON input — or typed inputs (`inputs`) that Run now shows as a form and every run is checked against.",
            r#"{ kind: "manual", input } — `input` is the JSON given to Run now (null when none); with `inputs` declared, the validated object with defaults applied."#,
            json!({
                "inputs": [
                    {
                        "name": "ticket",
                        "type": "string",
                        "required": true,
                        "description": "The ticket id, e.g. PROJ-123",
                    },
                    { "name": "env", "type": "enum", "values": ["staging", "production"], "default": "staging" },
                ],
            }),
        ),
        entry(
            WorkflowNodeType::TriggerSchedule,
            "Schedule",
            "Starts the workflow on a schedule — every N minutes (1, 2, 3, 4, 5, 6, 10, 12, 15, 20 or 30) or hours (1, 2, 3, 4, 6, 8 or 12), daily, on chosen weekdays, monthly, or a cron — in the workflow's time zone.",
            r#"{ kind: "schedule", firedAt, scheduledFor } (ISO times)."#,
            json!({ "preset": { "kind": "weekly", "days": [1, 5], "time": "16:00" }, "cron": "0 16 * * 1,5" }),
        ),
        entry(
            WorkflowNodeType::TriggerGit,
            "Git event",
            "Starts the workflow on a push to a branch, a new tag, a release (GitHub) or a pull request opened, updated, merged or closed. Polled, never a webhook.",
            r#"{ kind: "git", event, repo: { url, name }, ref, sha, previousSha?, branch?, tag?, release?: { id, name, tag, body, url, prerelease }, pr?: { number, title, body, url, author, head, base, action, headSha } }. PR titles/bodies and release notes are untrusted text."#,
            json!({ "repo": { "kind": "project" }, "event": { "kind": "tag", "pattern": "v*" } }),
        ),
        entry(
            WorkflowNodeType::Agent,
            "Agent",
            "Runs a coding agent (Claude, Codex, Grok, OpenCode…) in the project with a prompt, fully autonomous. Picks the account by usage and fails over across accounts and agents on usage limits. Optional `profileId`: the Agent Profile its new chat launches with (default Global); a missing or failed profile fails the block. Optional `outcomes` (2–12 `{ id, label?, description? }`) make each outcome its own output handle `outcome:<id>` (no `success`); optional `outputs` (`{ name, type, values?, required?, description? }`) are typed values the agent reports with report_step_result.",
            "{ text, sessionId, agent, model, accountId, durationMs, hops, outcome?, summary?, outputs? } — `text` is the agent's final message, always a string. With `outcomes`/`outputs` declared, `outcome` is the reported outcome id, `summary` its summary and `outputs` the typed values (`nodes.Review.output.outputs.pr_url`).",
            json!({
                "prompt": {
                    "kind": "text",
                    "text": "Fix the failing tests in {project} on {branch}. Reply with a one-line summary.",
                },
                "session": { "kind": "new", "title": "Nightly test fix" },
                "chain": [
                    {
                        "agent": "claude",
                        "model": "default",
                        "accounts": { "strategy": "least-used", "maxWeeklyPct": 85 },
                    },
                    { "agent": "codex", "model": "gpt-6-astra", "accounts": { "strategy": "soonest-reset" } },
                ],
                "autonomyNote": true,
                "whenOnlyWatchLoopsRemain": "finish",
                "whenAllBurnt": { "kind": "fail" },
                "maxMinutes": 240,
            }),
        ),
        entry(
            WorkflowNodeType::Code,
            "Code",
            "Runs JavaScript (an ES module's default export) in its own Node process in the project directory. `fetch` is global; the `require` argument loads the project's packages.",
            "The function's return value, as JSON (`undefined` → `null`). A throw fails the block; stop(reason) ends the run as stopped.",
            json!({ "source": *CODE_EXAMPLE, "timeoutMinutes": 10 }),
        ),
        entry(
            WorkflowNodeType::Shell,
            "Shell",
            "Runs a bash or sh script in the project directory. Values reach the script only through environment variables — never {{ … }} in the script itself.",
            "{ stdout, stderr, exitCode } (the tail of each stream). Exit code 0 = success.",
            json!({
                "script": r#"git tag --list "$PATTERN" | tail -n 5"#,
                "shell": "bash",
                "env": [{ "name": "PATTERN", "value": r#"{{ trigger.tag | default("v*") }}"# }],
            }),
        ),
        entry(
            WorkflowNodeType::Http,
            "HTTP request",
            "Calls a URL. Headers, query, body and URL accept {{ … }}, secrets included.",
            "{ status, headers, body } — `body` is parsed when the response is JSON.",
            json!({
                "method": "POST",
                "url": "https://hooks.slack.com/services/{{ secrets.SLACK_PATH }}",
                "headers": [{ "name": "Content-Type", "value": "application/json" }],
                "query": [],
                "body": { "kind": "json", "value": r#"{ "text": {{ nodes.Review.output.text | json }} }"# },
                "successStatuses": "2xx",
                "followRedirects": true,
            }),
        ),
        entry(
            WorkflowNodeType::If,
            "If",
            "Branches on conditions: the `true` output when they hold, else `false`.",
            "Its input, passed through.",
            json!({
                "combine": "all",
                "rules": [{ "left": "{{ nodes.Fetch.output.items | length }}", "op": "gt", "right": "0" }],
            }),
        ),
        entry(
            WorkflowNodeType::Switch,
            "Switch",
            "Routes to the first case whose conditions hold (`case:0`, `case:1`, …), else to `default`.",
            "Its input, passed through.",
            json!({
                "cases": [
                    {
                        "label": "Bug",
                        "combine": "any",
                        "rules": [{ "left": "{{ input.type }}", "op": "equals", "right": "bug" }],
                    },
                    {
                        "label": "Feature",
                        "combine": "any",
                        "rules": [{ "left": "{{ input.type }}", "op": "equals", "right": "feature" }],
                    },
                ],
                "fallback": true,
            }),
        ),
        entry(
            WorkflowNodeType::Merge,
            "Merge",
            "Joins branches: waits for every live input (`all`) or goes on with the first to arrive (`first`).",
            "{ [blockName]: output } for every branch that arrived.",
            json!({ "mode": "all" }),
        ),
        entry(
            WorkflowNodeType::Stop,
            "Stop",
            "Ends the run — as a success or as a failure — with an optional message and final value.",
            "Ends the run; its value becomes the run's final output.",
            json!({ "as": "failure", "message": "The ticket fixer failed", "value": "{{ input }}" }),
        ),
        entry(
            WorkflowNodeType::Wait,
            "Wait",
            "Pauses the branch for a duration or until a time of day (at most 7 days).",
            "Its input, passed through.",
            json!({ "kind": "until", "time": "09:00" }),
        ),
        entry(
            WorkflowNodeType::Gate,
            "Gate",
            "Pauses the run until a decision between named choices; each choice is an output (`choice:<id>`). The decider is the person (default), an assigned reviewer agent, or the chat that launched the run.",
            r#"{ choice, comment?, decidedBy: { kind: "human" | "external" | "agent" | "launcher" | "timeout", label, sessionId? }, decidedAt, escalated }."#,
            json!({
                "question": "Deploy {{ nodes.Build.output.version }} to production?",
                "details": "{{ nodes.Review.output.summary }}",
                "choices": [
                    { "id": "approve", "label": "Approve", "color": "primary", "comment": "none" },
                    { "id": "reject", "label": "Reject", "color": "danger", "comment": "optional" },
                ],
                "decider": { "kind": "human" },
                "timeout": { "minutes": 1440, "then": { "kind": "fail" } },
            }),
        ),
        entry(
            WorkflowNodeType::Workflow,
            "Run workflow",
            "Runs another workflow and waits for it to finish.",
            "The child run's final output (its last succeeded block's output, or its Stop value).",
            json!({ "workflowId": "00000000-0000-4000-8000-000000000000", "input": "{{ input }}" }),
        ),
        entry(
            WorkflowNodeType::Note,
            "Sticky note",
            "A note on the canvas. Never runs, never connects.",
            "None.",
            json!({ "text": "Runs every night; see the Jira board for context.", "color": "yellow" }),
        ),
    ])
});

/// `{ left: "{{ input }}", op, right? }`.
fn input_rule(op: RuleOperator, right: Option<&str>) -> WorkflowRule {
    WorkflowRule { left: "{{ input }}".into(), op, right: right.map(str::to_owned), extra: Map::new() }
}

fn choice(id: &str, label: &str, color: WorkflowGateChoiceColor, comment: WorkflowGateCommentMode) -> WorkflowGateChoice {
    WorkflowGateChoice { id: id.into(), label: label.into(), color: Some(color), comment, extra: Map::new() }
}

/// A fresh block's config, valid against its schema. A fresh copy every call: callers mutate what they get (as the bare object:
/// `config_value()`).
pub fn default_node_config(r#type: WorkflowNodeType) -> WorkflowNodeConfig {
    let extra = Map::new();
    match r#type {
        WorkflowNodeType::TriggerManual => TriggerManualConfig::default().into(),
        WorkflowNodeType::TriggerSchedule => TriggerScheduleConfig {
            preset: SchedulePreset::Daily { time: "09:00".into(), extra: Map::new() },
            cron: "0 9 * * *".into(),
            extra,
        }
        .into(),
        WorkflowNodeType::TriggerGit => TriggerGitConfig {
            repo: GitRepoRef::Project { extra: Map::new() },
            event: GitTriggerEvent::Push { branches: Vec::new(), extra: Map::new() },
            extra,
        }
        .into(),
        WorkflowNodeType::Agent => AgentBlockConfig {
            prompt: AgentPrompt::Text { text: String::new(), extra: Map::new() },
            session: AgentSessionMode::default(),
            profile_id: None,
            chain: vec![AgentChainEntry {
                agent: "claude".into(),
                // Claude's catalogue always lists `default` (probed or not); `opus` is only a fallback slug.
                model: "default".into(),
                accounts: AccountPolicy::default(),
                ..Default::default()
            }],
            autonomy_note: true,
            when_only_watch_loops_remain: AgentWatchLoopsPolicy::Finish,
            when_all_burnt: AgentWhenAllBurnt::default(),
            max_minutes: 240,
            outcomes: None,
            outputs: None,
            extra,
        }
        .into(),
        WorkflowNodeType::Code => CodeBlockConfig { source: DEFAULT_CODE.clone(), ..Default::default() }.into(),
        WorkflowNodeType::Shell => ShellBlockConfig {
            script: "echo \"Hello from $PWD\"\n".into(),
            shell: ShellKind::Bash,
            env: Vec::new(),
            timeout_minutes: None,
            extra,
        }
        .into(),
        WorkflowNodeType::Http => HttpBlockConfig {
            method: HttpMethod::Get,
            url: String::new(),
            headers: Vec::new(),
            query: Vec::new(),
            body: None,
            timeout_seconds: None,
            success_statuses: HttpSuccessStatuses::Any2xx,
            follow_redirects: true,
            extra,
        }
        .into(),
        WorkflowNodeType::If => {
            IfConfig { combine: WorkflowCombine::All, rules: vec![input_rule(RuleOperator::IsNotEmpty, None)], extra }.into()
        }
        WorkflowNodeType::Switch => SwitchConfig {
            cases: vec![SwitchCase {
                label: "Case 1".into(),
                combine: WorkflowCombine::All,
                rules: vec![input_rule(RuleOperator::Equals, Some(""))],
                extra: Map::new(),
            }],
            fallback: true,
            extra,
        }
        .into(),
        WorkflowNodeType::Merge => MergeConfig { mode: MergeMode::All, extra }.into(),
        WorkflowNodeType::Stop => StopConfig { r#as: StopAs::Success, message: None, value: None, extra }.into(),
        WorkflowNodeType::Wait => WaitConfig::Duration { minutes: 5.0, extra }.into(),
        WorkflowNodeType::Gate => GateBlockConfig {
            choices: vec![
                choice("approve", "Approve", WorkflowGateChoiceColor::Primary, WorkflowGateCommentMode::None),
                choice("reject", "Reject", WorkflowGateChoiceColor::Danger, WorkflowGateCommentMode::Optional),
            ],
            decider: WorkflowGateDecider::default(),
            ..Default::default()
        }
        .into(),
        WorkflowNodeType::Workflow => SubWorkflowConfig { workflow_id: UNSET_SUBWORKFLOW_ID.into(), ..Default::default() }.into(),
        WorkflowNodeType::Note => NoteConfig { text: String::new(), color: NoteColor::Yellow, extra }.into(),
        WorkflowNodeType::Unknown(_) => WorkflowNodeConfig::Other { r#type, config: Value::Null },
    }
}

const fn default_name_base(r#type: WorkflowNodeType) -> &'static str {
    match r#type {
        WorkflowNodeType::TriggerManual => "Manual",
        WorkflowNodeType::TriggerSchedule => "Schedule",
        WorkflowNodeType::TriggerGit => "GitEvent",
        WorkflowNodeType::Agent => "Agent",
        WorkflowNodeType::Code => "Code",
        WorkflowNodeType::Shell => "Shell",
        WorkflowNodeType::Http => "HTTP",
        WorkflowNodeType::If => "If",
        WorkflowNodeType::Switch => "Switch",
        WorkflowNodeType::Merge => "Merge",
        WorkflowNodeType::Stop => "Stop",
        WorkflowNodeType::Wait => "Wait",
        WorkflowNodeType::Gate => "Gate",
        WorkflowNodeType::Workflow => "Workflow",
        WorkflowNodeType::Note => "Note",
        WorkflowNodeType::Unknown(name) => name,
    }
}

/// "Agent", then "Agent2", "Agent3", …: the first not in `existing_names`.
pub fn default_node_name<S: AsRef<str>>(r#type: WorkflowNodeType, existing_names: impl IntoIterator<Item = S>) -> String {
    let taken: HashSet<String> = existing_names.into_iter().map(|name| name.as_ref().to_owned()).collect();
    let base = default_name_base(r#type);
    if !taken.contains(base) {
        return base.to_owned();
    }
    let mut n: u64 = 2;
    loop {
        let candidate = format!("{base}{n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}
