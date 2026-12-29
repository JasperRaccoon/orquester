# Tests of this unit that are in another crate

`scripts/parity.mjs` counts fewer tests here because `preview-reads.test.ts` is split: the tests of the reads alone (trees, commits, what a
plugin's manifests declare, an installed plugin, `ProfileImportStore.inspect`) are in `agent_profile/preview_reads_test.rs` of
`orq-agent-profile-1`, beside the code they test. Those that need the service, an adapter or the routes are here.
