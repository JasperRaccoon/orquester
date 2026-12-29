// Automated workflows — the authoring facts: what each block receives, produces and refuses, how
// expressions and rules read data, and short recipes. ONE source for the MCP's guides
// (`list_workflow_block_types`) and the editor's inspector help.
//
// Every sentence describes what the engine does today. The tests check only that every recipe
// validates and that the process environment is complete; update the other facts by hand when the
// engine changes.
// Texts are plain sentences in which `backticks` mark code, names and values.

import { RULE_OPERATORS, type RuleOperator, type WorkflowNodeType } from "@orquester/config";

import { PROMPT_VARIABLES } from "../saved-prompts.ts";
import { EXPRESSION_FILTERS, type ExpressionFilterName, type ExpressionRoot } from "./expressions.ts";
import { WORKFLOW_LIMITS, type WorkflowEdgeLoopInput, type WorkflowPatchNodeInput } from "./types.ts";

/** One fact: an optional term (an argument, an operator, a field) and what it means. */
export interface WorkflowGuideItem {
  term?: string;
  text: string;
}

/** A titled group of facts (e.g. a Code block's "Arguments", "Result", "Limits"). */
export interface WorkflowGuideSection {
  title: string;
  items: readonly WorkflowGuideItem[];
}

const MIB = 1024 * 1024;
const mib = (bytes: number): string => `${Math.floor(bytes / MIB)} MiB`;
const hours = (minutes: number): string => (minutes % 60 === 0 ? `${minutes / 60} h` : `${minutes} min`);

// ---------------------------------------------------------------------------
// Code blocks
// ---------------------------------------------------------------------------

/** The keys of the object a Code block's default export is called with, in order (sandbox/code-host.mjs). */
export const WORKFLOW_CODE_ARGUMENT_NAMES = ["input", "nodes", "trigger", "run", "project", "secrets", "log", "stop", "require"] as const;
export type WorkflowCodeArgumentName = (typeof WORKFLOW_CODE_ARGUMENT_NAMES)[number];

/** What each argument holds (iterate `WORKFLOW_CODE_ARGUMENT_NAMES` for the order). */
export const WORKFLOW_CODE_ARGUMENTS: Record<WorkflowCodeArgumentName, string> = {
  input: "The output of the block wired into this one; with several live inputs `{ [blockName]: output }`. In a workflow with no trigger, a block nothing is wired into reads the run's input (`trigger.input`: the Run now value, or a parent workflow's). Else `undefined` when none.",
  nodes: "Every block that has finished in this run, by name: `nodes.Fetch.output`, `.status`, `.error` (`{ kind, message }`).",
  trigger: "What started the run, as `{{ trigger }}` reads it: the Run now / parent workflow value is `trigger.input`.",
  run: "`{ id, startedAt, workflowId, workflowName, attempt }`; `attempt` is this block's try, from 1.",
  project: "`{ path, name, workspace, branch }` of the project the block runs in (`branch` absent when unknown).",
  secrets: "The workflow's secrets by name: `secrets.API_TOKEN`.",
  log: "`log(...values)` writes one line to this block's log, like `console.log`.",
  stop: "`stop(reason?)` ends the whole run at once as `stopped` (not failed).",
  require: "`require(\"pkg\")` loads a package installed in the project (resolved from its `package.json`)."
};

/** How a Code module starts: its default export with every argument destructured. */
export const WORKFLOW_CODE_SIGNATURE = `export default async function ({ ${WORKFLOW_CODE_ARGUMENT_NAMES.join(", ")} })`;

/** The environment every Code or Shell process starts with (sandbox/env.ts) — never the daemon's own. */
export const WORKFLOW_SANDBOX_ENV_NAMES = [
  "PATH",
  "HOME",
  "USER",
  "LANG",
  "TERM",
  "TMPDIR",
  "ORQUESTER_WORKFLOW_ID",
  "ORQUESTER_WORKFLOW_RUN_ID",
  "ORQUESTER_AGENT_LAUNCH"
] as const;

/** The whole environment: a plugin's preload adds NODE_OPTIONS. */
const SANDBOX_ENV_TEXT = `${WORKFLOW_SANDBOX_ENV_NAMES.map((name) => (name === "TERM" ? "`TERM=dumb`" : `\`${name}\``)).join(", ")} and, while an active plugin loads code into Node processes, \`NODE_OPTIONS\``;

const CODE_GUIDE: readonly WorkflowGuideSection[] = [
  {
    title: "Arguments",
    items: WORKFLOW_CODE_ARGUMENT_NAMES.map((name) => ({ term: name, text: WORKFLOW_CODE_ARGUMENTS[name] }))
  },
  {
    title: "Runtime",
    items: [
      {
        text: "Each try runs in a fresh Node process (the daemon's own Node) in the project directory. It is not a security sandbox: it has the daemon user's file and network access."
      },
      {
        text: "The source is an ES module: top-level `await` and `import … from \"node:fs\"` work, but a bare `import` does not find the project's packages — use the `require` argument. There is no global `require` or `__dirname`."
      },
      { text: "Node's globals are there: `fetch`, `Buffer`, `URL`, `setTimeout`, `structuredClone`, `process`." },
      { text: `\`process.env\` holds only ${SANDBOX_ENV_TEXT} — no secrets: read them from \`secrets\`.` },
      { text: "The process exits as soon as the function settles: await all work before returning (an open timer or socket is cut off, not waited for)." }
    ]
  },
  {
    title: "Result",
    items: [
      {
        term: "return",
        text: "The resolved value is the block's output, through JSON: `undefined` becomes `null`, a `Date` its ISO text, `NaN` `null`. A BigInt, a cycle, a function or a symbol fails the block."
      },
      {
        term: "throw",
        text: "A throw or a rejected promise fails the block (`exception`, with message and stack): the run takes its `error` connection, else the run fails."
      },
      {
        term: "stop(reason)",
        text: "Not a failure: the run ends with status `stopped` and `reason` as its message; other running blocks are cancelled."
      }
    ]
  },
  {
    title: "Limits",
    items: [
      {
        term: "memoryMb",
        text: `The JavaScript heap limit: ${WORKFLOW_LIMITS.codeMemoryMb.default} MB by default, ${WORKFLOW_LIMITS.codeMemoryMb.min}–${WORKFLOW_LIMITS.codeMemoryMb.max} MB.`
      },
      {
        term: "timeoutMinutes",
        text: `${WORKFLOW_LIMITS.processTimeoutMinutes.default} min by default (the block's own \`timeoutMinutes\` when the config has none), at most ${hours(WORKFLOW_LIMITS.processTimeoutMinutes.max)}; then SIGTERM, SIGKILL 5 s later, and the block fails with \`timeout\`.`
      },
      {
        term: "size",
        text: `The output is at most ${mib(WORKFLOW_LIMITS.maxOutputBytes)} of JSON; stdout and stderr keep ${mib(WORKFLOW_LIMITS.maxLogBytes)} each; the source at most ${WORKFLOW_LIMITS.maxCodeSourceBytes / 1024} KiB.`
      }
    ]
  }
];

