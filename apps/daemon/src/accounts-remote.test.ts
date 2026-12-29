// AccountsService's remote reads for the git trigger (ls-remote, PR/release listings) and the
// clone-at-a-ref path, driven through a fake exec and a stubbed fetch: no git process touches a
// network, no request reaches a forge.

import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, afterEach, before, test, type TestContext } from "node:test";
import { parse as parseYaml } from "yaml";

import { type AccountsExec, AccountsService, isSshKeyRefusal } from "./accounts";
import { AccountError } from "./account-error";
import { GitRemoteError } from "./providers/types";

const SHA = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const TAG_OBJECT = "7ada497f806e271f569e1399b5e61d17fcb77cb4";

let root: string;
let keysDir: string;
let workspace: string;
let caPath: string;

const baseAccount = {
  gitName: "Test",
  gitEmail: "test@example.invalid",
  publicKey: "ssh-ed25519 AAAA test",
  createdAt: "2026-09-28T00:00:00.000Z"
};

before(async () => {
  root = await mkdtemp(join(tmpdir(), "orq-accounts-remote-"));
  keysDir = join(root, "keys");
  workspace = join(root, "ws");
  await mkdir(keysDir, { recursive: true });
  await mkdir(workspace, { recursive: true });
  caPath = join(keysDir, "dc.ca.pem");
  await writeFile(caPath, "-----BEGIN CERTIFICATE-----\nnot-a-real-cert\n-----END CERTIFICATE-----\n");
  await writeFile(
    join(root, "accounts.json"),
    JSON.stringify({
      version: 1,
      accounts: [
        { ...baseAccount, id: "gh", label: "gh", provider: "github", login: "octocat", keyPath: "/k/gh", token: "ghp_secret" },
        { ...baseAccount, id: "gh-ssh-only", label: "gh2", provider: "github", login: "octocat", keyPath: "/k/gh2" },
        {
          ...baseAccount,
          id: "dc",
          label: "dc",
          provider: "bitbucket-server",
          login: "jdoe",
          baseUrl: "https://bb.corp.example/bitbucket",
          caCertPath: caPath,
          sshHost: "bb.corp.example:7999",
          keyPath: "/k/dc",
          token: "dc-secret"
        },
        {
          ...baseAccount,
          id: "cloud",
          label: "cloud",
          provider: "bitbucket-cloud",
          login: "jdoe",
          email: "jdoe@example.invalid",
          keyPath: "/k/cloud",
          token: "ATATTsecret"
        }
      ]
    })
  );
});

after(async () => {
  await rm(root, { recursive: true, force: true });
});

interface Call {
  file: string;
  args: string[];
  cwd?: string;
  env?: NodeJS.ProcessEnv;
  timeout?: number;
  maxBuffer?: number;
}

/** A fake exec answering from `reply` (throw → a failed git) and recording every call. */
function fakeExec(reply: (args: string[], call: Call) => string | Error = () => "") {
  const calls: Call[] = [];
  const exec: AccountsExec = async (file, args, options) => {
    const call = { file, args, ...options };
    calls.push(call);
    const out = reply(args, call);
    if (out instanceof Error) throw out;
    return { stdout: out, stderr: "" };
  };
  return { exec, calls };
}

/** A git failure the way promisified execFile reports one. */
function gitFailure(stderr: string, extra: Record<string, unknown> = {}): Error {
  return Object.assign(new Error(`Command failed: git\n${stderr}`), { stderr, code: 128, ...extra });
}

const service = (exec: AccountsExec) =>
  new AccountsService(join(root, "accounts.json"), keysDir, { exec, refreshKnownHosts: false });

/** The command after the leading `-c key=value` pairs. */
const command = (args: string[]): string[] => {
  let i = 0;
  while (args[i] === "-c") i += 2;
  return args.slice(i);
};

const configOf = (args: string[]): string[] => {
  const out: string[] = [];
  for (let i = 0; args[i] === "-c"; i += 2) out.push(args[i + 1]);
  return out;
};

// --- lsRemote ------------------------------------------------------------------

