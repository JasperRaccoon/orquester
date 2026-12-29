//! Port of packages/api/src/workflows/guide.ts
//!
//! Automated workflows: the authoring facts: what each block receives, produces and refuses, how expressions and rules read data,
//! and short recipes. ONE source for the MCP's guides (`list_workflow_block_types`) and the editor's inspector help.
//!
//! Every sentence describes what the engine does today. The tests check only that every recipe validates and that the process
//! environment is complete; update the other facts by hand when the engine changes. Texts are plain sentences in which
//! `backticks` mark code, names and values.
use std::sync::LazyLock;

use indexmap::IndexMap;
use orq_api_3::api_pkg::saved_prompts::PROMPT_VARIABLES;
use orq_api_workflows_1::api_pkg::workflows::expressions::{EXPRESSION_FILTERS, ExpressionFilterName, ExpressionRoot};
use orq_config_3::config_pkg::{RULE_OPERATORS, RuleOperator, WorkflowLoopSessionMode, WorkflowNodeRetry, WorkflowNodeType};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::types::{WORKFLOW_LIMITS, WorkflowEdgeInput, WorkflowEdgeLoopInput, WorkflowPatchNodeInput};

/// One fact: an optional term (an argument, an operator, a field) and what it means.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowGuideItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub term: Option<String>,
    pub text: String,
}

/// A titled group of facts (e.g. a Code block's "Arguments", "Result", "Limits"). Two block types that share a section (If and
/// Switch) hold equal ones: where TS compares them by identity, compare with `==`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowGuideSection {
    pub title: String,
    pub items: Vec<WorkflowGuideItem>,
}

/// A TS template literal: the parts, one after the other.
macro_rules! text {
    ($($part:expr),+ $(,)?) => { [$($part.to_string()),+].concat() };
}
fn item(term: &str, text: impl Into<String>) -> WorkflowGuideItem {
    WorkflowGuideItem { term: Some(term.into()), text: text.into() }
}
fn fact(text: impl Into<String>) -> WorkflowGuideItem {
    WorkflowGuideItem { term: None, text: text.into() }
}
fn section(title: &str, items: Vec<WorkflowGuideItem>) -> WorkflowGuideSection {
    WorkflowGuideSection { title: title.into(), items }
}
fn mib(bytes: usize) -> String {
    format!("{} MiB", bytes / (1024 * 1024))
}
fn hours(minutes: i64) -> String {
    if minutes % 60 == 0 { format!("{} h", minutes / 60) } else { format!("{minutes} min") }
}

// Code blocks

rt::string_enum! {
    /// A key of the object a Code block's default export is called with.
    pub enum WorkflowCodeArgumentName {
        Input = "input",
        Nodes = "nodes",
        Trigger = "trigger",
        Run = "run",
        Project = "project",
        Secrets = "secrets",
        Log = "log",
        Stop = "stop",
        Require = "require",
    }
}
/// The keys of the object a Code block's default export is called with, in order (sandbox/code-host.mjs).
pub const WORKFLOW_CODE_ARGUMENT_NAMES: &[WorkflowCodeArgumentName] = WorkflowCodeArgumentName::ALL;

/// What each argument holds.
pub static WORKFLOW_CODE_ARGUMENTS: LazyLock<IndexMap<WorkflowCodeArgumentName, &'static str>> = LazyLock::new(|| {
    IndexMap::from([
        (
            WorkflowCodeArgumentName::Input,
            "The output of the block wired into this one; with several live inputs `{ [blockName]: output }`. In a workflow with no trigger, a block nothing is wired into reads the run's input (`trigger.input`: the Run now value, or a parent workflow's). Else `undefined` when none.",
        ),
        (
            WorkflowCodeArgumentName::Nodes,
            "Every block that has finished in this run, by name: `nodes.Fetch.output`, `.status`, `.error` (`{ kind, message }`).",
        ),
        (
            WorkflowCodeArgumentName::Trigger,
            "What started the run, as `{{ trigger }}` reads it: the Run now / parent workflow value is `trigger.input`.",
        ),
        (WorkflowCodeArgumentName::Run, "`{ id, startedAt, workflowId, workflowName, attempt }`; `attempt` is this block's try, from 1."),
        (
            WorkflowCodeArgumentName::Project,
            "`{ path, name, workspace, branch }` of the project the block runs in (`branch` absent when unknown).",
        ),
        (WorkflowCodeArgumentName::Secrets, "The workflow's secrets by name: `secrets.API_TOKEN`."),
        (WorkflowCodeArgumentName::Log, "`log(...values)` writes one line to this block's log, like `console.log`."),
        (WorkflowCodeArgumentName::Stop, "`stop(reason?)` ends the whole run at once as `stopped` (not failed)."),
        (
            WorkflowCodeArgumentName::Require,
            r#"`require("pkg")` loads a package installed in the project (resolved from its `package.json`)."#,
        ),
    ])
});

/// How a Code module starts: its default export with every argument destructured.
pub static WORKFLOW_CODE_SIGNATURE: LazyLock<String> = LazyLock::new(|| {
    let names: Vec<_> = WORKFLOW_CODE_ARGUMENT_NAMES.iter().map(|name| name.as_str()).collect();
    format!("export default async function ({{ {} }})", names.join(", "))
});

/// The environment every Code or Shell process starts with (sandbox/env), never the daemon's own.
pub const WORKFLOW_SANDBOX_ENV_NAMES: &[&str] =
    &["PATH", "HOME", "USER", "LANG", "TERM", "TMPDIR", "ORQUESTER_WORKFLOW_ID", "ORQUESTER_WORKFLOW_RUN_ID", "ORQUESTER_AGENT_LAUNCH"];

/// The whole environment: a plugin's preload adds NODE_OPTIONS.
static SANDBOX_ENV_TEXT: LazyLock<String> = LazyLock::new(|| {
    let names = WORKFLOW_SANDBOX_ENV_NAMES.iter().map(|&name| if name == "TERM" { "`TERM=dumb`".into() } else { format!("`{name}`") });
    format!("{} and, while an active plugin loads code into Node processes, `NODE_OPTIONS`", names.collect::<Vec<_>>().join(", "))
});

