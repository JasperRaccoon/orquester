import React, { useEffect, useRef, useState } from "react";
import { Check, Copy } from "lucide-react";
import type { SystemPortsResponse } from "@orquester/api";
import { copyText } from "../../lib/clipboard";
import { SessionChip } from "./SessionChip";

/**
 * TCP sockets the daemon's processes are listening on.
 *
 * Deliberately NOT rendered as `http://host:port` links: on the VPS deployment
 * everything but 443 is firewalled, so such a link is a dead end that looks like
 * a feature. The address is offered for copying instead — the user knows whether
 * they have an SSH tunnel or a reverse proxy in front of it.
 */
export const PortsTable: React.FC<{ snapshot: SystemPortsResponse }> = ({ snapshot }) => {
  const [copied, setCopied] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(
    () => () => {
      if (timer.current) {
        clearTimeout(timer.current);
      }
    },
    []
  );

  const copy = (key: string, value: string) => {
    void copyText(value);
    setCopied(key);
    if (timer.current) {
      clearTimeout(timer.current);
    }
    timer.current = setTimeout(() => setCopied(null), 1500);
  };

  if (snapshot.ports.length === 0) {
    return (
      <p className="rounded-xl border border-dashed border-neutral-800 px-3 py-6 text-center text-xs text-neutral-500">
        Nothing in this daemon&rsquo;s process tree is listening on a TCP port.
      </p>
    );
  }

  return (
    <div className="overflow-x-auto rounded-xl border border-neutral-800 bg-neutral-900/40">
      {/* On a phone the address folds under the port and the session under the process, so the
          table fits without scrolling sideways. */}
      <table className="w-full text-left sm:min-w-[30rem]">
        <thead>
          <tr className="border-b border-neutral-800 bg-neutral-900/60 text-[10px] font-medium uppercase tracking-wider text-neutral-500">
            <th className="px-2 py-1.5 font-medium">Port</th>
            <th className="hidden px-2 py-1.5 font-medium sm:table-cell">Address</th>
            {/* Takes the slack on a phone, so the process name gets the room the port doesn't need. */}
            <th className="w-full px-2 py-1.5 font-medium sm:w-auto">Process</th>
            <th className="hidden px-2 py-1.5 font-medium sm:table-cell">Session</th>
            <th className="px-2 py-1.5">
              <span className="sr-only">Copy</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {snapshot.ports.map((entry) => {
            const key = `${entry.address}:${entry.port}:${entry.pid}`;
            const target = `${entry.address}:${entry.port}`;
            const done = copied === key;
            return (
              <tr key={key} className="border-b border-neutral-800/60 transition-colors last:border-b-0 hover:bg-neutral-800/40">
                <td className="whitespace-nowrap px-2 py-1.5 align-top text-xs tabular-nums text-neutral-100 coarse:py-2.5">
                  {entry.port}
                  <span className="block text-[11px] text-neutral-500 [overflow-wrap:anywhere] sm:hidden">{entry.address}</span>
                </td>
                <td className="hidden px-2 py-1.5 text-xs tabular-nums text-neutral-400 [overflow-wrap:anywhere] sm:table-cell">
                  {entry.address}
                </td>
                <td className="max-w-0 px-2 py-1.5 align-top text-xs text-neutral-300 coarse:py-2.5 sm:max-w-[12rem]">
                  <span className="block truncate" title={`${entry.processName} · PID ${entry.pid}`}>
                    {entry.processName} <span className="tabular-nums text-neutral-600">· {entry.pid}</span>
                  </span>
                  {entry.sessionId ? (
                    <span className="mt-1 flex min-w-0 sm:hidden">
                      <SessionChip sessionId={entry.sessionId} className="max-w-full" />
                    </span>
                  ) : null}
                </td>
                <td className="hidden px-2 py-1.5 sm:table-cell">
                  {entry.sessionId ? <SessionChip sessionId={entry.sessionId} /> : null}
                </td>
                <td className="w-0 px-1 py-1 text-right align-top sm:align-middle">
                  <button
                    type="button"
                    onClick={() => copy(key, target)}
                    aria-label={`Copy ${target}`}
                    title={done ? "Copied" : `Copy ${target}`}
                    className="rounded p-1.5 text-neutral-500 transition-colors hover:bg-neutral-800 hover:text-neutral-200 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:p-2.5"
                  >
                    {done ? <Check size={12} className="text-ok" /> : <Copy size={12} />}
                  </button>
                  <span aria-live="polite" className="sr-only">
                    {done ? `Copied ${target}` : ""}
                  </span>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
};
