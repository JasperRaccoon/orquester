/**
 * Agent host — the launch environment for provider children
 * (spec §3.1 "Launch environment for provider children").
 *
 * Built **explicitly, never by spreading `process.env`**: the daemon's own
 * environment holds push and daemon secrets, and a provider child has no
 * business seeing them. That is the one place this differs from T3, which
 * layers per-instance vars over a spread of `process.env`
 * (`apps/server/src/provider/ProviderInstanceEnvironment.ts:5-22`).
 *
 * Two further rules from the same section:
 * - **Ambient credentials for the same vendor that did not come from the
 *   selected account are removed rather than left to win**, so a thread can
 *   never silently bill a different identity. Since nothing is inherited here,
 *   that is enforced by construction plus an explicit denylist for anything a
 *   caller passes in through `extraEnv`.
 * - **Values are passed verbatim.** `child_process.spawn` does not shell-expand
 *   env values, so any path the host injects must already be absolute — a
 *   `CODEX_HOME=~/.codex_work` reaches codex as the literal `~/...` and it
 *   errors that the path does not exist (§4.5 Codex).
 */

import { readFileSync, statSync } from "node:fs";

import type { PluginId } from "@orquester/api";
import type { AgentAdapterId } from "@orquester/api/agent-chat";
import {
  appendNodeRequireOption,
  parsePluginsConfig,
  pluginStateOf,
  pluginsConfigPath,
  tsRustPreloadPath
} from "@orquester/config";

import { AGENT_LAUNCH_ENV_VAR } from "./leftover-processes.ts";

/** `TS_RUST_PLUGIN_ID`, spelled here so the host never loads the whole `@orquester/api` graph. */
const TS_RUST_PLUGIN_ID: PluginId = "ts-rust";

/** The env variable each adapter binds its managed account home through. */
export const ACCOUNT_HOME_ENV_VAR: Record<AgentAdapterId, string> = {
  /**
   * `CLAUDE_CONFIG_DIR` only. `HOME` is **never** overridden for Claude:
   * relocating `HOME` also relocates the macOS keychain lookup and the CLI
   * then reports "Not logged in" (§4.5 Claude).
   */
  claude: "CLAUDE_CONFIG_DIR",
  codex: "CODEX_HOME",
  opencode: "OPENCODE_DATA",
  grok: "GROK_HOME",
  antigravity: "GEMINI_HOME"
};

/**
 * Vendor credentials that must not reach a child unless they came from the
 * selected account. Anything matching is dropped from `extraEnv` for the
 * adapter that owns it; nothing is ever inherited, so this is a second line of
 * defence against a caller that builds `extraEnv` from a wider source.
 */
export const AMBIENT_CREDENTIAL_ENV_VARS: Record<AgentAdapterId, readonly string[]> = {
  claude: ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_API_KEY"],
  codex: ["OPENAI_API_KEY", "OPENAI_API_BASE", "CODEX_API_KEY"],
  opencode: ["OPENCODE_API_KEY"],
  grok: ["XAI_API_KEY", "GROK_API_KEY"],
  antigravity: [
    "GOOGLE_OAUTH_ACCESS_TOKEN", "GOOGLE_API_ACCESS_TOKEN", "GOOGLE_CLOUD_ACCESS_TOKEN",
    "GEMINI_HOME", "GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_LOCATION", "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI", "GCLOUD_PROJECT", "CLOUDSDK_CORE_PROJECT",
    "AGY_ACP_CCPA_PROJECT", "AGY_ACP_ENABLE_OAUTH", "AGY_ACP_FORCE_FILE_STORAGE"
  ]
};

/**
 * Variables an adapter's CLI gets unless the launcher env (the registry entry's
 * env, the per-launcher env file) set them itself — the user's value wins.
 */
export const PROVIDER_DEFAULT_ENV: Partial<Record<AgentAdapterId, Readonly<Record<string, string>>>> = {
  // Claude Code offers its task tools (TodoWrite, TaskCreate/TaskUpdate/TaskList) only on some
  // models unless this is set; the chat timeline folds them into the turn's task list. The
  // registry entry sets it for terminal launches too (`packages/registry`).
  claude: { CLAUDE_CODE_ENABLE_TODO_TOOLS: "1" }
};