fn code_guide() -> Vec<WorkflowGuideSection> {
    vec![
        section("Arguments", WORKFLOW_CODE_ARGUMENT_NAMES.iter().map(|name| item(name.as_str(), WORKFLOW_CODE_ARGUMENTS[name])).collect()),
        section(
            "Runtime",
            vec![
                fact(
                    "Each try runs in a fresh Node process (the daemon's own Node) in the project directory. It is not a security sandbox: it has the daemon user's file and network access.",
                ),
                fact(
                    r#"The source is an ES module: top-level `await` and `import … from "node:fs"` work, but a bare `import` does not find the project's packages — use the `require` argument. There is no global `require` or `__dirname`."#,
                ),
                fact("Node's globals are there: `fetch`, `Buffer`, `URL`, `setTimeout`, `structuredClone`, `process`."),
                fact(text!["`process.env` holds only ", SANDBOX_ENV_TEXT, " — no secrets: read them from `secrets`."]),
                fact(
                    "The process exits as soon as the function settles: await all work before returning (an open timer or socket is cut off, not waited for).",
                ),
            ],
        ),
        section(
            "Result",
            vec![
                item(
                    "return",
                    "The resolved value is the block's output, through JSON: `undefined` becomes `null`, a `Date` its ISO text, `NaN` `null`. A BigInt, a cycle, a function or a symbol fails the block.",
                ),
                item(
                    "throw",
                    "A throw or a rejected promise fails the block (`exception`, with message and stack): the run takes its `error` connection, else the run fails.",
                ),
                item(
                    "stop(reason)",
                    "Not a failure: the run ends with status `stopped` and `reason` as its message; other running blocks are cancelled.",
                ),
            ],
        ),
        section(
            "Limits",
            vec![
                item(
                    "memoryMb",
                    text![
                        "The JavaScript heap limit: ",
                        WORKFLOW_LIMITS.code_memory_mb.default,
                        " MB by default, ",
                        WORKFLOW_LIMITS.code_memory_mb.min,
                        "–",
                        WORKFLOW_LIMITS.code_memory_mb.max,
                        " MB."
                    ],
                ),
                item(
                    "timeoutMinutes",
                    text![
                        WORKFLOW_LIMITS.process_timeout_minutes.default,
                        " min by default (the block's own `timeoutMinutes` when the config has none), at most ",
                        hours(WORKFLOW_LIMITS.process_timeout_minutes.max),
                        "; then SIGTERM, SIGKILL 5 s later, and the block fails with `timeout`."
                    ],
                ),
                item(
                    "size",
                    text![
                        "The output is at most ",
                        mib(WORKFLOW_LIMITS.max_output_bytes),
                        " of JSON; stdout and stderr keep ",
                        mib(WORKFLOW_LIMITS.max_log_bytes),
                        " each; the source at most ",
                        WORKFLOW_LIMITS.max_code_source_bytes / 1024,
                        " KiB."
                    ],
                ),
            ],
        ),
    ]
}

// Rules (If / Switch)

/// What each rule operator tests (rules).
pub static WORKFLOW_RULE_OPERATOR_GUIDE: LazyLock<IndexMap<RuleOperator, &'static str>> = LazyLock::new(|| {
    IndexMap::from([
        (
            RuleOperator::Equals,
            "The same text (case matters); numbers compare as numbers (`1` equals `1.0`); a boolean equals the word `true` / `false`.",
        ),
        (RuleOperator::NotEquals, "Not `equals`."),
        (RuleOperator::Contains, "The text contains `right` (case matters); a list contains an item that `equals` it."),
        (RuleOperator::NotContains, "Not `contains`."),
        (RuleOperator::StartsWith, "The text starts with `right` (case matters)."),
        (RuleOperator::EndsWith, "The text ends with `right` (case matters)."),
        (RuleOperator::Matches, r"A regular-expression search: `^v\d+`, or `/pattern/i` for flags."),
        (RuleOperator::Gt, "Greater than — both sides must be numbers or numeric text."),
        (RuleOperator::Gte, "Greater than or equal — both sides numeric."),
        (RuleOperator::Lt, "Less than — both sides numeric."),
        (RuleOperator::Lte, "Less than or equal — both sides numeric."),
        (RuleOperator::IsEmpty, "Missing, `null`, blank text, an empty list or an empty object (no `right`)."),
        (RuleOperator::IsNotEmpty, "Not `isEmpty` (no `right`)."),
        (RuleOperator::Exists, r#"The path reads any value, even `null` or `""` (no `right`)."#),
        (RuleOperator::IsTrue, "`true`, or the text `true` in any case (no `right`)."),
        (RuleOperator::IsFalse, "`false`, or the text `false` in any case (no `right`)."),
    ])
});

/// How rules read their sides and fail.
pub static WORKFLOW_RULE_GUIDE: LazyLock<Vec<WorkflowGuideItem>> = LazyLock::new(|| {
    vec![
        item(
            "left",
            "A template. Exactly one `{{ … }}` keeps the raw value (a number stays a number, a list a list); anything else is text.",
        ),
        item("right", "Always rendered to text."),
        fact(
            "A rule never throws: one that cannot be decided (a number check on text, a refused pattern) is false and the block records a warning.",
        ),
        item(
            "matches",
            "Patterns that can run forever — nested quantifiers like `(a+)+`, overlapping repeated alternations, backreferences — are refused; a pattern is at most 1000 characters and only the first 100 KB of the value is searched.",
        ),
    ]
});

fn rule_sections() -> Vec<WorkflowGuideSection> {
    vec![
        section("Rules", WORKFLOW_RULE_GUIDE.clone()),
        section("Operators", RULE_OPERATORS.iter().map(|op| item(op.as_str(), WORKFLOW_RULE_OPERATOR_GUIDE[op])).collect()),
    ]
}

// Failures and retries (every block)

/// How a block's failure travels.
pub static WORKFLOW_FAILURE_GUIDE: LazyLock<Vec<WorkflowGuideItem>> = LazyLock::new(|| {
    vec![
        item(
            "error connection",
            "A failed block takes its `error` connection; without one the run fails and the blocks still running are cancelled.",
        ),
        item(
            "input after error",
            "The failed block's output when it has one (Shell `{ stdout, stderr, exitCode }`, HTTP `{ status, headers, body }`; a Code throw has none); `nodes.<Name>.error` is `{ kind, message }`.",
        ),
        item(
            "run status",
            r#"A failure handled down an `error` connection no longer fails the run: end that branch in a Stop with `as: "failure"` to keep the run failed."#,
        ),
        item(
            "retry",
            "A block field (beside `config`): `retry: { maxTries, delaySeconds }`, 1–10 tries, 0–3600 s apart. The `error` connection is taken only after the last try.",
        ),
        item(
            "never retried",
            "`all_burnt` (every agent account out of usage), `limit_exceeded` (an output or body too large, sub-workflows nested too deep), `loop_limit` (a loop stopped at its limit) and `gate_expired`; nor a Stop block, `stop()` or a cancelled run. `no_report` is retried.",
        ),
    ]
});

// Loop edges

/// What happens when a loop edge is taken at its limit, in words (the loop-limit gate).
pub const WORKFLOW_LOOP_LIMIT_TEXT: &str = "A loop edge taken after `maxLoops` loops opens a loop-limit gate on its source for the person (a gate like any other, source `loop_limit`): `allow` raises that edge's limit by one for this run and loops; `stop`, or no decision in 7 days, fails the source with `loop_limit`, so its `error` connection runs, else the run fails.";

