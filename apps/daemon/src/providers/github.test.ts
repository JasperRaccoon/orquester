import assert from "node:assert/strict";
import test from "node:test";
import { bitbucketCloudProvider } from "./bitbucket-cloud";
import { bitbucketServerProvider } from "./bitbucket-server";
import { githubProvider } from "./github";

test("parseRepoUrl accepts https, ssh and shorthand forms", () => {
  const ctx = {};
  assert.deepEqual(githubProvider.parseRepoUrl("https://github.com/o/r", ctx), { owner: "o", repo: "r" });
  assert.deepEqual(githubProvider.parseRepoUrl("git@github.com:o/r.git", ctx), { owner: "o", repo: "r" });
  assert.deepEqual(githubProvider.parseRepoUrl("o/r", ctx), { owner: "o", repo: "r" });
  assert.equal(githubProvider.parseRepoUrl("https://bitbucket.org/o/r", ctx), null);
});

test("credentialSpec and sshProbe match today's behavior", () => {
  assert.deepEqual(githubProvider.credentialSpec({ login: "octo" }), { host: "github.com", username: "octo" });
  const probe = githubProvider.sshProbe({ login: "octo" })!;
  assert.equal(probe.target, "git@github.com");
  assert.deepEqual(probe.parse("Hi octo! You've successfully authenticated"), {
    ok: true,
    login: "octo",
    message: "Hi octo! You've successfully authenticated"
  });
});

test("a failed ssh probe names the reason, not the warning banner before it", () => {
  const output = [
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
    "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @",
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
    "IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!",
    "Offending ED25519 key in /home/me/.ssh/known_hosts:3",
    "Host key for the server has changed and you have requested strict checking.",
    "Host key verification failed."
  ].join("\n");
  for (const provider of [githubProvider, bitbucketCloudProvider, bitbucketServerProvider]) {
    const probe = provider.sshProbe({ login: "octo", sshHost: "bb.corp.com:7999" })!;
    assert.deepEqual(probe.parse(output), { ok: false, message: "Host key verification failed." });
  }
});

test("cloneUrls derives both transports", async () => {
  assert.deepEqual(await githubProvider.cloneUrls({ token: "t" }, { owner: "o", repo: "r" }), {
    ssh: "git@github.com:o/r.git",
    https: "https://github.com/o/r.git"
  });
});