// ---------------------------------------------------------------------------
// Rules (If / Switch)
// ---------------------------------------------------------------------------

/** What each rule operator tests (rules.ts). */
export const WORKFLOW_RULE_OPERATOR_GUIDE: Record<RuleOperator, string> = {
  equals: "The same text (case matters); numbers compare as numbers (`1` equals `1.0`); a boolean equals the word `true` / `false`.",
  notEquals: "Not `equals`.",
  contains: "The text contains `right` (case matters); a list contains an item that `equals` it.",
  notContains: "Not `contains`.",
  startsWith: "The text starts with `right` (case matters).",
  endsWith: "The text ends with `right` (case matters).",
  matches: "A regular-expression search: `^v\\d+`, or `/pattern/i` for flags.",
  gt: "Greater than — both sides must be numbers or numeric text.",
  gte: "Greater than or equal — both sides numeric.",
  lt: "Less than — both sides numeric.",
  lte: "Less than or equal — both sides numeric.",
  isEmpty: "Missing, `null`, blank text, an empty list or an empty object (no `right`).",
  isNotEmpty: "Not `isEmpty` (no `right`).",
  exists: "The path reads any value, even `null` or `\"\"` (no `right`).",
  isTrue: "`true`, or the text `true` in any case (no `right`).",
  isFalse: "`false`, or the text `false` in any case (no `right`)."
};

/** How rules read their sides and fail. */
export const WORKFLOW_RULE_GUIDE: readonly WorkflowGuideItem[] = [
  {
    term: "left",
    text: "A template. Exactly one `{{ … }}` keeps the raw value (a number stays a number, a list a list); anything else is text."
  },
  { term: "right", text: "Always rendered to text." },
  {
    text: "A rule never throws: one that cannot be decided (a number check on text, a refused pattern) is false and the block records a warning."
  },
  {
    term: "matches",
    text: "Patterns that can run forever — nested quantifiers like `(a+)+`, overlapping repeated alternations, backreferences — are refused; a pattern is at most 1000 characters and only the first 100 KB of the value is searched."
  }
];

const RULE_SECTIONS: readonly WorkflowGuideSection[] = [
  { title: "Rules", items: WORKFLOW_RULE_GUIDE },
  { title: "Operators", items: RULE_OPERATORS.map((op) => ({ term: op, text: WORKFLOW_RULE_OPERATOR_GUIDE[op] })) }
];

// ---------------------------------------------------------------------------
// Failures and retries (every block)
// ---------------------------------------------------------------------------

export const WORKFLOW_FAILURE_GUIDE: readonly WorkflowGuideItem[] = [
  {
    term: "error connection",
    text: "A failed block takes its `error` connection; without one the run fails and the blocks still running are cancelled."
  },
  {
    term: "input after error",
    text: "The failed block's output when it has one (Shell `{ stdout, stderr, exitCode }`, HTTP `{ status, headers, body }`; a Code throw has none); `nodes.<Name>.error` is `{ kind, message }`."
  },
  {
    term: "run status",
    text: "A failure handled down an `error` connection no longer fails the run: end that branch in a Stop with `as: \"failure\"` to keep the run failed."
  },
  {
    term: "retry",
    text: "A block field (beside `config`): `retry: { maxTries, delaySeconds }`, 1–10 tries, 0–3600 s apart. The `error` connection is taken only after the last try."
  },
  {
    term: "never retried",
    text: "`all_burnt` (every agent account out of usage), `limit_exceeded` (an output or body too large, sub-workflows nested too deep), `loop_limit` (a loop stopped at its limit) and `gate_expired`; nor a Stop block, `stop()` or a cancelled run. `no_report` is retried."
  }
];

// ---------------------------------------------------------------------------
// Loop edges
// ---------------------------------------------------------------------------

/** What happens when a loop edge is taken at its limit, in words (the loop-limit gate). */
export const WORKFLOW_LOOP_LIMIT_TEXT =
  "A loop edge taken after `maxLoops` loops opens a loop-limit gate on its source for the person (a gate like any other, source `loop_limit`): `allow` raises that edge's limit by one for this run and loops; `stop`, or no decision in 7 days, fails the source with `loop_limit`, so its `error` connection runs, else the run fails.";

/** How loop edges behave: the facts of the MCP's authoring guide. */
export const WORKFLOW_LOOP_GUIDE: readonly WorkflowGuideItem[] = [
  {
    term: "loop edge",
    text: `A connection with \`loop: { maxLoops: ${WORKFLOW_LIMITS.loops.min}–${WORKFLOW_LIMITS.loops.max}, session: "continue" | "new" }\` that goes from a block's output back to an earlier block (one that runs before it through ordinary connections; not a trigger). Every other connection runs one way: a connection back without \`loop\` is a \`cycle\` error.`
  },
  {
    term: "outputs",
    text: "A loop edge may leave any output but `error`: an agent's outcome, a gate's choice, an If or Switch branch, or a plain `success`. That output carries the loop edge and nothing else."
  },
  {
    term: "taking it",
    text: "When the source finishes on that output, its target and every block after the target (the source included) run again as a new pass; blocks of that set still running are stopped first. Blocks before the target keep their results. A loop inside the repeated part gets a fresh budget on each outer pass."
  },
  { term: "limit", text: WORKFLOW_LOOP_LIMIT_TEXT },
  {
    term: "session",
    text: "Applies to every agent block the loop runs again. `continue` (default): a follow-up turn in that block's chat from the previous pass, headed \"Workflow loop: pass N of up to M\", with its prompt rendered again; `new`: a new chat whose prompt adds the previous pass's report. A chat that cannot continue starts a new one (noted on the pass). A block with `session: { kind: \"continue\", fromNode }` keeps continuing that block's chat."
  },
  {
    term: "feedback",
    text: "The target's next pass receives the source's feedback: an agent's report summary, or a gate decision's choice and comment (an If or Switch gives none). An agent target gets it as a feedback block; any block reads it as `{{ loop.feedback }}` (untrusted text, framed in prompts)."
  },
  {
    term: "passes",
    text: "`nodes.<Name>.output` is a block's latest pass; `{{ loop.pass }}` is the current block's pass, from 1. Earlier passes stay on the run (get_workflow_runs lists them with the loop counters)."
  }
];


