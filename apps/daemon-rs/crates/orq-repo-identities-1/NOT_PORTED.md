# Not ported literally

- `service.test.ts`, "overlapping changes land in order: the last state is on disk": every assertion is kept, but the second image starts
  once the first is in the record. `setImage` stores its file before it changes the record, so which of two calls started together changes
  it last is up to the file system, in Node too.
- `routes.test.ts`, "the daemon serves the routes on both transports; the remote one requires the bearer, ?token= included": it needs
  `createServer` (`src/index.ts`), so it belongs to `orq-root-7`, which lists `routes.test.ts`. The file's other tests are ported here.
