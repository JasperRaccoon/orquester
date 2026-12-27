export const meta = {
  name: 'rust-port-crates',
  description: 'Port the daemon crates to Rust: surfaces down the dependency graph, bodies and tests in parallel, then parity review',
  phases: [{ title: 'Surface' }, { title: 'Body' }, { title: 'Tests' }, { title: 'Review' }],
}
const U = __UNITS__
const BIG = __TESTS__
const R = '/var/lib/orquester/workspaces/jaspersito/daemon-rust-rewrite/apps/daemon-rs'
const by = Object.fromEntries(U.map(u => [u.n, u]))
const sem = n => { let free = n; const q = []; return async f => { if (free > 0) free--; else await new Promise(r => q.push(r)); try { return await f() } finally { const w = q.shift(); w ? w() : free++ } } }
const heavy = sem(__HEAVY__), reviewers = sem(__REVIEW__)
const PRE = `You are one worker in a literal port of the Orquester daemon from TypeScript to Rust (working directory for all commands: ${R}). Read PORTING.md first: every rule there binds you. plan/units.json lists your crate's TS files, tests and dependency crates; plan/PORTMAP.tsv maps every TS file to its Rust module. For rt and the library crates read their public signatures (crates/*/src) before using them. Dozens of other agents work in this same tree on other crates. Never spawn subagents. Your final text is read by a program and an integrator: under 15 lines, facts only, and say plainly what is not done.\n\n`
const stamp = (c, s) => `As the very last step, only when everything above is true, run: touch plan/status/${c}.${s}`
const PARTS = { type: 'object', required: ['summary', 'parts', 'complete'], properties: { complete: { type: 'boolean' }, summary: { type: 'string' }, parts: { type: 'array', items: { type: 'object', required: ['title', 'modules'], properties: { title: { type: 'string' }, modules: { type: 'array', items: { type: 'string' } } } } } } }
const RES = { type: 'object', required: ['complete', 'summary'], properties: { complete: { type: 'boolean' }, summary: { type: 'string' }, blocked: { type: 'array', items: { type: 'string' } } } }
const memo = {}
const RESUME = 'An earlier worker may have started this and been cut off: first look at `git log --oneline -5 -- crates/<crate>`, `git status --short crates/<crate>` and the files themselves, keep what is good (uncommitted work included) and finish it. '
const closure = c => { const s = new Set(); const go = n => { for (const d of by[n].d) if (!s.has(d)) { s.add(d); go(d) } }; go(c); return [...s] }
const once = (k, f) => (memo[k] ??= f())
const failed = []

const surface = c => once('s:' + c, async () => {
  const u = by[c]
  await Promise.all(u.d.map(surface))
  if (u.s) return { complete: true, parts: u.p ?? [] }
  const r = await agent(PRE + RESUME + `STAGE: SURFACE of crate ${c} (${u.l} TS lines). Read all of its TS files (and how callers and tests use their exports). Create every module with the COMPLETE public surface: all exported types, constants, enums, error classes, traits, struct fields and constructors, and every exported function and method with its final Rust signature and a one-line doc. Bodies are todo!(), except: serde types, constants, static tables, error classes, trivial accessors and re-exports, which you finish now. Private structs' state fields and private helpers belong to the next stage, but choose the shared-state layout (Rc<Self>, RefCell fields) now, because signatures depend on it. Signatures are a contract: dependents start coding against them the minute you finish, so think about ownership, async, callbacks, nullability and error types now, and keep every injection seam the TS tests use. Include the testing/fake modules' surface too. A TS file over 3000 lines is split into a directory of submodules by concern (impl blocks per file), the original module re-exporting everything.
Return "parts": a split of the remaining implementation work into groups of modules with disjoint files, each about 2500 to 4500 TS lines; ONE part when the crate is under 5000 lines. Write the same JSON array to plan/status/${c}.parts.json.
Checks: scripts/x check -p ${c} is clean, and node scripts/parity.mjs ${c} reports no missing module and no missing export. Commit with scripts/commit. Work fast: this stage blocks others. ${stamp(c, 'surface')}`, { label: 'surface:' + c, phase: 'Surface', schema: PARTS })
  if (!r?.complete) failed.push('surface ' + c)
  return r
})

const chunks = c => { const out = []; let cur = [], n = 0; for (const [f, l] of BIG[c] ?? []) { if (n + l > 6000 && cur.length) { out.push(cur); cur = []; n = 0 } cur.push(f); n += l } if (cur.length) out.push(cur); return out }

