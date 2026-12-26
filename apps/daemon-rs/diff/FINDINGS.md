# Differences between the TypeScript and the Rust daemon

Written by `node findings.mjs` from one run of every scenario, `ts` (expected) against `rs` (got). Of 65 scenarios 65 are the same, 0 differ in nothing but the order of JSON keys, 0 in more.
Rust binary of 2026-12-26T21:26:35.418Z. A finding is one likely cause and lists the steps it shows in; reproduce it with `node run.mjs --only <scenario>`. The causes are in `findings-notes.mjs`.

| crate | timing |
| --- | ---: |
| orq-agent-host-store-1 | 1 |
| **all** | 1 |

## orq-agent-host-store-1

### A deleted chat's folder is still there 20 seconds later

- Kind: timing, seen in an earlier run only
- TypeScript: `apps/daemon/src/agent-host/store/index.ts`, deleteThread; Rust `src/agent_host/store/mod.rs`
- TypeScript has this race too: a run of ts against ts failed the same way on a loaded machine. When a rewound session is closed at once, an event still queued behind `thread.deleted` is written after the `rm` and makes the folder again. Neither side checks `deleted` before that write; the port keeps it as it is.
- Scenario `mcp`, step `control_session {"action":"close"}` (timed out)
- Expected `the thread's folder is gone`
- Got `it is there`
