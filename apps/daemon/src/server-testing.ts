/**
 * Route tests: the daemon's `createServer` over the services a test hands it, driven through
 * `inject`. Its paths and file sandbox are `root`, a password is configured and its log is dropped;
 * the remote mode asks for auth (`auth/testing.ts` has a session and its bearer). `web`: the web apps it serves.
 */

import { join } from "node:path";
import type { TestContext } from "node:test";
import { createDefaultClientConfig, createDefaultDaemonConfig } from "@orquester/config";
import { tempDir } from "./fs-testing.ts";
import { createServer } from "./index.js";

type CreateServerArgs = Parameters<typeof createServer>;

export function testServer(root: string, services: Record<string, unknown>, mode: "local" | "remote", web: Pick<NonNullable<CreateServerArgs[5]>, "serveWeb" | "webFallback"> = {}): ReturnType<typeof createServer> {
  const config = createDefaultDaemonConfig({ env: {} });
  config.transports.http.username = "admin";
  // Only a session token authenticates; the hash just turns remote auth on.
  config.transports.http.passwordHash = "$2a$12$0123456789012345678901uFAKEfakeFAKEfakeFAKEfa";
  const resolved = {
    baseDir: root,
    daemonDir: root,
    configPath: join(root, "daemon.json"),
    appConfigFile: join(root, "app.json"),
    remotesFile: join(root, "remotes.json"),
    workspacesDir: root,
    workspacesMetaFile: join(root, "workspaces.json"),
    fsRoot: root
  };
  return createServer(
    config,
    resolved as unknown as CreateServerArgs[1],
    createDefaultClientConfig(join(root, "daemon.sock")),
    { write() {} },
    services as unknown as CreateServerArgs[4],
    { mode, ...web }
  );
}

/** The local-mode `testServer` over a temp root of its own, closed after the test. */
export async function localServer(t: TestContext, services: Record<string, unknown> = {}): Promise<{ root: string; app: ReturnType<typeof createServer> }> {
  const root = await tempDir(t);
  const app = testServer(root, services, "local");
  t.after(() => app.close());
  return { root, app };
}
