// Routes no scenario hits, each with the reason. coverage.mjs fails when a route is missing from both.
export const UNTESTED = [
  [/^[A-Z]+ \/api\/devices\/hosts\/:hostId\/hub\/\*$/, "one handler for every HTTP method, hit with GET, POST, PUT, PATCH, DELETE and PROPFIND; needs a running device hub to answer more"]
];