/// How loop edges behave: the facts of the MCP's authoring guide.
pub static WORKFLOW_LOOP_GUIDE: LazyLock<Vec<WorkflowGuideItem>> = LazyLock::new(|| {
    vec![
        item(
            "loop edge",
            text![
                "A connection with `loop: { maxLoops: ",
                WORKFLOW_LIMITS.loops.min,
                "–",
                WORKFLOW_LIMITS.loops.max,
                r#", session: "continue" | "new" }` that goes from a block's output back to an earlier block (one that runs before it through ordinary connections; not a trigger). Every other connection runs one way: a connection back without `loop` is a `cycle` error."#
            ],
        ),
        item(
            "outputs",
            "A loop edge may leave any output but `error`: an agent's outcome, a gate's choice, an If or Switch branch, or a plain `success`. That output carries the loop edge and nothing else.",
        ),
        item(
            "taking it",
            "When the source finishes on that output, its target and every block after the target (the source included) run again as a new pass; blocks of that set still running are stopped first. Blocks before the target keep their results. A loop inside the repeated part gets a fresh budget on each outer pass.",
        ),
        item("limit", WORKFLOW_LOOP_LIMIT_TEXT),
        item(
            "session",
            r#"Applies to every agent block the loop runs again. `continue` (default): a follow-up turn in that block's chat from the previous pass, headed "Workflow loop: pass N of up to M", with its prompt rendered again; `new`: a new chat whose prompt adds the previous pass's report. A chat that cannot continue starts a new one (noted on the pass). A block with `session: { kind: "continue", fromNode }` keeps continuing that block's chat."#,
        ),
        item(
            "feedback",
            "The target's next pass receives the source's feedback: an agent's report summary, or a gate decision's choice and comment (an If or Switch gives none). An agent target gets it as a feedback block; any block reads it as `{{ loop.feedback }}` (untrusted text, framed in prompts).",
        ),
        item(
            "passes",
            "`nodes.<Name>.output` is a block's latest pass; `{{ loop.pass }}` is the current block's pass, from 1. Earlier passes stay on the run (get_workflow_runs lists them with the loop counters).",
        ),
    ]
});

// Per block type

