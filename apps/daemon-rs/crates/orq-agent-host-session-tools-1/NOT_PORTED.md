# Tests of this unit that are not in this crate

- `support/spawn.test.ts`, "a child that got no file descriptors is a spawn error, with streams that end": it stubs Node's `ChildProcess`, which has no streams on
  `EMFILE`. `rt::process::spawn` answers the same error as an event, and `stdin()`, `stdout()` and `stderr()` of such a child are closed
  streams; a real `EMFILE` would need a file limit that every test of the process shares.

# TypeScript exports without a counterpart

- `childPipes` of `support/spawn.ts`: it stands closed streams in for those Node leaves out of a child that never started; every child of
  `rt::process::spawn` has its three streams.
