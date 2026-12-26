// Golden vectors of what query() makes of its options: the command, its arguments and environment, the first lines on
// stdin, what it throws and warns of.
//   env -i PATH="$PATH" node options.mjs
import { FakeCli, never, real, sdk, tick, writeGolden } from "./fake.mjs";

for (const key of Object.keys(process.env)) delete process.env[key];
Object.assign(process.env, { HOME: "/home/x", NODE_OPTIONS: "--foo", Z: "" });
const warnings = [];
process.removeAllListeners("warning");
process.on("warning", (w) => warnings.push(`${w.name} [${w.code}]: ${w.message}`));

const F = "$fn";
const native = { pathToClaudeCodeExecutable: "/x/claude", env: { PATH: "/bin" } };
const cases = [];
const add = async (options, prompt) => {
  let cli;
  const got = {};
  try {
    const q = sdk.query({ prompt: prompt ?? never(), options: { ...real(options), spawnClaudeCodeProcess: (o) => (cli = new FakeCli(o, () => {})) } });
    await tick(5);
    q.close();
    const { command, args, cwd, env } = cli.spawnOptions;
    Object.assign(got, { command, args, ...(cwd !== undefined && { cwd }), env });
    got.lines = cli.lines.map((line) => {
      const { request_id, ...frame } = JSON.parse(line);
      return frame;
    });
  } catch (e) {
    got.error = { name: e.name, message: e.message };
  }
  if (warnings.length > 0) got.warnings = warnings.splice(0);
  cases.push({ options, ...(prompt !== undefined && { prompt }), got });
};
const with_ = (options) => add({ ...native, ...options });

