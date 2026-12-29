import { open, readFile, readdir, stat } from "node:fs/promises";
import { join } from "node:path";
import type { AgentUsage, UsageWindow } from "@orquester/api";
import { type UsagePrefs, parseAppConfig } from "@orquester/config";
import {
  CLAUDE_SESSION_WINDOW_MINUTES,
  CLAUDE_WEEKLY_WINDOW_MINUTES,
  claudePlanLabel,
  currentScopedWindows,
  currentSessionWindow,
  currentWindow,
  findLastCodexTokenCount,
  parseClaudeUsage,
  parseCodexUsage,
  parseCodexWhamUsage,
  parseGrokBilling
} from "./usage-parse";
import { claudeLoginStatus, decodeJwtPayload, parseCodexIdentity, parseGrokIdentity } from "./agent-account-identity";
import { CLAUDE_SESSION_WINDOW_ID, CLAUDE_WEEKLY_WINDOW_ID } from "./agent-host/adapters/claude/usage.ts";

const CLAUDE_USAGE_URL = "https://api.anthropic.com/api/oauth/usage";
const CODEX_USAGE_URL = "https://chatgpt.com/backend-api/wham/usage";
const GROK_BILLING_URL = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const GROK_USER_URL = "https://cli-chat-proxy.grok.com/v1/user";
// cli-chat-proxy enforces the first-party client headers (426 without them);
// pinned to a grok CLI release — bump alongside grok releases.
const GROK_CLIENT_VERSION = "0.2.118";

export async function readUsagePrefs(appConfigFile: string): Promise<UsagePrefs> {
  try {
    return parseAppConfig(JSON.parse(await readFile(appConfigFile, "utf8"))).usage;
  } catch {
    // ENOENT / corrupt → defaults (enabled).
    return { enabled: true, agents: {}, chip: "busiest" };
  }
}

/** Agents and accounts are read one after the other: a hung request must not hold up the others' readings. */
const USAGE_REQUEST_TIMEOUT_MS = 15_000;

/** Backoff from a 429, honoring Retry-After (seconds) with a floor. */
function retryAfterMs(res: Response, floorMs: number): number {
  const secs = Number(res.headers.get("retry-after"));
  return Number.isFinite(secs) && secs > 0 ? Math.max(secs * 1000, floorMs) : floorMs;
}

/** Anthropic's usage endpoint answers ~1 request per 5 minutes per account (429, `retry-after: 300`). */
const CLAUDE_USAGE_MIN_INTERVAL_MS = 5 * 60_000;
/** A live reading (off a model response) this recent makes a poll pointless. */
const CLAUDE_LIVE_FRESH_MS = 5 * 60_000;
/** A reading older than this is served greyed. */
const USAGE_STALE_AFTER_MS = 15 * 60_000;
/** A `Retry-After` longer than this is not believed. */
const CLAUDE_MAX_RETRY_AFTER_MS = 24 * 60 * 60_000;

/**
 * What one Claude usage source remembers, persisted (`ClaudeUsageStateStore`) so a daemon restart
 * neither starts blank nor re-asks an endpoint the previous process asked a minute ago — which was
 * a 429 and five minutes of "usage updating…" after every deploy.
 */
export interface ClaudeUsageRecord {
  /** The last good reading (`asOf` stamped). */
  lastGood: AgentUsage | null;
  /** When the endpoint was last asked (ms epoch), whatever it answered. */
  lastFetchAt: number;
  /** Not before this (ms epoch): a 429's `Retry-After`, or a short pause after a failure. */
  retryAt: number;
  /** When the last live reading arrived (ms epoch). */
  liveAt: number;
  /** The last attempt failed with nothing newer since: the reading is served greyed. */
  failed: boolean;
  /** The login the rest is about ({@link claudeLoginIdentity}); absent while unknown. */
  account?: string;
}

const NO_CLAUDE_USAGE: ClaudeUsageRecord = { lastGood: null, lastFetchAt: 0, retryAt: 0, liveAt: 0, failed: false };