// ---------------------------------------------------------------------------
// Per block type
// ---------------------------------------------------------------------------

/** What each block type does beyond its catalogue entry (`WORKFLOW_BLOCK_CATALOG`), by section. */
export const WORKFLOW_BLOCK_GUIDES: Record<WorkflowNodeType, readonly WorkflowGuideSection[]> = {
  "trigger.manual": [
    {
      title: "Input",
      items: [
        {
          text: "Output `{ kind: \"manual\", input }`: the JSON given to Run now (`null` when none). A parent's Run workflow block starts here too, as `{ kind: \"subworkflow\", input, parentRunId, parentNodeId }` — read either as `trigger.input`."
        },
        {
          term: "inputs",
          text: `Optional typed inputs, in form order (at most ${WORKFLOW_LIMITS.maxInputs}): \`{ name, type: \"string\" | \"number\" | \"boolean\" | \"enum\", values? (enum: ${WORKFLOW_LIMITS.enumValues.min}–${WORKFLOW_LIMITS.enumValues.max}), required? (default false), default?, description? (≤ ${WORKFLOW_LIMITS.inputDescriptionChars} chars), multiline? (string only) }\`. Run now then shows a form, and every run's input (Run now, run_workflow, a parent's Run workflow block) must be an object of these names: defaults fill absent ones; a missing required input, a wrong type, a value not among an enum's values or an unknown key refuses the run (INVALID_INPUT, every problem listed). Only "42" → 42 and "true"/"false" are coerced. Read one as \`trigger.input.<name>\`. Without inputs any JSON is accepted and \`inputExample\` prefills Run now.`
        }
      ]
    }
  ],
  "trigger.schedule": [
    {
      title: "Schedule",
      items: [
        {
          text: "`cron` is what runs, in `settings.timezone`; `preset` is how the editor shows it (a warning when they disagree). It fires only while the workflow is enabled."
        }
      ]
    }
  ],
  "trigger.git": [
    {
      title: "Events",
      items: [
        {
          text: "Polled, never a webhook, and only while the workflow is enabled. Pull-request and release text is written by others: a prompt that includes it gets the `untrusted_prompt_input` warning. At run time an agent prompt inserts such text (and HTTP responses, sub-workflow outputs and other data written by others) inside `<workflow-data-…>` tags marked as untrusted data, with `$`, `@` and `/command` mentions broken and credentials redacted; the template's own text is sent as written."
        }
      ]
    }
  ],
  agent: [
    {
      title: "Session",
      items: [
        {
          term: "new",
          text: "Runs the prompt in a new chat session, unattended with full access, until the agent ends its turn."
        },
        {
          term: "continue",
          text: "`session: { kind: \"continue\", fromNode }` sends the prompt as a follow-up turn into the session an earlier agent block (by name) created in this run — same agent, same context. It never switches agents: for another agent, use a new session and pass the text on."
        },
        {
          term: "chain",
          text: "The fallback order of agents and models when usage limits hit; accounts are picked by the `accounts` policy. When every one is exhausted the block fails `all_burnt`, unless `whenAllBurnt` is `{ kind: \"wait-for-reset\", maxWaitHours }`."
        }
      ]
    },
    {
      title: "Output",
      items: [
        {
          term: "text",
          text: `Always a string: the agent's final message (\`""\` when it wrote none), cut at ${mib(WORKFLOW_LIMITS.maxAgentTextBytes)} (then \`textTruncated: true\`). Templates never parse it: for values to branch on or pass on, declare \`outcomes\` / \`outputs\` (below).`
        },
        {
          term: "outcome, outputs",
          text: "With `outcomes`/`outputs` declared: `outcome` (the id the agent reported), `summary` (its words, ≤ 2,000 characters) and `outputs` (the typed values: `{{ nodes.Review.output.outputs.pr_url }}`)."
        },
        { term: "failure", text: "A failed agent block's output holds `{ sessionId, hops }` once a session exists." }
      ]
    },
    {
      title: "Outcomes and outputs",
      items: [
        {
          term: "outcomes",
          text: `\`outcomes: [{ id, label?, description? }]\`, ${WORKFLOW_LIMITS.outcomes.min}–${WORKFLOW_LIMITS.outcomes.max}, ids \`^[a-z][a-z0-9_]*\` and unique. Each is an output handle \`outcome:<id>\` (in this order) beside \`error\`; there is no \`success\` handle. The block takes the outcome the agent reported; the other outcomes' connections are dead, so no Code or Switch block is needed to branch.`
        },
        {
          term: "outputs",
          text: `\`outputs: [{ name, type, values?, required?, description? }]\`, at most ${WORKFLOW_LIMITS.maxOutputs}; \`type\` string, number, boolean, enum (\`values\`: the allowed strings) or json; \`required\` defaults to true. Declared alone, the handles stay \`success\` / \`error\`.`
        },
        {
          term: "report",
          text: "The prompt gets a protocol block naming the outcomes and outputs, and the agent ends its work with report_step_result { outcome, summary, outputs }. The tool refuses a wrong call with what is allowed; a later valid call replaces the earlier one."
        },
        {
          term: "no_report",
          text: "A turn that ends with no report gets one reminder turn in the same chat; still none, the block fails with error kind `no_report` (retried by `retry`, else its `error` connection)."
        },
        {
          term: "disabled, pinned",
          text: "A disabled block with outcomes passes its input on through its first outcome (never a loop edge there: a warning says so). Pinned data of a block with outcomes must include `outcome` (a declared id): it picks the handle."
        }
      ]
    },
    {
      title: "Limits",
      items: [
        {
          term: "maxMinutes",
          text: `The working time: ${WORKFLOW_LIMITS.agentMaxMinutes.default} min by default (the block's \`timeoutMinutes\` wins), at most ${hours(WORKFLOW_LIMITS.agentMaxMinutes.max)}.`
        }
      ]
    }
  ],
  code: CODE_GUIDE,
  shell: [
    {
      title: "Script",
      items: [
        {
          text: "`script` runs as `bash -c` (`sh -c` with `shell: \"sh\"`) in the project directory. Anything it leaves running in the background is ended when it exits."
        },
        {
          term: "env",
          text: "Values reach the script only through `env`: each `{ name, value }` has a template value rendered to text, read as `\"$NAME\"`. `{{ … }}` in `script` is refused (`shell_template`)."
        },
        {
          text: `The environment is ${SANDBOX_ENV_TEXT}, plus the \`env\` entries (which cannot replace the three \`ORQUESTER_\` ones).`
        }
      ]
    },
    {
      title: "Result",
      items: [
        {
          text: `Output \`{ stdout, stderr, exitCode }\`: the last ~${mib(WORKFLOW_LIMITS.maxOutputBytes / 2)} of each stream, secrets redacted; the full logs (${mib(WORKFLOW_LIMITS.maxLogBytes)} each) stay in the block's log.`
        },
        {
          text: "Exit code 0 succeeds; any other fails the block (`exit_code`) with the output attached, so an `error` connection can read `{{ input.stderr }}` and `{{ input.exitCode }}`."
        }
      ]
    },
    {
      title: "Limits",
      items: [
        {
          term: "timeoutMinutes",
          text: `${WORKFLOW_LIMITS.processTimeoutMinutes.default} min by default, at most ${hours(WORKFLOW_LIMITS.processTimeoutMinutes.max)}; then SIGTERM, SIGKILL 5 s later, and the block fails with \`timeout\`.`
        }
      ]
    }
  ],
  http: [
    {
      title: "Request",
      items: [
        {
          text: "`method` is GET, POST, PUT, PATCH, DELETE or HEAD; `url` must render to an http(s) URL. The URL, `query` values, `headers` values and the body are templates (secrets allowed); a header value that renders with a line break fails the block."
        },
        {
          term: "body",
          text: "Not sent with GET or HEAD. `{ kind: \"json\", value }`: exactly one `{{ … }}` makes its value the body (text that is already JSON goes as is); otherwise the rendered text must parse as JSON, so embed values with `| json`. Also `{ kind: \"text\", value, contentType? }` and `{ kind: \"form\", fields }`. A matching Content-Type is set unless you set one."
        }
      ]
    },
    {
      title: "Response",
      items: [
        {
          text: "Output `{ status, headers, body }`: header names in lower case; `body` is parsed when the Content-Type is JSON (`application/json`, `…+json`), else text (`\"\"` for HEAD)."
        },
        {
          term: "successStatuses",
          text: "`\"2xx\"` (the default) or a list like `[200, 404]`. Another status fails the block (`http_status`) with the output attached; a connection error fails it with `network`."
        }
      ]
    },
    {
      title: "Limits",
      items: [
        {
          term: "timeoutSeconds",
          text: `${WORKFLOW_LIMITS.httpTimeoutSeconds.default} s by default, at most ${WORKFLOW_LIMITS.httpTimeoutSeconds.max} s. The response body is at most ${mib(WORKFLOW_LIMITS.maxHttpBodyBytes)} (\`limit_exceeded\`). Redirects are followed unless \`followRedirects: false\`.`
        },
        { term: "restart", text: "A GET or HEAD cut off by a daemon restart is sent again; any other method fails `interrupted`." }
      ]
    }
  ],
  if: [
    {
      title: "Branching",
      items: [
        {
          text: "`combine: \"all\"` takes `true` when every rule holds, `\"any\"` when one does; else `false`. Its output is its input, so the blocks after it read the same `input`."
        }
      ]
    },
    ...RULE_SECTIONS
  ],
  switch: [
    {
      title: "Routing",
      items: [
        {
          text: "`cases` are tried in order; the first whose rules hold takes `case:<index>` (from 0). No match: `default` while `fallback` is true (the default), else nothing after it runs. Its output is its input."
        }
      ]
    },
    ...RULE_SECTIONS
  ],
  merge: [
    {
      title: "Joining",
      items: [
        {
          term: "all",
          text: "Runs once every incoming connection has settled and at least one delivered; a branch not taken does not hold it."
        },
        {
          term: "first",
          text: "Runs on the first arrival; the other branches still run but reach nothing through it."
        },
        {
          text: "Output `{ [blockName]: output }` for every branch that arrived. Any block with several incoming connections already waits like `all`, and its `input` is that same object."
        }
      ]
    }
  ],
  stop: [
    {
      title: "Ending",
      items: [
        {
          term: "as",
          text: "`\"success\"` ends the run as `stopped`, `\"failure\"` as `failed`. Blocks still running are cancelled."
        },
        {
          term: "value",
          text: "The run's final output: exactly one `{{ … }}` keeps its raw value, other text renders to text; empty, this block's input."
        },
        { term: "message", text: "A template: the run's message, shown in its history and notification." }
      ]
    }
  ],
  wait: [
    {
      title: "Waiting",
      items: [
        {
          text: "`{ kind: \"duration\", minutes }` (at most 7 days) or `{ kind: \"until\", time: \"HH:MM\", timezone? }` — the next such time in that zone, else the workflow's. It outlives a daemon restart and holds no concurrency slot. Output: its input."
        }
      ]
    }
  ],
  gate: [
    {
      title: "Deciding",
      items: [
        {
          term: "choices",
          text: `${WORKFLOW_LIMITS.gateChoices.min}–${WORKFLOW_LIMITS.gateChoices.max} \`{ id, label, color?, comment? }\`; each is an output handle \`choice:<id>\` (plus \`error\`). \`comment\`: \`"none"\` (default), \`"optional"\` or \`"required"\` — a required one refuses a decision without a comment.`
        },
        {
          term: "question",
          text: `A template (at most ${WORKFLOW_LIMITS.gateQuestionChars} characters rendered); \`details\` a Markdown template (at most ${WORKFLOW_LIMITS.gateDetailsBytes / 1024} KB) the decider reads first.`
        },
        {
          term: "decider",
          text: "`{ kind: \"human\" }` (default): the person decides in Orquester (push, a Needs-you row, a decision card), or with `decide_workflow_gate` from their own MCP client. `{ kind: \"agent\", prompt, chain, profileId?, maxMinutes? }`: a new reviewer chat (same chain, accounts and profile rules as an agent block) gets the prompt plus the question, details and choices, and must call `decide_workflow_gate` with a comment. `{ kind: \"launcher\", maxMinutes? }`: the chat that started the run with `run_workflow` is asked (a queued message; `run_workflow` with `wait` returns at once with the gate); a run started otherwise asks the person."
        }
      ]
    },
    {
      title: "Phases and time",
      items: [
        {
          text: `An agent or launcher decider has an agent phase of \`maxMinutes\` (default ${WORKFLOW_LIMITS.gateAgentPhaseDefaultMinutes}). It ends with a decision; anything else — the agent escalates (\`escalate: true\`), fails, is closed, ends its turn twice without deciding (it gets one reminder), or runs out of time — hands the gate to the person (escalated). The person may decide first in either phase; the first decision wins.`
        },
        {
          term: "timeout",
          text: "`{ minutes, then }` bounds the person phase only, counted from its start (at most 7 days): `then: { kind: \"choice\", choice }` takes that choice (`decidedBy.kind: \"timeout\"`), `{ kind: \"fail\" }` fails the block `gate_expired` (never retried). Without it the person has 7 days, then `gate_expired`. Gates survive restarts, hold no concurrency slot, and time spent waiting on them does not count toward `runTimeoutMinutes`."
        },
        {
          term: "output",
          text: "`{ choice, comment?, decidedBy: { kind: \"human\"|\"external\"|\"agent\"|\"launcher\"|\"timeout\", label, sessionId? }, decidedAt, escalated }`. Downstream follows `choice:<id>`; the other choices' edges are dead."
        },
        {
          text: "A disabled gate asks nobody and takes its first choice; a pinned gate needs a `choice`. A retry asks every gate again. A test run's gate is answered by the person in the editor only (no push, no agent)."
        }
      ]
    }
  ],
  workflow: [
    {
      title: "Child run",
      items: [
        {
          term: "workflowId",
          text: `Another workflow without validation errors — not itself, not one already running above it; nested at most ${WORKFLOW_LIMITS.maxSubWorkflowDepth} deep. Enabled or not: a workflow meant only to be called by others stays disabled (no triggers of its own).`
        },
        {
          term: "input",
          text: "A template (exactly one `{{ … }}` keeps the raw value; empty, this block's input) that the child reads as `trigger.input` — give the child a Manual trigger. When its Manual trigger declares inputs, the value must fit them (defaults applied) or this block fails with every input problem listed."
        },
        {
          term: "output",
          text: "The child's final output: its Stop's value, else the output of its last block (in graph order) that succeeded with one. A child that ends `stopped` counts as success; failed or cancelled fails this block (`child_run_failed`)."
        },
        { text: "One block starts exactly one child run: it cannot fan out over a list. No time limit unless the block's `timeoutMinutes` is set." }
      ]
    }
  ],
  note: []
};

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

