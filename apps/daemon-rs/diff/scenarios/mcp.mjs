// The MCP endpoint as an outside client uses it: handshake, the whole catalogue, and calls of its tools.
import { existsSync } from "node:fs";
import { join } from "node:path";
import { q, seedProject } from "../lib/seed.mjs";
import { until } from "../lib/side.mjs";
import { Chat, forChats, providerReady } from "../lib/chat.mjs";

/** A new chat asks for attention as soon as its first state is known: before or after the answer. */
const calm = (value) => {
  if (Array.isArray(value)) return value.map(calm);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).filter(([key]) => key !== "attention" && key !== "needsAttentionAt").map(([key, item]) => [key, calm(item)]));
  return value;
};

async function mcp(d) {
  const dir = seedProject(d, { repo: true });
  forChats(d);
  await d.start();
  await d.events();
  await providerReady(d, "claude");
  let id = 0;
  const headers = { accept: "application/json, text/event-stream" };
  const send = (step, message, options = {}) => d.post("/mcp", message, { step, headers, ...options });
  const rpc = (method, params, step = method) => send(step, { jsonrpc: "2.0", id: ++id, method, ...(params ? { params } : {}) });
  /** One tool call; its answer's text is recorded as the JSON it holds. */
  const tool = async (name, args = {}, options = {}) => {
    const answer = await d.post("/mcp", { jsonrpc: "2.0", id: ++id, method: "tools/call", params: { name, arguments: args } }, { quiet: true, headers, timeoutMs: 60_000 });
    let message = answer.json;
    if (!message) { const line = answer.body.toString("utf8").split("\n").find((row) => row.startsWith("data: ")); try { message = JSON.parse(line.slice(6)); } catch { message = answer.body.toString("utf8"); } }
    const parsed = (message?.result?.content ?? []).map((part) => { if (part.type !== "text") return part; try { return { type: "text", json: JSON.parse(part.text) }; } catch { return part; } });
    if (!options.quiet) d.record(options.step ?? `${name} ${JSON.stringify(args).replaceAll(d.root, "<ROOT>").replace(/[0-9a-f]{8}-[0-9a-f-]{27}/g, "<id>").slice(0, 120)}`, { status: answer.status, type: answer.headers["content-type"], message: message?.result ? calm({ ...message, result: { ...message.result, content: d.pick(parsed) } }) : message });
    return { answer, message, value: message?.result?.structuredContent ?? parsed[0]?.json ?? parsed[0]?.text };
  };

  await rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "diff", version: "1" } });
  await rpc("initialize", { protocolVersion: "1999-01-01", capabilities: {}, clientInfo: { name: "diff", version: "1" } }, "initialize with an unknown version");
  await send("notifications/initialized", { jsonrpc: "2.0", method: "notifications/initialized" });
  await rpc("ping");
  const list = await rpc("tools/list", {});
  await rpc("resources/list");
  await rpc("prompts/list");
  await rpc("nope/none");
  await send("no token", { jsonrpc: "2.0", id: 1, method: "ping" }, { auth: null });
  await send("a batch", [{ jsonrpc: "2.0", id: 90, method: "ping" }, { jsonrpc: "2.0", id: 91, method: "ping" }]);
  await send("not JSON-RPC", { hello: 1 });
  await send("an Accept without event-stream", { jsonrpc: "2.0", id: 92, method: "ping" }, { headers: { accept: "application/json" } });
  await d.call("POST", "/mcp", { body: "{ bad", contentType: "application/json", headers, step: "bad JSON" });
  await d.get("/mcp");
  await d.delete("/mcp");

  await tool("nobody_has_this");
  // Every tool once without arguments: what it says it needs, or its answer in an empty world.
  const listed = (list.json ?? JSON.parse(list.body.toString("utf8").split("\n").find((row) => row.startsWith("data: ")).slice(6))).result.tools.map((entry) => entry.name);
  const SKIP = new Set(["wait_for_session"]);
  for (const name of listed) if (!SKIP.has(name)) await tool(name, {}, { step: `${name} with nothing` });

  const project = "acme/demo";
  await tool("list_projects");
  await tool("read_file", { path: `${dir}/README.md` });
  await tool("read_file", { path: `${dir}/README.md`, offset: 3, maxBytes: 4 });
  await tool("read_file", { path: `${dir}/../../../../../../../../../etc/passwd` });
  await tool("read_file", { path: `${dir}/missing` });
  for (const view of ["status", "branches", "log", "diff"]) await tool("get_git_state", { project, view });
  const created = await tool("create_session", { project, agent: "claude", prompt: "do: say Hello from MCP", model: "sonnet", runtimeMode: "approval-required" });
  const sessionId = created.value.sessionId ?? created.value.session?.id;
  if (!sessionId) throw new Error(`create_session: ${JSON.stringify(created.message)}`);
  const thread = async () => (await d.get(`/api/sessions/${sessionId}/thread`, { quiet: true })).json?.thread;
  const over = (count) => until(`turn ${count} is over`, async () => { const turns = (await thread())?.turns ?? []; return turns.length === count && turns[count - 1].state === "completed"; }).then(() => chat.idle());
  const chat = new Chat(d, { id: sessionId }, "claude");
  await over(1);
  await tool("get_session", { sessionId });
  await tool("send_message", { sessionId, text: "do: bash echo from mcp > mcp.txt; say Ran it" });
  const requestId = await until("the chat asks", async () => /"requestId":"([^"]+)"/.exec(JSON.stringify(((await thread())?.items ?? []).filter((item) => item.activityKind === "approval.requested")))?.[1]);
  await tool("get_session", { sessionId }, { step: "get_session of a chat that asks" });
  await tool("respond_to_request", { sessionId, requestId, decision: "accept" });
  await over(2);
  await tool("respond_to_request", { sessionId, requestId, decision: "accept" }, { step: "respond_to_request again" });
  await tool("read_transcript", { sessionId, include: ["tools"] });
  await tool("wait_for_session", { sessionId, timeoutSeconds: 5 });
  await tool("get_turn_diff", { sessionId, turn: 2 });
  await tool("update_session", { sessionId, title: "Named by MCP" });
  await tool("search_sessions", { query: "Hello", project });
  const itemId = (await thread()).items.find((item) => item.activityKind === "tool.completed")?.id;
  await tool("read_tool_output", { sessionId, itemId });
  const fork = await tool("fork_session", { sessionId, title: "Forked by MCP", throughTurn: 1 }, { quiet: true });
  d.record("the fork", Object.keys(fork.value?.session ?? {}).sort());
  await tool("list_conversations", { project });
  await tool("control_session", { sessionId, action: "rewind", keepTurns: 1 }, { quiet: true }); // Its answer has the session "ready" or "stopped", as it catches it.
  await until("the chat is rewound", async () => (await thread())?.turns.length === 1);
  await tool("control_session", { sessionId, action: "close" });
  await until("the thread's folder is gone", () => !existsSync(join(d.daemonDir, "agent", "threads", sessionId)));
  const todo = await tool("update_todos", { project, action: "create", name: "List", body: "- [ ] From MCP\n- [ ] Second" });
  const todoId = todo.value?.todo?.id ?? todo.value?.id;
  await tool("update_todos", { project, action: "toggle", id: todoId, item: 1, checked: true });
  await tool("list_todos", { project });
  await tool("update_todos", { project, action: "delete", id: todoId });
  const prompt = await tool("update_saved_prompts", { action: "create", title: "Greeting", body: "Hello {{name}}", tags: ["x"] });
  await tool("update_saved_prompts", { action: "update", id: prompt.value?.prompt?.id ?? prompt.value?.id, description: "Says hello" });
  await tool("list_saved_prompts");
  await tool("set_workflow_secret", { name: "TOKEN", value: "hidden" });
  const definition = { name: "Via MCP", project: { kind: "existing", project }, nodes: [{ type: "trigger.manual", name: "Start", config: {} }, { type: "shell", name: "Echo", config: { script: "echo hi" } }], edges: [{ source: "Start", target: "Echo" }] };
  await tool("create_workflow", { ...definition, dryRun: true });
  const flow = await tool("create_workflow", definition);
  const workflowId = flow.value?.workflow?.id ?? flow.value?.workflowId;
  await tool("list_workflows", { project });
  await tool("get_workflow", { workflowId });
  const changed = await tool("update_workflow", { workflowId, revision: 0, ops: [{ op: "rename_node", node: "Echo", to: "Say" }] });
  await tool("preview_expression", { workflowId, template: "{{ workflow.name | upper }}" });
  await tool("run_workflow", { workflowId, revision: changed.value?.workflow?.revision ?? 1, wait: true, timeoutSeconds: 30 });
  await tool("get_workflow_runs", { workflowId });
  await tool("delete_workflow", { workflowId, confirm: true });
  await tool("get_agent_profile", { agent: "claude" });
  await tool("edit_agent_profile", { agent: "claude", changes: [{ action: "create", command: { name: "hello", body: "Say hello" } }, { action: "create", mcp: { name: "one", transport: "stdio", command: "true" } }] });
  await tool("get_agent_profile", { agent: "claude", kind: "command" });
  // What the list says of a chat follows the chat with a delay.
  await until("the fork's turn is listed", async () => (await d.get("/api/sessions", { quiet: true })).json.every((session) => session.kind !== "agent-chat" || session.latestTurn));
  await tool("list_sessions", { project });
  await d.get(`/api/todos?projectPath=${q(dir)}`, { step: "the todos MCP wrote" });
  await d.stop();
  d.recordAppdir("appdir on disk", { skip: (path) => /workflow-runs?\/.*\.(log|ndjson)$/.test(path) });
  d.recordLogs();
}

export default [{ name: "mcp", about: "the MCP endpoint: handshake, tools/list, every tool once, a chat, todos and a workflow through its tools", world: { fakes: ["claude"] }, run: mcp }];
