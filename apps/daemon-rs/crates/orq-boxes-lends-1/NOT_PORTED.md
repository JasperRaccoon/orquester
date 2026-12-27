Every test is ported.

# Cases inside ported tests that Rust types cannot hold

- `plugins/ts-rust/box-tooling.test.ts`, "off, unsupported and refusals: …": the plan of a box whose arch is `riscv64`. TS writes
  `"riscv64" as BoxArch`; `BoxArch` is an enum of `x64` and `arm64` here, so no box can have another one.

`boxes/wiring.ts` has no TS test; `src/boxes/wiring_test.rs` was written for the port.
