// Golden vectors of the built-in spawn: CLIs that are really started, by scripts `spawn_test.rs` writes again.
//   env -i HOME=/tmp PATH="$PATH" node spawn.mjs
import { chmodSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { never, sdk, tick, writeGolden } from "./fake.mjs";

const dir = realpathSync(mkdtempSync(join(tmpdir(), "claude-sdk-spawn-")));
writeFileSync(join(dir, "cli"), '#!/bin/sh\neval "$SCRIPT"\n');
chmodSync(join(dir, "cli"), 0o755);
writeFileSync(join(dir, "plain"), "text");
mkdirSync(join(dir, "folder"));

const init = `read l; id=$(echo "$l" | sed 's/.*"request_id":"\\([^"]*\\)".*/\\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'$id'","response":{"commands":[]}}}'; `;
const cases = [
  { path: "nope" }, { path: "plain" }, { path: "folder" }, { path: "cli/x" }, { path: "cli", cwd: "nowhere" }, { path: "cli", cwd: "plain" }, { path: "nope.mjs", executable: "no-such-runtime" },
  { path: "cli", script: "pwd >&2; exit 0", cwd: "folder" },
  { path: "cli", script: "exit 6" }, { path: "cli", script: "echo '{\"type\":\"a\"}'; echo oops >&2; exit 5" }, { path: "cli", script: "printf 'a\\n\\n\\n' >&2; exit 1" }, { path: "cli", script: "echo fine >&2; exit 0" },
  { path: "cli", script: "i=0; while [ $i -lt 400 ]; do echo \"line $i é😀\" >&2; i=$((i+1)); done; exit 1" }, { path: "cli", script: "head -c 9000 /dev/zero | tr '\\0' x >&2; exit 1" },
  { path: "cli", script: "(sleep 0.05; echo late >&2) & exec 1>&-; exit 5" }, { path: "cli", script: "(sleep 1; echo too late >&2) >/dev/null & exec 1>&-; exit 5" },
  { path: "cli", script: "kill -9 $$" }, { path: "cli", script: "kill -TERM $$" },
  { path: "cli", script: `${init}echo '{"type":"result","subtype":"error_x","is_error":true,"errors":["e"]}'; exit 1` },
  { path: "cli", script: `${init}read l; echo "$l"; cat > /dev/null; echo '{"type":"eof"}'; echo '{"type":"result"}'; exit 0`, prompt: { type: "user", message: { role: "user", content: "é\u2028" } } },
  { path: "cli", script: `${init}read l; echo '{"type":"result","subtype":"success"}'; cat > /dev/null; echo '{"type":"eof"}'; exit 0`, prompt: "hi" },
  { path: "cli", script: `${init}echo '{"type":"up"}'; cat > /dev/null; echo '{"type":"eof"}'; exit 3`, then: "close" },
  { path: "cli", script: `${init}echo '{"type":"up"}'; cat > /dev/null; echo '{"type":"eof"}'; exit 3`, then: "abort" },
  { path: "cli", script: `${init}echo '{"type":"up"}'; trap 'echo TERM >&2; exit 9' TERM; while :; do sleep 0.05; done`, then: "close" },
  { path: "cli", script: `${init}echo '{"type":"up"}'; trap 'echo TERM >&2; exit 9' TERM; while :; do sleep 0.05; done`, then: "abort" }
];
const plain = (value) => JSON.parse(JSON.stringify(value).replaceAll(dir, "$DIR"));

const run = async ({ path, script = "", cwd, executable, prompt, then }) => {
  const got = { messages: [], stderr: "" };
  const abortController = new AbortController();
  const env = { PATH: "/usr/bin:/bin", SCRIPT: script };
  const input = typeof prompt === "string" ? prompt : prompt ? (async function* () { yield prompt; })() : never();
  try {
    const q = sdk.query({ prompt: input, options: { abortController, pathToClaudeCodeExecutable: join(dir, path), env, executable, ...(cwd && { cwd: join(dir, cwd) }), stderr: (text) => (got.stderr += text) } });
    q.initializationResult().catch(() => {});
    try {
      for await (const m of q) {
        got.messages.push(m);
        if (m.type === "up") then === "close" ? q.close() : abortController.abort();
      }
      got.end = "done";
    } catch (e) {
      got.end = { name: e.name, message: e.message, ...e };
    }
    // What a stopped process still says.
    if (then) await tick(2500);
  } catch (e) {
    got.thrown = { name: e.name, message: e.message, ...e };
  }
  return plain(got);
};
const played = await Promise.all(cases.map(async (c) => ({ ...c, got: await run(c) })));
writeGolden("spawn", { cases: played });
rmSync(dir, { recursive: true });
process.exit(0);
