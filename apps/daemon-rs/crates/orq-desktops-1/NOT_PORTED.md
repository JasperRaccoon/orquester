# Parts of this unit that have no Rust counterpart of their own

- `integration-testing.ts`: `exited` and `killGroup` end a test's detached child; their Rust users are the tests of `orq-desktops-x11-1` and
  `orq-desktops-automation-1`, below this crate, which do it with their own child guards.
