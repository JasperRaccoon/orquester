import React, { useCallback, useEffect, useRef, useState } from "react";
import { KeyRound, Laptop, Loader2, LogOut, Plus, X } from "lucide-react";
import {
  AUTH_SESSION_LABEL_MAX,
  type AuthIssuedTokenResponse,
  type AuthSecondFactorProof,
  type AuthSessionSummary
} from "@orquester/api";
import { Button, Input } from "../ui";
import { CopyButton } from "../agent-chat/primitives/CopyButton";
import { useApi } from "../../context/orquester-context";
import { apiErrorText } from "../../lib/api-client";
import { isComposingKey } from "../../lib/ime";
import { relativeTime } from "../../lib/relative-time";
import { useAppStore } from "../../store/app";
import { Badge, EmptyState, Notice, RowsSkeleton, SettingRow, SettingsSection } from "./primitives";
import { ProofPrompt } from "./ProofPrompt";

const dateOf = (iso: string): string => {
  const date = new Date(iso);
  return Number.isFinite(date.getTime()) ? date.toLocaleDateString() : "";
};

/** This many devices show at once; the rest, idle ones mostly, wait behind "Show all". */
const DEVICES_SHOWN = 5;

/**
 * Settings → Security: the remote transport's signed-in devices and API tokens. A device session
 * comes from a password sign-in and lapses after 30 idle days; an API token is minted here for an
 * external client (an MCP client) and lasts until revoked. Changing the password signs every device
 * out; API tokens stay. The daemon keeps only token digests, so a new token is shown once.
 */
