//! Port of apps/daemon/src/mcp/tools/workflows-guide.ts
//!
//! The authoring guide `list_workflow_block_types` returns beside the block catalogue and the expression guide: the rules an agent
//! needs to build a workflow that validates and runs, each block's contract, recipes and one worked example end to end. Tool
//! descriptions are capped at 400 characters (`server_test.rs`), so the teaching lives here. The facts about blocks, failures and
//! recipes come from `api_pkg/workflows/guide.rs`, which the editor's help reads too; only the MCP's own instructions
//! (tools, ops, revisions) are written here.
use orq_api_5::api_pkg::{
    WORKFLOW_BLOCK_CATALOG, WORKFLOW_BLOCK_GUIDES, WORKFLOW_CODE_SIGNATURE, WORKFLOW_FAILURE_GUIDE, WORKFLOW_LOOP_GUIDE, WORKFLOW_RECIPES,
    WorkflowGuideItem, WorkflowGuideSection, render_workflow_guide_sections, render_workflow_recipe,
};
use orq_config_3::config_pkg::{WORKFLOW_NODE_TYPES, WorkflowNodeType};
use serde_json::{Value, json};
use std::sync::LazyLock;

/// The worked example's create_workflow arguments (a Jira fixer).
fn jira_fixer_example() -> Value {
    json!({
        "name": "Jira fixer",
        "description": "Every 15 minutes: new Jira tickets → Claude fixes them → the tickets move to Done.",
        "project": {
            "kind": "existing",
            "project": "acme/api"
        },
        "nodes": [
            {
                "type": "trigger.schedule",
                "name": "Every15Min",
                "config": {
                    "preset": {
                        "kind": "minutes",
                        "every": 15
                    },
                    "cron": "*/15 * * * *"
                }
            },
            {
                "type": "code",
                "name": "FetchTickets",
                "config": {
                    "source": "export default async function ({ secrets, log }) {\n  const res = await fetch(`${secrets.JIRA_BASE_URL}/rest/api/3/search/jql`, { method: \"POST\", headers: { Authorization: `Basic ${secrets.JIRA_AUTH}`, \"Content-Type\": \"application/json\" }, body: JSON.stringify({ jql: \"labels = orquester-fix AND status = \\\"To Do\\\"\", fields: [\"summary\", \"description\"] }) });\n  if (!res.ok) throw new Error(`Jira: HTTP ${res.status}`);\n  const tickets = ((await res.json()).issues ?? []).map((i) => ({ key: i.key, summary: i.fields.summary }));\n  log(`${tickets.length} ticket(s)`);\n  return { tickets };\n}\n"
                }
            },
            {
                "type": "if",
                "name": "HasTickets",
                "config": {
                    "combine": "all",
                    "rules": [
                        {
                            "left": "{{ nodes.FetchTickets.output.tickets | length }}",
                            "op": "gt",
                            "right": "0"
                        }
                    ]
                }
            },
            {
                "type": "stop",
                "name": "NothingToDo",
                "config": {
                    "as": "success",
                    "message": "No new tickets"
                }
            },
            {
                "type": "agent",
                "name": "FixTickets",
                "config": {
                    "prompt": {
                        "kind": "text",
                        "text": "Fix these Jira tickets in {project} on {branch}, one commit per ticket (\"KEY: …\"). Do not push.\n{{ nodes.FetchTickets.output.tickets | json }}"
                    },
                    "chain": [
                        {
                            "agent": "claude",
                            "model": "default"
                        }
                    ],
                    "outputs": [
                        {
                            "name": "fixed",
                            "type": "json",
                            "description": "The keys of the tickets you fixed, e.g. [\"KEY-1\"]."
                        }
                    ]
                }
            },
            {
                "type": "code",
                "name": "MarkDone",
                "config": {
                    "source": "export default async function ({ nodes, secrets }) {\n  const fixed = nodes.FixTickets.output.outputs.fixed ?? [];\n  for (const key of fixed) {\n    await fetch(`${secrets.JIRA_BASE_URL}/rest/api/3/issue/${key}/transitions`, { method: \"POST\", headers: { Authorization: `Basic ${secrets.JIRA_AUTH}`, \"Content-Type\": \"application/json\" }, body: JSON.stringify({ transition: { id: secrets.JIRA_DONE_ID } }) });\n  }\n  return { moved: fixed };\n}\n"
                }
            }
        ],
        "edges": [
            {
                "source": "Every15Min",
                "target": "FetchTickets"
            },
            {
                "source": "FetchTickets",
                "target": "HasTickets"
            },
            {
                "source": "HasTickets",
                "sourceHandle": "true",
                "target": "FixTickets"
            },
            {
                "source": "HasTickets",
                "sourceHandle": "false",
                "target": "NothingToDo"
            },
            {
                "source": "FixTickets",
                "target": "MarkDone"
            }
        ]
    })
}

