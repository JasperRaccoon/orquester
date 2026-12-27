//! Port of packages/api/src/workflows/templates.test.ts
use std::cell::RefCell;
use std::rc::Rc;

use rt::date::Date;
use rt::json::{Value, parse, stringify, to_value};
use rt::testing::temp_dir;
use serde_json::json;

use orq_api_workflows_3::api_pkg::workflows::testing::sequential_ids;

use super::*;

fn env() -> PatchEnvironment {
    let ids = RefCell::new(sequential_ids("id"));
    PatchEnvironment::at(move || ids.borrow_mut()(), Date::parse("2026-09-28T10:00:00Z"))
}

fn build(id: WorkflowTemplateId) -> Workflow {
    let request = build_template(id, &BuildTemplateOptions { project_path: "/w/ws/app".into(), timezone: "Europe/Madrid".into() });
    create_workflow_from_request(&to_value(&request), &env()).unwrap()
}

fn agent(id: &str, enabled: Option<bool>, status: &str, models: &[&str]) -> WorkflowCatalogAgentSource {
    WorkflowCatalogAgentSource {
        id: id.into(),
        enabled,
        status: Some(status.into()),
        models: Some(models.iter().map(|&slug| slug.into()).collect()),
    }
}

/// every template starts disabled in the selected project and timezone
#[test]
fn every_template_starts_disabled() {
    for id in [WorkflowTemplateId::NightlyAgent, WorkflowTemplateId::JiraFixer, WorkflowTemplateId::ReleaseReviewer] {
        let workflow = build(id);
        assert!(!workflow.enabled, "{id}");
        assert_eq!(workflow.settings.timezone, "Europe/Madrid");
        assert_eq!(to_value(&workflow.project), json!({ "kind": "existing", "projectPath": "/w/ws/app" }));
    }
}

/// every template validates with zero errors against catalogues shaped like a live host's and a pending one's
#[test]
fn every_template_validates_with_zero_errors() {
    let catalogs = [
        // A probed host: Claude lists `opus[1m]`, not `opus`; Codex keeps gpt-5.5 as a legacy model.
        (
            "live",
            to_workflow_agent_catalog(&[
                agent(
                    "claude",
                    Some(true),
                    "ready",
                    &["default", "opus[1m]", "claude-fable-5[1m]", "claude-fable-5-1[1m]", "sonnet", "haiku"],
                ),
                agent("codex", Some(true), "ready", &["gpt-6-astra", "gpt-6-sol", "gpt-5.6-sol", "gpt-5.5"]),
                agent("opencode", Some(true), "ready", &["opencode/big-pickle"]),
                agent("grok", Some(true), "error", &["grok-4.6"]),
            ]),
        ),
        // Claude's pre-probe fallback list.
        (
            "fallback",
            to_workflow_agent_catalog(&[
                agent("claude", Some(true), "ready", &["default", "opus", "sonnet", "haiku", "fable"]),
                agent("codex", Some(true), "unknown", &["gpt-5.5"]),
            ]),
        ),
    ];
    for (label, catalog) in catalogs {
        let catalog = Rc::new(catalog);
        for template in WORKFLOW_TEMPLATES {
            let workflow = build(template.id);
            let result = validate_workflow(
                &to_value(&workflow),
                &ValidateWorkflowOptions {
                    catalog: Some(catalog.clone()),
                    secret_names: Some(["JIRA_BASE_URL", "JIRA_EMAIL", "JIRA_TOKEN"].map(str::to_owned).into()),
                    saved_prompt_ids: Some(Vec::new()),
                    known_workflow_ids: Some(vec![workflow.id.clone()]),
                    ..Default::default()
                },
            );
            let errors: Vec<_> = result.problems.iter().filter(|problem| problem.severity == WorkflowProblemSeverity::Error).collect();
            assert!(errors.is_empty(), "{label}: {}: {errors:?}", template.id);
        }
    }
}

/// a fresh agent block's default chain validates against a live Claude catalogue
#[test]
fn a_fresh_agent_blocks_default_chain_validates() {
    let catalog = to_workflow_agent_catalog(&[agent("claude", None, "ready", &["default", "opus[1m]", "sonnet"])]);
    let workflow = create_workflow_from_request(
        &json!({
            "name": "W",
            "project": { "kind": "existing", "projectPath": "/w/ws/app" },
            "nodes": [
                { "type": "trigger.manual" },
                { "type": "agent", "name": "A", "config": { "prompt": { "kind": "text", "text": "Go" } } },
            ],
            "edges": [],
        }),
        &env(),
    )
    .unwrap();
    let options = ValidateWorkflowOptions { catalog: Some(Rc::new(catalog)), ..Default::default() };
    let result = validate_workflow(&to_value(&workflow), &options);
    assert!(result.workflow.is_some());
    assert!(!result.problems.iter().any(|problem| problem.code == "unknown_model"), "{:?}", result.problems);
}

