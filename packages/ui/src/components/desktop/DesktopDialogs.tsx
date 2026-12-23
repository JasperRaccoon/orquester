import React, { useCallback, useEffect, useState } from "react";
import { ArrowLeft, Loader2, RefreshCw } from "lucide-react";
import type { DesktopAppSummary, DesktopSummary, DesktopVideoBackend } from "@orquester/api";
import type { ApiClient } from "../../lib/api-client";
import type { DesktopAudioState } from "../../lib/desktop-audio";
import type { DesktopPrefs } from "../../lib/desktop-prefs";
import { cn } from "../../lib/cn";
import { ActivityPulse } from "../ui/activity-pulse";
import { Button } from "../ui/button";
import { IconButton } from "../ui/icon-button";
import { Modal, ModalCloseButton } from "../ui/modal";
import { Skeleton } from "../ui/skeleton";

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

const AppLog: React.FC<{ api: ApiClient; desktopId: string; app: DesktopAppSummary; onBack: () => void }> = ({
  api,
  desktopId,
  app,
  onBack
}) => {
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);

  useEffect(() => {
    const ctrl = new AbortController();
    setError(null);
    api.desktopAppLog(desktopId, app.id, ctrl.signal).then(
      (log) => setText(log),
      (err: unknown) => {
        if (!ctrl.signal.aborted) setError(errorText(err));
      }
    );
    return () => ctrl.abort();
  }, [api, desktopId, app.id, nonce]);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2">
      <div className="flex items-center gap-1">
        <IconButton label="Back to the apps" onClick={onBack} className="-ml-1.5">
          <ArrowLeft size={16} />
        </IconButton>
        <span className="min-w-0 flex-1 truncate font-mono text-xs text-neutral-300" title={app.command}>
          {app.command}
        </span>
        <IconButton label="Refresh the log" onClick={() => setNonce((n) => n + 1)} className="-mr-1.5">
          <RefreshCw size={15} />
        </IconButton>
      </div>
      {error && <p className="text-xs text-danger">{error}</p>}
      <pre
        aria-busy={text === null && !error}
        className="min-h-[14rem] flex-1 select-text overflow-auto whitespace-pre-wrap rounded-lg bg-neutral-950 p-3 font-mono text-xs text-neutral-300 [overflow-wrap:anywhere]"
      >
        {text === null && !error ? (
          <span className="flex animate-pulse flex-col gap-2 motion-reduce:animate-none">
            <Skeleton className="w-2/3" />
            <Skeleton className="w-1/2" />
            <Skeleton className="w-3/5" />
          </span>
        ) : (
          text || <span className="text-neutral-500">The app has written nothing yet.</span>
        )}
      </pre>
      <p className="text-micro text-neutral-500">The last 64 KiB of its output.</p>
    </div>
  );
};

const appState = (app: DesktopAppSummary): string =>
  app.status === "running"
    ? "Running"
    : app.status === "starting"
      ? "Starting"
      : app.exitCode === null || app.exitCode === 0
        ? "Closed"
        : `Exited with code ${app.exitCode}`;

const DialogTitle: React.FC<{ title: string; onClose: () => void }> = ({ title, onClose }) => (
  <div className="flex shrink-0 items-center justify-between gap-3 px-4 pb-1 pt-3">
    <h2 className="min-w-0 truncate text-sm font-medium text-neutral-100" title={title}>
      {title}
    </h2>
    <ModalCloseButton onClose={onClose} />
  </div>
);