/** The `{{ … }}` roots, as the guide lists them (`nodes` has three rows). */
export const WORKFLOW_EXPRESSION_ROOT_GUIDE: readonly { root: ExpressionRoot; path: string; text: string }[] = [
  {
    root: "input",
    path: "input",
    text: "The output of the block wired into this one (several live inputs: `{ [blockName]: output }`). In a workflow with no trigger, a block nothing is wired into reads the run's input (`trigger.input`). If, Switch and Wait pass their input on unchanged."
  },
  {
    root: "nodes",
    path: "nodes.<Name>.output",
    text: "Any block's output by its unique name (`nodes.FetchTickets.output.tickets`), once it has finished in this run — wired to this block or not. A block a loop ran again reads as its latest pass."
  },
  { root: "nodes", path: "nodes.<Name>.status", text: "`succeeded`, `failed`, `skipped` or `cancelled`." },
  { root: "nodes", path: "nodes.<Name>.error", text: "`{ kind, message }` of a failed block." },
  {
    root: "trigger",
    path: "trigger",
    text: "What started the run: `trigger.input` (Run now or a parent workflow's value), the schedule times, the git event."
  },
  { root: "run", path: "run", text: "`{ id, startedAt, workflowId, workflowName, attempt }` (`attempt`: this block's try, from 1)." },
  { root: "project", path: "project", text: "`{ path, name, workspace, branch }`." },
  { root: "secrets", path: "secrets.<NAME>", text: "One workflow secret (never the whole set), redacted wherever it is stored." },
  { root: "workflow", path: "workflow", text: "`{ id, name }` of this workflow." },
  { root: "loop", path: "loop.pass", text: "This block's pass, from 1: a loop edge running the block again starts its next pass." },
  {
    root: "loop",
    path: "loop.feedback",
    text: "On a loop's target, from its second pass: what the loop's source sent back (an agent's report summary, a gate's choice and comment). Empty otherwise: write `{{ loop.feedback | default(\"\") }}`."
  }
];

