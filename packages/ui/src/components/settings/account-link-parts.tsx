import React from "react";
import { ExternalLink } from "lucide-react";
import { ApiError } from "../../lib/api-client";

/** The pieces the account sign-in links (device code, Claude) share. */

export const formatStamp = (iso: string | null): string => {
  if (!iso) return "unknown";
  const t = Date.parse(iso);
  return Number.isNaN(t) ? iso : new Date(t).toLocaleString();
};

/** A failed request's message; a daemon refusal (409, 400, 502) carries its own reason. */
export const linkErrorMessage = (e: unknown): string =>
  e instanceof ApiError ? (e.serverMessage ?? e.message) : e instanceof Error ? e.message : String(e);

/** One numbered step of a sign-in. */
export const LinkStep: React.FC<{ title: string; children: React.ReactNode }> = ({ title, children }) => (
  <li className="min-w-0 space-y-2 rounded-lg bg-neutral-800/40 p-3">
    <p className="text-xs font-medium text-neutral-300">{title}</p>
    {children}
  </li>
);

/** The sign-in page to open, in a new tab. */
export const LinkOpenUrl: React.FC<{ url: string }> = ({ url }) => (
  <a
    href={url}
    target="_blank"
    rel="noreferrer"
    className="inline-flex max-w-full items-center gap-1.5 rounded text-ui font-medium text-accent underline-offset-2 hover:underline focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
  >
    <ExternalLink size={13} className="shrink-0" />
    <span className="truncate">{url}</span>
  </a>
);
