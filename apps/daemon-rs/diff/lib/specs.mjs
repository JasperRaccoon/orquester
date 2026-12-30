// The daemons that can stand on a side: `ts` (the separate checkout), `altered` (the
// same with a few wrong answers, to see the harness catch them) and `rs` (the Rust binary).
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { CHECKOUT, DIFF_DIR, TS_DAEMON_DIR } from "./paths.mjs";

/** Where a deploy has it. It finds its assets, and `apps/box-agent` with any agent builds, from there: the same files as the TypeScript side's. */
export const RS_TARGET = process.env.ORQ_RS_BIN_DIR ?? join(CHECKOUT, "apps", "daemon-rs", "bin");
export const DEFAULT_RS_CMD = `${RS_TARGET}/orquester-daemon --appdir <dir>`;

export function daemonSpec(name, { rsCmd = DEFAULT_RS_CMD } = {}) {
  if (name === "ts" || name === "altered") {
    const tsx = createRequire(join(TS_DAEMON_DIR, "package.json")).resolve("tsx");
    return { name, code: [CHECKOUT], argv: (dir) => [process.execPath, "--import", pathToFileURL(tsx).href, join(TS_DAEMON_DIR, "src", "cli.ts"), "--appdir", dir], ...(name === "altered" ? { env: { NODE_OPTIONS: `--require ${join(DIFF_DIR, "lib/alter.cjs")}` } } : {}) };
  }
  if (name === "rs") {
    const words = rsCmd.split(/\s+/).filter(Boolean);
    if (!words.includes("<dir>")) throw new Error("--rs-cmd must contain <dir>, the appdir's place");
    if (!existsSync(words[0])) throw new Error(`no Rust daemon at ${words[0]}; build it or pass --rs-cmd`);
    return { name, code: [CHECKOUT, words[0]], argv: (dir) => words.map((word) => (word === "<dir>" ? dir : word)) };
  }
  throw new Error(`unknown side "${name}" (ts, rs or altered)`);
}