/** The account and organization a `.claude.json` names as signed in, or null when it names none. */
async function claudeLoginIdentity(configFile: string): Promise<string | null> {
  try {
    const login = JSON.parse(await readFile(configFile, "utf8"))?.oauthAccount;
    if (typeof login?.accountUuid !== "string" || !login.accountUuid) return null;
    return typeof login.organizationUuid === "string" ? `${login.accountUuid}/${login.organizationUuid}` : login.accountUuid;
  } catch {
    return null;
  }
}

export interface ClaudeUsageStateStore {
  get(key: string): ClaudeUsageRecord | undefined;
  set(key: string, record: ClaudeUsageRecord): void;
}

/** A live reading of an account's windows, off its own model responses. */
interface ClaudeLiveUsage {
  session?: UsageWindow | null;
  weekly?: UsageWindow | null;
  /** When the reading was taken (ms epoch). */
  observedAt: number;
}

/**
 * A chat thread's live windows (the host's `ProviderUsageWindow`s, Claude's ids) as a
 * {@link ClaudeLiveUsage}: only the two account windows, a window the reading does not carry is
 * left as it was. Null when the reading carries neither or its time does not parse.
 */
export function claudeLiveUsageFromWindows(
  windows: ReadonlyArray<{ id: string; usedPercent: number; resetsAt?: string }>,
  observedAt: string
): ClaudeLiveUsage | null {
  const observedAtMs = Date.parse(observedAt);
  if (!Number.isFinite(observedAtMs)) return null;
  const window = (id: string, windowMinutes: number): UsageWindow | undefined => {
    const found = windows.find((w) => w.id === id);
    if (!found || !Number.isFinite(found.usedPercent)) return undefined;
    const percent = Math.max(0, Math.min(100, found.usedPercent));
    return { percent, ...(found.resetsAt ? { resetsAt: found.resetsAt } : {}), windowMinutes };
  };
  const session = window(CLAUDE_SESSION_WINDOW_ID, CLAUDE_SESSION_WINDOW_MINUTES);
  const weekly = window(CLAUDE_WEEKLY_WINDOW_ID, CLAUDE_WEEKLY_WINDOW_MINUTES);
  if (!session && !weekly) return null;
  return { ...(session ? { session } : {}), ...(weekly ? { weekly } : {}), observedAt: observedAtMs };
}

export type ClaudeUsageSource = (() => Promise<AgentUsage | null>) & {
  /** Take a live reading (a chat thread's `rate_limit_event`). Older than what is held: ignored. */
  ingestLive(reading: ClaudeLiveUsage): boolean;
};