const body = c => once('b:' + c, async () => {
  const u = by[c]
  const s = await surface(c)
  if (u.b) return true
  if (!s) return false
  const parts = s.parts?.length ? s.parts : [{ title: 'whole crate', modules: ['all'] }]
  const big = chunks(c)
  const rs = await Promise.all(parts.map((p, i) => (u.bp ?? [])[i] ? { complete: true } : heavy(() => agent(PRE + RESUME + `STAGE: BODY of crate ${c}, part ${i + 1} of ${parts.length}: "${p.title}", modules ${p.modules.join(', ')}. ${parts.length > 1 ? `The other parts (${parts.filter(x => x !== p).map(x => x.title).join('; ')}) are being written right now by other agents in this same crate: touch only your modules, ignore compile errors in theirs, keep your own files compiling at every save.` : ''}
Replace every todo!() with the full port, reading the TS line by line: every branch, guard, default, log line, error text, ordering and timeout. Do not summarise, merge or skip branches. ${big.length ? 'The TS tests of this crate are ported by other agents afterwards; port only small ones you need to check yourself.' : `Then port ALL the TS tests of your modules (units.json "tests"${parts.length > 1 ? '; those belonging to your modules' : ''}) and make them pass.`} A test that needs a dependency whose body is still todo!() may stay red for now: say which. If a signature from the surface stage is wrong, change it and fix the crates already using it (grep for it).
Checks: scripts/x check -p ${c}; scripts/x test -p ${c}; node scripts/parity.mjs ${c} (no stub left in your modules). Commit with scripts/commit. ${stamp(c, 'part' + (i + 1))}`, { label: `body:${c}${parts.length > 1 ? '/' + (i + 1) : ''}`, phase: 'Body', schema: RES }))))
  const ok = rs.every(r => r?.complete)
  if (!ok) failed.push(`body ${c}: ${rs.map(r => r ? (r.complete ? 'ok' : r.summary) : 'died').join(' | ')}`)
  if (big.length) {
    await Promise.all(closure(c).map(body))
    const ts = await Promise.all(big.map((fs, i) => (u.tp ?? [])[i] ? { complete: true } : heavy(() => agent(PRE + RESUME + `STAGE: TESTS of crate ${c}, group ${i + 1} of ${big.length}. Port these TS test files completely, every test with the same assertions:\n${fs.join('\n')}\nThey go in crates/${c}/tests/part${i + 1}/ (an integration test target "part${i + 1}" with main.rs and one module per TS file, named after it), so your work does not break the other groups being written now. A red test that is right means the port is wrong: fix the crate (small, careful edits; others are in it too). Checks: scripts/x test -p ${c} --test part${i + 1}. Commit with scripts/commit. ${stamp(c, 'tests' + (i + 1))}`, { label: `tests:${c}/${i + 1}`, phase: 'Tests', schema: RES }))))
    if (!ts.every(r => r?.complete)) failed.push(`tests ${c}: ${ts.map(r => r ? (r.complete ? 'ok' : r.summary) : 'died').join(' | ')}`)
  }
  return ok
})

const review = c => once('v:' + c, async () => {
  const u = by[c]
  await Promise.all([body(c), ...closure(c).map(body)])
  if (u.v) return true
  const r = await reviewers(() => agent(PRE + `STAGE: PARITY REVIEW of crate ${c}. Another agent ported it; assume it made mistakes and find them. Go through each TS file from top to bottom beside its Rust module and check, function by function: missing branches, changed conditions (|| versus ??, truthiness, off-by-one, UTF-16 versus bytes), changed or missing error text, codes, statuses and log lines, lost ordering or atomicity (an added await, a borrow held over a callback, a lazy future that JS would have started, a dropped future that JS would have finished), wrong null/undefined/absent handling in JSON, key order, unknown fields dropped on rewrite, timers and their clamps, regex semantics, panics (unwrap, index, slice on char boundary, integer overflow, RefCell double borrow), resource cleanup, secrets in logs, file modes. Then the tests: each TS test exists in Rust with the same assertions; none weakened, ignored or missing without a reason in NOT_PORTED.md. FIX everything you find in place, with a test when the TS suite did not cover it. JSON that TS only casts must not be refused for a missing or odd field (PORTING.md, Data). Remove leftovers: todo!, "simplified", "for now".
Checks, all green: scripts/x check -p ${c}; scripts/x clippy -p ${c} (its denied lints); scripts/x test -p ${c}; node scripts/parity.mjs ${c}. Commit with scripts/commit. In the summary list the real defects you fixed and whatever is still open. ${stamp(c, 'review')} (and plan/status/${c}.body if it is missing).`, { label: 'review:' + c, phase: 'Review', schema: RES }))
  if (!r?.complete) failed.push(`review ${c}: ${r ? r.summary : 'died'}`)
  return r
})

await Promise.all(U.map(u => __LAST__(u.n)))
return { failed, blocked: 'see crates/*/BLOCKED.md' }
