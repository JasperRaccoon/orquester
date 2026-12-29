# Not ported

No test is left out. One carries less than in TS:

- `ts-worker.test.ts`: that a plain `new Worker` cannot load a `.ts` module, and the two ways to carry the tsx loader over. A Rust worker
  runs a function; that it runs, answers, fails, exits and is terminated as a Node worker is, is checked in `ts_worker_test.rs`.

# TypeScript exports under another form

- `AccountReleaseOutcome`: `release_account_for_removal` answers a `Result`, whose error is the text.
