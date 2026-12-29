import React, { useState } from "react";
import { Check, ChevronsUpDown, Plus, Trash2 } from "lucide-react";
import { cn } from "../../lib/cn";
import {
  AdaptiveMenu,
  Button,
  ConfirmDialog,
  DropdownContext,
  DropdownItem,
  DropdownLabel,
  DropdownSeparator,
  Input
} from "../ui";
import { SystemStatusChip } from "../system";
import { useIsDesktop } from "../../hooks/use-media-query";
import { useAppStore } from "../../store/app";
import type { ConnectionStatus } from "../../types";

const STATUS_COLOR: Record<ConnectionStatus, string> = {
  connected: "bg-ok",
  connecting: "bg-warn animate-pulse motion-reduce:animate-none",
  disconnected: "bg-neutral-600",
  error: "bg-danger-500"
};

/** Said beside the name whenever the dot alone would be a riddle. */
const STATUS_TEXT: Record<ConnectionStatus, string | null> = {
  connected: null,
  connecting: "Connecting…",
  disconnected: "Offline",
  error: "No connection"
};

/**
 * Per-row remove affordance. Closes the menu before arming the confirm dialog:
 * the dialog is a Modal (z-[100]) and would otherwise render *under* the mobile
 * bottom sheet (z-[110]), and it lives outside the menu subtree so it survives
 * the close.
 */
const RemoveServerButton: React.FC<{ onRequest: () => void }> = ({ onRequest }) => {
  const { close } = React.useContext(DropdownContext);
  return (
    <button
      type="button"
      aria-label="Remove server"
      // 32px hit box (40px on touch) with a gap from the row, so a thumb can't
      // catch the adjacent "switch server" item. Revealed on hover only where
      // a pointer can hover (and on keyboard focus); always visible on touch,
      // a landscape phone's desktop dropdown included.
      className={cn(
        "mx-1 flex h-8 w-8 shrink-0 items-center justify-center rounded text-neutral-500 transition-colors",
        "can-hover:hover:bg-neutral-800 can-hover:hover:text-danger focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10 coarse:w-10",
        "md:can-hover:opacity-0 md:can-hover:group-hover:opacity-100 md:can-hover:group-focus-within:opacity-100"
      )}
      onClick={() => {
        close();
        onRequest();
      }}
    >
      <Trash2 size={14} />
    </button>
  );
};

/**
 * Sidebar footer: shows the active daemon and switches/manages servers, with
 * the host CPU/memory chip on the right.
 */
export const ServerSwitcher: React.FC = () => {
  const connections = useAppStore((s) => s.connections);
  const activeId = useAppStore((s) => s.activeConnectionId);
  const homeId = useAppStore((s) => s.homeConnectionId);
  const status = useAppStore((s) => s.connectionStatus);
  const select = useAppStore((s) => s.selectConnection);
  const removeRemote = useAppStore((s) => s.removeRemote);
  const addRemote = useAppStore((s) => s.addRemote);

  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [pendingRemove, setPendingRemove] = useState<{ id: string; name: string } | null>(null);

  const active = connections.find((c) => c.id === activeId);
  const isDesktop = useIsDesktop();

  // No credential is collected here: a protected server prompts via AuthModal on
  // first connect, which derives the hash + builds the bearer client-side (the
  // raw password never leaves the client nor lands in remotes.json).
  const submit = async () => {
    if (!url.trim()) {
      return;
    }
    const id = await addRemote({ name, baseUrl: url });
    if (id === null) {
      return;
    }
    setAdding(false);
    setName("");
    setUrl("");
    void select(id);
  };

  const statusText = STATUS_TEXT[status];
  const trigger = (
    <span className="flex h-8 w-full min-w-0 items-center gap-2.5 rounded-md pl-2 pr-1 text-left text-neutral-200 transition-colors duration-150 can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-50 active:bg-neutral-800/60 coarse:h-11">
      <span className="flex w-4 shrink-0 justify-center">
        <span className={cn("h-2 w-2 rounded-full transition-colors duration-200", STATUS_COLOR[status])} />
      </span>
      {/* The name first: what does not fit beside it wraps out of the line. */}
      <span className="flex h-5 min-w-0 flex-1 flex-wrap items-center gap-x-1.5 overflow-hidden">
        <span className="max-w-full truncate text-ui font-medium" title={active?.name ?? "No server"}>
          {active?.name ?? "No server"}
        </span>
        {statusText && (
          <span className={cn("shrink-0 text-xs leading-5", status === "error" ? "text-danger" : "text-neutral-500")}>{statusText}</span>
        )}
        <span aria-hidden className="flex h-5 shrink-0 items-center text-neutral-500">
          <ChevronsUpDown size={13} />
        </span>
      </span>
    </span>
  );

  return (
    <div className="flex shrink-0 items-center gap-1 p-2 short:py-1">
      <div className="min-w-0 flex-1">
        <AdaptiveMenu trigger={trigger} width="w-64" title="Servers" triggerClassName="w-full">
          {/* The phone's bottom sheet already carries the "Servers" title. */}
          {isDesktop && <DropdownLabel>Servers</DropdownLabel>}
          {connections.map((connection) => (
            <div key={connection.id} className="group flex items-center">
              <DropdownItem
                className="flex-1"
                icon={
                  connection.id === activeId ? (
                    <Check size={14} />
                  ) : (
                    <span className={cn("h-2 w-2 rounded-full", STATUS_COLOR[connection.status])} />
                  )
                }
                onClick={() => void select(connection.id)}
              >
                <span className="block truncate" title={connection.name}>
                  {connection.name}
                </span>
              </DropdownItem>
              {connection.kind === "remote" && connection.id !== homeId && (
                <RemoveServerButton
                  onRequest={() => setPendingRemove({ id: connection.id, name: connection.name })}
                />
              )}
            </div>
          ))}

          <DropdownSeparator />

          {adding ? (
            <form
              className="space-y-1.5 p-1.5"
              onClick={(e) => e.stopPropagation()}
              onSubmit={(e) => {
                e.preventDefault();
                void submit();
              }}
            >
              <Input
                aria-label="Server name"
                placeholder="Name"
                autoFocus
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
              <Input
                aria-label="Server URL"
                inputMode="url"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                placeholder="https://host:47831"
                value={url}
                onChange={(e) => setUrl(e.target.value)}
              />
              <div className="flex gap-1.5">
                <Button type="submit" size="sm" className="flex-1" disabled={!url.trim()}>
                  Add
                </Button>
                <Button type="button" size="sm" variant="outline" onClick={() => setAdding(false)}>
                  Cancel
                </Button>
              </div>
            </form>
          ) : (
            <DropdownItem icon={<Plus size={14} />} keepOpen onClick={() => setAdding(true)}>
              Add server…
            </DropdownItem>
          )}
        </AdaptiveMenu>
      </div>

      <SystemStatusChip />

      <ConfirmDialog
        open={pendingRemove !== null}
        title="Remove server"
        confirmLabel="Remove"
        message={
          <>
            Remove{" "}
            <span className="font-medium text-neutral-200">{pendingRemove?.name || "this server"}</span>{" "}
            from this client? Nothing on the server itself is touched — you can add it back with its URL.
          </>
        }
        onCancel={() => setPendingRemove(null)}
        onConfirm={() => {
          const target = pendingRemove;
          setPendingRemove(null);
          if (target) {
            void removeRemote(target.id);
          }
        }}
      />
    </div>
  );
};