/// The follow-up edit of the worked example: update_workflow ops (revision from the create's answer).
fn jira_fixer_edit_ops() -> Value {
    json!([
        {
            "op": "add_node",
            "node": {
                "type": "http",
                "name": "NotifySlack",
                "config": {
                    "method": "POST",
                    "url": "https://hooks.slack.com/services/{{ secrets.SLACK_PATH }}",
                    "body": {
                        "kind": "json",
                        "value": "{ \"text\": {{ nodes.MarkDone.output.moved | compact | json }} }"
                    }
                }
            }
        },
        {
            "op": "connect",
            "source": "MarkDone",
            "target": "NotifySlack"
        },
        {
            "op": "add_node",
            "node": {
                "type": "stop",
                "name": "Failed",
                "config": {
                    "as": "failure",
                    "message": "The Jira fixer failed"
                }
            }
        },
        {
            "op": "connect",
            "source": "FixTickets",
            "sourceHandle": "error",
            "target": "Failed"
        },
        {
            "op": "rename_node",
            "node": "NothingToDo",
            "to": "NoTickets"
        },
        {
            "op": "update_node",
            "node": "Every15Min",
            "set": {
                "config": {
                    "preset": {
                        "kind": "hours",
                        "every": 1,
                        "atMinute": 0
                    },
                    "cron": "0 * * * *"
                }
            }
        }
    ])
}

/// Each block type's contract, one markdown bullet list per type (notes have none). A section shared by several types (If and Switch
/// compare rules alike) is written out once and referred to after that.
fn block_contracts() -> String {
    let mut first_seen_in: Vec<(&WorkflowGuideSection, WorkflowNodeType)> = Vec::new();
    let mut types = Vec::new();
    for &node_type in WORKFLOW_NODE_TYPES {
        let Some(sections) = WORKFLOW_BLOCK_GUIDES.get(&node_type).filter(|sections| !sections.is_empty()) else { continue };
        let mut lines = Vec::new();
        for section in sections {
            if let Some((_, seen)) = first_seen_in.iter().find(|(known, _)| *known == section) {
                lines.push(format!("- {} — as for {}.", section.title, seen.as_str()));
                continue;
            }
            first_seen_in.push((section, node_type));
            lines.push(render_workflow_guide_sections(std::slice::from_ref(section)));
        }
        let title = WORKFLOW_BLOCK_CATALOG.get(&node_type).map(|entry| entry.title.to_string()).unwrap_or_default();
        types.push(format!("### {} ({title})\n\n{}", node_type.as_str(), lines.join("\n")));
    }
    types.join("\n\n")
}

/// The MCP's own hints on a recipe, after its shared notes.
fn recipe_mcp_notes(recipe_id: &str) -> &'static [&'static str] {
    match recipe_id {
        "loop-until-approved" => &[
            r#"list_workflow_gates lists a waiting gate; decide_workflow_gate {runId, nodeName: "Approve", choice: "approve"} decides it (an external client as the person; a chat only a gate assigned to it)."#,
        ],
        "agent-outcomes" => &[
            r#"After a run, get_workflow_runs {runId} shows Triage's `report` (outcome, summary, outputs) and which connection was taken; preview_expression {workflowId, node: "Page", template: "{{ input.outputs.summary_line }}"} shows the value Page sends."#,
        ],
        _ => &[],
    }
}

