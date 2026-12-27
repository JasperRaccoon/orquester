// A fake `sudo`: becomes nobody. `sudo -n true` and `sudo -n tailscale …` (the fake one) work once
// the scenario's tailscale.json says `sudo: true`; everything else is refused.
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const file = join(process.env.DIFF_FAKE_STATE, "tailscale.json");
const args = process.argv.slice(2);
if (args[0] !== "-n" || !existsSync(file) || JSON.parse(readFileSync(file, "utf8")).sudo !== true) { console.error("sudo: a password is required"); process.exit(1); }
if (args[1] === "true") process.exit(0);
if (args[1] !== "tailscale") { console.error(`sudo: ${args[1]}: command not found`); process.exit(1); }
const { status } = spawnSync(process.execPath, [join(dirname(fileURLToPath(import.meta.url)), "tailscale.mjs"), ...args.slice(2)], { stdio: "inherit", env: { ...process.env, DIFF_FAKE_ROOT: "1" } });
process.exit(status ?? 1);
