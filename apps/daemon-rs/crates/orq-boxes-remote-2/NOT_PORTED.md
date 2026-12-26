# Not ported from the TS tests

No TS test of this crate is left out. What differs:

- Some TS cases registered in a loop are one Rust function that goes through all of them, and some are one function each; the doc
  comment quotes the TS title.
- `project-fs.test.ts` reads with lengths `undefined`, `Infinity` and `2.5`: the Rust `length` is an `i64`, so those values cannot
  be written.
- `temporary/tools.test.ts` mocks `fsPromises.rm` for "a directory in place succeeds even when its emptied staging directory cannot be
  removed". There is no module to mock in Rust: a real read-only directory in the staging makes the removal fail.
- `temporary/tools.test.ts`'s early-tar wrapper is a shell script rather than a Node one.

`remote/fs/routes.test.ts` belongs to `orq-root-7` (`plan/units.json`): it runs the box file routes in the daemon's own server.
