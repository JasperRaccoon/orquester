# Not ported literally

- `repo-identities/routes.test.ts`: only "the daemon serves the routes on both transports; the remote one requires the bearer, ?token=
  included" needs `createServer`, so it alone is here. The file's other eight tests mount the routes alone and are in
  `orq-repo-identities-1`, `repo_identities/routes_test.rs`.

Two inputs of ported tests have no Rust form and are replaced:

- `mcp/todo-tools.test.ts`, "the longest refusal there can be …": a hundred lone surrogates are no Rust string; a hundred control
  characters, which escape to the same length, stand in for them.
- `knowledge/e2e-tools.test.ts`, "knowledge tools end to end …": how many worker chats find a task left is not fixed, so only the chats
  that answered are counted against the refused first answers.
