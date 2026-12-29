// The real SDK, resolved as the daemon resolves it, and a CLI stand-in it talks to through
// `spawnClaudeCodeProcess`: it records the spawn options and every line written to stdin.
import { EventEmitter } from "node:events";
import { createRequire } from "node:module";
import { PassThrough, Writable } from "node:stream";
import { pathToFileURL, fileURLToPath } from "node:url";
import { writeFileSync } from "node:fs";

const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
export const sdk = await import(pathToFileURL(require.resolve("@anthropic-ai/claude-agent-sdk")).href);

export const INIT = { commands: [{ name: "c", description: "d", argumentHint: "" }], agents: [{ name: "a", description: "b" }], output_style: "default", available_output_styles: ["default"], models: [{ value: "m", displayName: "M", description: "x" }], account: { email: "e@example.invalid" } };

export class FakeCli extends EventEmitter {
  constructor(spawn, onFrame) {
    super();
    this.spawnOptions = spawn;
    this.lines = [];
    this.ended = false;
    this.killed = false;
    this.exitCode = null;
    this.signalCode = null;
    this.stdout = new PassThrough();
    let buffer = "";
    this.stdin = new Writable({
      write: (chunk, _e, done) => {
        buffer += chunk.toString("utf8");
        let i;
        while ((i = buffer.indexOf("\n")) >= 0) {
          const line = buffer.slice(0, i);
          buffer = buffer.slice(i + 1);
          this.lines.push(line);
          onFrame?.(JSON.parse(line), this);
        }
        done();
      },
      final: (done) => {
        this.ended = true;
        this.emit("stdin-end");
        done();
      }
    });
  }
  send(frame) {
    this.stdout.write(typeof frame === "string" ? frame : JSON.stringify(frame) + "\n");
  }
  exit(code, signal = null) {
    if (this.exitCode !== null || this.signalCode !== null) return;
    this.exitCode = code;
    this.signalCode = signal;
    this.stdout.end();
    this.emit("exit", code, signal);
  }
  kill(signal) {
    if (this.exitCode !== null || this.signalCode !== null) return false;
    this.killed = true;
    return true;
  }
}

export const writeGolden = (name, value) => writeFileSync(fileURLToPath(new URL(`../golden/${name}.json`, import.meta.url)), `{\n${Object.entries(value).map(([k, v]) => `${JSON.stringify(k)}: ${Array.isArray(v) ? `[\n${v.map((x) => JSON.stringify(x)).join(",\n")}\n]` : JSON.stringify(v)}`).join(",\n")}\n}\n`);
export const never = () => ({ [Symbol.asyncIterator]: () => ({ next: () => new Promise(() => {}) }) });
export const tick = (ms = 0) => new Promise((r) => setTimeout(r, ms));

/** `$fn` where a callback goes, or the instance of an SDK MCP server. */
export const real = (value, key) => {
  if (value === "$fn") return key === "instance" ? { connect: async () => {}, close: async () => {} } : async () => ({});
  if (Array.isArray(value)) return value.map((v) => real(v));
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, real(v, k)]));
};