export function createClaudeSource(opts: {
  userhome: string;
  now: () => number;
  claudeHome?: string;
  logger?: Pick<Console, "warn">;
  /** Persisted state, under `key` (default: in memory only). */
  state?: { store: ClaudeUsageStateStore; key: string };
}): ClaudeUsageSource {
  const configDir = opts.claudeHome || process.env.CLAUDE_CONFIG_DIR;
  const credsFile = join(configDir || join(opts.userhome, ".claude"), ".credentials.json");
  // Beside `~/.claude`, not in it, unless a config dir is set.
  const configFile = join(configDir || opts.userhome, ".claude.json");
  let record: ClaudeUsageRecord = opts.state?.store.get(opts.state.key) ?? NO_CLAUDE_USAGE;
  const save = (next: ClaudeUsageRecord): void => {
    record = next;
    opts.state?.store.set(opts.state.key, next);
  };

  const source = async (): Promise<AgentUsage | null> => {
    let parsed: unknown;
    let oauth: { accessToken?: string; expiresAt?: number; subscriptionType?: string; rateLimitTier?: string } | undefined;
    try {
      parsed = JSON.parse(await readFile(credsFile, "utf8"));
      oauth = (parsed as { claudeAiOauth?: typeof oauth } | null)?.claudeAiOauth;
    } catch {
      // A login disappearing must not erase the last successful reading.
    }
    const account = await claudeLoginIdentity(configFile);
    if (account !== null && account !== record.account) {
      // Another login's numbers and endpoint timing say nothing about this one.
      save({ ...(record.account === undefined ? record : NO_CLAUDE_USAGE), account });
    }
    if (!oauth?.accessToken && !record.lastGood) return null;
    const login = claudeLoginStatus(parsed);

    // Keep an account with credentials or saved readings visible. Historical
    // numbers are separate from the current windows used by quota selection.
    const creds = { subscriptionType: oauth?.subscriptionType, rateLimitTier: oauth?.rateLimitTier };
    const now = opts.now();
    const expired = !oauth?.accessToken || (typeof oauth.expiresAt === "number" && oauth.expiresAt <= now);
    // Serving last-known numbers: drop any window whose reset has since passed —
    // a frozen pre-reset reading (e.g. weekly 100%) must not outlive its window.
    // The 5h one refills to 0% instead, so an idle account keeps its bar.
    const serve = (): AgentUsage => {
      const good = record.lastGood;
      if (!good) {
        return { id: "claude", available: true, stale: true, ...login, plan: claudePlanLabel(creds), session: null, weekly: null };
      }
      const asOfMs = good.asOf ? Date.parse(good.asOf) : Number.NaN;
      const old = !Number.isFinite(asOfMs) || now - asOfMs > USAGE_STALE_AFTER_MS;
      const stale = record.failed || expired || old;
      return {
        ...good,
        ...login,
        plan: good.plan ?? claudePlanLabel(creds),
        stale,
        ...(stale ? {
          lastKnown: {
            session: good.session,
            weekly: good.weekly,
            ...(good.scopedWindows ? { scopedWindows: good.scopedWindows } : {}),
            asOf: good.asOf
          }
        } : {}),
        session: currentSessionWindow(good.session, now),
        weekly: currentWindow(good.weekly, now),
        scopedWindows: currentScopedWindows(good.scopedWindows, now)
      };
    };

    // Asked recently, backing off, fed live a moment ago, or the token is
    // expired until Claude Code refreshes it: serve what is held.
    // The interval holds with nothing to show too: asking again inside it is only a 429.
    // A stamp in the future (the clock moved back) is not believed.
    const sinceFetch = now - record.lastFetchAt;
    const sinceLive = now - record.liveAt;
    if (sinceFetch >= 0 && sinceFetch < CLAUDE_USAGE_MIN_INTERVAL_MS) return serve();
    if (record.lastGood && sinceLive >= 0 && sinceLive < CLAUDE_LIVE_FRESH_MS) return serve();
    if (now < record.retryAt && record.retryAt - now <= CLAUDE_MAX_RETRY_AFTER_MS) return serve();
    if (expired || !oauth?.accessToken) return serve();

    record = { ...record, lastFetchAt: now };
    const asked = record.account;
    // An answer that arrives after the home changed to another login is not about that one.
    const settle = (answer: Partial<ClaudeUsageRecord>): void => {
      if (asked === undefined || asked === record.account) save({ ...record, ...answer });
    };
    try {
      const res = await fetch(CLAUDE_USAGE_URL, {
        headers: {
          Authorization: `Bearer ${oauth.accessToken}`,
          "anthropic-beta": "oauth-2025-04-20",
          "User-Agent": "claude-code/2.1.0",
          Accept: "application/json"
        },
        signal: AbortSignal.timeout(USAGE_REQUEST_TIMEOUT_MS)
      });
      if (res.status === 429) {
        // Floor at the endpoint's own window, persisted: a restart must not re-ask.
        const wait = Math.min(retryAfterMs(res, CLAUDE_USAGE_MIN_INTERVAL_MS), CLAUDE_MAX_RETRY_AFTER_MS);
        settle({ retryAt: now + wait, failed: true });
        opts.logger?.warn?.("usage: claude usage endpoint rate-limited (429); backing off");
        return serve();
      }
      if (!res.ok) {
        settle({ retryAt: now + 60_000, failed: true }); // brief backoff on 5xx/other
        return serve();
      }
      const agent = parseClaudeUsage(await res.json(), creds, now);
      if (agent.available) {
        settle({ lastGood: { ...agent, asOf: new Date(now).toISOString() }, retryAt: 0, failed: false });
        return serve();
      }
      settle({});
      return serve(); // 200 but unparseable → still signed in, no number yet
    } catch (err) {
      opts.logger?.warn?.(`usage: claude fetch failed: ${String(err)}`);
      settle({ retryAt: now + 60_000, failed: true });
      return serve();
    }
  };

  const ingestLive = (reading: ClaudeLiveUsage): boolean => {
    const good = record.lastGood;
    const asOfMs = good?.asOf ? Date.parse(good.asOf) : Number.NaN;
    if (Number.isFinite(asOfMs) && reading.observedAt <= asOfMs) return false;
    if (reading.session === undefined && reading.weekly === undefined) return false;
    const session = reading.session !== undefined ? reading.session : (good?.session ?? null);
    const weekly = reading.weekly !== undefined ? reading.weekly : (good?.weekly ?? null);
    save({
      ...record,
      lastGood: {
        id: "claude",
        ...(good ?? {}),
        available: true,
        stale: false,
        session,
        weekly,
        asOf: new Date(reading.observedAt).toISOString()
      },
      liveAt: reading.observedAt,
      failed: false
    });
    return true;
  };

  return Object.assign(source, { ingestLive });
}

