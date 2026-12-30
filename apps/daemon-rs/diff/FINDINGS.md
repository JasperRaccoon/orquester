# Differences between the TypeScript and the Rust daemon

Written by `node findings.mjs` from one run of every scenario, `ts` (expected) against `rs` (got). Of 66 scenarios 66 are the same, 0 differ in nothing but the order of JSON keys, 0 in more.
Rust binary of 2026-12-30T21:01:54.752Z. A finding is one likely cause and lists the steps it shows in; reproduce it with `node run.mjs --only <scenario>`. The causes are in `findings-notes.mjs`.