// The Jira template's code runs

/// Runs a Code block of the Jira template in Node: `scenario` is an async body with the block as `run`, the secrets as `secrets`
/// and a stub-able `fetch`; what it returns, as JSON.
fn run_block(name: &str, scenario: &str) -> Value {
    let workflow = build(WorkflowTemplateId::JiraFixer);
    let source = &find_workflow_node(&workflow, name).unwrap().config_of::<CodeBlockConfig>().unwrap().source;
    let dir = temp_dir("wf-template-");
    dir.write("block.mjs", source);
    let secrets = json!({ "JIRA_BASE_URL": "https://acme.atlassian.net/", "JIRA_EMAIL": "me@acme.test", "JIRA_TOKEN": "tok" });
    let runner = dir.write(
        "runner.mjs",
        format!(
            "import run from './block.mjs';\nconst secrets = {};\nconst out = await (async () => {{{scenario}}})();\nprocess.stdout.write(JSON.stringify(out));\n",
            stringify(&secrets)
        ),
    );
    let output = rt::process::exec_file_sync(&rt::process::node_path(), &[&runner], rt::process::SpawnSyncOptions::default());
    parse(&output.unwrap()).unwrap()
}

/// FetchTickets searches, flattens descriptions, and stops when there is nothing
#[test]
fn fetch_tickets_searches_and_stops_when_there_is_nothing() {
    let out = run_block(
        "FetchTickets",
        r#"
        const calls = [];
        let issues = [{
          key: "PROJ-1",
          fields: {
            summary: "Crash",
            issuetype: { name: "Bug" },
            priority: { name: "High" },
            description: { type: "doc", content: [{ type: "paragraph", content: [{ type: "text", text: "It breaks" }] }] }
          }
        }];
        globalThis.fetch = async (url, init) => {
          calls.push({ url, init });
          return new Response(JSON.stringify({ issues }), { status: 200 });
        };
        const stopped = Symbol("stopped");
        const args = { secrets, log: () => {}, stop: () => stopped };
        const result = await run(args);
        issues = [];
        const second = await run(args);
        return { result, url: calls[0].url, authorization: calls[0].init.headers.Authorization, stopped: second === stopped };
        "#,
    );
    assert_eq!(
        out["result"],
        json!({
            "tickets": [
                { "key": "PROJ-1", "url": "https://acme.atlassian.net/browse/PROJ-1", "summary": "Crash", "type": "Bug", "priority": "High", "description": "It breaks" },
            ],
        })
    );
    assert_eq!(out["url"], "https://acme.atlassian.net/rest/api/3/search/jql");
    assert_eq!(out["authorization"], format!("Basic {}", rt::base64::encode("me@acme.test:tok")));
    assert_eq!(out["stopped"], true);
}

/// MarkDone transitions what the agent fixed
#[test]
fn mark_done_transitions_what_the_agent_fixed() {
    let out = run_block(
        "MarkDone",
        r#"
        const posted = [];
        globalThis.fetch = async (url, init) => {
          if (init?.method === "POST") {
            posted.push(`${url} ${String(init.body)}`);
            return new Response(null, { status: 204 });
          }
          const transitions = url.includes("PROJ-2") ? [{ id: "1", name: "In Progress" }] : [{ id: "31", name: "Done" }];
          return new Response(JSON.stringify({ transitions }), { status: 200 });
        };
        const nodes = (text) => ({ FixTickets: { output: { text } } });
        const text = 'Here you go:\n{"fixed": ["PROJ-1", "PROJ-2"], "skipped": [{"key": "PROJ-3", "reason": "unclear"}]}';
        const outcome = await run({ nodes: nodes(text), secrets, log: () => {} });
        const posts = [...posted];
        const rejected = await run({ nodes: nodes("no json"), secrets, log: () => {} }).then(() => null, (error) => String(error));
        return { outcome, posted: posts, rejected };
        "#,
    );
    assert_eq!(out["outcome"]["moved"], json!(["PROJ-1"]));
    let failed: Vec<&Value> = out["outcome"]["failed"].as_array().unwrap().iter().map(|entry| &entry["key"]).collect();
    assert_eq!(failed, ["PROJ-2"]);
    assert_eq!(out["outcome"]["skipped"], json!([{ "key": "PROJ-3", "reason": "unclear" }]));
    assert_eq!(out["posted"], json!([r#"https://acme.atlassian.net/rest/api/3/issue/PROJ-1/transitions {"transition":{"id":"31"}}"#]));
    let rejected = out["rejected"].as_str().unwrap();
    assert!(rejected.contains("no JSON object"), "{rejected}");
}