await add({ pathToClaudeCodeExecutable: "/x/claude" });
await add({ ...native, env: { PATH: "/bin", NODE_OPTIONS: "--foo", E: "", CLAUDE_CODE_ENTRYPOINT: "zz", DEBUG: "1", CLAUDE_AGENT_SDK_VERSION: "9" } });
await add({ ...native, env: { CLAUDE_CODE_ENTRYPOINT: "", A: "1", DEBUG_CLAUDE_AGENT_SDK: "1", CLAUDE_AGENT_SDK_VERSION: "" } });
for (const value of ["0", "", "v", "true", "TRUE", "yes", "on", "false", "2"]) await add({ ...native, env: { DEBUG_CLAUDE_AGENT_SDK: value, DEBUG: "x" } });
for (const path of ["cli.js", "cli.mjs", "cli.cjs", "cli.ts", "cli.tsx", "cli.jsx", "cli.JS", "js", ".js"]) await with_({ pathToClaudeCodeExecutable: `/x/${path}` });
await with_({ pathToClaudeCodeExecutable: "/x/cli.js", executableArgs: ["--a", "b"] });
await with_({ pathToClaudeCodeExecutable: "/x/cli.js", executable: "bun" });
await with_({ pathToClaudeCodeExecutable: "/x/cli.js", executable: "deno", executableArgs: ["-q"] });
await with_({ executable: "bun", executableArgs: ["--b"] });
await with_({ pathToClaudeCodeExecutable: "claude" });
await with_({ cwd: "/tmp" });
await with_({ cwd: "" });
for (const o of [
  { additionalDirectories: ["/a", "/b"] }, { additionalDirectories: [] }, { projectConfigRoot: "/r" }, { projectConfigRoot: "" }, { agent: "x", agents: { x: { description: "d", prompt: "p", tools: ["A"] } } }, { agents: {} }, { agent: "" }, { allowedTools: ["A", "B(c, d)"], disallowedTools: ["C", "D"] }, { allowedTools: [], disallowedTools: [] },
  { canUseTool: F }, { canUseTool: F, permissionPromptToolName: "t" }, { permissionPromptToolName: "t" }, { permissionPrompts: "none" }, { permissionPrompts: "none", canUseTool: F }, { permissionPrompts: "host" }, { continue: true }, { continue: false }, { toolAliases: { Bash: "x" } }, { toolAliases: {} },
  { tools: ["A", "B"] }, { tools: [] }, { tools: { type: "preset", preset: "claude_code" } }, { extraArgs: { a: "1", b: null, c: "", "mcp-config": "/f", debug: null } }, { extraArgs: { settings: "/s", effort: "low" }, effort: "high", settings: { a: 1 } }, { extraArgs: { x: "1", settings: "/s", y: "2" } }, { extraArgs: { x: "1", settings: null }, settings: "/f" }, { extraArgs: { settings: '{"a":1}' }, sandbox: { enabled: true } }, { extraArgs: {} },
  { extraArgs: { settings: "/s" }, sandbox: { enabled: true } }, { fallbackModel: "m", model: "o" }, { fallbackModel: "m", model: "m" }, { fallbackModel: "m" }, { enableFileCheckpointing: true }, { enableFileCheckpointing: false }, { toolConfig: { askUserQuestion: { previewFormat: "html" } } }, { toolConfig: {} }, { toolConfig: { askUserQuestion: {} } }, { forkSession: true, resume: "abc" }, { forkSession: false }, { betas: ["b1", "b2"] }, { betas: [] },
  { hooks: { PreToolUse: [{ matcher: "X", hooks: [F, F], timeout: 3 }, { hooks: [F] }], Stop: [], UserPromptSubmit: [{ hooks: [] }] } }, { hooks: {} }, { hooks: { Stop: [{ matcher: "", hooks: [F], timeout: 0 }] } }, { onElicitation: F }, { onUserDialog: F, supportedDialogKinds: ["a"] }, { onUserDialog: F }, { onUserDialog: F, supportedDialogKinds: [] }, { supportedDialogKinds: ["a"] }, { supportedDialogKinds: [] },
  { perTaskStopAffordance: true }, { perTaskStopAffordance: false }, { persistSession: false }, { persistSession: true }, { includeHookEvents: true }, { includePartialMessages: true }, { includeHookEvents: false, includePartialMessages: false }, { forwardSubagentText: true }, { forwardSubagentText: false },
  { thinking: { type: "adaptive" } }, { thinking: { type: "adaptive", display: "summarized" } }, { thinking: { type: "enabled", budgetTokens: 5 } }, { thinking: { type: "enabled", budgetTokens: 0 } }, { thinking: { type: "enabled" } }, { thinking: { type: "enabled", display: "summarized" } }, { thinking: { type: "disabled" } }, { thinking: { type: "enabled", budgetTokens: 5, display: "omitted" } }, { maxThinkingTokens: 9 }, { maxThinkingTokens: 0 }, { maxThinkingTokens: 9, thinking: { type: "adaptive" } }, { maxThinkingTokens: 9, thinking: { type: "enabled" } },
  { effort: "xhigh" }, { maxTurns: 1 }, { maxTurns: 0 }, { maxBudgetUsd: 1.5 }, { maxBudgetUsd: 0 }, { taskBudget: { total: 100 } },
  { mcpServers: { s: { command: "c", args: ["x"], env: { A: "b" } }, h: { type: "http", url: "http://u" }, k: { type: "sdk", name: "kk", timeout: 3, instance: F } } }, { mcpServers: {} }, { mcpServers: { k: { type: "sdk", name: "kk", instance: F } } }, { mcpServers: { k: { type: "sdk", name: "kk", timeout: 0, instance: F } } }, { strictMcpConfig: true, mcpServers: {} }, { strictMcpConfig: false }, { mcpServers: { "é \"": { command: "ü\n" } } },
  { outputFormat: { type: "json_schema", schema: { type: "object" } } }, { permissionMode: "plan" }, { permissionMode: "bypassPermissions" }, { permissionMode: "bypassPermissions", allowDangerouslySkipPermissions: true }, { allowDangerouslySkipPermissions: true }, { allowDangerouslySkipPermissions: false }, { planModeInstructions: "do" }, { planModeInstructions: "" },
  { plugins: [{ type: "local", path: "/p" }, { type: "local", path: "/q", skipMcpDiscovery: true }] }, { plugins: [{ type: "local", path: "/p", skipMcpDiscovery: true }], pluginDelivery: "initialize" }, { plugins: [{ type: "remote", path: "/p" }] }, { plugins: [{ type: "remote", path: "/p" }], pluginDelivery: "initialize" }, { plugins: [] }, { pluginDelivery: "initialize", plugins: [] }, { pluginDelivery: "argv", plugins: [{ type: "local", path: "/p", skipMcpDiscovery: false }] },
  { promptSuggestions: true }, { promptSuggestions: false }, { agentProgressSummaries: true }, { agentProgressSummaries: false }, { resume: "abc", resumeSessionAt: "def", resumeDropsTurn: "ghi" }, { sessionId: "z" }, { sessionId: "z", resume: "a" }, { sessionId: "z", resume: "a", forkSession: true }, { continue: true, resume: "a" }, { resume: "", sessionId: "", resumeSessionAt: "", resumeDropsTurn: "" }, { continue: true, sessionId: "z" },
  { sandbox: { enabled: true } }, { sandbox: { enabled: true }, settings: { model: "x" } }, { sandbox: { enabled: true }, settings: "/s.json" }, { sandbox: { enabled: false, failIfUnavailable: false }, settings: '{"a":1}' }, { sandbox: { autoAllowBashIfSandboxed: true } }, { sandbox: { enabled: true, failIfUnavailable: false }, settings: { sandbox: { x: 1 }, b: 2 } }, { sandbox: {} }, { sandbox: { enabled: true }, settings: " {bad" }, { sandbox: { enabled: true }, settings: "" },
  { settings: { a: { b: [1, "é"] } } }, { settings: "/s.json" }, { settings: {} }, { settings: "" }, { settings: '{"a": 1}' }, { managedSettings: { a: 1 } }, { managedSettings: {} }, { settingSources: ["user", "local"] }, { settingSources: [] },
  { skills: ["a", "b"] }, { skills: "all" }, { skills: [] }, { skills: ["a"], allowedTools: ["X"] }, { skills: ["a"], allowedTools: ["Skill"] }, { skills: ["a"], allowedTools: ["Skill(a)"] }, { skills: ["a"], tools: ["Read"] }, { skills: "all", allowedTools: ["X"] }, { skills: "all", allowedTools: ["Skill"] }, { skills: ["a", "a"], allowedTools: ["X", "X"] },
  { debug: true }, { debug: false }, { debugFile: "/d" }, { debug: true, debugFile: "/d" }, { debugFile: "" }, { stderr: F },
  { systemPrompt: "hello" }, { systemPrompt: ["a", "b"] }, { systemPrompt: "" }, { systemPrompt: [] }, { systemPrompt: { type: "preset", preset: "claude_code" } }, { systemPrompt: { type: "preset", preset: "claude_code", append: "x", excludeDynamicSections: true, snapshot: false } }, { systemPrompt: { type: "preset", preset: "claude_code", append: "", excludeDynamicSections: false, snapshot: true } },
  { systemPrompt: { type: "custom", prompt: "p" } }, { systemPrompt: { type: "custom", prompt: ["p", "q"], snapshot: true } }, { systemPrompt: { type: "custom", prompt: "", snapshot: false } }, { title: "T" }, { title: "" },
  { canUseTool: F, allowedTools: ["A", "B(x)", "", "C"] }, { canUseTool: F, allowedTools: ["B(x)"] }, { canUseTool: F, permissionMode: "bypassPermissions", allowedTools: ["A"] }, { canUseTool: F, skills: ["a"] }, { canUseTool: F, skills: "all" }, { canUseTool: F, allowedTools: ["mcp__o__x"] }, { model: "" }, { model: "o p" }
]) await with_(o);
await with_({
  additionalDirectories: ["/a"], projectConfigRoot: "/r", agent: "x", agents: { x: { description: "d", prompt: "p" } }, allowedTools: ["A(1)"], disallowedTools: ["D"], canUseTool: F, continue: true, toolAliases: { A: "b" }, tools: ["T"], extraArgs: { zz: "1" }, fallbackModel: "f", enableFileCheckpointing: true, toolConfig: { askUserQuestion: { previewFormat: "html" } }, forkSession: true, betas: ["b"], hooks: { Stop: [{ hooks: [F] }] }, onUserDialog: F, supportedDialogKinds: ["k"],
  perTaskStopAffordance: true, persistSession: false, includeHookEvents: true, includePartialMessages: true, forwardSubagentText: true, thinking: { type: "enabled", budgetTokens: 3, display: "omitted" }, effort: "low", maxTurns: 2, maxBudgetUsd: 3, taskBudget: { total: 4 }, mcpServers: { s: { command: "c" }, a: { type: "sdk", name: "aa", timeout: 9, instance: F }, b: { type: "sdk", name: "bb", instance: F } }, model: "m", outputFormat: { type: "json_schema", schema: { a: 1 } }, permissionMode: "plan",
  planModeInstructions: "pi", allowDangerouslySkipPermissions: true, permissionPrompts: "host", plugins: [{ type: "local", path: "/p" }], pluginDelivery: "initialize", promptSuggestions: true, agentProgressSummaries: true, resume: "r", sessionId: "i", resumeSessionAt: "ra", resumeDropsTurn: "rd", settings: { a: 1 }, sandbox: { enabled: true }, managedSettings: { m: 1 }, settingSources: ["user"], skills: ["k"], debug: true, strictMcpConfig: true, title: "t", cwd: "/c",
  systemPrompt: { type: "preset", preset: "claude_code", append: "x", excludeDynamicSections: true, snapshot: true }
});
await with_({ systemPrompt: { type: "custom", prompt: "p", snapshot: true }, permissionPromptToolName: "t", plugins: [{ type: "local", path: "/p" }], debugFile: "/df", tools: { type: "preset", preset: "claude_code" }, additionalDirectories: ["/a"], projectConfigRoot: "/r", sessionId: "s", forkSession: true });
for (const prompt of ["hi", "", "é\n\"\u2028"]) await add(native, prompt);
await add({ ...native, canUseTool: F, hooks: { Stop: [{ hooks: [F] }] } }, "hi");
writeGolden("options", { cases });
process.exit(0);