interface GrokCredential {
  token: string;
  userId: string | null;
  /** Display label (email) when the credential file carries one. */
  email: string | null;
  /** ms epoch, or null when the file carries no parseable expiry. */
  expiresAtMs: number | null;
}

async function fromGrokAuthJson(file: string): Promise<GrokCredential | null> {
  try {
    const auth = JSON.parse(await readFile(file, "utf8"));
    if (typeof auth !== "object" || auth === null) return null;
    // Keyed by issuer::client-id; prefer the auth.x.ai (SuperGrok) entry.
    const entries = Object.entries(auth as Record<string, any>).filter(
      ([, v]) => typeof v === "object" && v !== null && typeof v.key === "string" && v.key
    );
    const [, acct] = entries.find(([k]) => k.includes("auth.x.ai")) ?? entries[0] ?? [];
    if (!acct) return null;
    const exp = typeof acct.expires_at === "string" ? Date.parse(acct.expires_at) : NaN;
    const idn = parseGrokIdentity(auth);
    return {
      token: acct.key,
      userId: idn.userId ?? (typeof acct.user_id === "string" && acct.user_id ? acct.user_id : null),
      email: idn.email,
      expiresAtMs: Number.isFinite(exp) ? exp : null
    };
  } catch {
    return null;
  }
}

/** Attach a single labeled account row so the usage panel matches Claude/Codex. */
function withGrokAccountLabel(agent: AgentUsage, email: string | null): AgentUsage {
  if (!email) return agent;
  return {
    ...agent,
    accounts: [
      {
        id: "grok",
        label: email,
        available: agent.available,
        stale: agent.stale,
        plan: agent.plan,
        session: agent.session,
        weekly: agent.weekly,
        asOf: agent.asOf
      }
    ]
  };
}

/**
 * Grok Build subscription usage via the first-party billing endpoint (the one
 * behind the grok CLI's /usage command). Undocumented and reverse-engineered —
 * an accepted risk — so every failure path degrades to signed-in/stale rather
 * than breaking the widget.
 */
