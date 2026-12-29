import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { repoDisplayName } from "./triggers-text.ts";

describe("repoDisplayName", () => {
  it("reads owner/repo from any clone URL", () => {
    assert.equal(repoDisplayName("https://github.com/a/b.git"), "a/b");
    assert.equal(repoDisplayName("https://github.com/a/b/"), "a/b");
    assert.equal(repoDisplayName("git@ssh.bitbucket.org:team/repo.git"), "team/repo");
    assert.equal(repoDisplayName("ssh://git@host:7999/proj/repo.git"), "proj/repo");
    assert.equal(repoDisplayName("https://git.example.com/scm/PROJ/repo.git"), "PROJ/repo");
    assert.equal(repoDisplayName("repo"), "repo");
  });

  it("names a repository as the git poller does: no user in the scp form, subgroups, browse suffixes", () => {
    assert.equal(repoDisplayName("github.com:o/r.git"), "o/r");
    assert.equal(repoDisplayName("https://gitlab.com/group/sub/repo.git"), "group/sub/repo");
    assert.equal(repoDisplayName("git@gitlab.com:group/sub/repo.git"), "group/sub/repo");
    assert.equal(repoDisplayName("https://github.com/o/r/tree/main?tab=readme"), "o/r");
    assert.equal(repoDisplayName("ssh://me@git.example.com/srv/app/.git"), "srv/app");
    assert.equal(repoDisplayName("https://bb.example.com/ctx/projects/PRJ/repos/api/browse"), "PRJ/api");
    assert.equal(repoDisplayName("https://bb.example.com/users/ann/repos/api"), "~ann/api");
  });

  it("keeps the original case, a folder named scm on a cloud host, and a text that is no URL", () => {
    assert.equal(repoDisplayName("git@github.com:AppsStats/Apps-Stats.git"), "AppsStats/Apps-Stats");
    assert.equal(repoDisplayName("https://bb.corp.example/bitbucket/scm/PRJ/api.git"), "PRJ/api");
    assert.equal(repoDisplayName("https://bb.corp.example/projects/PRJ/repos/api.git/browse"), "PRJ/api");
    assert.equal(repoDisplayName("https://gitlab.com/scm/acme/app.git"), "scm/acme/app");
    assert.equal(repoDisplayName("ssh://git@altssh.gitlab.com:443/scm/acme/app.git"), "scm/acme/app");
    assert.equal(repoDisplayName("  not a url  "), "not a url");
  });
});
