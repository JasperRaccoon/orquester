# Tests of this unit that are not in this crate

- `search.test.ts`, "a file list whose tool got no file descriptors is an error, not the end of the daemon": it stubs Node's `ChildProcess`, which has no streams on
  `EMFILE`. `rt::process::spawn` answers the same error as an event, and `stdin()`, `stdout()` and `stderr()` of such a child are closed
  streams; a real `EMFILE` would need a file limit that every test of the process shares.