export const AuthSessionsSettings: React.FC<{
  remoteAccessOn: boolean;
  /** Changing it reloads the list in place (a token shown once and an open prompt stay). */
  reloadSignal?: number;
}> = ({ remoteAccessOn, reloadSignal }) => {
  const api = useApi();
  const isLocal = api.connection.kind === "local";
  const signOut = useAppStore((s) => s.signOut);
  const [sessions, setSessions] = useState<AuthSessionSummary[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  /** Why the last revoke failed. Apart from `loadError`: the reload after a revoke must not clear it. */
  const [revokeError, setRevokeError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [showAll, setShowAll] = useState(false);
  const [confirmOthers, setConfirmOthers] = useState(false);
  const [naming, setNaming] = useState(false);
  const [label, setLabel] = useState("");
  const [issued, setIssued] = useState<AuthIssuedTokenResponse | null>(null);
  // Remotely a new token needs the password, and a code while two-step sign-in is on.
  const [codeRequired, setCodeRequired] = useState(false);

  const reload = useCallback(async () => {
    try {
      setSessions((await api.listAuthSessions()).sessions);
      setLoadError(null);
    } catch (err) {
      setLoadError(apiErrorText(err, "Could not load signed-in devices."));
    }
  }, [api]);

  useEffect(() => {
    setSessions(null);
    setIssued(null);
    void reload();
  }, [reload]);

  useEffect(() => setRevokeError(null), [api.connection.id]);

  const seenSignal = useRef(reloadSignal);
  useEffect(() => {
    if (seenSignal.current === reloadSignal) return;
    seenSignal.current = reloadSignal;
    void reload();
  }, [reloadSignal, reload]);

  const run = async (id: string, action: () => Promise<unknown>, failure: string) => {
    setBusyId(id);
    setRevokeError(null);
    try {
      await action();
    } catch (err) {
      setRevokeError(apiErrorText(err, failure));
    } finally {
      setBusyId(null);
      await reload();
    }
  };

  const revoke = (session: AuthSessionSummary) =>
    session.current
      ? void signOut()
      : void run(session.id, () => api.revokeAuthSession(session.id), "Could not revoke it.");

  const revokeOthers = () => {
    setConfirmOthers(false);
    void run("others", () => api.revokeOtherAuthSessions(), "Could not revoke the other sessions.");
  };

  const startNaming = () => {
    setNaming(true);
    if (isLocal) return;
    api
      .secondFactorStatus()
      .then((status) => setCodeRequired(status.enabled))
      // An older daemon has no such route; the prompt still adds the code field if the daemon asks.
      .catch(() => setCodeRequired(false));
  };

  /** Rejections stay with the prompt, which shows them under the field they concern. */
  const createToken = async (proof: AuthSecondFactorProof) => {
    const name = label.trim();
    if (!name) return;
    setBusyId("create");
    setRevokeError(null);
    try {
      setIssued(await api.createApiToken(name, proof));
      setNaming(false);
      setLabel("");
      void reload();
    } finally {
      setBusyId(null);
    }
  };

  const others = (sessions ?? []).filter((session) => !session.current).length;
  // Where an MCP client reaches this daemon: this connection's origin when remote; over the
  // socket the public URL is not known here.
  const mcpUrl = `${isLocal ? "https://<your-domain>" : api.connection.endpoint.replace(/\/$/, "")}/mcp`;

  // This device first, then the ones used most recently.
  const lastUsed = (session: AuthSessionSummary) => Date.parse(session.lastUsedAt ?? session.createdAt) || 0;
  const devices = (sessions ?? [])
    .filter((session) => session.kind !== "api")
    .sort((a, b) => Number(b.current) - Number(a.current) || lastUsed(b) - lastUsed(a));
  const tokens = (sessions ?? []).filter((session) => session.kind === "api");
  const shownDevices = showAll ? devices : devices.slice(0, DEVICES_SHOWN);

  const row = (session: AuthSessionSummary) => (
    <SettingRow
      key={session.id}
      icon={session.kind === "api" ? <KeyRound size={16} /> : <Laptop size={16} />}
      label={
        <span className="flex flex-wrap items-center gap-2">
          <span className="min-w-0 max-w-full truncate" title={session.label}>
            {session.label}
          </span>
          {session.current && <Badge tone="ok">This device</Badge>}
        </span>
      }
      description={
        <span title={`Added ${dateOf(session.createdAt)}${session.expiresAt ? `, lapses ${dateOf(session.expiresAt)} if unused` : ""}`}>
          {session.lastUsedAt ? `Used ${relativeTime(session.lastUsedAt)}` : "Never used"} · added {dateOf(session.createdAt)}
        </span>
      }
    >
      <Button
        size="sm"
        variant="ghost"
        className="-mr-2.5 coarse:-mr-3.5"
        disabled={busyId !== null}
        onClick={() => revoke(session)}
        aria-label={session.current ? "Sign out" : `Revoke ${session.label}`}
      >
        {busyId === session.id ? <Loader2 size={13} className="animate-spin" /> : session.current && <LogOut size={13} />}
        {session.current ? "Sign out" : "Revoke"}
      </Button>
    </SettingRow>
  );

  return (
    <>
      <SettingsSection title="Signed-in devices" description="A device is signed out after 30 days without use, or when the password changes.">
        {!remoteAccessOn && isLocal && (
          <div className="px-4 py-3">
            <Notice tone="info">Remote access is off, so no device or token can connect until it is back on.</Notice>
          </div>
        )}
        {(revokeError ?? loadError) && (
          <div className="px-4 py-3">
            <Notice tone="danger">{revokeError ?? loadError}</Notice>
          </div>
        )}
        {sessions === null ? (
          !loadError && <RowsSkeleton rows={3} icon label="Loading signed-in devices" />
        ) : devices.length === 0 ? (
          <EmptyState title="No signed-in devices" description="They appear here after signing in over remote access." />
        ) : (
          shownDevices.map(row)
        )}
        {devices.length > DEVICES_SHOWN && (
          <div className="px-1.5 py-2">
            <Button size="sm" variant="ghost" aria-expanded={showAll} onClick={() => setShowAll((all) => !all)}>
              {showAll ? "Show fewer" : `Show all ${devices.length}`}
            </Button>
          </div>
        )}
      </SettingsSection>

      <SettingsSection
        title="API tokens"
        description="For another program, like an MCP client. A token works until you revoke it."
        actions={
          !naming && (
            <Button size="sm" variant="outline" onClick={startNaming}>
              <Plus size={13} />
              API token
            </Button>
          )
        }
      >
        {naming && (
          <div className="px-4 py-3">
            <ProofPrompt
              password={!isLocal}
              code={!isLocal && codeRequired}
              submitLabel="Create"
              canSubmit={label.trim() !== "" && busyId === null}
              message={isLocal ? undefined : "Confirm it's you: a token signs in without your password."}
              failureMessage="Could not create the token."
              onCancel={() => setNaming(false)}
              onSubmit={createToken}
            >
              <Input
                autoFocus
                aria-label="API token name"
                className="min-w-0"
                maxLength={AUTH_SESSION_LABEL_MAX}
                placeholder="Name, e.g. Claude Code on my laptop"
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key !== "Escape" || isComposingKey(e)) return;
                  // Closes this form, not Settings around it.
                  e.stopPropagation();
                  e.nativeEvent.stopImmediatePropagation();
                  setNaming(false);
                }}
              />
            </ProofPrompt>
          </div>
        )}

        {issued && (
          <div className="animate-rise space-y-3 px-4 py-3 motion-reduce:animate-none">
            <Notice
              tone="ok"
              title={`Token “${issued.session.label}” created`}
              action={
                <button
                  type="button"
                  aria-label="Dismiss"
                  onClick={() => setIssued(null)}
                  className="rounded p-1 text-neutral-400 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:p-2.5"
                >
                  <X size={13} />
                </button>
              }
            >
              <p>Copy it now: it is not shown again.</p>
            </Notice>
            <div className="flex items-center gap-2 rounded-lg bg-neutral-900/70 px-3 py-1.5">
              <code className="min-w-0 flex-1 truncate font-mono text-xs text-neutral-100" data-testid="issued-token">
                {issued.token}
              </code>
              <CopyButton value={issued.token} label="Copy token" />
            </div>
            <p className="text-xs leading-relaxed text-neutral-400">
              To add it to Claude Code, or send it to{" "}
              <code className="break-all font-mono text-neutral-300">{mcpUrl}</code> as{" "}
              <code className="font-mono text-neutral-300">Authorization: Bearer &lt;token&gt;</code>:
            </p>
            <pre className="overflow-x-auto rounded-lg bg-neutral-900/70 px-3 py-2 font-mono text-xs text-neutral-300">
              claude mcp add --transport http --scope user orquester_remote {mcpUrl} --header "Authorization: Bearer &lt;token&gt;"
            </pre>
          </div>
        )}

        {sessions === null
          ? !loadError && <RowsSkeleton rows={1} icon label="Loading API tokens" />
          : tokens.length === 0
            ? !naming && !issued && <p className="px-4 py-3 text-xs text-neutral-400">No tokens yet.</p>
            : tokens.map(row)}

        {others > 0 && (
          <SettingRow
            className="mt-4"
            label={isLocal ? "Revoke everything" : "Revoke everything else"}
            description={isLocal ? "Signs out every device and token above." : "Signs out every other device and token above."}
          >
            {confirmOthers ? (
              <>
                <Button size="sm" variant="ghost" onClick={() => setConfirmOthers(false)}>
                  Keep
                </Button>
                <Button size="sm" variant="danger" disabled={busyId !== null} onClick={revokeOthers}>
                  {others === 1 ? "Revoke 1 device or token" : `Revoke ${others} devices and tokens`}
                </Button>
              </>
            ) : (
              <Button size="sm" variant="outline" className="text-danger" disabled={busyId !== null} onClick={() => setConfirmOthers(true)}>
                {isLocal ? "Revoke all" : "Revoke all others"}
              </Button>
            )}
          </SettingRow>
        )}
      </SettingsSection>
    </>
  );
};
