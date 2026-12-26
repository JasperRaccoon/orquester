Every test is ported. `scripts/parity.mjs` counts 14 fewer because `devices.test.ts` is split: its first test (the path helpers of
the barrel) is in `devices_test.rs` here, the other 14 are beside the code they test, in `orq-config-2`.