/** ⋯ → Apps: every app launched into this desktop, with Stop / Force quit / Relaunch / View log. */
export const DesktopAppsDialog: React.FC<{
  open: boolean;
  onClose: () => void;
  api: ApiClient | null;
  desktop: DesktopSummary;
}> = ({ open, onClose, api, desktop }) => {
  const [logAppId, setLogAppId] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) {
      setLogAppId(null);
      setError(null);
    }
  }, [open]);

  const run = useCallback(async (key: string, fn: () => Promise<unknown>) => {
    setBusy(key);
    setError(null);
    try {
      await fn();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  }, []);

  const logApp = logAppId ? desktop.apps.find((a) => a.id === logAppId) : undefined;
  const apps = [...desktop.apps].sort((a, b) => b.startedAt.localeCompare(a.startedAt));

  return (
    <Modal open={open} onClose={onClose} className="max-w-xl flex-col">
      <DialogTitle title={`Apps in ${desktop.title}`} onClose={onClose} />
      <div className="flex min-h-0 flex-1 flex-col overflow-y-auto px-4 pb-4 pt-1">
        {error && <p className="pb-2 text-xs text-danger">{error}</p>}
        {api && logApp ? (
          <AppLog api={api} desktopId={desktop.id} app={logApp} onBack={() => setLogAppId(null)} />
        ) : apps.length === 0 ? (
          <p className="py-2 text-ui text-neutral-400">Nothing has run here yet. Use + in the toolbar to launch an app.</p>
        ) : (
          <ul className="divide-y divide-neutral-800/70">
            {apps.map((app) => {
              const live = app.status !== "exited";
              const failed = !live && app.exitCode !== null && app.exitCode !== 0;
              return (
                <li key={app.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2.5">
                  <div className="min-w-[12rem] flex-1">
                    <p className={cn("truncate font-mono text-xs", live ? "text-neutral-100" : "text-neutral-400")} title={app.command}>
                      {app.command}
                    </p>
                    <p className="mt-0.5 flex min-w-0 items-center gap-1.5 text-xs text-neutral-500">
                      {live && <ActivityPulse size={9} />}
                      <span className={cn("shrink-0", failed && "text-danger")}>{appState(app)}</span>
                      <span aria-hidden>·</span>
                      <span className="min-w-0 truncate" title={app.cwd}>
                        {app.cwd}
                      </span>
                    </p>
                  </div>
                  <div className="-mr-2.5 flex shrink-0 items-center max-sm:-ml-3.5">
                    <Button size="sm" variant="ghost" disabled={!api} onClick={() => setLogAppId(app.id)}>
                      View log
                    </Button>
                    {live ? (
                      <>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={!api || busy !== null}
                          onClick={() => void run(`stop:${app.id}`, () => api!.stopDesktopApp(desktop.id, app.id, false))}
                        >
                          {busy === `stop:${app.id}` && <Loader2 size={13} className="animate-spin motion-reduce:animate-none" />}
                          Stop
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          title="Close it without letting it save"
                          disabled={!api || busy !== null}
                          onClick={() => void run(`kill:${app.id}`, () => api!.stopDesktopApp(desktop.id, app.id, true))}
                          className="text-danger can-hover:hover:text-danger"
                        >
                          {busy === `kill:${app.id}` && <Loader2 size={13} className="animate-spin motion-reduce:animate-none" />}
                          Force quit
                        </Button>
                      </>
                    ) : (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={!api || busy !== null || desktop.status !== "running"}
                        onClick={() =>
                          void run(`relaunch:${app.id}`, () =>
                            api!.launchDesktopApp(desktop.id, { command: app.command, cwd: app.cwd, env: app.env })
                          )
                        }
                      >
                        {busy === `relaunch:${app.id}` && <Loader2 size={13} className="animate-spin motion-reduce:animate-none" />}
                        Relaunch
                      </Button>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </Modal>
  );
};

export interface DesktopConnectionInfo {
  state: string;
  rttMs: number | null;
  qualityLevel: number;
  desktopName: string | null;
  /** The current connection attempt's video backend (null before the first). */
  backend: DesktopVideoBackend | null;
  /** Why a voxl desktop is shown over RFB instead (one line), if it is. */
  fallback: string | null;
}

/** ⋯ → Info: display, size, connection, video quality and audio jitter-buffer stats. */
export const DesktopInfoDialog: React.FC<{
  open: boolean;
  onClose: () => void;
  desktop: DesktopSummary;
  prefs: DesktopPrefs;
  audio: DesktopAudioState;
  connection: DesktopConnectionInfo;
}> = ({ open, onClose, desktop, prefs, audio, connection }) => {
  const cap = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);
  type Rows = [label: string, value: string][];
  const display: Rows = [
    ["Status", cap(desktop.status)],
    ["Size", `${desktop.size.width} × ${desktop.size.height}`],
    [
      "View",
      prefs.view === "fit"
        ? "Fit to tab"
        : `Fixed ${prefs.fixedSize?.width ?? "?"} × ${prefs.fixedSize?.height ?? "?"}, ${prefs.fixedMode === "pan" ? "actual size" : "scaled"}`
    ],
    ["Display", desktop.display === null ? "None yet" : `:${desktop.display}`],
    ...((connection.desktopName ? [["Name", connection.desktopName]] : []) as Rows),
    ["Render threads", String(desktop.renderThreads)]
  ];
  const picture: Rows = [
    ["Connection", connection.state === "idle" ? "Not connected" : cap(connection.state)],
    ...((connection.rttMs === null ? [] : [["Round trip", `${Math.round(connection.rttMs)} ms`]]) as Rows),
    ["Video", connection.backend === "voxl" ? "Fast (H.264)" : connection.backend === "rfb" ? "Compatible (VNC)" : "Not connected"],
    ...((connection.backend !== "voxl" ? [["Quality", `${connection.qualityLevel} of 9`]] : []) as Rows)
  ];
  const sound: Rows = [
    ["Playing", !audio.unlocked ? "Not turned on in this browser" : prefs.muted ? "Muted" : `At ${Math.round(prefs.volume * 100)}%`],
    ["Desktop audio", cap(desktop.audio)],
    ["Stream", audio.serverState ? `${cap(audio.serverState.audio)}${audio.serverState.reason ? `: ${audio.serverState.reason}` : ""}` : "Not connected"],
    ["Decoder", audio.decoder === "none" ? "None" : audio.decoder],
    ...((audio.stats
      ? [
          ["Buffer", `${Math.round(audio.stats.depthMs)} ms (target ${Math.round(audio.stats.targetMs)} ms)`],
          ["Underruns, drops", `${audio.stats.underruns}, ${audio.stats.drops}`]
        ]
      : []) as Rows)
  ];
  const groups: { title: string; rows: Rows; note?: string | null; error?: string | null }[] = [
    { title: "Display", rows: display, error: desktop.error },
    { title: "Picture", rows: picture, note: connection.fallback },
    { title: "Sound", rows: sound, error: audio.error }
  ];

  return (
    <Modal open={open} onClose={onClose} className="max-w-md flex-col">
      <DialogTitle title={desktop.title} onClose={onClose} />
      <div className="space-y-5 overflow-y-auto px-4 pb-5 pt-2">
        {groups.map((group) => (
          <section key={group.title}>
            <h3 className="mb-1.5 text-xs font-medium text-neutral-400">{group.title}</h3>
            <dl className="grid grid-cols-[8.5rem_1fr] gap-x-3 gap-y-1.5 text-ui max-sm:grid-cols-[7rem_1fr]">
              {group.rows.map(([label, value]) => (
                <React.Fragment key={label}>
                  <dt className="text-neutral-500">{label}</dt>
                  <dd className="min-w-0 tabular-nums text-neutral-200 [overflow-wrap:anywhere]">{value}</dd>
                </React.Fragment>
              ))}
            </dl>
            {group.note && <p className="mt-1.5 text-xs text-neutral-400 [overflow-wrap:anywhere]">{group.note}</p>}
            {group.error && <p className="mt-1.5 text-xs text-danger [overflow-wrap:anywhere]">{group.error}</p>}
          </section>
        ))}
      </div>
    </Modal>
  );
};