const LS_OUTPUT = [
  "ref: refs/heads/main\tHEAD",
  `${SHA}\tHEAD`,
  `${SHA}\trefs/heads/main`,
  `${TAG_OBJECT}\trefs/tags/v1`,
  `${SHA}\trefs/tags/v1^{}`,
  `${SHA}\trefs/pull/7/head`
].join("\n");

test("lsRemote over SSH pins the account key, BatchMode, no prompt, 30 s, no shell", async () => {
  const { exec, calls } = fakeExec(() => LS_OUTPUT);
  const result = await service(exec).lsRemote("gh", "git@github.com:octo-org/hello-world.git");
  assert.deepEqual(result, {
    heads: { main: SHA },
    tags: { v1: { sha: TAG_OBJECT, commit: SHA } },
    defaultBranch: "main"
  });
  assert.equal(calls.length, 1);
  const [call] = calls;
  assert.equal(call.file, "git");
  assert.equal(command(call.args)[0], "ls-remote");
  assert.ok(call.args.includes("--symref"));
  assert.deepEqual(call.args.slice(-2), ["--", "git@github.com:octo-org/hello-world.git"]);
  assert.equal(call.env?.GIT_TERMINAL_PROMPT, "0");
  const ssh = call.env?.GIT_SSH_COMMAND ?? "";
  assert.match(ssh, /(?:^|\s)-i\s+["']?\/k\/gh["']?(?:\s|$)/);
  assert.match(ssh, /(?:^|\s)-o\s*IdentitiesOnly=yes(?:\s|$)/);
  assert.match(ssh, /(?:^|\s)-o\s*StrictHostKeyChecking=accept-new(?:\s|$)/);
  assert.match(ssh, /(?:^|\s)-o\s*BatchMode=yes(?:\s|$)/);
  assert.equal(call.timeout, 30_000);
  // The token never reaches argv or env.
  assert.ok(!JSON.stringify(call.args).includes("ghp_secret"));
});

test("lsRemote over HTTPS uses the credential store and the DC CA bundle; defaultBranch:false narrows", async () => {
  const { exec, calls } = fakeExec(() => `${SHA}\trefs/heads/master\n`);
  const url = "https://bb.corp.example/bitbucket/scm/PRJ/api.git";
  const result = await service(exec).lsRemote("dc", url, { defaultBranch: false, timeoutMs: 5_000 });
  assert.deepEqual(result, { heads: { master: SHA }, tags: {} });
  const [call] = calls;
  assert.deepEqual(configOf(call.args).sort(), [
    `credential.helper=store --file=${join(keysDir, "dc.git-credentials")}`,
    `http.sslCAInfo=${caPath}`
  ].sort());
  assert.equal(command(call.args)[0], "ls-remote");
  assert.ok(call.args.includes("--heads") && call.args.includes("--tags"));
  assert.deepEqual(call.args.slice(-2), ["--", url]);
  assert.equal(call.env?.GIT_SSH_COMMAND, process.env.GIT_SSH_COMMAND);
  assert.equal(call.timeout, 5_000);
  assert.ok(!JSON.stringify(call).includes("dc-secret"));
});

test("lsRemote on a Bitbucket account pins the daemon-owned known_hosts", async () => {
  const { exec, calls } = fakeExec(() => "");
  await service(exec).lsRemote("cloud", "git@ssh.bitbucket.org:acme/web-app.git");
  const ssh = calls[0].env?.GIT_SSH_COMMAND ?? "";
  assert.match(ssh, /(?:^|\s)-i\s+["']?\/k\/cloud["']?(?:\s|$)/);
  assert.equal(/UserKnownHostsFile=["']?([^"'\s]+)/.exec(ssh)?.[1], join(keysDir, "known_hosts"));
  assert.match(ssh, /(?:^|\s)-o\s*BatchMode=yes(?:\s|$)/);
});

test("lsRemote anonymously resets every credential helper", async () => {
  const { exec, calls } = fakeExec(() => "");
  await service(exec).lsRemote(null, "https://github.com/octo-org/hello-world");
  assert.deepEqual(configOf(calls[0].args), ["credential.helper="]);
});

test("lsRemote refuses an anonymous SSH read (it would offer this host's own keys) and points at https", async () => {
  const { exec, calls } = fakeExec(() => "");
  for (const url of ["git@github.com:octo-org/hello-world.git", "ssh://git@github.com/octo-org/hello-world.git"]) {
    await assert.rejects(service(exec).lsRemote(null, url), (error: unknown) => {
      return error instanceof GitRemoteError && error.kind === "unsupported";
    });
  }
  assert.equal(calls.length, 0);
});

test("lsRemote refuses unsafe URLs before running anything", async () => {
  const { exec, calls } = fakeExec();
  for (const url of ["--upload-pack=touch /tmp/x", "file:///etc", "ext::sh -c id", "https://h/o/r\nx"]) {
    await assert.rejects(service(exec).lsRemote(null, url), (error: unknown) => {
      return error instanceof GitRemoteError && error.kind === "unsupported" && error.status === 400;
    });
  }
  assert.equal(calls.length, 0);
});

test("lsRemote classifies failures: auth, not found, timeout — and redacts userinfo", async () => {
  const svc = (err: Error) => service(fakeExec(() => err).exec);
  await assert.rejects(
    svc(gitFailure("fatal: Authentication failed for 'https://u:hunter2@github.com/o/r.git/'")).lsRemote(
      null,
      "https://github.com/o/r.git"
    ),
    (error: unknown) => {
      assert.ok(error instanceof GitRemoteError);
      assert.equal(error.kind, "auth");
      assert.ok(!error.message.includes("hunter2"));
      return true;
    }
  );
  await assert.rejects(
    svc(gitFailure("git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.")).lsRemote(
      "gh",
      "git@github.com:o/r.git"
    ),
    (error: unknown) => error instanceof GitRemoteError && error.kind === "auth"
  );
  await assert.rejects(
    svc(gitFailure("remote: Repository not found.\nfatal: repository 'https://github.com/o/r.git/' not found")).lsRemote(
      null,
      "https://github.com/o/r.git"
    ),
    (error: unknown) => error instanceof GitRemoteError && error.kind === "not_found"
  );
  await assert.rejects(
    svc(gitFailure("", { killed: true, signal: "SIGTERM", code: null })).lsRemote(null, "https://github.com/o/r.git", {
      timeoutMs: 2_000
    }),
    (error: unknown) => error instanceof GitRemoteError && error.kind === "timeout"
  );
  await assert.rejects(service(fakeExec().exec).lsRemote("nope", "https://github.com/o/r.git"), (error: unknown) => {
    return error instanceof AccountError && error.status === 404;
  });
});

// --- cloneRepo at a ref --------------------------------------------------------

test("cloneRepo without options is the New Project dialog's clone: no ceiling, git's prompting untouched", async () => {
  const { exec, calls } = fakeExec();
  await service(exec).cloneRepo("gh", "git@github.com:o/r.git", "r", workspace);
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].args, ["clone", "--", "git@github.com:o/r.git", "r"]);
  assert.equal(calls[0].cwd, workspace);
  assert.equal(calls[0].env?.GIT_TERMINAL_PROMPT, process.env.GIT_TERMINAL_PROMPT);
  assert.match(calls[0].env?.GIT_SSH_COMMAND ?? "", /(?:^|\s)-i\s+["']?\/k\/gh["']?(?:\s|$)/);
  assert.equal(calls[0].timeout, undefined);
});

test("an unattended clone (a workflow's) gets a prompt-free env and a 10 min ceiling", async () => {
  const { exec, calls } = fakeExec();
  await service(exec).cloneRepo("gh", "https://github.com/o/r.git", "r2", workspace, { unattended: true });
  assert.equal(calls[0].env?.GIT_TERMINAL_PROMPT, "0");
  assert.ok((calls[0].timeout ?? 0) > 9 * 60_000 && (calls[0].timeout ?? 0) <= 10 * 60_000);
});

test("cloneRepo removes the clone when the sha cannot be checked out", async () => {
  const dest = join(workspace, "wf-d");
  const { exec } = fakeExec((args) => {
    const cmd = command(args);
    if (cmd[0] === "clone") {
      return "";
    }
    return gitFailure(`fatal: couldn't find remote ref ${SHA}`);
  });
  await mkdir(dest, { recursive: true }); // what the real clone would have created
  await assert.rejects(
    service(exec).cloneRepo("gh", "git@github.com:o/r.git", "wf-d", workspace, { ref: SHA }),
    (error: unknown) => error instanceof AccountError && error.status === 400 && error.message.includes(SHA)
  );
  assert.equal(existsSync(dest), false);
});

test("cloneRepo: a missing branch name is a clone failure, a bad ref never runs, a timeout says so", async () => {
  const missing = fakeExec(() => gitFailure("fatal: Remote branch nope not found in upstream origin"));
  await assert.rejects(
    service(missing.exec).cloneRepo("gh", "git@github.com:o/r.git", "wf-f", workspace, { ref: "nope" }),
    (error: unknown) => error instanceof AccountError && error.status === 502
  );
  assert.equal(missing.calls.length, 1);

  const none = fakeExec();
  for (const ref of ["-b", "has space", "x".repeat(251), ""]) {
    await assert.rejects(
      service(none.exec).cloneRepo("gh", "git@github.com:o/r.git", "wf-g", workspace, { ref }),
      (error: unknown) => error instanceof AccountError && error.status === 400
    );
  }
  assert.equal(none.calls.length, 0);

  const slow = fakeExec(() => gitFailure("", { killed: true, signal: "SIGTERM", code: null }));
  await assert.rejects(
    service(slow.exec).cloneRepo("gh", "git@github.com:o/r.git", "wf-h", workspace, { timeoutMs: 3_000 }),
    (error: unknown) => error instanceof GitRemoteError && error.kind === "timeout" && error.status === 504
  );
});

// --- clone: SSH key refused → HTTPS -------------------------------------------

const REFUSED = "Cloning into 'r'...\ngit@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n";

test("isSshKeyRefusal tells an SSH-layer refusal from a repository's answer", () => {
  assert.equal(isSshKeyRefusal(REFUSED), true);
  assert.equal(isSshKeyRefusal("git@ssh.bitbucket.org: Permission denied (publickey,keyboard-interactive)."), true);
  assert.equal(isSshKeyRefusal("Host key verification failed.\nfatal: Could not read from remote repository."), true);
  assert.equal(isSshKeyRefusal("Received disconnect from 1.2.3.4 port 22:2: Too many authentication failures"), true);
  assert.equal(isSshKeyRefusal("ERROR: Repository not found.\nfatal: Could not read from remote repository."), false);
  assert.equal(isSshKeyRefusal("conq: repository access denied. access via a deployment key is read-only."), false);
  assert.equal(isSshKeyRefusal("fatal: unable to access 'https://x/': Could not resolve host: x"), false);
  assert.equal(isSshKeyRefusal(""), false);
});

test("a clone whose SSH key is refused is retried once over HTTPS through the credential store", async () => {
  const dest = join(workspace, "fb-r");
  const leftBehindAtRetry: boolean[] = [];
  const { exec, calls } = fakeExec((args) => {
    const url = command(args)[2] ?? "";
    if (url.startsWith("https://")) {
      leftBehindAtRetry.push(existsSync(dest));
      return "";
    }
    return gitFailure(REFUSED);
  });
  const result = await service(async (file, args, options) => {
    // What a real failed clone can leave behind.
    if ((command(args)[2] ?? "").startsWith("git@")) await mkdir(dest, { recursive: true });
    return exec(file, args, options);
  }).cloneFromInput("gh", "o/r", "fb-r", workspace);
  assert.equal(result.name, "fb-r");
  assert.equal(result.transport, "https");
  assert.ok(result.notice, "the caller receives a fallback notice");
  assert.deepEqual(calls.map((c) => command(c.args)), [
    ["clone", "--", "git@github.com:o/r.git", "fb-r"],
    ["clone", "--", "https://github.com/o/r.git", "fb-r"]
  ]);
  assert.deepEqual(leftBehindAtRetry, [false], "the failed clone's directory is gone before the retry");
  const retry = calls[1];
  assert.ok(configOf(retry.args).some((c) => /^credential\.helper=store --file=.*gh\.git-credentials$/.test(c)));
  assert.equal(retry.env?.GIT_TERMINAL_PROMPT, "0", "the retry never waits on a prompt");
  assert.ok(!retry.args.join(" ").includes("ghp_secret"), "the token stays out of argv");
  assert.ok(!JSON.stringify(result).includes("ghp_secret"));
});

test("a clone that went through over SSH says so", async () => {
  const { exec, calls } = fakeExec();
  assert.deepEqual(await service(exec).cloneFromInput("gh", "o/r", "fb-ok", workspace), { name: "fb-ok", transport: "ssh" });
  assert.equal(calls.length, 1);
});

test("no HTTPS retry for a failure that is not a key refusal, nor for an account with no token", async () => {
  const notFound = fakeExec(() => gitFailure("ERROR: Repository not found.\nfatal: Could not read from remote repository."));
  await assert.rejects(
    service(notFound.exec).cloneFromInput("gh", "o/r", "fb-nf", workspace),
    (error: unknown) => error instanceof AccountError && error.status === 502 && /Repository not found/.test(error.message)
  );
  assert.equal(notFound.calls.length, 1);

  const tokenless = fakeExec(() => gitFailure(REFUSED));
  await assert.rejects(
    service(tokenless.exec).cloneFromInput("gh-ssh-only", "o/r", "fb-nt", workspace),
    (error: unknown) =>
      error instanceof GitRemoteError && error.kind === "auth" && error.status === 400 && /key was refused/.test(error.message)
  );
  assert.equal(tokenless.calls.length, 1, "no credential for HTTPS: nothing to retry with");
});

test("when the HTTPS retry fails too, both failures are reported", async () => {
  const { exec, calls } = fakeExec((args) =>
    (command(args)[2] ?? "").startsWith("git@")
      ? gitFailure(REFUSED)
      : gitFailure("remote: Invalid username or token.\nfatal: Authentication failed for 'https://github.com/o/r.git/'")
  );
  await assert.rejects(service(exec).cloneFromInput("gh", "o/r", "fb-both", workspace), (error: unknown) => {
    assert.ok(error instanceof AccountError);
    assert.match(error.message, /key was refused.*Cloning over HTTPS instead also failed: .*Authentication failed/s);
    return true;
  });
  assert.equal(calls.length, 2);
});

// --- PR / release listings: provider + repo resolution ------------------------

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

function stubFetch(body: string, status = 200): string[] {
  const urls: string[] = [];
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    urls.push(`${String(input)} auth=${(init?.headers as Record<string, string>)?.Authorization ?? "none"}`);
    return new Response(body, { status, headers: { "content-type": "application/json" } });
  }) as typeof fetch;
  return urls;
}

test("listPullRequests resolves the account's provider and repo from any URL form", async () => {
  const urls = stubFetch("[]");
  const svc = service(fakeExec().exec);
  assert.deepEqual(await svc.listPullRequests("gh", "git@github.com:Octo-Org/Hello-World.git"), { items: [] });
  assert.match(urls[0], /^https:\/\/api\.github\.com\/repos\/Octo-Org\/Hello-World\/pulls\?/);
  assert.match(urls[0], /auth=Bearer ghp_secret$/);

  stubFetch('{"values":[]}');
  await svc.listPullRequests("dc", "ssh://git@bb.corp.example:7999/PRJ/api.git");

  const anon = stubFetch("[]");
  await svc.listPullRequests(null, "https://github.com/o/r");
  assert.match(anon[0], /auth=none$/);

  // An account without a token reads anonymously.
  const tokenless = stubFetch("[]");
  await svc.listPullRequests("gh-ssh-only", "https://github.com/o/r");
  assert.match(tokenless[0], /auth=none$/);

  const cloud = stubFetch('{"values":[]}');
  await svc.listPullRequests(null, "git@ssh.bitbucket.org:acme/web-app.git");
  assert.match(cloud[0], /^https:\/\/api\.bitbucket\.org\/2\.0\/repositories\/acme\/web-app\/pullrequests\?/);
});

test("listPullRequests refuses a URL the account's provider cannot parse, and anonymous unknown hosts", async () => {
  stubFetch("[]");
  const svc = service(fakeExec().exec);
  await assert.rejects(svc.listPullRequests("gh", "https://bitbucket.org/a/b"), (error: unknown) => {
    return error instanceof GitRemoteError && error.kind === "unsupported";
  });
  await assert.rejects(svc.listPullRequests(null, "https://gitlab.com/a/b"), (error: unknown) => {
    return error instanceof GitRemoteError && error.kind === "unsupported";
  });
  await assert.rejects(svc.listPullRequests(null, "a/b"), (error: unknown) => error instanceof GitRemoteError);
});

test("an abbreviated commit no ref resolves fails clearly and removes the clone (never fetches a prefix)", async () => {
  const short = SHA.slice(0, 12);
  const dest = join(workspace, "wf-g");
  const { exec, calls } = fakeExec((args) => {
    const cmd = command(args);
    if (cmd.includes("--branch")) return gitFailure(`fatal: Remote branch ${short} not found in upstream origin`);
    if (cmd[0] === "checkout") return gitFailure("error: pathspec did not match");
    if (cmd[0] === "ls-remote") return `${"f".repeat(40)}\trefs/heads/main\n`;
    return "";
  });
  await mkdir(dest, { recursive: true });
  await assert.rejects(
    service(exec).cloneRepo("cloud", "git@ssh.bitbucket.org:acme/web-app.git", "wf-g", workspace, { ref: short }),
    (error: unknown) => error instanceof AccountError && error.status === 400
  );
  assert.ok(!calls.some((call) => command(call.args)[0] === "fetch"));
  assert.equal(existsSync(dest), false);
});

test("an abbreviated commit is resolved against the remote's whole ref list, however large", async () => {
  const short = SHA.slice(0, 12);
  const { exec, calls } = fakeExec((args) => {
    const cmd = command(args);
    if (cmd.includes("--branch")) return gitFailure(`fatal: Remote branch ${short} not found in upstream origin`);
    if (cmd[0] === "checkout" && cmd[2] === short) return gitFailure("error: pathspec did not match");
    if (cmd[0] === "ls-remote") return `${SHA}\trefs/pull/7/head\n`;
    return "";
  });
  await service(exec).cloneRepo("gh", "git@github.com:o/r.git", "wf-big", workspace, { ref: short });
  const listing = calls.find((call) => command(call.args)[0] === "ls-remote");
  assert.ok((listing?.maxBuffer ?? 0) >= 64 * 1024 * 1024);
  assert.ok(calls.some((call) => command(call.args).join(" ") === `fetch origin ${SHA}`));
});

// --- the files other tools sign in with ----------------------------------------

test("HTTPS git as an account bound to no workspace finds its credential store, also after git emptied it", async () => {
  const store = join(keysDir, "cloud.git-credentials");
  const { exec } = fakeExec();
  for (let run = 0; run < 2; run++) {
    await service(exec).lsRemote("cloud", "https://bitbucket.org/acme/web-app.git");
    assert.match(await readFile(store, "utf8"), /^https:\/\/[^:]+:ATATTsecret@bitbucket\.org\n$/);
    await writeFile(store, "");
  }
});

/** A service of its own whose HOME is a temp dir, with one GitHub account that has a token. */
async function atHome(t: TestContext) {
  const home = await mkdtemp(join(tmpdir(), "orq-accounts-home-"));
  const keys = join(home, "keys");
  await mkdir(keys);
  await mkdir(join(home, "ws"));
  const config = join(home, "accounts.json");
  await writeFile(
    config,
    JSON.stringify({
      version: 1,
      accounts: [{ ...baseAccount, id: "gh", label: "gh", provider: "github", login: "octocat", keyPath: join(keys, "gh"), token: "ghp_secret" }]
    })
  );
  const previous = process.env.HOME;
  process.env.HOME = home;
  t.after(async () => {
    if (previous === undefined) delete process.env.HOME;
    else process.env.HOME = previous;
    await rm(home, { recursive: true, force: true });
  });
  const hostsPath = join(home, ".config", "gh", "hosts.yml");
  return {
    home,
    keys,
    svc: new AccountsService(config, keys, { refreshKnownHosts: false }),
    writeHosts: async (text: string) => {
      await mkdir(join(home, ".config", "gh"), { recursive: true });
      await writeFile(hostsPath, text);
    },
    readHosts: () => readFile(hostsPath, "utf8")
  };
}

const ENTERPRISE = { user: "corp", oauth_token: "ghe-token", git_protocol: "https" };

test("binding and disconnecting a GitHub account leaves gh's other logins alone", async (t) => {
  const { home, svc, writeHosts, readHosts } = await atHome(t);
  await writeHosts(`ghe.corp.example:
    user: corp
    oauth_token: ghe-token
    git_protocol: https
github.com:
    users:
        alice:
            oauth_token: alice-token
    git_protocol: https
    user: alice
    oauth_token: alice-token
`);
  await svc.bindWorkspace("gh", join(home, "ws"));
  assert.deepEqual(parseYaml(await readHosts()), {
    "ghe.corp.example": ENTERPRISE,
    "github.com": {
      users: { alice: { oauth_token: "alice-token" }, octocat: { oauth_token: "ghp_secret" } },
      git_protocol: "https",
      user: "octocat",
      oauth_token: "ghp_secret"
    }
  });
  await svc.remove("gh", []);
  assert.deepEqual(parseYaml(await readHosts()), {
    "ghe.corp.example": ENTERPRISE,
    "github.com": {
      users: { alice: { oauth_token: "alice-token" } },
      git_protocol: "https",
      user: "alice",
      oauth_token: "alice-token"
    }
  });
});

test("disconnecting a GitHub account signs gh out of it, and only of it", async (t) => {
  const { home, svc, readHosts } = await atHome(t);
  await svc.bindWorkspace("gh", join(home, "ws"));
  assert.deepEqual(parseYaml(await readHosts()), {
    "github.com": { git_protocol: "ssh", oauth_token: "ghp_secret", user: "octocat" }
  });
  await svc.remove("gh", []);
  assert.deepEqual(parseYaml(await readHosts()), {});

  const other = await atHome(t);
  const foreign = "github.com:\n    oauth_token: alice-token # hers\n";
  await other.writeHosts(foreign);
  await other.svc.remove("gh", []);
  assert.equal(await other.readHosts(), foreign);
});

test("disconnecting the GitHub account gh uses signs gh in as the newest other one with a token", async (t) => {
  const { home, svc, readHosts } = await atHome(t);
  const configPath = join(home, "accounts.json");
  const config = JSON.parse(await readFile(configPath, "utf8"));
  const [gh] = config.accounts;
  const another = (login: string, token?: string) => ({ ...gh, id: login, login, keyPath: join(home, "keys", login), token });
  config.accounts.push(another("older", "ghp_older"), another("newer", "ghp_newer"), another("keyonly"));
  await writeFile(configPath, JSON.stringify(config));

  await svc.bindWorkspace("gh", join(home, "ws"));
  await svc.remove("older", []);
  assert.equal(parseYaml(await readHosts())["github.com"].user, "octocat", "gh keeps the login it uses");
  await svc.remove("gh", []);
  assert.deepEqual(parseYaml(await readHosts()), {
    "github.com": { git_protocol: "ssh", oauth_token: "ghp_newer", user: "newer" }
  });
});

test("a hosts.yml gh could not read is left as it is", async (t) => {
  const { home, svc, writeHosts, readHosts } = await atHome(t);
  const warn = t.mock.method(console, "warn", () => {});
  const broken = "github.com: {oauth_token: other-token\n";
  await writeHosts(broken);
  await svc.bindWorkspace("gh", join(home, "ws"));
  assert.equal(await readHosts(), broken);
  assert.equal(warn.mock.callCount(), 1);
  assert.ok(!/other-token|ghp_secret/.test(String(warn.mock.calls[0].arguments[0])));
});

test("an account whose gh login cannot be written is connected with its key", async (t) => {
  const { home, keys, svc } = await atHome(t);
  t.mock.method(console, "warn", () => {});
  await writeFile(join(home, ".config"), "a file, not a directory");
  stubFetch('{"login":"mona","name":"Mona","email":"mona@example.invalid","id":7}');
  const account = await svc.add({ provider: "github", label: "mona", token: "ghp_mona" });
  assert.equal(account.login, "mona");
  assert.ok((await svc.list()).some((listed) => listed.id === account.id));
  assert.equal(existsSync(join(keys, account.id)), true);
});
