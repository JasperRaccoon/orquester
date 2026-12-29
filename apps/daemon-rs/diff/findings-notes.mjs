// What `findings.mjs` knows about a difference: one rule per cause. A rule is matched on the scenario,
// the step, the path in the answer and the right value (regular expressions, all but the
// step's optional); a difference in key order only matches none.
// A rule with an `example` is listed even when the given runs do not show it.
// `file` is the TypeScript source (its crate comes from plan/PORTMAP.tsv; `crate` where no single file
// was ported), `fn` the likely function, `why` what was seen and `kind` how much it matters:
//   behaviour  a client, a CLI or a file sees something else
//   timing     the same work in another order or at another moment, seen on a loaded machine
//   text       the wording of an error or a log line
const daemon = (path) => `apps/daemon/src/${path}`;

export const NOTES = [
  {
    what: "Agent Profiles are prepared before the CLI's version is known, at every start", kind: "timing", file: daemon("session-profiles/lifecycle.ts"), fn: "start / fingerprint (cliVersion comes from registry.ts detectVersions, which runs in the background)",
    why: "The fingerprint holds the CLI version. Rust starts so fast that the version is still unknown (`cli: null`), so a prepared version that is current is made again, and once more later: the profile answers `preparing` after a restart and one more prepared folder stays behind. TypeScript has the same race but in practice the detection wins.",
    scenario: /^(cross|session-profiles)/, step: /./, path: /prepar/
  },
  {
    what: "Turning a plugin on answers with a later job state", kind: "timing", file: daemon("plugins/plugins-service.ts"), fn: "update / setJob",
    why: "TypeScript always answers `job: \"checking\"`: the answer is made in the tick that queued the check. In Rust the job has moved on to `installing` by then.",
    scenario: /^knowledge$/, step: /PUT \/api\/plugins/, path: /job/
  },
  {
    what: "Knowledge events: one status event less", kind: "timing", file: daemon("knowledge/service.ts"), fn: "the coalescing of graph-status events",
    why: "Coalescing: the ends are the same, one intermediate `knowledge.graph-status` or `knowledge.status` is not sent.",
    scenario: /^knowledge$/, step: /^events$/
  },
  {
    what: "A deleted chat's folder is still there 20 seconds later", kind: "timing", file: daemon("agent-host/store/index.ts"), fn: "deleteThread",
    why: "TypeScript has this race too: a run of ts against ts failed the same way on a loaded machine. When a rewound session is closed at once, an event still queued behind `thread.deleted` is written after the `rm` and makes the folder again. Neither side checks `deleted` before that write; the port keeps it as it is.",
    scenario: /^mcp$/, step: /./,
    example: { scenario: "mcp", step: "control_session {\"action\":\"close\"}", path: "", why: "timed out", left: "the thread's folder is gone", right: "it is there" }
  }
];