export function createGrokSource(opts: {
  /** The grok CLI home (`GROK_HOME` || `~/.grok`). */
  grokHome: string;
  /** When set, ONLY this managed-home `auth.json` is used (per-account poll). */
  authFile?: string;
  now: () => number;
  logger?: Pick<Console, "warn">;
}): () => Promise<AgentUsage | null> {
  /** The endpoint's last answer, and the login it was for. */
  let lastGood: { reading: AgentUsage; email: string | null } | null = null;
  let backoffUntil = 0;
  // userId resolved from GET /user when the credential file lacks one; keyed by
  // token prefix so a rotated credential re-resolves.
  let resolvedUser: { tokenKey: string; userId: string } | null = null;

  const grokHeaders = (cred: GrokCredential, userId: string | null): Record<string, string> => {
    const headers: Record<string, string> = {
      Authorization: `Bearer ${cred.token}`,
      "X-XAI-Token-Auth": "xai-grok-cli",
      "x-grok-client-version": GROK_CLIENT_VERSION,
      "x-grok-client-identifier": "grok-shell",
      "User-Agent": "xai-grok-cli",
      Accept: "application/json"
    };
    if (userId) headers["x-userid"] = userId;
    return headers;
  };

  return async () => {
    const cred = await fromGrokAuthJson(opts.authFile || join(opts.grokHome, "auth.json"));
    if (!cred) return null; // genuinely not linked/logged in

    const signedIn = (): AgentUsage =>
      withGrokAccountLabel(
        lastGood && lastGood.email === cred.email
          ? { ...lastGood.reading, stale: true, session: null, weekly: currentWindow(lastGood.reading.weekly, opts.now()) }
          : { id: "grok", available: true, stale: true, session: null, weekly: null },
        cred.email
      );

    const now = opts.now();
    if (now < backoffUntil) return signedIn();
    // Expired token: the accounts refresher (or the CLI) refreshes it, never us —
    // skip the fetch, a 401 with a stale bearer would just churn.
    if (cred.expiresAtMs !== null && cred.expiresAtMs <= now) return signedIn();

    try {
      let userId = cred.userId;
      const tokenKey = cred.token.slice(0, 24);
      if (!userId) {
        if (resolvedUser?.tokenKey === tokenKey) {
          userId = resolvedUser.userId;
        } else {
          const ures = await fetch(GROK_USER_URL, { headers: grokHeaders(cred, null), signal: AbortSignal.timeout(USAGE_REQUEST_TIMEOUT_MS) });
          if (ures.ok) {
            const u = (await ures.json()) as { userId?: unknown };
            if (typeof u?.userId === "string" && u.userId) {
              userId = u.userId;
              resolvedUser = { tokenKey, userId };
            }
          }
        }
      }
      const res = await fetch(GROK_BILLING_URL, { headers: grokHeaders(cred, userId), signal: AbortSignal.timeout(USAGE_REQUEST_TIMEOUT_MS) });
      if (res.status === 429) {
        backoffUntil = now + retryAfterMs(res, 5 * 60_000);
        opts.logger?.warn?.("usage: grok billing endpoint rate-limited (429); backing off");
        return signedIn();
      }
      if (!res.ok) {
        backoffUntil = now + 60_000;
        return signedIn();
      }
      const agent = parseGrokBilling(await res.json(), now);
      if (agent.available) {
        lastGood = { reading: agent, email: cred.email };
        return withGrokAccountLabel(agent, cred.email);
      }
      return signedIn(); // 200 but unparseable → still linked, no number yet
    } catch (err) {
      opts.logger?.warn?.(`usage: grok fetch failed: ${String(err)}`);
      backoffUntil = now + 60_000;
      return signedIn();
    }
  };
}

/** Rollout log paths under a Codex sessions dir, newest (by mtime) first. */
async function rolloutsNewestFirst(sessionsDir: string): Promise<string[]> {
  let entries: string[];
  try {
    entries = await readdir(sessionsDir, { recursive: true });
  } catch {
    return []; // no sessions dir yet
  }
  const files: { full: string; mtime: number }[] = [];
  for (const rel of entries) {
    if (!rel.endsWith(".jsonl") || !rel.includes("rollout-")) continue;
    const full = join(sessionsDir, rel);
    try {
      const s = await stat(full);
      files.push({ full, mtime: s.mtimeMs });
    } catch {
      /* ignore */
    }
  }
  return files.sort((a, b) => b.mtime - a.mtime).map((f) => f.full);
}

/** The newest token count of a rollout, and when it was logged (the file's mtime when the line has no time).
 * Read newest complete JSONL lines first, without loading a long rollout's history.
 * Keep an unfinished line as bytes until its start is found, so chunk boundaries
 * cannot split UTF-8 or turn part of a large JSON record into another record. */
async function lastCodexRateLimits(path: string): Promise<{ rateLimits: unknown; at: number } | null> {
  const file = await open(path, "r");
  try {
    const { size, mtimeMs } = await file.stat();
    let position = size;
    // Pieces of the line crossing a chunk boundary, newest piece first. Join
    // once when complete; repeatedly prepending a giant line would be quadratic.
    const pending: Buffer[] = [];
    while (position > 0) {
      const start = Math.max(0, position - 64 * 1024);
      const buffer = Buffer.alloc(position - start);
      let filled = 0;
      while (filled < buffer.length) {
        const { bytesRead } = await file.read(buffer, filled, buffer.length - filled, start + filled);
        if (bytesRead === 0) break; // the rollout may have been truncated
        filled += bytesRead;
      }
      position = start;
      const chunk = buffer.subarray(0, filled);
      const newline = chunk.indexOf(0x0a);
      if (newline < 0 && position > 0) {
        pending.push(chunk);
        continue;
      }
      const split = position > 0 ? newline + 1 : 0;
      const tail = chunk.subarray(split);
      const complete = pending.length > 0 ? Buffer.concat([tail, ...pending.reverse()]) : tail;
      const found = findLastCodexTokenCount(complete.toString("utf8").split("\n"));
      if (found) return Number.isFinite(found.at) ? found : { ...found, at: mtimeMs };
      pending.length = 0;
      if (split > 0) pending.push(chunk.subarray(0, split));
    }
    return null;
  } finally {
    await file.close();
  }
}

