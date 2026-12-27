// Writes tests/golden/launch.json: `defaultArgs`, what `launch` starts a browser with, and how it says that it could not.
// The browsers are shell scripts; tests/launch.rs starts the same ones.
//   node tests/oracle/launch.mjs
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createRequire } from "node:module";

const puppeteer = createRequire(path.resolve(import.meta.dirname, "../../../../../daemon/package.json"))("puppeteer-core");
const golden = {};

golden.defaultArgs = [
  { options: {} },
  { options: { headless: true, userDataDir: "/tmp/p", args: ["--no-first-run", "--window-size=1,2"] } },
  { options: { headless: "shell", args: ["http://a.test/", "--x"] } },
  { options: { headless: false } },
  { options: { devtools: true } },
  { options: { devtools: true, headless: true } },
  { options: { args: ["--disable-features=A,B", "--x", "--disable-features= C ", "--enable-features=D"] } },
  { options: { args: ["--disable-features=", "--enable-features", "--enable-features=E,--enable-features=F", "--disable-featuresX=1"] } },
  { options: { userDataDir: "C:\\profile" } },
  { options: { userDataDir: "\\\\host\\share" } },
  { options: { userDataDir: "/a/../b" } },
  { options: { userDataDir: "" } },
  { options: { args: [""] } },
  { env: { PUPPETEER_DANGEROUS_NO_SANDBOX: "true" }, options: {} },
  { env: { PUPPETEER_DANGEROUS_NO_SANDBOX: "true" }, options: { args: ["--no-sandbox"] } },
  { env: { PUPPETEER_DANGEROUS_NO_SANDBOX: "1", PUPPETEER_TEST_EXPERIMENTAL_CHROME_FEATURES: "true" }, options: {} }
].map((given) => {
  Object.assign(process.env, given.env);
  const args = puppeteer.defaultArgs(structuredClone(given.options));
  for (const name of Object.keys(given.env ?? {})) delete process.env[name];
  return { ...given, args };
});

// `$DIR` is the test's own directory, `$TMP` a temporary profile.
const dumps = `printf '%s\\n' "$@" > "$DIR/args"; exit 3`;
const cases = [
  { name: "arguments", script: dumps },
  { name: "port", script: dumps, options: { debuggingPort: 9333, userDataDir: "$DIR/profile", args: ["--one"] } },
  { name: "own port", script: dumps, options: { args: ["--remote-debugging-port=1", "--user-data-dir=$DIR/a=b"] } },
  { name: "only my arguments", script: dumps, options: { ignoreDefaultArgs: true, args: ["about:blank"] } },
  { name: "without some", script: dumps, options: { ignoreDefaultArgs: ["--mute-audio", "about:blank", "--enable-automation"], devtools: true } },
  { name: "pipe", script: dumps, options: { pipe: true } },
  { name: "environment", script: `env | grep -v '^PWD=\\|^SHLVL=\\|^_=\\|^OLDPWD=' | sort > "$DIR/args"; exit 3`, options: { env: { A: "1", DIR: "$DIR", PATH: "/usr/bin:/bin" } } },
  { name: "output", script: `echo one >&2; echo >&2; echo '   ' >&2; echo ' two ñ' >&2; exit 7` },
  { name: "signal", script: "kill -9 $$" },
  { name: "last line without an end", script: "printf 'no end' >&2; exit 1" },
  { name: "singleton", script: "echo '[1:ERROR] Failed to create a ProcessSingleton for your profile directory. This means' >&2; exit 21", options: { userDataDir: "$DIR/p" } },
  { name: "no X server", script: "echo 'Missing X server or $DISPLAY' >&2; exit 1", options: { headless: false } },
  { name: "no X server, headless", script: "echo 'Missing X server or $DISPLAY' >&2; exit 1", options: { headless: true } },
  { name: "silence", script: "sleep 60", options: { timeout: 300 } },
  { name: "pipe that ends", script: "exit 0", options: { pipe: true } },
  { name: "pipe that is not spoken", script: "sleep 60", options: { pipe: true, protocolTimeout: 200 } },
  { name: "no browser", options: { executablePath: "/no/such/browser" } },
  { name: "no path", options: { executablePath: "" } },
  { name: "not executable", script: "exit 0", mode: 0o644 },
  { name: "both", script: "exit 0", options: { pipe: true, debuggingPort: 1 } },
  { name: "malformed", script: "exit 0", options: { args: ["--user-data-dir"] } }
];
golden.launch = [];
for (const given of cases) {
  const dir = mkdtempSync(path.join(tmpdir(), "cdp-launch-"));
  const executablePath = path.join(dir, "browser");
  if (given.script) writeFileSync(executablePath, `#!/bin/sh\n${given.script}\n`, { mode: given.mode ?? 0o755 });
  const options = JSON.parse(JSON.stringify({ executablePath, ...given.options }).replaceAll("$DIR", dir));
  process.env.DIR = dir;
  const temporary = () => new Set(readdirSync(tmpdir()).filter((name) => name.startsWith("puppeteer_dev_chrome_profile-")));
  const before = temporary();
  const outcome = await puppeteer.launch(options).then(() => ({}), (error) => ({ error: `${error.name}: ${error.message}` }));
  delete process.env.DIR;
  const file = path.join(dir, "args");
  if (existsSync(file)) outcome.args = readFileSync(file, "utf8").trimEnd().split("\n");
  const plain = JSON.stringify(outcome).replaceAll(dir, "$DIR").replaceAll(/[^"=]*puppeteer_dev_chrome_profile-\w+/g, "$TMP");
  golden.launch.push({ ...given, ...JSON.parse(plain) });
  for (const name of temporary()) if (!before.has(name)) rmSync(path.join(tmpdir(), name), { recursive: true, force: true });
  rmSync(dir, { recursive: true, force: true });
}
writeFileSync(path.resolve(import.meta.dirname, "../golden/launch.json"), `${JSON.stringify(golden, null, 1)}\n`);
process.exit(0);
