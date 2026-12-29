Every test is ported. `scripts/parity.mjs` counts fewer because `devices.test.ts` is split: its first test (the path helpers of
the barrel) is in `devices_test.rs` here, the other 14 are beside the code they test, in `orq-config-2`.

# TypeScript exports under another form

- `USAGE_HISTORY_SOURCES`, `USAGE_HISTORY_SPEEDS` and `TS_CHECKER_ENGINE_IDS`: the enums `UsageHistorySource`, `UsageHistorySpeed` and
  `StoredTsCheckerEngine`, whose `parse` takes a known value only.
- `IDLE_COMPACTION_MODES`: the labels of the settings page; the daemon has the enum `IdleCompactionMode`.
- `sessionsConfigSchema`: `parse_sessions_config` and `create_default_sessions_config`.