/** The newest reading in a Codex home's rollout logs, dated when it was logged; null when there is none. */
async function newestCodexLogReading(codexHome: string, now: number): Promise<AgentUsage | null> {
  // A brand-new session writes its rollout file BEFORE the first token_count
  // event, so the newest-by-mtime file may carry no usage yet. Scan recent files
  // newest-first and use the first that has a real reading.
  const files = await rolloutsNewestFirst(join(codexHome, "sessions"));
  for (const file of files.slice(0, 8)) {
    let logged: { rateLimits: unknown; at: number } | null;
    try {
      logged = await lastCodexRateLimits(file);
    } catch {
      continue;
    }
    if (!logged) continue;
    const agent = parseCodexUsage(logged.rateLimits, now);
    if (!agent.available) continue;
    const at = Math.min(logged.at, now);
    return { ...agent, stale: now - at > USAGE_STALE_AFTER_MS, asOf: new Date(at).toISOString() };
  }
  return null;
}

/**
 * Should the System (daemon-HOME) reading be hidden from the usage panel when
 * managed accounts exist? Two cases make the row pure noise:
 *  - expired system credentials: nothing in the daemon refreshes the system
 *    login (only the user's own CLI does), so the row is a permanent "—";
 *  - the system login IS one of the managed accounts (typical after importing
 *    the system auth.json), so the row duplicates that account's numbers.
 * Identity comparison is Codex/Grok (email / account_id); Claude credentials
 * carry no identity, so Claude only gets the expiry rule. Missing/unreadable
 * credentials never hide — the source already reports null.
 */
export async function shouldHideSystemUsage(
  agent: "claude" | "codex" | "grok",
  opts: {
    userhome: string;
    now: number;
    claudeHome?: string;
    codexHome?: string;
    grokHome?: string;
    managedHomes?: string[];
  }
): Promise<boolean> {
  if (agent === "claude") {
    const home = opts.claudeHome || process.env.CLAUDE_CONFIG_DIR || join(opts.userhome, ".claude");
    let oauth: { expiresAt?: unknown } | undefined;
    try {
      oauth = JSON.parse(await readFile(join(home, ".credentials.json"), "utf8"))?.claudeAiOauth;
    } catch {
      return false;
    }
    return typeof oauth?.expiresAt === "number" && oauth.expiresAt <= opts.now;
  }

  if (agent === "grok") {
    // System for Grok is the CLI login only (managed homes are polled separately).
    const sys = await fromGrokAuthJson(join(opts.grokHome || process.env.GROK_HOME || join(opts.userhome, ".grok"), "auth.json"));
    if (!sys) return true; // nothing to show on System
    if (sys.expiresAtMs !== null && sys.expiresAtMs <= opts.now) return true;
    if (!sys.email && !sys.userId) return false;
    for (const managedHome of opts.managedHomes ?? []) {
      const managed = await fromGrokAuthJson(join(managedHome, "auth.json"));
      if (!managed) continue;
      if ((sys.email && managed.email && sys.email === managed.email) || (sys.userId && managed.userId && sys.userId === managed.userId)) {
        return true;
      }
    }
    return false;
  }

  const home = opts.codexHome || process.env.CODEX_HOME || join(opts.userhome, ".codex");
  let auth: { tokens?: { access_token?: unknown } } | undefined;
  try {
    auth = JSON.parse(await readFile(join(home, "auth.json"), "utf8"));
  } catch {
    return false;
  }
  const exp = typeof auth?.tokens?.access_token === "string" ? decodeJwtPayload(auth.tokens.access_token)?.exp : undefined;
  if (typeof exp === "number" && exp * 1000 <= opts.now) return true;

  const sys = parseCodexIdentity(auth);
  if (!sys.accountId && !sys.email) return false;
  for (const managedHome of opts.managedHomes ?? []) {
    let managed: unknown;
    try {
      managed = JSON.parse(await readFile(join(managedHome, "auth.json"), "utf8"));
    } catch {
      continue;
    }
    const idn = parseCodexIdentity(managed);
    if ((sys.accountId && idn.accountId === sys.accountId) || (sys.email && idn.email === sys.email)) return true;
  }
  return false;
}

