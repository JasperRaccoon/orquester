import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
for (const name of ["json", "num", "str", "regex", "regex-syntax", "regex-case", "date", "intl", "uri"])
  execFileSync(process.execPath, [fileURLToPath(new URL(`${name}.mjs`, import.meta.url))], { stdio: "inherit", env: { ...process.env, TZ: "UTC", LC_ALL: "en_US.UTF-8" } });
