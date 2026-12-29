# Not ported from the TS tests

`code-stamp.test.ts` checks the module graph the TypeScript daemon stamps (`computeCodeStamp`). The Rust stamp is the hash of the
running executable, which "stamps this checkout's agent host" checks. The graph's own tests have no Rust counterpart:

- "is deterministic: the same code gives the same stamp, run after run and checkout after checkout"
- "does not move for a change outside the host's import graph"
- "moves when ${what} changes"
- "moves when the lockfile changes (third-party versions) and with the Node major"
- "is null without an entry or a workspace, and never throws"
