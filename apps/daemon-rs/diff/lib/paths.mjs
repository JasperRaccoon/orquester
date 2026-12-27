// Where the harness works. Everything it creates is below BASE; nothing outside it is written.
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const DIFF_DIR = resolve(dirname(fileURLToPath(import.meta.url)), "..");
export const BASE = process.env.DIFF_BASE ?? "/var/lib/orquester/tmp/daemon-diff";
export const RUNS = join(BASE, "runs");
/** The separate checkout the TypeScript daemon runs from. Never the working checkout. */
export const CHECKOUT = process.env.DIFF_CHECKOUT ?? join(BASE, "checkout");
export const TS_DAEMON_DIR = join(CHECKOUT, "apps", "daemon");
export const FIXTURES = join(TS_DAEMON_DIR, "test", "fixtures");
/** tsx's transpile cache, shared by the runs so a boot does not transpile the whole daemon again. */
export const TSX_CACHE = join(BASE, "tsx-cache");

export function requireCheckout() {
  if (!existsSync(join(CHECKOUT, "node_modules")) || !existsSync(TS_DAEMON_DIR)) {
    throw new Error(`no TypeScript checkout at ${CHECKOUT}; see README.md, "Setup"`);
  }
  if (resolve(DIFF_DIR).startsWith(resolve(CHECKOUT) + "/")) {
    throw new Error("the harness must not run from the checkout it tests");
  }
}

/** A package the daemon has installed (`ws`, `better-sqlite3`), so the harness needs no dependency of its own. */
export const daemonRequire = (name) => createRequire(join(TS_DAEMON_DIR, "package.json"))(name);