/** What each filter does; `usage` is how it is written after `|`. */
export const WORKFLOW_EXPRESSION_FILTER_GUIDE: Record<ExpressionFilterName, { usage: string; text: string }> = {
  json: { usage: "json", text: "Pretty JSON text (a text gets quoted): embeds a value in a JSON body. It encodes, never parses." },
  compact: { usage: "compact", text: "One-line JSON text." },
  default: { usage: "default(\"x\")", text: "`x` when the value is missing, `null` or empty text." },
  trim: { usage: "trim", text: "The text without surrounding whitespace." },
  lines: { usage: "lines(5)", text: "The first n lines." },
  first: { usage: "first", text: "The first item of a list (or character of a text)." },
  last: { usage: "last", text: "The last item of a list (or character of a text)." },
  length: { usage: "length", text: "The number of items, characters or keys." },
  upper: { usage: "upper", text: "Upper case." },
  lower: { usage: "lower", text: "Lower case." }
};

/** The warning a path that reads nothing leaves on the block (expressions.ts), for the example below. */
const MISSING_PATH_EXAMPLE = "{{ input.text.severity }} is empty: nothing at input.text.severity";

/** How templates are read and rendered. */
export const WORKFLOW_EXPRESSION_RULES: readonly WorkflowGuideItem[] = [
  {
    term: "fields",
    text: "Templates: agent prompts and chat titles, Shell `env` values, the HTTP URL, query, header values and body, If/Switch rule sides, Stop `value` and `message`, Run workflow `input`. A Code source and a Shell script are not."
  },
  {
    term: "paths",
    text: "Start at a root and walk `.name`, `[0]` (a list item) or `[\"key with spaces\"]`; `.length` reads a list's length (use `| length` otherwise)."
  },
  { term: "text", text: "A value that is not text is inserted as pretty JSON." },
  {
    term: "raw value",
    text: "Exactly one `{{ … }}` (spaces around allowed) keeps the raw value in a rule's left side, a Stop `value`, a Run workflow `input` and an HTTP JSON body; a number stays a number."
  },
  {
    term: "missing",
    text: `A path that reads nothing inserts nothing, and the block records a warning like \`${MISSING_PATH_EXAMPLE}\`.`
  },
  {
    term: "no parsing",
    text: "Templates never parse JSON text: an agent's `text` is a string, so `{{ input.text.severity }}` reads nothing. Declare the agent block's `outputs` (and `outcomes` to branch) and read `{{ input.outputs.severity }}` / `{{ nodes.Triage.output.outcome }}`; `| json` only encodes."
  },
  { term: "escape", text: "Write `\\{{` for a literal `{{`." }
];

