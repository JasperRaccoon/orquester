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
await with_({ pathToClaudeCodeExecutable: "claude" });
await with_({ cwd: "/tmp" });
await with_({ cwd: "" });
for (const o of [
  { additionalDirectories: ["/a", "/b"] }, { additionalDirectories: [] }, { allowedTools: ["A", "B(c, d)"], disallowedTools: ["C", "D"] }, { allowedTools: [], disallowedTools: [] },
  { canUseTool: F },
  { tools: ["A", "B"] }, { tools: [] }, { tools: { type: "preset", preset: "claude_code" } }, { extraArgs: { a: "1", b: null, c: "", "mcp-config": "/f", debug: null } }, { extraArgs: { settings: "/s", effort: "low" }, effort: "high", settings: { a: 1 } }, { extraArgs: { x: "1", settings: "/s", y: "2" } }, { extraArgs: { x: "1", settings: null }, settings: "/f" }, { extraArgs: { settings: '{"a":1}' } }, { extraArgs: {} },
  { extraArgs: { settings: "/s" } }, { toolConfig: { askUserQuestion: { previewFormat: "html" } } }, { toolConfig: {} }, { toolConfig: { askUserQuestion: {} } }, { resume: "abc" },
  { hooks: { PreToolUse: [{ matcher: "X", hooks: [F, F], timeout: 3 }, { hooks: [F] }], Stop: [], UserPromptSubmit: [{ hooks: [] }] } }, { hooks: {} }, { hooks: { Stop: [{ matcher: "", hooks: [F], timeout: 0 }] } }, { onUserDialog: F, supportedDialogKinds: ["a"] }, { onUserDialog: F }, { onUserDialog: F, supportedDialogKinds: [] }, { supportedDialogKinds: ["a"] }, { supportedDialogKinds: [] },
  { persistSession: false }, { persistSession: true }, { includePartialMessages: true }, { includePartialMessages: false },
  { thinking: { type: "adaptive" } }, { thinking: { type: "adaptive", display: "summarized" } }, { thinking: { type: "enabled", budgetTokens: 5 } }, { thinking: { type: "enabled", budgetTokens: 0 } }, { thinking: { type: "enabled" } }, { thinking: { type: "enabled", display: "summarized" } }, { thinking: { type: "disabled" } }, { thinking: { type: "enabled", budgetTokens: 5, display: "omitted" } },
  { effort: "xhigh" },
  { mcpServers: { s: { command: "c", args: ["x"], env: { A: "b" } }, h: { type: "http", url: "http://u" }, k: { type: "sdk", name: "kk", timeout: 3, instance: F } } }, { mcpServers: {} }, { mcpServers: { k: { type: "sdk", name: "kk", instance: F } } }, { mcpServers: { k: { type: "sdk", name: "kk", timeout: 0, instance: F } } }, { strictMcpConfig: true, mcpServers: {} }, { strictMcpConfig: false }, { mcpServers: { "é \"": { command: "ü\n" } } },
  { permissionMode: "plan" }, { permissionMode: "bypassPermissions" }, { permissionMode: "bypassPermissions", allowDangerouslySkipPermissions: true }, { allowDangerouslySkipPermissions: true }, { allowDangerouslySkipPermissions: false },
  { plugins: [{ type: "local", path: "/p" }, { type: "local", path: "/q", skipMcpDiscovery: true }] }, { plugins: [{ type: "local", path: "/p", skipMcpDiscovery: true }] }, { plugins: [{ type: "remote", path: "/p" }] }, { plugins: [] }, { plugins: [{ type: "local", path: "/p", skipMcpDiscovery: false }] },
  { agentProgressSummaries: true }, { agentProgressSummaries: false }, { resume: "abc", resumeSessionAt: "def" }, { sessionId: "z" }, { sessionId: "z", resume: "a" }, { resume: "a" }, { resume: "", sessionId: "", resumeSessionAt: "" },
  { settings: { model: "x" } }, { settings: { sandbox: { x: 1 }, b: 2 } }, { settings: " {bad" },
  { settings: { a: { b: [1, "é"] } } }, { settings: "/s.json" }, { settings: {} }, { settings: "" }, { settings: '{"a": 1}' }, { settingSources: ["user", "local"] }, { settingSources: [] },
  { skills: ["a", "b"] }, { skills: "all" }, { skills: [] }, { skills: ["a"], allowedTools: ["X"] }, { skills: ["a"], allowedTools: ["Skill"] }, { skills: ["a"], allowedTools: ["Skill(a)"] }, { skills: ["a"], tools: ["Read"] }, { skills: "all", allowedTools: ["X"] }, { skills: "all", allowedTools: ["Skill"] }, { skills: ["a", "a"], allowedTools: ["X", "X"] },
  { stderr: F },
  { systemPrompt: "hello" }, { systemPrompt: ["a", "b"] }, { systemPrompt: "" }, { systemPrompt: [] }, { systemPrompt: { type: "preset", preset: "claude_code" } }, { systemPrompt: { type: "preset", preset: "claude_code", append: "x", excludeDynamicSections: true, snapshot: false } }, { systemPrompt: { type: "preset", preset: "claude_code", append: "", excludeDynamicSections: false, snapshot: true } },
  { systemPrompt: { type: "custom", prompt: "p" } }, { systemPrompt: { type: "custom", prompt: ["p", "q"], snapshot: true } }, { systemPrompt: { type: "custom", prompt: "", snapshot: false } },
  { canUseTool: F, allowedTools: ["A", "B(x)", "", "C"] }, { canUseTool: F, allowedTools: ["B(x)"] }, { canUseTool: F, permissionMode: "bypassPermissions", allowedTools: ["A"] }, { canUseTool: F, skills: ["a"] }, { canUseTool: F, skills: "all" }, { canUseTool: F, allowedTools: ["mcp__o__x"] }, { model: "" }, { model: "o p" }
]) await with_(o);
await with_({
  additionalDirectories: ["/a"], allowedTools: ["A(1)"], disallowedTools: ["D"], canUseTool: F, tools: ["T"], extraArgs: { zz: "1" }, toolConfig: { askUserQuestion: { previewFormat: "html" } }, hooks: { Stop: [{ hooks: [F] }] }, onUserDialog: F,
  supportedDialogKinds: ["k"], persistSession: false, includePartialMessages: true, thinking: { type: "enabled", budgetTokens: 3, display: "omitted" }, effort: "low", mcpServers: { s: { command: "c" }, a: { type: "sdk", name: "aa", timeout: 9, instance: F }, b: { type: "sdk", name: "bb", instance: F } }, model: "m", permissionMode: "plan", allowDangerouslySkipPermissions: true,
  plugins: [{ type: "local", path: "/p" }], agentProgressSummaries: true, resume: "r", sessionId: "i", resumeSessionAt: "ra", settings: { a: 1 }, settingSources: ["user"], skills: ["k"], strictMcpConfig: true,
  cwd: "/c", systemPrompt: { type: "preset", preset: "claude_code", append: "x", excludeDynamicSections: true, snapshot: true }
});
await with_({ systemPrompt: { type: "custom", prompt: "p", snapshot: true }, plugins: [{ type: "local", path: "/p" }], tools: { type: "preset", preset: "claude_code" }, additionalDirectories: ["/a"], sessionId: "s" });
for (const prompt of ["hi", "", "é\n\"\u2028"]) await add(native, prompt);
await add({ ...native, canUseTool: F, hooks: { Stop: [{ hooks: [F] }] } }, "hi");
writeGolden("options", { cases });
process.exit(0);