fn bullets(items: &[WorkflowGuideItem]) -> String {
    let line = |item: &WorkflowGuideItem| match &item.term {
        Some(term) => format!("   - {term}: {}", item.text),
        None => format!("   - {}", item.text),
    };
    items.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn recipes() -> String {
    WORKFLOW_RECIPES.iter().map(|recipe| render_workflow_recipe(recipe, recipe_mcp_notes(&recipe.id))).collect::<Vec<_>>().join("\n")
}

/// The authoring guide, whole.
pub static WORKFLOW_AUTHORING_GUIDE: LazyLock<String> = LazyLock::new(|| {
    [
        r#"# Authoring workflows through the MCP

1. A workflow is a graph of blocks (nodes). An edge goes from one block's output
   handle to the next block. A run starts at a trigger (trigger.manual, trigger.schedule,
   trigger.git); run_workflow starts one by hand, from any trigger, even while the workflow is
   disabled. Edges run one way; a loop edge (point 4b) is the only way back to an earlier block,
   and it repeats steps until a check passes, never once per item (see "Process a list of items").
2. Every block has a unique name ([A-Za-z][A-Za-z0-9_]*, at most 40). Edges and patch ops name
   blocks by name (or id). A block reads an earlier block's output with
   {{ nodes.<Name>.output… }} (e.g. {{ nodes.FetchTickets.output.tickets | json }}); {{ input }}
   is the output of the block feeding it. rename_node rewrites every {{ }} reference, but NOT a
   name inside a code block's JavaScript (nodes.FixTickets.output…): fix those with update_node.
   Check a path before relying on it: preview_expression {workflowId, node, template} renders it
   against the latest run's data (usePinned: pinned outputs) without running anything; a warning
   "… is empty: nothing at <path>" means the path reads nothing, and `available` lists the keys.
3. Output handles: triggers `success`; agent, code, shell, http, merge, wait and workflow
   `success` and `error`; an agent with `outcomes` `outcome:<id>` per outcome and `error`
   (no `success`); gate `choice:<id>` per choice and `error`; if `true` / `false` /
   `error`; switch `case:0`, `case:1`, …, `default`, `error`; stop and note have none. An edge without sourceHandle is `success`.
   A block runs once all its incoming edges are settled and at least one is live; a block whose
   incoming edges are all dead (an if's other branch) is skipped.
4. Failures and retries:
"#,
        &bullets(&WORKFLOW_FAILURE_GUIDE),
        r#"
4b. Loop edges: connect {source, sourceHandle, target, loop: {maxLoops, session}} (or a
   create_workflow edge with `loop`); set_loop {edgeId, loop} changes one's settings in place
   (null: an ordinary edge again).
"#,
        &bullets(&WORKFLOW_LOOP_GUIDE),
        r#"
5. Shell: NEVER put {{ }} in `script` (validation refuses it). Map values to environment
   variables in `env`, e.g. [{"name":"TICKETS","value":"{{ nodes.Fetch.output.tickets | compact }}"}],
   and read "$TICKETS" in the script.
6. Code: an ES module, `"#,
        &WORKFLOW_CODE_SIGNATURE,
        r#" { … }`;
   its return value (JSON) is the output. "Block contracts" below has every argument and limit.
7. Agent: output `text` is always a string, never parsed. To branch on the agent's judgment,
   declare `outcomes` (2–12 ids; each is a handle `outcome:<id>`); for values to pass on, declare
   typed `outputs` (read `{{ nodes.<Name>.output.outputs.<name> }}`). The agent then reports
   them with report_step_result, refused until the call fits; a turn with no report gets one
   reminder, then the block fails `no_report`. Pinned data of a block with outcomes needs
   `outcome`. `chain` is the agent/model fallback order on usage limits (list_agents names
   each agent's models).
8. Secrets: see the expression guide. list_workflow_secrets names them; set_workflow_secret sets
   one. In an Orquester chat you never send the value: the user types it into the approval card;
   an external client's value lands in its transcript — prefer asking the user.
9. Edit with update_workflow, never by recreating: call get_workflow first for the current
   `revision`, then send only what changes. update_node's set.config merges ONE level deep: a
   top-level config key you send replaces that key whole (send the whole `prompt` object, the
   whole `rules` list); `null` removes a key; `retry` and `timeoutMinutes` are block fields
   beside `config`. The whole batch applies or none of it.
10. New workflows are created disabled. Fix every problem of severity "error", then
   update_workflow [{"op":"set_enabled","enabled":true}] — schedule and git triggers fire only
   while enabled. run_workflow {workflowId, revision, wait:true} tests it (the revision you
   read: a run of a workflow changed since is refused); get_workflow_runs {runId} shows each
   block, {runId, nodeId} one block's whole output, {runId, nodeId, log: "stderr"} its log.
11. Check before you change: create_workflow / update_workflow with dryRun:true validate without
   saving. In an Orquester chat every create, edit (enabling and disabling too), run, delete and
   secret asks the user on an approval card showing the whole change: batch an edit's ops into one
   update_workflow call.

## Block contracts

"#,
        &block_contracts(),
        r#"

## Recipes

Each gives create_workflow's nodes and edges (add name and project).

"#,
        &recipes(),
        r#"
## Worked example: a Jira fixer

"Every 15 minutes fetch new Jira tickets; if there are none stop; else let Claude fix them and
mark them done":

create_workflow "#,
        &rt::json::stringify(&jira_fixer_example()),
        r#"

Then set its secrets (JIRA_BASE_URL, JIRA_AUTH, JIRA_DONE_ID — or ask the user to) and edit it
without resending it: notify Slack, route a failed fix to a failing Stop, rename a block, run
hourly (revision = the one create_workflow or get_workflow returned):

update_workflow {"workflowId":"<id>","revision":0,"ops":"#,
        &rt::json::stringify(&jira_fixer_edit_ops()),
        r#"}

Finally run_workflow {"workflowId":"<id>","revision":1,"wait":true} and, once it works,
update_workflow ops [{"op":"set_enabled","enabled":true}].
"#,
    ]
    .concat()
});
