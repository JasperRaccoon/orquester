import React, { useEffect, useRef, useState } from "react";
import { Check, Copy, Plug } from "lucide-react";
import type { SystemPortsResponse } from "@orquester/api";
import { copyText } from "../../lib/clipboard";
import { cn } from "../../lib/cn";
import { EmptyState } from "../settings/primitives";
import { IconButton } from "../ui";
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

  const copy = async (key: string, value: string) => {
    if (!(await copyText(value))) return;
    setCopied(key);
    if (timer.current) {
      clearTimeout(timer.current);
    }
    timer.current = setTimeout(() => setCopied(null), 1500);
  };

  if (snapshot.ports.length === 0) {
    return (
      <EmptyState
        icon={<Plug size={20} />}
        title="No listening ports"
        description="A port shows here as soon as something Orquester started listens on it."
      />
    );
  }

  return (
    <div className="-mx-2 overflow-x-auto">
      {/* On a phone the address folds under the port and the session under the process, so the
          table fits without scrolling sideways. */}
      <table className="w-full text-left sm:min-w-[30rem]">
        <thead>
          <tr className="border-b border-neutral-800 text-xs text-neutral-500">
            <th className="px-2 py-1.5 font-normal">Port</th>
            <th className="hidden px-2 py-1.5 font-normal sm:table-cell">Address</th>
            {/* Takes the slack on a phone, so the process name gets the room the port doesn't need. */}
            <th className="w-full px-2 py-1.5 font-normal sm:w-auto">Process</th>
            <th className="hidden px-2 py-1.5 font-normal sm:table-cell">Session</th>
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
              <tr key={key} className="align-middle max-sm:align-top border-b border-neutral-800/60 transition-colors last:border-b-0 can-hover:hover:bg-neutral-900">
                <td className="whitespace-nowrap px-2 py-1.5 text-ui font-medium tabular-nums text-neutral-100 coarse:py-2.5">
                  {entry.port}
                  <span className="block text-xs font-normal text-neutral-500 [overflow-wrap:anywhere] sm:hidden">{entry.address}</span>
                </td>
                <td className="hidden px-2 py-1.5 text-xs tabular-nums text-neutral-400 [overflow-wrap:anywhere] sm:table-cell">
                  {entry.address}
                </td>
                <td className="max-w-0 px-2 py-1.5 text-xs text-neutral-300 coarse:py-2.5 sm:max-w-[12rem]">
                  <span className="block truncate" title={`${entry.processName} · PID ${entry.pid}`}>
                    {entry.processName} <span className="tabular-nums text-neutral-500">· {entry.pid}</span>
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
                <td className="w-0 px-1 py-1 text-right">
                  <IconButton label={`Copy ${target}`} title={done ? "Copied" : `Copy ${target}`} onClick={() => void copy(key, target)}>
                    <span key={String(done)} className={cn("inline-flex", done && "animate-pop-in motion-reduce:animate-none")}>
                      {done ? <Check size={13} className="text-ok" /> : <Copy size={13} />}
                    </span>
                  </IconButton>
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
