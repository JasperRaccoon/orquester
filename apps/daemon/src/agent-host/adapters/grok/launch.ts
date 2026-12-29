/**
 * Grok adapter — launch configuration.
 *
 * Ported from T3 Code (MIT): `apps/server/src/provider/acp/GrokAcpSupport.ts`.
 *
 * Everything that decides *how the child is started* lives here: argv per
 * runtime mode, the extra environment, the minimum-version gate, the model /
 * reasoning-effort payload for `session/set_model`, and the one piece of
 * on-disk configuration the host owns.
 */

import { lstat, mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";

import type { ModelSelection, RuntimeMode } from "@orquester/api/agent-chat";

/**
 * Argv per runtime mode. **The flag position moves**: `--permission-mode` is a
 * *global* option and must precede the `agent` subcommand, while
 * `--always-approve` is an option *of* `agent` and must follow it. It is
 * `grok agent stdio`, never `grok --acp`.
 *
 * *T3: `GrokAcpSupport.ts:33-46` (`grokAcpSpawnArgs`).*
 *
 * **Reality check** (`apps/daemon/test/fixtures/grok/09*.ndjson`, observation
 * 6): measured against a file write with `support_permission = true`,
 * `default` asks, `auto` does not, `agent --always-approve` does not — and
 * `acceptEdits` **still asks**, i.e. the flag is a no-op for the ACP edit
 * gate. The argv below is kept, because it is what the CLI
 * documents and a later release may honour; the *behaviour* the mode promises
 * is delivered by {@link autoApprovesEdits} instead, which makes the adapter
 * answer edit approvals itself. Without that compensation the mode would be a
 * label for nothing.
 */
export function grokSpawnArgs(mode: RuntimeMode): readonly string[] {
  switch (mode) {
    case "approval-required":
      return ["--permission-mode", "default", "agent", "stdio"];
    case "auto-accept-edits":
      return ["--permission-mode", "acceptEdits", "agent", "stdio"];
    case "auto":
      return ["--permission-mode", "auto", "agent", "stdio"];
    case "full-access":
      // `--always-approve` belongs to `agent`, so it goes AFTER it.
      return ["agent", "--always-approve", "stdio"];
    default: {
      const exhaustive: never = mode;
      void exhaustive;
      return ["--permission-mode", "default", "agent", "stdio"];
    }
  }
}

/**
 * True where the adapter must answer an edit-flavoured approval itself,
 * because the CLI flag that should have done it is a no-op (see
 * {@link grokSpawnArgs}). `full-access` is covered here too as belt and
 * braces: `--always-approve` did suppress every ask in the captures, but a
 * mode the user selected must not depend on that holding.
 */
export function autoApprovesEdits(mode: RuntimeMode): boolean {
  return mode === "auto-accept-edits" || mode === "auto" || mode === "full-access";
}

/** True where EVERY approval is answered by the adapter without a card. */
export function autoApprovesEverything(mode: RuntimeMode): boolean {
  return mode === "full-access";
}

/**
 * True where the user was promised approval cards the CLI must raise: the
 * modes whose argv lets it ask. Under `auto` and `full-access` the CLI
 * resolves its own interactions by design (`--permission-mode auto`, `agent
 * --always-approve`: observation 6, and every 2026-09-25 capture), so a
 * self-resolved interaction there is what was asked for — not the missing
 * `support_permission` it signals under a supervised mode (observation 5).
 */
export function expectsApprovalCards(mode: RuntimeMode): boolean {
  return mode === "approval-required" || mode === "auto-accept-edits";
}

/**
 * Extra environment for the child, on top of `support/env.ts`'s base.
 *
 * - `GROK_OAUTH2_REFERRER` is T3's marker (`GrokAcpSupport.ts:48-63`).
 * - `GROK_ASK_USER_QUESTION=1` turns on the `ask_user_question` tool. It is
 *   off by default and **in every capture without this variable the model
 *   never called the tool** (observation 16), so the question card would
 *   simply never appear on Grok. It is opt-in per spawn, not a user setting.
 * - `GROK_HOME` is NOT set here — `support/env.ts` binds the managed account
 *   home through `ACCOUNT_HOME_ENV_VAR`, and `XAI_API_KEY` is stripped by the
 *   same module's ambient-credential denylist so a thread can never silently
 *   bill an identity the user did not select.
 */
export const GROK_EXTRA_ENV: Readonly<Record<string, string>> = {
  GROK_OAUTH2_REFERRER: "orquester",
  GROK_ASK_USER_QUESTION: "1"
};

/**
 * Where the CLI compacts, as a percentage of the model's window (Settings → Agent chat). Measured
 * on 1.0.77: the variable is honoured, while `[session] auto_compact_threshold_percent` in a
 * `GROK_CONFIG_PATH` overlay is dropped like every other table the overlay does not keep.
 */
export const GROK_AUTO_COMPACT_ENV = "GROK_AUTO_COMPACT_THRESHOLD_PERCENT";
/** The CLI's own threshold (its config reference). */
const GROK_DEFAULT_AUTO_COMPACT_PERCENT = 85;
/** Kept short of the whole window, so there is room left for the compaction itself. */
const GROK_MAX_AUTO_COMPACT_PERCENT = 95;

/** `tokens` of a `contextWindow` as the CLI's whole percentage. */
export function grokAutoCompactPercent(tokens: number, contextWindow: number): number {
  return Math.min(GROK_MAX_AUTO_COMPACT_PERCENT, Math.max(1, Math.round((tokens * 100) / contextWindow)));
}

/** What Settings offers for a model of this window. */
export function grokAutoCompactRange(contextWindow: number): { maxTokens: number; defaultTokens: number } {
  return {
    maxTokens: Math.floor((contextWindow * GROK_MAX_AUTO_COMPACT_PERCENT) / 100),
    defaultTokens: Math.floor((contextWindow * GROK_DEFAULT_AUTO_COMPACT_PERCENT) / 100)
  };
}

/**
 * The lowest CLI this adapter will start a session against. A CLI
 * below it is **refused with the required version in the message** rather than
 * started and allowed to fail on the first unrecognised frame.
 *
 * 1.0.3 is the oldest build seen speaking this protocol on this host; 1.0.34
 * is what every fixture was captured from.
 */
const MINIMUM_GROK_VERSION = "1.0.3";
/** The version the fixtures — and therefore the normaliser — were built against. */
export const VALIDATED_GROK_VERSION = "1.0.34";

/** `grok 1.0.34 (3736acbc8658) [stable]` → `1.0.34`. */
export function parseGrokVersion(output: string): string | null {
  const match = /(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)/.exec(output);
  return match === null ? null : match[1];
}

/** Numeric-segment compare; a non-numeric suffix is ignored. -1 / 0 / 1. */
function compareVersions(a: string, b: string): number {
  const left = a.split(/[.+-]/).map((part) => Number.parseInt(part, 10));
  const right = b.split(/[.+-]/).map((part) => Number.parseInt(part, 10));
  const length = Math.max(left.length, right.length);
  for (let index = 0; index < length; index += 1) {
    const l = Number.isFinite(left[index]) ? (left[index] as number) : 0;
    const r = Number.isFinite(right[index]) ? (right[index] as number) : 0;
    if (l !== r) {
      return l < r ? -1 : 1;
    }
  }
  return 0;
}

export function meetsMinimumGrokVersion(version: string | null): boolean {
  // A CLI whose version cannot be read normally counts as unsupported. Grok's
  // is read from the handshake itself, so null means a protocol surprise, not
  // an old binary: allowing it keeps a working CLI usable.
  if (version === null) {
    return true;
  }
  return compareVersions(version, MINIMUM_GROK_VERSION) >= 0;
}

export function versionGateMessage(version: string | null): string {
  return `Grok ${version ?? "(unknown version)"} is too old for chat. Update to ${MINIMUM_GROK_VERSION} or newer (\`npm install -g @xai-official/grok\`).`;
}

// ---------------------------------------------------------------------------
// Model + reasoning
// effort
// ---------------------------------------------------------------------------

/**
 * The product slug. It means "keep the session's current model" and is
 * **never sent over the wire** — `13-errors-and-rpcs.ndjson` shows it coming
 * back as a hard `-32602 "unknown model id"`, exactly like a typo.
 */
const GROK_PRODUCT_SLUG = "grok-build";

/** T3's validation for a reasoning-effort id. *T3: `GrokAcpSupport.ts:101-122`.* */
const REASONING_EFFORT_RE = /^[a-z0-9][a-z0-9._-]{0,31}$/i;

/**
 * The descriptor id Grok's model options use. Carried as ACP `_meta`, not as
 * a config option.
 */
export const GROK_EFFORT_OPTION_ID = "reasoningEffort";

interface GrokModelRequest {
  modelId: string;
  /** Omitted entirely when there is no valid preference — see below. */
  meta?: { reasoningEffort: string };
}

interface GrokModelState {
  currentModelId?: string;
  currentReasoningEffort?: string;
}

/**
 * The `session/set_model` decision table, or `null` when **nothing must be
 * sent**.
 *
 * Four rules, all load-bearing:
 * - the product slug is never sent (see {@link GROK_PRODUCT_SLUG});
 * - the call is skipped entirely when neither the model nor the effort
 *   changed, which is what stops a same-model reselection from touching the
 *   CLI-advertised default;
 * - an **invalid** effort is dropped rather than forwarded, so a stale client
 *   value cannot make the RPC fail; and
 * - an **absent** preference is never sent as an explicit clear — `_meta` is
 *   omitted, not sent empty.
 *
 * *T3: `GrokAcpSupport.ts:156-187` (`applyGrokAcpModelSelection`), with the
 * no-explicit-clear comment at `:181-187`.*
 */
export function resolveGrokModelUpdate(
  selection: ModelSelection | undefined,
  state: GrokModelState = {}
): GrokModelRequest | null {
  const requestedRaw = selection?.model.trim();
  const requestedModelId =
    requestedRaw === undefined || requestedRaw.length === 0 || requestedRaw === GROK_PRODUCT_SLUG
      ? undefined
      : requestedRaw;

  const provided = hasReasoningEffortPreference(selection);
  const effort = grokReasoningEffort(selection);

  const modelChanged = requestedModelId !== undefined && requestedModelId !== state.currentModelId;
  // `provided && effort !== current` — an explicitly-sent INVALID effort still
  // counts as a change (undefined !== "high"), and then goes out as a bare
  // `{modelId}`, which is how the invalid value is dropped rather than echoed.
  const effortChanged = provided && (effort ?? undefined) !== state.currentReasoningEffort;

  const targetModelId = requestedModelId ?? state.currentModelId;
  if ((!modelChanged && !effortChanged) || targetModelId === undefined) {
    return null;
  }
  return provided && effort !== null
    ? { modelId: targetModelId, meta: { reasoningEffort: effort } }
    : { modelId: targetModelId };
}

/** Whether the selection names a reasoning effort at all, valid or not. */
function hasReasoningEffortPreference(selection: ModelSelection | undefined): boolean {
  return selection?.options?.some((entry) => entry.id === GROK_EFFORT_OPTION_ID) === true;
}

/** The validated `reasoningEffort` of a selection, or null. */
function grokReasoningEffort(selection: ModelSelection | undefined): string | null {
  const option = selection?.options?.find((entry) => entry.id === GROK_EFFORT_OPTION_ID);
  if (option === undefined || typeof option.value !== "string") {
    return null;
  }
  const value = option.value.trim();
  return REASONING_EFFORT_RE.test(value) ? value : null;
}

// ---------------------------------------------------------------------------
// The one piece of on-disk configuration the host owns
// ---------------------------------------------------------------------------

/** The env var the CLI reads an additional config layer from. */
export const GROK_CONFIG_PATH_ENV = "GROK_CONFIG_PATH";

/**
 * boxes: the box's Grok gets its login from `orq-agent token grok`, never a
 * credential file. The command is written as `[auth] auth_provider_command` into the overlay and
 * ALSO set as `GROK_AUTH_PROVIDER_COMMAND`, because grok 1.0.46
 * keeps only `[features]` of a `GROK_CONFIG_PATH` overlay (`grok inspect --json` reports
 * `sections: features` for an overlay holding `[features]` + `[auth]`, measured 2026-10-20); its
 * own config reference documents the variable as the same setting ("Also
 * GROK_AUTH_PROVIDER_COMMAND"). The command runs through `sh -c` / `cmd /C`.
 */
export const GROK_AUTH_PROVIDER_COMMAND_ENV = "GROK_AUTH_PROVIDER_COMMAND";

/** A TOML literal string (single quotes) — a Windows path's backslashes survive it. */
function tomlLiteral(value: string): string {
  if (!value.includes("'") && !value.includes("\n")) return `'${value}'`;
  return JSON.stringify(value);
}

/**
 * The config the adapter needs the CLI to see, as an **overlay it owns
 * outright**, so it is rendered, not patched — never a key written into a file
 * somebody else's process owns (an account home's `config.toml` can be a
 * symlink to the user's global one). `authProviderCommand` (a box launch only)
 * adds the `[auth]` table.
 *
 * - `[features] support_permission = true` (observation 5): with the stock
 *   configuration a file write under `--permission-mode default` produces **no
 *   `session/request_permission` at all**; the agent resolves the interaction
 *   itself and the approvals surface silently never fires while the UI claims
 *   the thread is supervised.
 * - `[cli] auto_update = false`: the stock home ships `true` and the binary
 *   replaced itself *mid-capture* (observation 26). `grok inspect --json`
 *   reports the overlay as `sections: features` only, so the CLI appears to
 *   honour `[cli]` at user scope alone. It is emitted anyway because it costs
 *   nothing; the adapter's real defence is reading `agentVersion` on every
 *   handshake.
 *
 * **Deliberately NOT here: `[ui] permission_mode`.** An overlay keeps only
 * `models`, `features`, a narrowed `toolset` and `shell_environment_policy`
 * and drops every other table (1.0.34), so the line would pin nothing; an
 * unsupported value (`acceptEdits` is a flag value, not a config one) risks
 * the CLI rejecting the whole overlay. The mode rides argv instead ({@link
 * grokSpawnArgs}): the CLI documents its flags as layer 8, above an overlay
 * (5) and the user's `config.toml` (3). **UNMEASURED: that argv beats a
 * user-level `always-approve`** — a live supervised chat asked to write a file
 * would show it, by its approval card.
 */
export function renderGrokOverlayConfig(options: { authProviderCommand?: string } = {}): string {
  const lines = [
    "# Written by Orquester for one agent-chat thread. Not the user's config:",
    "# it reaches the CLI through GROK_CONFIG_PATH as an overlay layer.",
    "",
    "[features]",
    "support_permission = true",
    "",
    "[cli]",
    "auto_update = false",
    ""
  ];
  if (options.authProviderCommand !== undefined) {
    lines.push("[auth]", `auth_provider_command = ${tomlLiteral(options.authProviderCommand)}`, "");
  }
  return lines.join("\n");
}

/**
 * What to tell the user when the overlay could not be written. Returned rather
 * than thrown: a missing setting degrades the approvals surface, it does not
 * stop the session.
 */
export function grokConfigAdvisory(): string {
  return "Grok will approve tool calls itself unless `[features] support_permission = true` reaches it; approval cards are disabled for this session.";
}

/**
 * Write the overlay into a host-owned directory and return its path, or `null`
 * when it could not be written.
 *
 * **Refuses to follow a symlink.** The whole reason this module changed is that
 * a path inside an account home turned out to be a link into the user's global
 * config; the guard makes that class of mistake impossible rather than merely
 * unlikely, even though the directory is now the host's own.
 */
export async function writeGrokOverlayConfig(dir: string): Promise<string | null> {
  const path = join(dir, "orquester-grok.toml");
  try {
    await mkdir(dir, { recursive: true, mode: 0o700 });
  } catch {
    return null;
  }
  try {
    const existing = await lstat(path);
    if (existing.isSymbolicLink()) {
      // Never write through a link: the target belongs to somebody else.
      return null;
    }
    if (!existing.isFile()) {
      return null;
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") {
      return null;
    }
  }
  try {
    await writeFile(path, renderGrokOverlayConfig(), { encoding: "utf8", mode: 0o600 });
    return path;
  } catch {
    return null;
  }
}