/// What each block type does beyond its catalogue entry (`WORKFLOW_BLOCK_CATALOG`), by section: `WORKFLOW_BLOCK_GUIDES[&type]`.
pub static WORKFLOW_BLOCK_GUIDES: LazyLock<IndexMap<WorkflowNodeType, Vec<WorkflowGuideSection>>> = LazyLock::new(|| {
    IndexMap::from([(WorkflowNodeType::TriggerManual, vec![section("Input", vec![fact(r#"Output `{ kind: "manual", input }`: the JSON given to Run now (`null` when none). A parent's Run workflow block starts here too, as `{ kind: "subworkflow", input, parentRunId, parentNodeId }` — read either as `trigger.input`."#), item("inputs", text!["Optional typed inputs, in form order (at most ", WORKFLOW_LIMITS.max_inputs, r#"): `{ name, type: "string" | "number" | "boolean" | "enum", values? (enum: "#, WORKFLOW_LIMITS.enum_values.min, "–", WORKFLOW_LIMITS.enum_values.max, "), required? (default false), default?, description? (≤ ", WORKFLOW_LIMITS.input_description_chars, r#" chars), multiline? (string only) }`. Run now then shows a form, and every run's input (Run now, run_workflow, a parent's Run workflow block) must be an object of these names: defaults fill absent ones; a missing required input, a wrong type, a value not among an enum's values or an unknown key refuses the run (INVALID_INPUT, every problem listed). Only "42" → 42 and "true"/"false" are coerced. Read one as `trigger.input.<name>`. Without inputs any JSON is accepted and `inputExample` prefills Run now."#])])]), (WorkflowNodeType::TriggerSchedule, vec![section("Schedule", vec![fact("`cron` is what runs, in `settings.timezone`; `preset` is how the editor shows it (a warning when they disagree). It fires only while the workflow is enabled.")])]), (WorkflowNodeType::TriggerGit, vec![section("Events", vec![fact("Polled, never a webhook, and only while the workflow is enabled. Pull-request and release text is written by others: a prompt that includes it gets the `untrusted_prompt_input` warning. At run time an agent prompt inserts such text (and HTTP responses, sub-workflow outputs and other data written by others) inside `<workflow-data-…>` tags marked as untrusted data, with `$`, `@` and `/command` mentions broken and credentials redacted; the template's own text is sent as written.")])]), (WorkflowNodeType::Agent, vec![section("Session", vec![item("new", "Runs the prompt in a new chat session, unattended with full access, until the agent ends its turn."), item("continue", r#"`session: { kind: "continue", fromNode }` sends the prompt as a follow-up turn into the session an earlier agent block (by name) created in this run — same agent, same context. It never switches agents: for another agent, use a new session and pass the text on."#), item("chain", r#"The fallback order of agents and models when usage limits hit; accounts are picked by the `accounts` policy. When every one is exhausted the block fails `all_burnt`, unless `whenAllBurnt` is `{ kind: "wait-for-reset", maxWaitHours }`."#)]), section("Output", vec![item("text", text![r#"Always a string: the agent's final message (`""` when it wrote none), cut at "#, mib(WORKFLOW_LIMITS.max_agent_text_bytes), " (then `textTruncated: true`). Templates never parse it: for values to branch on or pass on, declare `outcomes` / `outputs` (below)."]), item("outcome, outputs", "With `outcomes`/`outputs` declared: `outcome` (the id the agent reported), `summary` (its words, ≤ 2,000 characters) and `outputs` (the typed values: `{{ nodes.Review.output.outputs.pr_url }}`)."), item("failure", "A failed agent block's output holds `{ sessionId, hops }` once a session exists.")]), section("Outcomes and outputs", vec![item("outcomes", text!["`outcomes: [{ id, label?, description? }]`, ", WORKFLOW_LIMITS.outcomes.min, "–", WORKFLOW_LIMITS.outcomes.max, ", ids `^[a-z][a-z0-9_]*` and unique. Each is an output handle `outcome:<id>` (in this order) beside `error`; there is no `success` handle. The block takes the outcome the agent reported; the other outcomes' connections are dead, so no Code or Switch block is needed to branch."]), item("outputs", text!["`outputs: [{ name, type, values?, required?, description? }]`, at most ", WORKFLOW_LIMITS.max_outputs, "; `type` string, number, boolean, enum (`values`: the allowed strings) or json; `required` defaults to true. Declared alone, the handles stay `success` / `error`."]), item("report", "The prompt gets a protocol block naming the outcomes and outputs, and the agent ends its work with report_step_result { outcome, summary, outputs }. The tool refuses a wrong call with what is allowed; a later valid call replaces the earlier one."), item("no_report", "A turn that ends with no report gets one reminder turn in the same chat; still none, the block fails with error kind `no_report` (retried by `retry`, else its `error` connection)."), item("disabled, pinned", "A disabled block with outcomes passes its input on through its first outcome (never a loop edge there: a warning says so). Pinned data of a block with outcomes must include `outcome` (a declared id): it picks the handle.")]), section("Limits", vec![item("maxMinutes", text!["The working time: ", WORKFLOW_LIMITS.agent_max_minutes.default, " min by default (the block's `timeoutMinutes` wins), at most ", hours(WORKFLOW_LIMITS.agent_max_minutes.max), "."])])]), (WorkflowNodeType::Code, code_guide()), (WorkflowNodeType::Shell, vec![section("Script", vec![fact(r#"`script` runs as `bash -c` (`sh -c` with `shell: "sh"`) in the project directory. Anything it leaves running in the background is ended when it exits."#), item("env", r#"Values reach the script only through `env`: each `{ name, value }` has a template value rendered to text, read as `"$NAME"`. `{{ … }}` in `script` is refused (`shell_template`)."#), fact(text!["The environment is ", SANDBOX_ENV_TEXT, ", plus the `env` entries (which cannot replace the three `ORQUESTER_` ones)."])]), section("Result", vec![fact(text!["Output `{ stdout, stderr, exitCode }`: the last ~", mib(WORKFLOW_LIMITS.max_output_bytes / 2), " of each stream, secrets redacted; the full logs (", mib(WORKFLOW_LIMITS.max_log_bytes), " each) stay in the block's log."]), fact("Exit code 0 succeeds; any other fails the block (`exit_code`) with the output attached, so an `error` connection can read `{{ input.stderr }}` and `{{ input.exitCode }}`.")]), section("Limits", vec![item("timeoutMinutes", text![WORKFLOW_LIMITS.process_timeout_minutes.default, " min by default, at most ", hours(WORKFLOW_LIMITS.process_timeout_minutes.max), "; then SIGTERM, SIGKILL 5 s later, and the block fails with `timeout`."])])]), (WorkflowNodeType::Http, vec![section("Request", vec![fact("`method` is GET, POST, PUT, PATCH, DELETE or HEAD; `url` must render to an http(s) URL. The URL, `query` values, `headers` values and the body are templates (secrets allowed); a header value that renders with a line break fails the block."), item("body", r#"Not sent with GET or HEAD. `{ kind: "json", value }`: exactly one `{{ … }}` makes its value the body (text that is already JSON goes as is); otherwise the rendered text must parse as JSON, so embed values with `| json`. Also `{ kind: "text", value, contentType? }` and `{ kind: "form", fields }`. A matching Content-Type is set unless you set one."#)]), section("Response", vec![fact(r#"Output `{ status, headers, body }`: header names in lower case; `body` is parsed when the Content-Type is JSON (`application/json`, `…+json`), else text (`""` for HEAD)."#), item("successStatuses", r#"`"2xx"` (the default) or a list like `[200, 404]`. Another status fails the block (`http_status`) with the output attached; a connection error fails it with `network`."#)]), section("Limits", vec![item("timeoutSeconds", text![WORKFLOW_LIMITS.http_timeout_seconds.default, " s by default, at most ", WORKFLOW_LIMITS.http_timeout_seconds.max, " s. The response body is at most ", mib(WORKFLOW_LIMITS.max_http_body_bytes), " (`limit_exceeded`). Redirects are followed unless `followRedirects: false`."]), item("restart", "A GET or HEAD cut off by a daemon restart is sent again; any other method fails `interrupted`.")])]), (WorkflowNodeType::If, [vec![section("Branching", vec![fact(r#"`combine: "all"` takes `true` when every rule holds, `"any"` when one does; else `false`. Its output is its input, so the blocks after it read the same `input`."#)])], rule_sections()].concat()), (WorkflowNodeType::Switch, [vec![section("Routing", vec![fact("`cases` are tried in order; the first whose rules hold takes `case:<index>` (from 0). No match: `default` while `fallback` is true (the default), else nothing after it runs. Its output is its input.")])], rule_sections()].concat()), (WorkflowNodeType::Merge, vec![section("Joining", vec![item("all", "Runs once every incoming connection has settled and at least one delivered; a branch not taken does not hold it."), item("first", "Runs on the first arrival; the other branches still run but reach nothing through it."), fact("Output `{ [blockName]: output }` for every branch that arrived. Any block with several incoming connections already waits like `all`, and its `input` is that same object.")])]), (WorkflowNodeType::Stop, vec![section("Ending", vec![item("as", r#"`"success"` ends the run as `stopped`, `"failure"` as `failed`. Blocks still running are cancelled."#), item("value", "The run's final output: exactly one `{{ … }}` keeps its raw value, other text renders to text; empty, this block's input."), item("message", "A template: the run's message, shown in its history and notification.")])]), (WorkflowNodeType::Wait, vec![section("Waiting", vec![fact(r#"`{ kind: "duration", minutes }` (at most 7 days) or `{ kind: "until", time: "HH:MM", timezone? }` — the next such time in that zone, else the workflow's. It outlives a daemon restart and holds no concurrency slot. Output: its input."#)])]), (WorkflowNodeType::Gate, vec![section("Deciding", vec![item("choices", text![WORKFLOW_LIMITS.gate_choices.min, "–", WORKFLOW_LIMITS.gate_choices.max, r#" `{ id, label, color?, comment? }`; each is an output handle `choice:<id>` (plus `error`). `comment`: `"none"` (default), `"optional"` or `"required"` — a required one refuses a decision without a comment."#]), item("question", text!["A template (at most ", WORKFLOW_LIMITS.gate_question_chars, " characters rendered); `details` a Markdown template (at most ", WORKFLOW_LIMITS.gate_details_bytes / 1024, " KB) the decider reads first."]), item("decider", r#"`{ kind: "human" }` (default): the person decides in Orquester (push, a Needs-you row, a decision card), or with `decide_workflow_gate` from their own MCP client. `{ kind: "agent", prompt, chain, profileId?, maxMinutes? }`: a new reviewer chat (same chain, accounts and profile rules as an agent block) gets the prompt plus the question, details and choices, and must call `decide_workflow_gate` with a comment. `{ kind: "launcher", maxMinutes? }`: the chat that started the run with `run_workflow` is asked (a queued message; `run_workflow` with `wait` returns at once with the gate); a run started otherwise asks the person."#)]), section("Phases and time", vec![fact(text!["An agent or launcher decider has an agent phase of `maxMinutes` (default ", WORKFLOW_LIMITS.gate_agent_phase_default_minutes, "). It ends with a decision; anything else — the agent escalates (`escalate: true`), fails, is closed, ends its turn twice without deciding (it gets one reminder), or runs out of time — hands the gate to the person (escalated). The person may decide first in either phase; the first decision wins."]), item("timeout", r#"`{ minutes, then }` bounds the person phase only, counted from its start (at most 7 days): `then: { kind: "choice", choice }` takes that choice (`decidedBy.kind: "timeout"`), `{ kind: "fail" }` fails the block `gate_expired` (never retried). Without it the person has 7 days, then `gate_expired`. Gates survive restarts, hold no concurrency slot, and time spent waiting on them does not count toward `runTimeoutMinutes`."#), item("output", r#"`{ choice, comment?, decidedBy: { kind: "human"|"external"|"agent"|"launcher"|"timeout", label, sessionId? }, decidedAt, escalated }`. Downstream follows `choice:<id>`; the other choices' edges are dead."#), fact("A disabled gate asks nobody and takes its first choice; a pinned gate needs a `choice`. A retry asks every gate again. A test run's gate is answered by the person in the editor only (no push, no agent).")])]), (WorkflowNodeType::Workflow, vec![section("Child run", vec![item("workflowId", text!["Another workflow without validation errors — not itself, not one already running above it; nested at most ", WORKFLOW_LIMITS.max_sub_workflow_depth, " deep. Enabled or not: a workflow meant only to be called by others stays disabled (no triggers of its own)."]), item("input", "A template (exactly one `{{ … }}` keeps the raw value; empty, this block's input) that the child reads as `trigger.input` — give the child a Manual trigger. When its Manual trigger declares inputs, the value must fit them (defaults applied) or this block fails with every input problem listed."), item("output", "The child's final output: its Stop's value, else the output of its last block (in graph order) that succeeded with one. A child that ends `stopped` counts as success; failed or cancelled fails this block (`child_run_failed`)."), fact("One block starts exactly one child run: it cannot fan out over a list. No time limit unless the block's `timeoutMinutes` is set.")])]), (WorkflowNodeType::Note, vec![])])
});

// Expressions

/// One row of [`WORKFLOW_EXPRESSION_ROOT_GUIDE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct WorkflowExpressionRootGuide {
    pub root: ExpressionRoot,
    pub path: &'static str,
    pub text: &'static str,
}

/// The `{{ … }}` roots, as the guide lists them (`nodes` has three rows).
pub const WORKFLOW_EXPRESSION_ROOT_GUIDE: &[WorkflowExpressionRootGuide] = &[
    WorkflowExpressionRootGuide {
        root: ExpressionRoot::Input,
        path: "input",
        text: "The output of the block wired into this one (several live inputs: `{ [blockName]: output }`). In a workflow with no trigger, a block nothing is wired into reads the run's input (`trigger.input`). If, Switch and Wait pass their input on unchanged.",
    },
    WorkflowExpressionRootGuide {
        root: ExpressionRoot::Nodes,
        path: "nodes.<Name>.output",
        text: "Any block's output by its unique name (`nodes.FetchTickets.output.tickets`), once it has finished in this run — wired to this block or not. A block a loop ran again reads as its latest pass.",
    },
    WorkflowExpressionRootGuide {
        root: ExpressionRoot::Nodes,
        path: "nodes.<Name>.status",
        text: "`succeeded`, `failed`, `skipped` or `cancelled`.",
    },
    WorkflowExpressionRootGuide { root: ExpressionRoot::Nodes, path: "nodes.<Name>.error", text: "`{ kind, message }` of a failed block." },
    WorkflowExpressionRootGuide {
        root: ExpressionRoot::Trigger,
        path: "trigger",
        text: "What started the run: `trigger.input` (Run now or a parent workflow's value), the schedule times, the git event.",
    },
    WorkflowExpressionRootGuide {
        root: ExpressionRoot::Run,
        path: "run",
        text: "`{ id, startedAt, workflowId, workflowName, attempt }` (`attempt`: this block's try, from 1).",
    },
    WorkflowExpressionRootGuide { root: ExpressionRoot::Project, path: "project", text: "`{ path, name, workspace, branch }`." },
    WorkflowExpressionRootGuide {
        root: ExpressionRoot::Secrets,
        path: "secrets.<NAME>",
        text: "One workflow secret (never the whole set), redacted wherever it is stored.",
    },
    WorkflowExpressionRootGuide { root: ExpressionRoot::Workflow, path: "workflow", text: "`{ id, name }` of this workflow." },
    WorkflowExpressionRootGuide {
        root: ExpressionRoot::Loop,
        path: "loop.pass",
        text: "This block's pass, from 1: a loop edge running the block again starts its next pass.",
    },
    WorkflowExpressionRootGuide {
        root: ExpressionRoot::Loop,
        path: "loop.feedback",
        text: r#"On a loop's target, from its second pass: what the loop's source sent back (an agent's report summary, a gate's choice and comment). Empty otherwise: write `{{ loop.feedback | default("") }}`."#,
    },
];

/// One filter of [`WORKFLOW_EXPRESSION_FILTER_GUIDE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct WorkflowExpressionFilterGuide {
    pub usage: &'static str,
    pub text: &'static str,
}

/// What each filter does; `usage` is how it is written after `|`.
pub static WORKFLOW_EXPRESSION_FILTER_GUIDE: LazyLock<IndexMap<ExpressionFilterName, WorkflowExpressionFilterGuide>> =
    LazyLock::new(|| {
        IndexMap::from([
            (
                ExpressionFilterName::Json,
                WorkflowExpressionFilterGuide {
                    usage: "json",
                    text: "Pretty JSON text (a text gets quoted): embeds a value in a JSON body. It encodes, never parses.",
                },
            ),
            (ExpressionFilterName::Compact, WorkflowExpressionFilterGuide { usage: "compact", text: "One-line JSON text." }),
            (
                ExpressionFilterName::Default,
                WorkflowExpressionFilterGuide { usage: r#"default("x")"#, text: "`x` when the value is missing, `null` or empty text." },
            ),
            (ExpressionFilterName::Trim, WorkflowExpressionFilterGuide { usage: "trim", text: "The text without surrounding whitespace." }),
            (ExpressionFilterName::Lines, WorkflowExpressionFilterGuide { usage: "lines(5)", text: "The first n lines." }),
            (
                ExpressionFilterName::First,
                WorkflowExpressionFilterGuide { usage: "first", text: "The first item of a list (or character of a text)." },
            ),
            (
                ExpressionFilterName::Last,
                WorkflowExpressionFilterGuide { usage: "last", text: "The last item of a list (or character of a text)." },
            ),
            (
                ExpressionFilterName::Length,
                WorkflowExpressionFilterGuide { usage: "length", text: "The number of items, characters or keys." },
            ),
            (ExpressionFilterName::Upper, WorkflowExpressionFilterGuide { usage: "upper", text: "Upper case." }),
            (ExpressionFilterName::Lower, WorkflowExpressionFilterGuide { usage: "lower", text: "Lower case." }),
        ])
    });

/// The warning a path that reads nothing leaves on the block (expressions), for the example below.
const MISSING_PATH_EXAMPLE: &str = "{{ input.text.severity }} is empty: nothing at input.text.severity";

/// How templates are read and rendered.
pub static WORKFLOW_EXPRESSION_RULES: LazyLock<Vec<WorkflowGuideItem>> = LazyLock::new(|| {
    vec![
        item(
            "fields",
            "Templates: agent prompts and chat titles, Shell `env` values, the HTTP URL, query, header values and body, If/Switch rule sides, Stop `value` and `message`, Run workflow `input`. A Code source and a Shell script are not.",
        ),
        item(
            "paths",
            r#"Start at a root and walk `.name`, `[0]` (a list item) or `["key with spaces"]`; `.length` reads a list's length (use `| length` otherwise)."#,
        ),
        item("text", "A value that is not text is inserted as pretty JSON."),
        item(
            "raw value",
            "Exactly one `{{ … }}` (spaces around allowed) keeps the raw value in a rule's left side, a Stop `value`, a Run workflow `input` and an HTTP JSON body; a number stays a number.",
        ),
        item(
            "missing",
            text!["A path that reads nothing inserts nothing, and the block records a warning like `", MISSING_PATH_EXAMPLE, "`."],
        ),
        item(
            "no parsing",
            "Templates never parse JSON text: an agent's `text` is a string, so `{{ input.text.severity }}` reads nothing. Declare the agent block's `outputs` (and `outcomes` to branch) and read `{{ input.outputs.severity }}` / `{{ nodes.Triage.output.outcome }}`; `| json` only encodes.",
        ),
        item("escape", r"Write `\{{` for a literal `{{`."),
    ]
});

/// Where a secret may be used.
pub static WORKFLOW_SECRETS_GUIDE: LazyLock<Vec<WorkflowGuideItem>> = LazyLock::new(|| {
    vec![
        item(
            "where",
            r#"`{{ secrets.NAME }}` works in any template field — an HTTP header value, URL or query; a Shell `env` value (the script reads `"$NAME"`) — and `secrets.NAME` in Code."#,
        ),
        item(
            "agent prompts",
            "In an agent prompt a secret is allowed, with a `secret_in_prompt` warning, but its value lands in the agent's transcript: do the authenticated call in HTTP, Code or Shell and hand the agent the result.",
        ),
        item("redaction", "Stored outputs, logs and events show `«secret:NAME»` instead of a value; so does a chat title."),
    ]
});

fn table_cell(text: &str) -> String {
    text.replace('|', r"\|")
}
fn bullets(items: &[WorkflowGuideItem]) -> String {
    items.iter().map(|item| format!("- {}", item.text)).collect::<Vec<_>>().join("\n")
}

/// The `{{ … }}` / `{variable}` guide, markdown (the MCP's block-types answer).
pub static WORKFLOW_EXPRESSION_GUIDE: LazyLock<String> = LazyLock::new(|| {
    let rows: Vec<_> = WORKFLOW_EXPRESSION_ROOT_GUIDE.iter().map(|row| format!("| `{}` | {} |", row.path, table_cell(row.text))).collect();
    let filters: Vec<_> = EXPRESSION_FILTERS
        .iter()
        .map(|name| &WORKFLOW_EXPRESSION_FILTER_GUIDE[name])
        .map(|filter| format!("| `{}` | {} |", table_cell(filter.usage), table_cell(filter.text)))
        .collect();
    let variables: Vec<_> = PROMPT_VARIABLES.iter().map(|spec| format!("`{{{}}}`", spec.name)).collect();
    text![
        "# Expressions

Template fields read the run's data with `{{ path | filter }}`.

## Paths

| Root | What it holds |
|---|---|
",
        rows.join("\n"),
        "

",
        bullets(&WORKFLOW_EXPRESSION_RULES),
        "

## Filters

| Filter | Result |
|---|---|
",
        filters.join("\n"),
        "

Filters chain left to right: `{{ nodes.Review.output.text | lines(5) | trim }}`.

## Prompt variables

Agent prompts also take the saved-prompt variables, in single braces, rendered when the block runs:
",
        variables.join(", "),
        r#" (`{time}` in the workflow's time zone). `{{ … }}`
renders first, and text it inserts is never read as a variable. `{{name}}` with a variable's name is the literal `{name}`.

## Shell blocks

A shell script never contains `{{ … }}`: map values to environment variables in the block's
`env` list (`TICKETS = {{ nodes.Fetch.output.tickets | compact }}`) and read `"$TICKETS"` in the
script. Text from a git event (branch names, PR titles) is attacker-controlled — it must never
become script text.

## Secrets

"#,
        bullets(&WORKFLOW_SECRETS_GUIDE),
        "
"
    ]
});

// Recipes

/// A short, complete pattern: create_workflow's `nodes` and `edges` (blocks by name) and why it is built so.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorkflowRecipe {
    pub id: &'static str,
    pub title: &'static str,
    /// Sentences: what the pattern shows and the pitfalls it avoids.
    pub notes: Vec<String>,
    pub nodes: Vec<WorkflowPatchNodeInput>,
    pub edges: Vec<WorkflowEdgeInput>,
}

fn node(r#type: WorkflowNodeType, name: &str, config: Option<Value>) -> WorkflowPatchNodeInput {
    WorkflowPatchNodeInput { name: Some(name.into()), config, ..WorkflowPatchNodeInput::new(r#type) }
}
fn edge(source: &str, target: &str) -> WorkflowEdgeInput {
    WorkflowEdgeInput { id: None, source: source.into(), source_handle: None, target: target.into(), r#loop: None }
}
fn edge_on(source: &str, source_handle: &str, target: &str) -> WorkflowEdgeInput {
    WorkflowEdgeInput { source_handle: Some(source_handle.into()), ..edge(source, target) }
}
fn claude() -> Value {
    json!([{ "agent": "claude", "model": "default" }])
}
const SLACK_URL: &str = "https://hooks.slack.com/services/{{ secrets.SLACK_PATH }}";

const CLOSE_EACH_SOURCE: &str = r#"export default async function ({ input, secrets, log }) {
  const results = [];
  for (const issue of input.body.issues) {
    const res = await fetch(`https://api.example.com/issues/${issue.id}/close`, { method: "POST", headers: { Authorization: `Bearer ${secrets.API_TOKEN}` } });
    results.push({ id: issue.id, ok: res.ok });
  }
  log(`${results.filter((r) => r.ok).length}/${results.length} closed`);
  return { results, failed: results.filter((r) => !r.ok).length };
}
"#;

const ANNOUNCE_SOURCE: &str = r#"export default async function ({ nodes, secrets }) {
  const tag = nodes.LatestRelease.output.body.tag_name;
  const res = await fetch(secrets.SLACK_WEBHOOK_URL, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ text: `Published ${tag}` }) });
  if (!res.ok) throw new Error(`Slack: HTTP ${res.status}`);
  return { announced: tag };
}
"#;

pub static WORKFLOW_RECIPES: LazyLock<Vec<WorkflowRecipe>> = LazyLock::new(|| {
    vec![WorkflowRecipe { id: "chain-agents", title: "Chain two agents", notes: vec!["`{{ input.text }}` is the reply of the block wired just before; `{{ nodes.Plan.output.text }}` reads any earlier block by name, however far back.".into(), r#"Each agent block starts a new session with its own `chain`, so a later step can use another agent or model. `session: { kind: "continue", fromNode: "Plan" }` only adds a turn to Plan's own session (same agent): use it to keep one agent's context, never to switch agents."#.into()], nodes: vec![node(WorkflowNodeType::TriggerManual, "Start", Some(json!({ "inputExample": r#"{ "task": "Add a --json flag to the CLI" }"# }))), node(WorkflowNodeType::Agent, "Plan", Some(json!({ "prompt": { "kind": "text", "text": "Write a short implementation plan for: {{ trigger.input.task }}. Change no files." }, "chain": claude() }))), node(WorkflowNodeType::Agent, "Implement", Some(json!({ "prompt": { "kind": "text", "text": "Implement this plan in {project}. Reply with a one-line summary.\n{{ input.text }}" }, "chain": claude() }))), node(WorkflowNodeType::Agent, "Review", Some(json!({ "prompt": { "kind": "text", "text": "Review the uncommitted changes against the plan.\nPlan:\n{{ nodes.Plan.output.text }}\nSummary: {{ input.text }}" }, "chain": claude() })))], edges: vec![edge("Start", "Plan"), edge("Plan", "Implement"), edge("Implement", "Review")] }, WorkflowRecipe { id: "agent-outcomes", title: "Agent reports an outcome and typed outputs; each outcome has its own connection", notes: vec!["`outcomes` turn the block's handles into `outcome:high` and `outcome:low` (plus `error`): the run follows the one the agent reported with report_step_result, and the other connection is dead. No Code or If block is needed to branch.".into(), "`outputs` are typed values the agent reports beside its outcome: `{{ input.outputs.summary_line }}` in the next block, `{{ nodes.Triage.output.outputs.summary_line }}` anywhere later; `{{ nodes.Triage.output.summary }}` is the report's own summary.".into(), text!["An agent's `text` stays a string that templates cannot parse: `{{ input.text.severity }}` inserts nothing and records the warning `", MISSING_PATH_EXAMPLE, "`."], "A turn that ends without a report gets one reminder; still none, the block fails `no_report`.".into()], nodes: vec![node(WorkflowNodeType::TriggerManual, "Start", None), node(WorkflowNodeType::Agent, "Triage", Some(json!({ "prompt": { "kind": "text", "text": "Classify the newest error in logs/app.log." }, "chain": claude(), "outcomes": [{ "id": "high", "label": "Urgent", "description": "Users are affected now." }, { "id": "low", "label": "Can wait", "description": "Nobody is blocked." }], "outputs": [{ "name": "summary_line", "type": "string", "description": "The error in one line." }] }))), node(WorkflowNodeType::Http, "Page", Some(json!({ "method": "POST", "url": SLACK_URL, "body": { "kind": "json", "value": r#"{ "text": {{ input.outputs.summary_line | json }} }"# } }))), node(WorkflowNodeType::Stop, "Calm", Some(json!({ "as": "success", "message": "Low severity: {{ nodes.Triage.output.outputs.summary_line }}" })))], edges: vec![edge("Start", "Triage"), edge_on("Triage", "outcome:high", "Page"), edge_on("Triage", "outcome:low", "Calm")] }, WorkflowRecipe { id: "switch-route", title: "Route by a value with Switch", notes: vec!["Cases are tried in order; the first that holds takes `case:<index>`; no match takes `default` (`fallback: true`).".into(), r#"Run it with input `{ "type": "bug", "title": "…" }`: the rules read `{{ trigger.input.type }}`."#.into()], nodes: vec![node(WorkflowNodeType::TriggerManual, "Start", Some(json!({ "inputExample": r#"{ "type": "bug", "title": "Crash on empty config" }"# }))), node(WorkflowNodeType::Switch, "Route", Some(json!({ "cases": [{ "label": "Bug", "combine": "all", "rules": [{ "left": "{{ trigger.input.type }}", "op": "equals", "right": "bug" }] }, { "label": "Feature", "combine": "all", "rules": [{ "left": "{{ trigger.input.type }}", "op": "equals", "right": "feature" }] }], "fallback": true }))), node(WorkflowNodeType::Agent, "FixBug", Some(json!({ "prompt": { "kind": "text", "text": "Fix this bug in {project}: {{ trigger.input.title }}" }, "chain": claude() }))), node(WorkflowNodeType::Agent, "PlanFeature", Some(json!({ "prompt": { "kind": "text", "text": "Write a plan, no code, for: {{ trigger.input.title }}" }, "chain": claude() }))), node(WorkflowNodeType::Stop, "Unknown", Some(json!({ "as": "failure", "message": "Unknown type: {{ trigger.input.type }}" })))], edges: vec![edge("Start", "Route"), edge_on("Route", "case:0", "FixBug"), edge_on("Route", "case:1", "PlanFeature"), edge_on("Route", "default", "Unknown")] }, WorkflowRecipe { id: "handle-failure", title: "Retry, then handle the failure", notes: vec!["`retry` is a block field, not config: the `error` connection is taken only after the last try. `all_burnt`, `limit_exceeded`, `loop_limit` and `gate_expired` are never retried.".into(), "After `error`, `input` is the failed block's output (Shell `{ stdout, stderr, exitCode }`, e.g. `{{ input.stderr | lines(20) }}`) and `{{ nodes.Deploy.error.message }}` says why.".into(), r#"A handled failure no longer fails the run: the Stop with `as: "failure"` keeps it failed (and notified)."#.into()], nodes: vec![node(WorkflowNodeType::TriggerSchedule, "Nightly", Some(json!({ "preset": { "kind": "daily", "time": "02:00" }, "cron": "0 2 * * *" }))), WorkflowPatchNodeInput { retry: Some(WorkflowNodeRetry { max_tries: 3, delay_seconds: 60.0, ..Default::default() }), ..node(WorkflowNodeType::Shell, "Deploy", Some(json!({ "script": r#"./scripts/deploy.sh "$TARGET""#, "env": [{ "name": "TARGET", "value": "staging" }] }))) }, node(WorkflowNodeType::Http, "Alert", Some(json!({ "method": "POST", "url": SLACK_URL, "body": { "kind": "json", "value": r#"{ "text": {{ nodes.Deploy.error.message | json }} }"# } }))), node(WorkflowNodeType::Stop, "Failed", Some(json!({ "as": "failure", "message": "Deploy failed: {{ nodes.Deploy.error.message }}" })))], edges: vec![edge("Nightly", "Deploy"), edge_on("Deploy", "error", "Alert"), edge("Alert", "Failed")] }, WorkflowRecipe { id: "each-item", title: "Process a list of items", notes: vec!["There is no for-each block, and a loop edge repeats steps until a check passes, never once per item. Iterate inside one block: a Code block's `for … of` (as here; `Promise.all` for parallel calls), or one agent given the whole list (`{{ input.body.issues | json }}`).".into(), "A Run workflow block starts exactly one child run, so it cannot fan out per item.".into()], nodes: vec![node(WorkflowNodeType::TriggerManual, "Start", None), node(WorkflowNodeType::Http, "ListOpen", Some(json!({ "method": "GET", "url": "https://api.example.com/issues?state=open", "headers": [{ "name": "Authorization", "value": "Bearer {{ secrets.API_TOKEN }}" }] }))), node(WorkflowNodeType::Code, "CloseEach", Some(json!({ "source": CLOSE_EACH_SOURCE })))], edges: vec![edge("Start", "ListOpen"), edge("ListOpen", "CloseEach")] }, WorkflowRecipe { id: "loop-until-approved", title: "Fix, review, loop back on requested changes, then a person approves the merge", notes: vec![r#"Review's `outcomes` replace its `success` handle. `outcome:changes_requested` carries only the loop edge back to Fix: Fix and Review run again, Fix in its previous chat (`session: "continue"`) with Review's summary as feedback; a fourth request opens the loop-limit gate."#.into(), "`outcome:approved` reaches the Approve gate: the person picks `choice:approve` (Merge) or `choice:reject` (the run fails with the comment).".into()], nodes: vec![node(WorkflowNodeType::TriggerManual, "Start", Some(json!({ "inputExample": r#"{ "task": "Add a --json flag to the CLI" }"# }))), node(WorkflowNodeType::Agent, "Fix", Some(json!({ "prompt": { "kind": "text", "text": "Implement in {project}: {{ trigger.input.task }}. Commit on a new branch; do not merge." }, "chain": claude() }))), node(WorkflowNodeType::Agent, "Review", Some(json!({ "prompt": { "kind": "text", "text": "Review the branch Fix committed for: {{ trigger.input.task }}. Approve it, or request changes and say which." }, "chain": claude(), "outcomes": [{ "id": "approved", "label": "Approved" }, { "id": "changes_requested", "label": "Changes requested", "description": "Something must change first; the summary says what." }] }))), node(WorkflowNodeType::Gate, "Approve", Some(json!({ "question": "Merge the fix for: {{ trigger.input.task }}?", "details": "{{ nodes.Review.output.summary }}", "choices": [{ "id": "approve", "label": "Approve" }, { "id": "reject", "label": "Reject", "comment": "optional" }] }))), node(WorkflowNodeType::Agent, "Merge", Some(json!({ "prompt": { "kind": "text", "text": "Merge the branch Fix committed into the branch it started from." }, "chain": claude() }))), node(WorkflowNodeType::Stop, "Rejected", Some(json!({ "as": "failure", "message": r#"Rejected: {{ nodes.Approve.output.comment | default("no comment") }}"# })))], edges: vec![edge("Start", "Fix"), edge("Fix", "Review"), WorkflowEdgeInput { r#loop: Some(WorkflowEdgeLoopInput { max_loops: 3, session: Some(WorkflowLoopSessionMode::Continue) }), ..edge_on("Review", "outcome:changes_requested", "Fix") }, edge_on("Review", "outcome:approved", "Approve"), edge_on("Approve", "choice:approve", "Merge"), edge_on("Approve", "choice:reject", "Rejected")] }, WorkflowRecipe { id: "secrets", title: "Pass secrets", notes: vec![r#"HTTP: a header value (or the URL). Shell: only through `env` — the script reads `"$NPM_TOKEN"`. Code: `secrets.NAME`."#.into(), "Never in an agent prompt: the value would land in its transcript.".into()], nodes: vec![node(WorkflowNodeType::TriggerManual, "Start", None), node(WorkflowNodeType::Http, "LatestRelease", Some(json!({ "method": "GET", "url": "https://api.github.com/repos/acme/api/releases/latest", "headers": [{ "name": "Authorization", "value": "Bearer {{ secrets.GITHUB_TOKEN }}" }] }))), node(WorkflowNodeType::Shell, "Publish", Some(json!({ "script": r#"./scripts/publish.sh "$VERSION""#, "env": [{ "name": "NPM_TOKEN", "value": "{{ secrets.NPM_TOKEN }}" }, { "name": "VERSION", "value": "{{ input.body.tag_name }}" }] }))), node(WorkflowNodeType::Code, "Announce", Some(json!({ "source": ANNOUNCE_SOURCE })))], edges: vec![edge("Start", "LatestRelease"), edge("LatestRelease", "Publish"), edge("Publish", "Announce")] }]
});

// Markdown renderers (the MCP; the editor renders the structures itself)

/// Sections as markdown bullets: `- Title — term: text …`.
pub fn render_workflow_guide_sections(sections: &[WorkflowGuideSection]) -> String {
    sections
        .iter()
        .map(|section| {
            let items: Vec<_> = section
                .items
                .iter()
                .map(|item| match &item.term {
                    Some(term) => format!("`{term}`: {}", item.text),
                    None => item.text.clone(),
                })
                .collect();
            format!("- {} — {}", section.title, items.join(" "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One recipe: its notes (and a client's own, e.g. the MCP's tool hints; none: `&[]`), then its nodes and edges as one line of JSON.
pub fn render_workflow_recipe(recipe: &WorkflowRecipe, extra_notes: &[&str]) -> String {
    #[derive(Serialize)]
    struct Graph<'a> {
        nodes: &'a [WorkflowPatchNodeInput],
        edges: &'a [WorkflowEdgeInput],
    }
    let notes: Vec<_> = recipe.notes.iter().map(String::as_str).chain(extra_notes.iter().copied()).collect();
    let graph = rt::json::stringify(&Graph { nodes: &recipe.nodes, edges: &recipe.edges });
    format!("### {}\n\n{}\n\n{graph}\n", recipe.title, notes.join(" "))
}
