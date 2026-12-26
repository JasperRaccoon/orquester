# Tests of this unit that have no Rust test function of their own

- `vm-desktop.integration.test.ts`: its nested `t.test` "Opus packets reach a subscriber through the box link" runs inside the Rust test
  of its parent (`src/boxes/remote/desktop/vm_desktop_integration_test.rs`). Nothing is skipped.
