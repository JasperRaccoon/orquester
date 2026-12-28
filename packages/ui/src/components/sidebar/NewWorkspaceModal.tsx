import React, { useState } from "react";
import { Check, Github, Loader2, Plus } from "lucide-react";
import { BitbucketIcon } from "../../icons";
import {
  AdaptiveMenu,
  Button,
  DropdownItem,
  DropdownLabel,
  DropdownSeparator,
  Input,
  Modal
} from "../ui";
import { ApiError } from "../../lib/api-client";
import { useAppStore } from "../../store/app";
import { DialogHeader } from "../right-rail/workflows/dialog-parts";
import { Field, SelectTrigger } from "./dialog-parts";

/** The "New workspace" dialog: a name and the git identity bound to it for good. */
export const NewWorkspaceModal: React.FC<{ open: boolean; onClose: () => void }> = ({
  open,
  onClose
}) => {
  const accounts = useAppStore((s) => s.accounts);
  const createWorkspace = useAppStore((s) => s.createWorkspace);
  const openSettings = useAppStore((s) => s.openSettings);

  const [name, setName] = useState("");
  const [accountId, setAccountId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const close = () => {
    onClose();
    setName("");
    setAccountId(null);
    setError(null);
  };

  /**
   * Closing by hand waits for a running create: its outcome belongs to this
   * dialog, and would otherwise land on the next one opened.
   */
  const requestClose = () => {
    if (!busy) {
      close();
    }
  };

  const submit = async () => {
    if (busy || !name.trim()) {
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await createWorkspace(name.trim(), accountId ?? undefined);
      close();
    } catch (err) {
      setError((err instanceof ApiError ? err.serverMessage : null) ?? "Could not create the workspace. Try again.");
    } finally {
      setBusy(false);
    }
  };

  const pickedLabel = accountId ? accounts.find((a) => a.id === accountId)?.label ?? null : "None (the server's own identity)";

  return (
    <Modal open={open} onClose={requestClose} className="max-w-sm" ariaLabel="New workspace">
      <form
        className="flex min-h-0 w-full flex-col overflow-y-auto"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <DialogHeader title="New workspace" onClose={requestClose} />
        <div className="space-y-4 px-5 pb-5">
          <Field label="Name" id="new-workspace-name">
            {(id) => (
              <Input
                id={id}
                autoFocus
                placeholder="workspace-name"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                value={name}
                onChange={(e) => {
                  setName(e.target.value);
                  setError(null);
                }}
              />
            )}
          </Field>
          <Field label="Git account" hint="Used by every project in it. It cannot be changed later.">
            <AdaptiveMenu
              width="w-72"
              title="Git account"
              triggerClassName="flex w-full"
              trigger={<SelectTrigger>{pickedLabel}</SelectTrigger>}
            >
              <DropdownLabel>Git account</DropdownLabel>
              <DropdownItem
                icon={accountId === null ? <Check size={14} /> : <span className="h-2 w-2" />}
                onClick={() => setAccountId(null)}
              >
                None (the server's own identity)
              </DropdownItem>
              {accounts.map((account) => (
                <DropdownItem
                  key={account.id}
                  icon={accountId === account.id ? <Check size={14} /> : <span className="h-2 w-2" />}
                  onClick={() => setAccountId(account.id)}
                >
                  {account.label}{" "}
                  <span className="inline-flex min-w-0 items-center gap-1 text-neutral-500 [overflow-wrap:anywhere]">
                    {account.provider === "github" ? (
                      <Github size={12} />
                    ) : (
                      <BitbucketIcon size={12} />
                    )}
                    @{account.login}
                  </span>
                </DropdownItem>
              ))}
              <DropdownSeparator />
              <DropdownItem
                icon={<Plus size={14} />}
                disabled={busy}
                onClick={() => {
                  close();
                  openSettings("git-hosting");
                }}
              >
                Add account…
              </DropdownItem>
            </AdaptiveMenu>
          </Field>
          {error && (
            <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
              {error}
            </p>
          )}
          <div className="flex justify-end gap-2 pt-1">
            <Button type="button" variant="ghost" disabled={busy} onClick={requestClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={busy || !name.trim()}>
              {busy && <Loader2 size={13} aria-hidden className="animate-spin motion-reduce:animate-none" />}
              {busy ? "Creating…" : "Create workspace"}
            </Button>
          </div>
        </div>
      </form>
    </Modal>
  );
};