interface BuildProviderEnvInput {
  adapter: AgentAdapterId;
  /**
   * `sessionPath()` — deliberately WIDER than the daemon's own PATH, which
   * under systemd omits the per-user bin dirs (`~/.local/bin`, `~/.cargo/bin`,
   * `~/go/bin`, …) that terminal sessions get.
   */
  sessionPath: string;
  /** `/tmp` is unavailable under `ProtectSystem=strict`; this is the appdir one. */
  tmpDir: string;
  /** The daemon user's HOME. Absolute. */
  homeDir: string;
  /**
   * The managed account's home dir, bound through
   * {@link ACCOUNT_HOME_ENV_VAR}. Absolute, already expanded. Omitted for a
   * system-identity thread.
   */
  accountHomeDir?: string;
  /**
   * The registry entry's own env plus the launcher env exactly as
   * `resolveExtraEnv` produces it for a terminal launch (the timeout vars, a
   * per-launcher env file).
   */
  extraEnv?: Readonly<Record<string, string | undefined>>;
  /** The chat session id. Stamped so a child can name its own tab. */
  sessionId: string;
  /**
   * This launch's marker, stamped as {@link AGENT_LAUNCH_ENV_VAR}: one random
   * value per provider launch — never the injectable `uuid()` — which every
   * process the provider starts inherits. It is how Settings → System finds
   * what a provider CLI left running once no root reaches it (a Claude chat's
   * background shells outlive its CLI, as a Grok chat's do), and how an
   * adapter finds what to sweep at a session's end: Grok its own way, Claude,
   * Codex and OpenCode through `provider-leftovers.ts` (the CLI's helpers and
   * its own group, never the user's later work nor a shared daemon).
   */
  launchId: string;
  /**
   * The plugins' NODE_OPTIONS preload ({@link providerNodePreload}), appended
   * to any NODE_OPTIONS in `extraEnv`. Omitted while no plugin needs one.
   */
  nodePreloadPath?: string;
}

/**
 * The TypeScript engine preload (tsrs or tsc-rs) a provider child loads through NODE_OPTIONS, or
 * `undefined` (plugins spec §3.3). Read from disk at every spawn — the host
 * has no plugin state of its own: the preload must exist (Node refuses to
 * start on a missing `--require`) and plugins.json must turn the plugin on
 * (`enabled`). Any read or parse failure means no preload; the
 * preload itself decides per `tsc` call whether to redirect.
 */
export function providerNodePreload(appdir: string): string | undefined {
  try {
    const preload = tsRustPreloadPath(appdir);
    if (!statSync(preload).isFile()) return undefined;
    const config = parsePluginsConfig(JSON.parse(readFileSync(pluginsConfigPath(appdir), "utf8")));
    return pluginStateOf(config, TS_RUST_PLUGIN_ID).enabled === true ? preload : undefined;
  } catch {
    return undefined;
  }
}

/**
 * Build the complete environment for one provider child. The result is the
 * whole env — there is nothing to merge it into.
 *
 * Entries whose value is `undefined` are dropped rather than passed as the
 * string `"undefined"`, which is what `spawn` would otherwise do.
 */
export function buildProviderEnv(input: BuildProviderEnvInput): Record<string, string> {
  const {
    adapter,
    sessionPath,
    tmpDir,
    homeDir,
    accountHomeDir,
    extraEnv,
    sessionId,
    launchId,
    nodePreloadPath
  } = input;

  const env: Record<string, string> = {
    PATH: sessionPath,
    TMPDIR: tmpDir,
    HOME: homeDir,
    ORQUESTER_SESSION_ID: sessionId
  };

  const denied = new Set(AMBIENT_CREDENTIAL_ENV_VARS[adapter]);

  for (const [key, value] of Object.entries(extraEnv ?? {})) {
    if (value === undefined || key.length === 0) {
      continue;
    }
    if (denied.has(adapter === "antigravity" ? key.toUpperCase() : key)) {
      continue;
    }
    // PATH/TMPDIR/HOME are the host's to decide; a launcher env must not move
    // a child off the session PATH or out of the writable TMPDIR.
    if (key === "PATH" || key === "TMPDIR" || key === "HOME") {
      continue;
    }
    env[key] = value;
  }

  for (const [key, value] of Object.entries(PROVIDER_DEFAULT_ENV[adapter] ?? {})) {
    env[key] ??= value;
  }

  // Appended, never replacing a NODE_OPTIONS the launcher env set.
  if (nodePreloadPath !== undefined) {
    env.NODE_OPTIONS = appendNodeRequireOption(env.NODE_OPTIONS, nodePreloadPath);
  }

  // Last, so nothing in extraEnv can shadow the account binding or the
  // launch's marker.
  if (adapter !== "antigravity" && accountHomeDir !== undefined && accountHomeDir.length > 0) {
    env[ACCOUNT_HOME_ENV_VAR[adapter]] = accountHomeDir;
  }
  env[AGENT_LAUNCH_ENV_VAR] = launchId;

  return env;
}
