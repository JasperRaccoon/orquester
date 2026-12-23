import React from "react";
import { MessageSquareOff } from "lucide-react";

import { EmptyState } from "../main/EmptyState";
import { Button } from "../ui";

/**
 * The tab of a chat the agent host does not hold — its stream answered
 * `THREAD_NOT_FOUND` (a fork whose create never landed, a thread deleted
 * there): said plainly, with the way out (close the tab) and a way back in
 * (try again: a fork the daemon confirmed since connects normally). The
 * stream does not reconnect on its own meanwhile.
 *
 * It covers the chat it replaces, so focus that was in that chat (the
 * composer, the timeline) or nowhere moves to its way out; focus elsewhere in
 * the app — another pane — is left where it is.
 */
export function ThreadGoneNotice({ onClose, onRetry }: { onClose: () => void; onRetry: () => void }) {
  const rootRef = React.useRef<HTMLDivElement>(null);
  const closeRef = React.useRef<HTMLButtonElement>(null);
  React.useEffect(() => {
    const chat = rootRef.current?.parentElement;
    const active = document.activeElement;
    if (active === null || active === document.body || chat?.contains(active)) {
      closeRef.current?.focus();
    }
  }, []);
  return (
    <div
      ref={rootRef}
      role="alert"
      className="absolute inset-0 z-30 bg-neutral-950"
    >
      <EmptyState
        icon={<MessageSquareOff aria-hidden size={24} strokeWidth={1.6} />}
        title="This chat no longer exists"
        description="The agent host has no conversation for this tab, so there is nothing to show or send to."
        action={
          <>
            <Button ref={closeRef} onClick={onClose}>
              Close tab
            </Button>
            <Button variant="ghost" onClick={onRetry}>
              Try again
            </Button>
          </>
        }
      />
    </div>
  );
}
