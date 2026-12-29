import React, { useEffect, useRef, useState } from "react";
import { Loader2, X } from "lucide-react";
import { DEFAULT_HTTP_HOST, DEFAULT_HTTP_PORT, type DaemonConfig } from "@orquester/config";
import { errorText } from "../../lib/error-text";
import { cn } from "../../lib/cn";
import { Button, Input } from "../ui";
import { useApi } from "../../context/orquester-context";
import { useAppStore } from "../../store/app";
import { Badge, FormField, InfoRow, Notice, RowsSkeleton, SettingRow, SettingsPage, SettingsSection, ToggleRow } from "./primitives";
import { TailnetSettings } from "./TailnetSettings";

/** The editable slice of daemon.json, as the form holds it. */
interface Draft {
  workspacesDir: string;
  httpEnabled: boolean;
  host: string;
  port: string;
}

const EMPTY_DRAFT: Draft = { workspacesDir: "", httpEnabled: false, host: "", port: "" };

const draftFrom = (config: DaemonConfig): Draft => ({
  workspacesDir: config.workspacesDir,
  httpEnabled: config.transports.http.enabled,
  host: config.transports.http.host,
  port: String(config.transports.http.port)
});

/**
 * The daemon masks the hash as a sentinel when one is set (never the hash
 * itself), so its presence is all this page can — and needs to — know.
 */
const passwordSetIn = (config: DaemonConfig): boolean => Boolean(config.transports.http.passwordHash);

const validPort = (value: string): boolean => {
  const n = Number(value);
  return Number.isInteger(n) && n >= 1 && n <= 65535;
};

type SaveResult = { tone: "ok" | "danger"; title: string; detail?: string };