export const WORKFLOW_SECRETS_GUIDE: readonly WorkflowGuideItem[] = [
  {
    term: "where",
    text: "`{{ secrets.NAME }}` works in any template field — an HTTP header value, URL or query; a Shell `env` value (the script reads `\"$NAME\"`) — and `secrets.NAME` in Code."
  },
  {
    term: "agent prompts",
    text: "In an agent prompt a secret is allowed, with a `secret_in_prompt` warning, but its value lands in the agent's transcript: do the authenticated call in HTTP, Code or Shell and hand the agent the result."
  },
  { term: "redaction", text: "Stored outputs, logs and events show `«secret:NAME»` instead of a value; so does a chat title." }
];

function tableCell(text: string): string {
  return text.replace(/\|/g, "\\|");
}

/** The `{{ … }}` / `{variable}` guide, markdown (the MCP's block-types answer). */
export const WORKFLOW_EXPRESSION_GUIDE = `# Expressions

Template fields read the run's data with \`{{ path | filter }}\`.

## Paths

| Root | What it holds |
|---|---|
${WORKFLOW_EXPRESSION_ROOT_GUIDE.map((row) => `| \`${row.path}\` | ${tableCell(row.text)} |`).join("\n")}

${WORKFLOW_EXPRESSION_RULES.map((item) => `- ${item.text}`).join("\n")}

## Filters

| Filter | Result |
|---|---|
${EXPRESSION_FILTERS.map((name) => `| \`${tableCell(WORKFLOW_EXPRESSION_FILTER_GUIDE[name].usage)}\` | ${tableCell(WORKFLOW_EXPRESSION_FILTER_GUIDE[name].text)} |`).join("\n")}