/** The usage source of a Codex home: the ChatGPT backend's endpoint, else the newest rollout log's last reading. */
export function createCodexSource(opts: {
  userhome: string;
  now: () => number;
  codexHome?: string;
  /**
   * True while other accounts' sessions are logged in this home's `sessions/` too. A rollout does
   * not say whose quota it reports, so none is read then.
   */
  sharedSessions?: () => boolean;
  logger?: Pick<Console, "warn">;
}): () => Promise<AgentUsage | null> {
  const codexHome = opts.codexHome || process.env.CODEX_HOME || join(opts.userhome, ".codex");
  const authFile = join(codexHome, "auth.json");
  /** The endpoint's last answer, and the login it was for. */
  let lastGood: { reading: AgentUsage; accountId?: string } | null = null;
  let backoffUntil = 0;
  const updating = (): AgentUsage => ({ id: "codex", available: true, stale: true, session: null, weekly: null });

  return async () => {
    const now = opts.now();
    const fromLogs = async () => (opts.sharedSessions?.() ? null : newestCodexLogReading(codexHome, now));
    let auth: { OPENAI_API_KEY?: unknown; auth_mode?: unknown; tokens?: { access_token?: string; account_id?: string } } | null;
    try {
      auth = JSON.parse(await readFile(authFile, "utf8"));
    } catch {
      // auth.json missing/unreadable → still try the rollout logs (a session may
      // have logged token_count events even without a usable oauth token here).
      return fromLogs();
    }
    const apiKey = Boolean(auth?.OPENAI_API_KEY || auth?.auth_mode === "apikey");
    const tokens = auth?.tokens;
    if (!tokens?.access_token) {
      if (apiKey) return null; // no subscription quota
      // Signed in but no usable reading yet → present + updating (not "not logged in").
      return (await fromLogs()) ?? (auth ? updating() : null);
    }

    // The newer of the logs' reading and the endpoint's last answer.
    const lastKnown = async (): Promise<AgentUsage> => {
      const logged = apiKey ? null : await fromLogs();
      const good = lastGood && lastGood.accountId === tokens.account_id ? lastGood.reading : null;
      if (logged && (logged.asOf ?? "") > (good?.asOf ?? "")) return logged;
      if (!good) return updating();
      return { ...good, stale: true, session: currentWindow(good.session, now), weekly: currentWindow(good.weekly, now) };
    };
    if (now < backoffUntil) return lastKnown();

    try {
      const headers: Record<string, string> = {
        Authorization: `Bearer ${tokens.access_token}`,
        "User-Agent": "codex-cli",
        "OpenAI-Beta": "codex-1",
        originator: "Codex Desktop",
        Accept: "application/json"
      };
      if (tokens.account_id) headers["ChatGPT-Account-Id"] = tokens.account_id;
      const res = await fetch(CODEX_USAGE_URL, { headers, signal: AbortSignal.timeout(USAGE_REQUEST_TIMEOUT_MS) });
      if (res.status === 429) {
        backoffUntil = now + retryAfterMs(res, 5 * 60_000);
        opts.logger?.warn?.("usage: codex usage endpoint rate-limited (429); backing off");
        return await lastKnown();
      }
      if (!res.ok) {
        backoffUntil = now + 60_000;
        return await lastKnown();
      }
      const agent = parseCodexWhamUsage(await res.json(), now);
      if (agent.available) {
        lastGood = { reading: agent, accountId: tokens.account_id };
        return agent;
      }
      return await lastKnown();
    } catch (err) {
      opts.logger?.warn?.(`usage: codex fetch failed: ${String(err)}`);
      backoffUntil = now + 60_000;
      return lastKnown();
    }
  };
}
