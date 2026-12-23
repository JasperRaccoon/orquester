import React, { useEffect, useState } from "react";
import { Check, Copy } from "lucide-react";

import { copyText } from "../../../lib/clipboard";
import { ActivityPulse, Button } from "../../ui";
import { Badge, type Tone } from "../../settings/primitives";

/** A machine's or provider's state. "info" is something under way, so it moves and wears the accent. */
export const StateBadge: React.FC<{ tone: Tone; title?: string | null; icon?: React.ReactNode; children: React.ReactNode }> = ({
  tone,
  title,
  icon,
  children
}) => (
  <Badge
    tone={tone === "info" ? "accent" : tone}
    title={title ?? undefined}
    icon={tone === "info" ? <ActivityPulse active size={8} /> : icon}
  >
    {children}
  </Badge>
);

/** Text to copy: a pairing command, the tailnet policy, shell commands. */
export const CopyBlock: React.FC<{ label: string; ariaLabel: string; text: string }> = ({ label, ariaLabel, text }) => {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1500);
    return () => clearTimeout(timer);
  }, [copied]);
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between gap-2">
        <span className="min-w-0 text-xs font-medium text-neutral-300">{label}</span>
        <Button size="sm" variant="ghost" aria-label={ariaLabel} onClick={() => void copyText(text).then((ok) => setCopied(ok))}>
          {copied ? <Check size={12} className="text-ok" /> : <Copy size={12} />} {copied ? "Copied" : "Copy"}
        </Button>
      </div>
      <pre className="max-h-48 select-text overflow-auto overscroll-contain rounded-md bg-neutral-900 px-3 py-2.5 font-mono text-xs text-neutral-200">
        <code>{text}</code>
      </pre>
    </div>
  );
};