export const ServerSettings: React.FC = () => {
  const api = useApi();
  const connections = useAppStore((s) => s.connections);
  const activeId = useAppStore((s) => s.activeConnectionId);
  const isLocal = connections.find((c) => c.id === activeId)?.kind === "local";

  // `saved` is the config as last read from / written to the daemon; `draft` is
  // the form. The save bar appears only while they differ.
  const [saved, setSaved] = useState<Draft | null>(null);
  const [draft, setDraft] = useState<Draft>(EMPTY_DRAFT);
  const [passwordSet, setPasswordSet] = useState(false);
  const [password, setPassword] = useState("");
  const [loadFailed, setLoadFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<SaveResult | null>(null);

  /** The connection the form was read from. */
  const loadedFrom = useRef<string | null>(null);

  useEffect(() => {
    // The client is replaced on every reconnect: that keeps what was typed.
    if (loadedFrom.current === api.connection.id) return;
    loadedFrom.current = null;
    let active = true;
    // A new connection starts from nothing: a failed read must not leave the
    // previous daemon's values in an editable form.
    setSaved(null);
    setDraft(EMPTY_DRAFT);
    setLoadFailed(false);
    api
      .getDaemonConfig()
      .then((config: DaemonConfig) => {
        if (!active) return;
        loadedFrom.current = api.connection.id;
        const loaded = draftFrom(config);
        setSaved(loaded);
        setDraft(loaded);
        setPasswordSet(passwordSetIn(config));
      })
      .catch(() => {
        if (active) setLoadFailed(true);
      });
    return () => {
      active = false;
    };
  }, [api]);

  const loaded = saved !== null;
  const editable = isLocal && loaded && !busy;

  const edit = (patch: Partial<Draft>) => {
    setDraft((d) => ({ ...d, ...patch }));
    setResult(null);
  };

  const transportDirty =
    saved !== null &&
    (draft.httpEnabled !== saved.httpEnabled ||
      draft.host !== saved.host ||
      draft.port !== saved.port ||
      password !== "");
  const dirty = saved !== null && (transportDirty || draft.workspacesDir !== saved.workspacesDir);

  // Client-side mirrors of what the daemon would reject, so the save bar can
  // say why instead of round-tripping for a 400.
  const portError = draft.httpEnabled && draft.port.trim() !== "" && !validPort(draft.port.trim());
  const passwordTooShort = password !== "" && password.length < 8;
  const passwordMissing = draft.httpEnabled && !passwordSet && password === "";
  const hostMissing = draft.httpEnabled && !draft.host.trim();
  const blocker = !draft.workspacesDir.trim()
    ? "Set a workspaces directory."
    : hostMissing
      ? "Enter a host for remote access."
      : portError
        ? "Enter a port between 1 and 65535."
        : passwordTooShort
          ? "The password needs at least 8 characters."
          : passwordMissing
            ? "Set a password to turn on remote access."
            : null;

  const discard = () => {
    if (saved) setDraft(saved);
    setPassword("");
    setResult(null);
  };

  const save = async () => {
    setBusy(true);
    setResult(null);
    try {
      const next = await api.updateDaemonConfig({
        workspacesDir: draft.workspacesDir,
        // Partial patch: the daemon merges onto its existing http config, so
        // unmanaged fields (username, fsRoot, passwordHash) are preserved.
        transports: {
          http: {
            enabled: draft.httpEnabled,
            host: draft.host,
            port: Number(draft.port) || DEFAULT_HTTP_PORT,
            ...(password ? { password } : {})
          } as DaemonConfig["transports"]["http"]
        }
      });
      // Adopt what the daemon actually stored (normalised port, etc.) so the
      // form is clean against it.
      const stored = draftFrom(next);
      setSaved(stored);
      setDraft(stored);
      setPasswordSet(passwordSetIn(next));
      setPassword("");
      setResult({
        tone: "ok",
        title: "Saved",
        // The daemon hot-restarts its HTTP listener on every save.
        detail: transportDirty ? "Remote access restarted with the new settings." : undefined
      });
    } catch (err) {
      setResult({
        tone: "danger",
        title: "Could not save",
        detail: errorText(err, "The server did not answer.")
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <SettingsPage title="Server" description="Where workspaces live, and how other devices reach this server.">
      {loadFailed && <Notice tone="danger">Could not read the server's settings.</Notice>}

      {!loaded ? (
        !loadFailed && (
          <SettingsSection title="Remote access">
            <RowsSkeleton rows={3} label="Loading server settings" />
          </SettingsSection>
        )
      ) : !isLocal ? (
        // Over HTTP the daemon refuses changes, so there is nothing to fill in: just the facts.
        <SettingsSection
          title="Storage and remote access"
          description="Change these in the desktop app on the server itself, or in its daemon.json."
        >
          <InfoRow label="Workspaces directory" mono value={saved.workspacesDir} />
          <InfoRow
            label="Remote access"
            value={
              saved.httpEnabled ? (
                <>
                  On, at{" "}
                  <span className="font-mono text-xs">
                    {saved.host}:{saved.port}
                  </span>
                </>
              ) : (
                "Off"
              )
            }
          />
          <InfoRow label="Password" value={passwordSet ? "Set" : "Not set"} />
        </SettingsSection>
      ) : (
        <>
          <SettingsSection title="Storage" scope="server">
            <SettingRow
              stacked
              label="Workspaces directory"
              htmlFor="server-workspaces-dir"
              description={
                <>
                  Existing workspaces are not moved. <code className="font-mono text-neutral-300">$userhome</code> and{" "}
                  <code className="font-mono text-neutral-300">$appdir</code> work here.
                </>
              }
            >
              <Input
                id="server-workspaces-dir"
                className="font-mono text-xs"
                spellCheck={false}
                autoComplete="off"
                value={draft.workspacesDir}
                disabled={!editable}
                onChange={(e) => edit({ workspacesDir: e.target.value })}
              />
            </SettingRow>
          </SettingsSection>

          <SettingsSection title="Remote access" scope="server">
            <ToggleRow
              label="External HTTP access"
              description="Serves the web app and other devices, behind a password."
              checked={draft.httpEnabled}
              disabled={!editable}
              onChange={(httpEnabled) => {
                edit({ httpEnabled });
                // The password field hides with the rest; don't send what can't be seen.
                if (!httpEnabled) setPassword("");
              }}
            >
              {saved.httpEnabled && draft.httpEnabled && (
                <Badge tone="ok">
                  {saved.host}:{saved.port}
                </Badge>
              )}
            </ToggleRow>

            {draft.httpEnabled && (
              <>
                <div className="grid gap-3 px-4 py-3.5 sm:grid-cols-[minmax(0,1fr)_8rem]">
                  <FormField
                    label="Host"
                    htmlFor="server-http-host"
                    hint={
                      <>
                        <code className="font-mono text-neutral-300">127.0.0.1</code> behind a reverse proxy,{" "}
                        <code className="font-mono text-neutral-300">0.0.0.0</code> for every interface.
                      </>
                    }
                  >
                    <Input
                      id="server-http-host"
                      className="font-mono text-xs"
                      spellCheck={false}
                      autoComplete="off"
                      value={draft.host}
                      placeholder={DEFAULT_HTTP_HOST}
                      disabled={!editable}
                      onChange={(e) => edit({ host: e.target.value })}
                    />
                  </FormField>
                  <FormField label="Port" htmlFor="server-http-port">
                    <Input
                      id="server-http-port"
                      className={cn("font-mono text-xs tabular-nums", portError && "border-danger")}
                      inputMode="numeric"
                      autoComplete="off"
                      aria-invalid={portError || undefined}
                      value={draft.port}
                      placeholder={String(DEFAULT_HTTP_PORT)}
                      disabled={!editable}
                      onChange={(e) => edit({ port: e.target.value })}
                    />
                  </FormField>
                </div>

                <SettingRow
                  stacked
                  htmlFor="server-http-password"
                  label="Password"
                  description={
                    passwordSet
                      ? "Leave blank to keep the current one. A new password signs every device out."
                      : "Needed to turn on remote access. At least 8 characters."
                  }
                >
                  <Input
                    id="server-http-password"
                    type="password"
                    // Never let the browser fill a saved login in here: that would
                    // silently mark the form dirty with someone else's password.
                    autoComplete="new-password"
                    data-1p-ignore=""
                    data-lpignore="true"
                    className={cn(passwordTooShort && "border-danger")}
                    aria-invalid={passwordTooShort || undefined}
                    placeholder={passwordSet ? "••••••••" : "New password"}
                    value={password}
                    disabled={!editable}
                    onChange={(e) => {
                      setPassword(e.target.value);
                      setResult(null);
                    }}
                  />
                </SettingRow>
              </>
            )}
          </SettingsSection>
        </>
      )}

      {/* Tailscale's https://….ts.net address for the remote transport, and shared dev-server previews. */}
      <TailnetSettings />

      {isLocal && (dirty || result) && (
        // Sticky measures from inside the scroller's padding, which only the desktop pane has.
        <div className="sticky bottom-3 z-10 md:-bottom-3 animate-rise motion-reduce:animate-none">
          {dirty ? (
            <div
              role="region"
              aria-label="Unsaved changes"
              className="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-neutral-700 bg-neutral-900 px-4 py-2.5 shadow-lg"
            >
              <div className="min-w-0 flex-1">
                <p className="text-ui font-medium text-neutral-100">Unsaved changes</p>
                {blocker ? (
                  <p className="text-xs text-warn">{blocker}</p>
                ) : result?.tone === "danger" ? (
                  <p role="alert" className="text-xs text-danger">
                    {result.title}: {result.detail}
                  </p>
                ) : (
                  transportDirty && <p className="text-xs text-neutral-400">{draft.httpEnabled ? "Saving reconnects remote devices." : "Saving disconnects remote devices."}</p>
                )}
              </div>
              <div className="ml-auto flex items-center gap-2">
                <Button size="sm" variant="ghost" disabled={busy} onClick={discard}>
                  Discard
                </Button>
                <Button size="sm" disabled={busy || blocker !== null} onClick={() => void save()}>
                  {busy && <Loader2 size={13} className="animate-spin" />}
                  {busy ? "Saving…" : "Save changes"}
                </Button>
              </div>
            </div>
          ) : (
            result && (
              <div role="status" className="rounded-lg bg-neutral-950 shadow-lg">
                <Notice
                  tone={result.tone}
                  title={result.title}
                  action={
                    <button
                      type="button"
                      aria-label="Dismiss"
                      onClick={() => setResult(null)}
                      className="rounded p-1 text-neutral-400 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:p-2.5"
                    >
                      <X size={13} />
                    </button>
                  }
                >
                  {result.detail && <p>{result.detail}</p>}
                </Notice>
              </div>
            )
          )}
        </div>
      )}
    </SettingsPage>
  );
};
