// Runs every case under the real node-pty and records what the terminal printed and how the process ended.
// node crates/pty/tests/oracle/cases.mjs   (from apps/daemon-rs; writes tests/golden/cases.json; Linux)
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";

const pty = createRequire(new URL("../../../../../daemon/package.json", import.meta.url))("node-pty");
const env = { PATH: "/usr/local/bin:/usr/bin:/bin", LC_ALL: "C" };
const sh = (script, rest = {}) => ({ file: "sh", args: ["-c", script], ...rest, options: { env, cwd: "/tmp", ...rest.options } });

// A step waits for output that only the process it is meant for can print: dash loses a ^C that comes while it forks.
// `steps`: once the output holds `after`, do the rest in order.
const cases = {
  "output and exit code": sh("echo hello; exit 3"),
  "line discipline": sh("stty -a"),
  "line discipline, encoding null": sh("stty -a", { options: { encoding: null } }),
  "size given": sh("stty size", { options: { cols: 132, rows: 43 } }),
  "size absent": sh("stty size"),
  "size zero": sh("stty size", { options: { cols: 0, rows: 0 } }),
  "environment": { file: "env", args: [], options: { env: { ...env, A: "b=c", EMPTY: "", "ñ": "日本" }, cwd: "/tmp" } },
  "environment, TERM kept": { file: "env", args: [], options: { env: { ...env, TERM: "screen", PWD: "/elsewhere" }, cwd: "/" } },
  "environment, name wins": { file: "env", args: [], options: { env: { TERM: "screen", ...env }, cwd: "/", name: "xterm-256color" } },
  "file found in the child's PATH": { file: "tool", args: ["x"], options: { env: { PATH: "/nowhere" }, cwd: "/tmp" } },
  "no such file": { file: "/no/such/file", args: [], options: { env, cwd: "/tmp" } },
  "file is a directory": { file: "/tmp", args: [], options: { env, cwd: "/tmp" } },
  "no such cwd": sh("echo never", { options: { cwd: "/no/such/dir" } }),
  "arguments": { file: "printf", args: ["[%s]", "a b", "", "'q\"", "ñ🙂", "-n"], options: { env, cwd: "/tmp" } },
  "file absent": { file: "", args: ["-c", "echo $0"], options: { env, cwd: "/tmp" } },
  "ended by a signal": sh("kill -TERM $$"),
  "ended by SIGKILL": sh("kill -KILL $$"),
  "session leader with the terminal": sh("test \"$(ps -o sid= -p $$ | tr -d ' ')\" = $$ && echo leader; echo tty > /dev/tty; tty | sed 's/[0-9]*$//'"),
  "signals are at their defaults": sh("grep -E 'Sig(Blk|Ign|Cgt)' /proc/self/status"),
  "no descriptors but its own": { file: "ls", args: ["/proc/self/fd"], options: { env, cwd: "/tmp" } },
  "utf-8 across writes": sh("printf 'a\\303'; sleep 0.05; printf '\\261\\360\\237'; sleep 0.05; printf '\\231\\202\\377z'"),
  "input echoed and read": sh("printf 'ready>'; read line; echo \"got $line\"", { steps: [{ after: "ready>", write: "ñandú 🙂\r" }] }),
  "interrupted from the keyboard": { file: "sh", args: ["-c", "echo x | cat - /dev/tty"], options: { env, cwd: "/tmp" }, steps: [{ after: "x\r\n", write: "\x03" }] },
  "end of input from the keyboard": sh("echo ready; cat; echo done", { steps: [{ after: "ready\r\n", write: "one\r\x04" }] }),
  "a printing process can still be interrupted": { ...sh("trap 'exit 7' INT; echo ready; yes >/dev/tty"), steps: [{ after: "y\r\ny\r\ny", write: "\x03" }], ignoreOutput: true },
  "resize": sh("trap 'stty size; exit 5' WINCH; echo ready; while :; do sleep 0.02; done", { steps: [{ after: "ready", resize: [100, 40] }] }),
  "kill is SIGHUP": sh("trap 'echo hup; exit 6' HUP; echo ready; while :; do sleep 0.02; done", { steps: [{ after: "ready", kill: true }] }),
  "kill, untrapped": sh("echo ready; exec sleep 30", { steps: [{ after: "ready", kill: true }] }),
  "kill with a signal": sh("echo ready; exec sleep 30", { steps: [{ after: "ready", kill: "SIGTERM", number: 15 }] }),
  "a background process holding the terminal": sh("trap '' HUP; sleep 3 & echo left; exit 4"),
  "much input": sh("stty -echo -icanon; printf ready; head -c 300000 | cksum", { steps: [{ after: "ready", write: "0123456789abcdef".repeat(18750) }] }),
  "much output": { ...sh("head -c 2000000 /dev/zero | tr '\\0' x; printf end"), count: true },
  "a login shell": { file: "bash", args: ["--norc", "--noprofile", "-i"], options: { env: { ...env, PS1: "$ " }, cwd: "/tmp", name: "xterm-256color" }, steps: [{ after: "$ ", write: "echo $((6 * 7)); echo $COLUMNS\r" }, { after: "80\r\n\x1b[?2004h$ ", write: "exit 9\r" }] }
};

const golden = {};
for (const [title, c] of Object.entries(cases)) {
  golden[title] = await new Promise((resolve) => {
    const term = pty.spawn(c.file, c.args, { ...c.options });
    const chunks = [];
    const output = () => c.options.encoding === null ? Buffer.concat(chunks).toString() : chunks.join("");
    const steps = [...(c.steps ?? [])];
    term.onData((d) => {
      chunks.push(d);
      while (steps.length && output().includes(steps[0].after)) {
        const step = steps.shift();
        if (step.write) term.write(step.write);
        if (step.resize) term.resize(...step.resize);
        if (step.kill) term.kill(step.kill === true ? undefined : step.kill);
      }
    });
    term.onExit(({ exitCode, signal }) => {
      const out = output();
      resolve({ case: c, exitCode, signal, ...(c.ignoreOutput ? {} : c.count ? { length: out.length } : { output: out }) });
    });
  });
}
writeFileSync(new URL("../golden/cases.json", import.meta.url), JSON.stringify(golden, null, 1) + "\n");
for (const [t, { case: _, ...r }] of Object.entries(golden)) console.log(t, "=>", JSON.stringify(r));
process.exit(0);
