/**
 * The `/api/fs/*` GET routes address their target as `?p=<base64url(path)>`
 * rather than `?path=<path>`. Browser ad blockers (uBlock, ABP, Brave
 * Shields…) filter on the raw request URL, query included: a file under a
 * `banners/` directory or named `*_300x250.jpg` matches EasyList's generic
 * rules and the fetch dies in the browser with ERR_BLOCKED_BY_CLIENT — the
 * preview just says "failed to load". base64url hides the file name from
 * those filters. It is not a security measure: the daemon decodes it and runs
 * the same sandbox check it runs on the plain form, which it still accepts.
 *
 * Mirror of `apps/daemon/src/fs-path-query.ts` (the decoder).
 */

import { base64Url } from "./base64-url";

/** Query parameter name carrying the base64url-encoded path. */
const FS_PATH_PARAM = "p";

/** The query object every fs GET call spreads: `{ p: <encoded path> }`. */
export function fsPathQuery(path: string): { [FS_PATH_PARAM]: string } {
  return { [FS_PATH_PARAM]: base64Url(path) };
}