Filters chain left to right: \`{{ nodes.Review.output.text | lines(5) | trim }}\`.

## Prompt variables

Agent prompts also take the saved-prompt variables, in single braces, rendered when the block runs:
${PROMPT_VARIABLES.map((spec) => `\`{${spec.name}}\``).join(", ")} (\`{time}\` in the workflow's time zone). \`{{ … }}\`
renders first, and text it inserts is never read as a variable. \`{{name}}\` with a variable's name is the literal \`{name}\`.

## Shell blocks

A shell script never contains \`{{ … }}\`: map values to environment variables in the block's
\`env\` list (\`TICKETS = {{ nodes.Fetch.output.tickets | compact }}\`) and read \`"$TICKETS"\` in the
script. Text from a git event (branch names, PR titles) is attacker-controlled — it must never
become script text.

## Secrets

${WORKFLOW_SECRETS_GUIDE.map((item) => `- ${item.text}`).join("\n")}
`;

// ---------------------------------------------------------------------------
// Recipes
// ---------------------------------------------------------------------------

/** A short, complete pattern: create_workflow's `nodes` and `edges` (blocks by name) and why it is built so. */
export interface WorkflowRecipe {
  id: string;
  title: string;
  /** Sentences: what the pattern shows and the pitfalls it avoids. */
  notes: readonly string[];
  nodes: readonly WorkflowPatchNodeInput[];
  edges: readonly { source: string; sourceHandle?: string; target: string; loop?: WorkflowEdgeLoopInput }[];
}

const CLAUDE = [{ agent: "claude", model: "default" }];
const SLACK_URL = "https://hooks.slack.com/services/{{ secrets.SLACK_PATH }}";

const CLOSE_EACH_SOURCE = [
  "export default async function ({ input, secrets, log }) {",
  "  const results = [];",
  "  for (const issue of input.body.issues) {",
  "    const res = await fetch(`https://api.example.com/issues/${issue.id}/close`, { method: \"POST\", headers: { Authorization: `Bearer ${secrets.API_TOKEN}` } });",
  "    results.push({ id: issue.id, ok: res.ok });",
  "  }",
  "  log(`${results.filter((r) => r.ok).length}/${results.length} closed`);",
  "  return { results, failed: results.filter((r) => !r.ok).length };",
  "}",
  ""
].join("\n");

const ANNOUNCE_SOURCE = [
  "export default async function ({ nodes, secrets }) {",
  "  const tag = nodes.LatestRelease.output.body.tag_name;",
  "  const res = await fetch(secrets.SLACK_WEBHOOK_URL, { method: \"POST\", headers: { \"Content-Type\": \"application/json\" }, body: JSON.stringify({ text: `Published ${tag}` }) });",
  "  if (!res.ok) throw new Error(`Slack: HTTP ${res.status}`);",
  "  return { announced: tag };",
  "}",
  ""
].join("\n");

export const WORKFLOW_RECIPES: readonly WorkflowRecipe[] = [
  {
    id: "chain-agents",
    title: "Chain two agents",
    notes: [
      "`{{ input.text }}` is the reply of the block wired just before; `{{ nodes.Plan.output.text }}` reads any earlier block by name, however far back.",
      "Each agent block starts a new session with its own `chain`, so a later step can use another agent or model. `session: { kind: \"continue\", fromNode: \"Plan\" }` only adds a turn to Plan's own session (same agent): use it to keep one agent's context, never to switch agents."
    ],
    nodes: [
      { type: "trigger.manual", name: "Start", config: { inputExample: "{ \"task\": \"Add a --json flag to the CLI\" }" } },
      {
        type: "agent",
        name: "Plan",
        config: { prompt: { kind: "text", text: "Write a short implementation plan for: {{ trigger.input.task }}. Change no files." }, chain: CLAUDE }
      },
      {
        type: "agent",
        name: "Implement",
        config: { prompt: { kind: "text", text: "Implement this plan in {project}. Reply with a one-line summary.\n{{ input.text }}" }, chain: CLAUDE }
      },
      {
        type: "agent",
        name: "Review",
        config: {
          prompt: { kind: "text", text: "Review the uncommitted changes against the plan.\nPlan:\n{{ nodes.Plan.output.text }}\nSummary: {{ input.text }}" },
          chain: CLAUDE
        }
      }
    ],
    edges: [
      { source: "Start", target: "Plan" },
      { source: "Plan", target: "Implement" },
      { source: "Implement", target: "Review" }
    ]
  },
  {
    id: "agent-outcomes",
    title: "Agent reports an outcome and typed outputs; each outcome has its own connection",
    notes: [
      "`outcomes` turn the block's handles into `outcome:high` and `outcome:low` (plus `error`): the run follows the one the agent reported with report_step_result, and the other connection is dead. No Code or If block is needed to branch.",
      "`outputs` are typed values the agent reports beside its outcome: `{{ input.outputs.summary_line }}` in the next block, `{{ nodes.Triage.output.outputs.summary_line }}` anywhere later; `{{ nodes.Triage.output.summary }}` is the report's own summary.",
      `An agent's \`text\` stays a string that templates cannot parse: \`{{ input.text.severity }}\` inserts nothing and records the warning \`${MISSING_PATH_EXAMPLE}\`.`,
      "A turn that ends without a report gets one reminder; still none, the block fails `no_report`."
    ],
    nodes: [
      { type: "trigger.manual", name: "Start" },
      {
        type: "agent",
        name: "Triage",
        config: {
          prompt: { kind: "text", text: "Classify the newest error in logs/app.log." },
          chain: CLAUDE,
          outcomes: [
            { id: "high", label: "Urgent", description: "Users are affected now." },
            { id: "low", label: "Can wait", description: "Nobody is blocked." }
          ],
          outputs: [{ name: "summary_line", type: "string", description: "The error in one line." }]
        }
      },
      {
        type: "http",
        name: "Page",
        config: { method: "POST", url: SLACK_URL, body: { kind: "json", value: "{ \"text\": {{ input.outputs.summary_line | json }} }" } }
      },
      { type: "stop", name: "Calm", config: { as: "success", message: "Low severity: {{ nodes.Triage.output.outputs.summary_line }}" } }
    ],
    edges: [
      { source: "Start", target: "Triage" },
      { source: "Triage", sourceHandle: "outcome:high", target: "Page" },
      { source: "Triage", sourceHandle: "outcome:low", target: "Calm" }
    ]
  },
  {
    id: "switch-route",
    title: "Route by a value with Switch",
    notes: [
      "Cases are tried in order; the first that holds takes `case:<index>`; no match takes `default` (`fallback: true`).",
      "Run it with input `{ \"type\": \"bug\", \"title\": \"…\" }`: the rules read `{{ trigger.input.type }}`."
    ],
    nodes: [
      { type: "trigger.manual", name: "Start", config: { inputExample: "{ \"type\": \"bug\", \"title\": \"Crash on empty config\" }" } },
      {
        type: "switch",
        name: "Route",
        config: {
          cases: [
            { label: "Bug", combine: "all", rules: [{ left: "{{ trigger.input.type }}", op: "equals", right: "bug" }] },
            { label: "Feature", combine: "all", rules: [{ left: "{{ trigger.input.type }}", op: "equals", right: "feature" }] }
          ],
          fallback: true
        }
      },
      { type: "agent", name: "FixBug", config: { prompt: { kind: "text", text: "Fix this bug in {project}: {{ trigger.input.title }}" }, chain: CLAUDE } },
      {
        type: "agent",
        name: "PlanFeature",
        config: { prompt: { kind: "text", text: "Write a plan, no code, for: {{ trigger.input.title }}" }, chain: CLAUDE }
      },
      { type: "stop", name: "Unknown", config: { as: "failure", message: "Unknown type: {{ trigger.input.type }}" } }
    ],
    edges: [
      { source: "Start", target: "Route" },
      { source: "Route", sourceHandle: "case:0", target: "FixBug" },
      { source: "Route", sourceHandle: "case:1", target: "PlanFeature" },
      { source: "Route", sourceHandle: "default", target: "Unknown" }
    ]
  },
  {
    id: "handle-failure",
    title: "Retry, then handle the failure",
    notes: [
      "`retry` is a block field, not config: the `error` connection is taken only after the last try. `all_burnt`, `limit_exceeded`, `loop_limit` and `gate_expired` are never retried.",
      "After `error`, `input` is the failed block's output (Shell `{ stdout, stderr, exitCode }`, e.g. `{{ input.stderr | lines(20) }}`) and `{{ nodes.Deploy.error.message }}` says why.",
      "A handled failure no longer fails the run: the Stop with `as: \"failure\"` keeps it failed (and notified)."
    ],
    nodes: [
      { type: "trigger.schedule", name: "Nightly", config: { preset: { kind: "daily", time: "02:00" }, cron: "0 2 * * *" } },
      {
        type: "shell",
        name: "Deploy",
        config: { script: "./scripts/deploy.sh \"$TARGET\"", env: [{ name: "TARGET", value: "staging" }] },
        retry: { maxTries: 3, delaySeconds: 60 }
      },
      {
        type: "http",
        name: "Alert",
        config: { method: "POST", url: SLACK_URL, body: { kind: "json", value: "{ \"text\": {{ nodes.Deploy.error.message | json }} }" } }
      },
      { type: "stop", name: "Failed", config: { as: "failure", message: "Deploy failed: {{ nodes.Deploy.error.message }}" } }
    ],
    edges: [
      { source: "Nightly", target: "Deploy" },
      { source: "Deploy", sourceHandle: "error", target: "Alert" },
      { source: "Alert", target: "Failed" }
    ]
  },
  {
    id: "each-item",
    title: "Process a list of items",
    notes: [
      "There is no for-each block, and a loop edge repeats steps until a check passes, never once per item. Iterate inside one block: a Code block's `for … of` (as here; `Promise.all` for parallel calls), or one agent given the whole list (`{{ input.body.issues | json }}`).",
      "A Run workflow block starts exactly one child run, so it cannot fan out per item."
    ],
    nodes: [
      { type: "trigger.manual", name: "Start" },
      {
        type: "http",
        name: "ListOpen",
        config: {
          method: "GET",
          url: "https://api.example.com/issues?state=open",
          headers: [{ name: "Authorization", value: "Bearer {{ secrets.API_TOKEN }}" }]
        }
      },
      { type: "code", name: "CloseEach", config: { source: CLOSE_EACH_SOURCE } }
    ],
    edges: [
      { source: "Start", target: "ListOpen" },
      { source: "ListOpen", target: "CloseEach" }
    ]
  },
  {
    id: "loop-until-approved",
    title: "Fix, review, loop back on requested changes, then a person approves the merge",
    notes: [
      "Review's `outcomes` replace its `success` handle. `outcome:changes_requested` carries only the loop edge back to Fix: Fix and Review run again, Fix in its previous chat (`session: \"continue\"`) with Review's summary as feedback; a fourth request opens the loop-limit gate.",
      "`outcome:approved` reaches the Approve gate: the person picks `choice:approve` (Merge) or `choice:reject` (the run fails with the comment)."
    ],
    nodes: [
      { type: "trigger.manual", name: "Start", config: { inputExample: "{ \"task\": \"Add a --json flag to the CLI\" }" } },
      { type: "agent", name: "Fix", config: { prompt: { kind: "text", text: "Implement in {project}: {{ trigger.input.task }}. Commit on a new branch; do not merge." }, chain: CLAUDE } },
      {
        type: "agent",
        name: "Review",
        config: {
          prompt: { kind: "text", text: "Review the branch Fix committed for: {{ trigger.input.task }}. Approve it, or request changes and say which." },
          chain: CLAUDE,
          outcomes: [
            { id: "approved", label: "Approved" },
            { id: "changes_requested", label: "Changes requested", description: "Something must change first; the summary says what." }
          ]
        }
      },
      {
        type: "gate",
        name: "Approve",
        config: {
          question: "Merge the fix for: {{ trigger.input.task }}?",
          details: "{{ nodes.Review.output.summary }}",
          choices: [
            { id: "approve", label: "Approve" },
            { id: "reject", label: "Reject", comment: "optional" }
          ]
        }
      },
      { type: "agent", name: "Merge", config: { prompt: { kind: "text", text: "Merge the branch Fix committed into the branch it started from." }, chain: CLAUDE } },
      { type: "stop", name: "Rejected", config: { as: "failure", message: "Rejected: {{ nodes.Approve.output.comment | default(\"no comment\") }}" } }
    ],
    edges: [
      { source: "Start", target: "Fix" },
      { source: "Fix", target: "Review" },
      { source: "Review", sourceHandle: "outcome:changes_requested", target: "Fix", loop: { maxLoops: 3, session: "continue" } },
      { source: "Review", sourceHandle: "outcome:approved", target: "Approve" },
      { source: "Approve", sourceHandle: "choice:approve", target: "Merge" },
      { source: "Approve", sourceHandle: "choice:reject", target: "Rejected" }
    ]
  },
  {
    id: "secrets",
    title: "Pass secrets",
    notes: [
      "HTTP: a header value (or the URL). Shell: only through `env` — the script reads `\"$NPM_TOKEN\"`. Code: `secrets.NAME`.",
      "Never in an agent prompt: the value would land in its transcript."
    ],
    nodes: [
      { type: "trigger.manual", name: "Start" },
      {
        type: "http",
        name: "LatestRelease",
        config: {
          method: "GET",
          url: "https://api.github.com/repos/acme/api/releases/latest",
          headers: [{ name: "Authorization", value: "Bearer {{ secrets.GITHUB_TOKEN }}" }]
        }
      },
      {
        type: "shell",
        name: "Publish",
        config: {
          script: "./scripts/publish.sh \"$VERSION\"",
          env: [
            { name: "NPM_TOKEN", value: "{{ secrets.NPM_TOKEN }}" },
            { name: "VERSION", value: "{{ input.body.tag_name }}" }
          ]
        }
      },
      { type: "code", name: "Announce", config: { source: ANNOUNCE_SOURCE } }
    ],
    edges: [
      { source: "Start", target: "LatestRelease" },
      { source: "LatestRelease", target: "Publish" },
      { source: "Publish", target: "Announce" }
    ]
  }
];

// ---------------------------------------------------------------------------
// Markdown renderers (the MCP; the editor renders the structures itself)
// ---------------------------------------------------------------------------

/** Sections as markdown bullets: `- Title — term: text …`. */
export function renderWorkflowGuideSections(sections: readonly WorkflowGuideSection[]): string {
  return sections
    .map((section) => {
      const items = section.items.map((item) => (item.term !== undefined ? `\`${item.term}\`: ${item.text}` : item.text));
      return `- ${section.title} — ${items.join(" ")}`;
    })
    .join("\n");
}

/** One recipe: its notes (and a client's own, e.g. the MCP's tool hints), then its nodes and edges as one line of JSON. */
export function renderWorkflowRecipe(recipe: WorkflowRecipe, extraNotes: readonly string[] = []): string {
  const notes = [...recipe.notes, ...extraNotes].join(" ");
  return `### ${recipe.title}\n\n${notes}\n\n${JSON.stringify({ nodes: recipe.nodes, edges: recipe.edges })}\n`;
}
