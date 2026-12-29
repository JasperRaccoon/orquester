import React, { useState } from "react";
import { Check, Laptop, Loader2, Plus, RefreshCw, SlidersHorizontal } from "lucide-react";
import type { BoxKind, BoxSummary, ByoMachineKind, ByoPairingResponse } from "@orquester/api";

import { useAppStore } from "../../../store/app";
import { errorText } from "../../../lib/error-text";
import { useNow } from "../../../lib/boxes/hooks";
import { addByoMachine, newByoPairing, removeByoMachine, useBoxes, useBoxesLoaded } from "../../../lib/boxes/store";
import { isComposingKey } from "../../../lib/ime";
import { ActivityPulse, Button, ConfirmDialog, Input, Modal, ModalCloseButton, Segmented } from "../../ui";
import { EmptyState, FormField, Notice, RowsSkeleton, SettingsSection } from "../../settings/primitives";
import { CopyBlock, StateBadge } from "./bits";
import {
  byoKindOf,
  byoMachines,
  byoStatusView,
  byoSubline,
  canRemoveMachine,
  machineNameProblem,
  manualUninstallText,
  pairingHint,
  pairingPhase,
  removeMachineText,
  MACHINE_NAME_MAX
} from "./byo.logic";

const KINDS: readonly { value: ByoMachineKind; label: string }[] = [
  { value: "macos", label: "macOS" },
  { value: "linux", label: "Linux" },
  { value: "windows", label: "Windows" }
];

const NAME_PLACEHOLDERS: Readonly<Record<ByoMachineKind, string>> = { macos: "Mac mini", linux: "Build server", windows: "Mini PC" };

/** Status pills and the pairing countdown move with a display tick. */
const TICK_MS = 15_000;

/**
 * "Your machines": the owner's own always-on Mac,
 * Linux or Windows machines. "Add your machine" shows a one-line pairing command and
 * follows it live (waiting → connected); each machine can be removed (it
 * uninstalls its own service when connected). What agents may do on a paired
 * machine — device simulators included — is set in Settings → Machines.
 */
export const ByoMachinesCard: React.FC = () => {
  const boxes = useBoxes();
  const loaded = useBoxesLoaded();
  const now = useNow(TICK_MS);
  const machines = byoMachines(boxes);
  /** The dialog: a new machine (no pairing yet), or the pairing of one. */
  const [dialog, setDialog] = useState<{ pairing: ByoPairingResponse | null } | null>(null);
  /** A removed machine that kept its service. Held here: its row leaves the list. */
  const [leftService, setLeftService] = useState<{ name: string; kind: BoxKind } | null>(null);

  return (
    <SettingsSection
      title="Your machines"
      description="An always-on Mac, Linux or Windows machine you own, for projects and for the agent chats you approve. Free, and never deleted."
      actions={
        <Button size="sm" variant="secondary" onClick={() => setDialog({ pairing: null })}>
          <Plus size={12} /> Add your machine
        </Button>
      }
    >
      {leftService && (
        <div className="px-4 py-3">
          <Notice tone="warn" title={`Removed ${leftService.name}, but its service is still installed`}>
            {manualUninstallText(leftService.kind)}
          </Notice>
        </div>
      )}
      {!loaded ? (
        <RowsSkeleton rows={2} icon label="Loading machines" />
      ) : machines.length === 0 ? (
        <EmptyState
          icon={<Laptop size={18} />}
          title="No machines yet"
          description="One command on it pairs it with this server."
        />
      ) : (
        <ul aria-label="Your machines" className="divide-y divide-neutral-800/80">
          {machines.map((box) => (
            <MachineRow
              key={box.id}
              box={box}
              now={now}
              onPairing={(pairing) => setDialog({ pairing })}
              onServiceLeft={(name) => setLeftService({ name, kind: box.kind })}
            />
          ))}
        </ul>
      )}
      {dialog && <AddMachineDialog initial={dialog.pairing} onClose={() => setDialog(null)} />}
    </SettingsSection>
  );
};

const MachineRow: React.FC<{
  box: BoxSummary;
  now: number;
  onPairing: (pairing: ByoPairingResponse) => void;
  onServiceLeft: (name: string) => void;
}> = ({ box, now, onPairing, onServiceLeft }) => {
  const api = useAppStore((s) => s.api);
  const openSettings = useAppStore((s) => s.openSettings);
  const [busy, setBusy] = useState<"remove" | "pairing" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState(false);
  const status = byoStatusView(box, now);
  const name = box.byo?.name ?? box.sizeLabel;

  const run = async (kind: "remove" | "pairing", action: () => Promise<void>, fallback: string) => {
    if (!api) return;
    setBusy(kind);
    setError(null);
    try {
      await action();
    } catch (err) {
      setError(errorText(err, fallback));
    } finally {
      setBusy(null);
    }
  };

  return (
    <li className="space-y-2 px-4 py-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
        <span aria-hidden className="flex h-9 w-9 shrink-0 items-center justify-center rounded-md bg-neutral-800/70 text-neutral-300">
          <Laptop size={16} />
        </span>
        <div className="min-w-0 flex-1 basis-40">
          <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
            <p className="min-w-0 truncate text-ui font-medium text-neutral-100 max-sm:text-sm" title={name}>
              {name}
            </p>
            <StateBadge tone={status.tone} title={status.title}>
              {status.label}
            </StateBadge>
          </div>
          <p className="truncate text-xs text-neutral-500">{byoSubline(box)}</p>
        </div>
        <div className="-mr-2 ml-auto flex shrink-0 flex-wrap items-center">
          {box.state !== "pairing" && (
            <Button
              size="sm"
              variant="ghost"
              aria-label={`Open ${name} in Settings → Machines`}
              title="What agents may do on it, device simulators included (Settings → Machines)"
              onClick={() => openSettings("machines")}
            >
              <SlidersHorizontal size={12} /> Access
            </Button>
          )}
          {box.state === "pairing" && (
            <Button
              size="sm"
              variant="ghost"
              disabled={busy !== null}
              aria-label={`New pairing command for ${name}`}
              onClick={() => void run("pairing", async () => onPairing(await newByoPairing(api!, box.id)), "Could not make a new pairing command.")}
            >
              {busy === "pairing" ? <Loader2 size={12} className="animate-spin motion-reduce:animate-none" /> : <RefreshCw size={12} />} Pairing command
            </Button>
          )}
          {canRemoveMachine(box) && (
            <Button size="sm" variant="ghost" disabled={busy !== null} aria-label={`Remove ${name}`} onClick={() => setConfirm(true)}>
              {busy === "remove" && <Loader2 size={12} className="animate-spin motion-reduce:animate-none" />}
              {box.state === "pairing" ? "Cancel" : "Remove"}
            </Button>
          )}
        </div>
      </div>
      {error && <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">{error}</p>}
      <ConfirmDialog
        open={confirm}
        title={box.state === "pairing" ? `Cancel pairing ${name}?` : `Remove ${name}?`}
        message={removeMachineText(box)}
        confirmLabel={box.state === "pairing" ? "Cancel pairing" : "Remove"}
        onCancel={() => setConfirm(false)}
        onConfirm={() => {
          setConfirm(false);
          void run(
            "remove",
            async () => {
              const { uninstalled } = await removeByoMachine(api!, box.id);
              if (!uninstalled && box.state !== "pairing") onServiceLeft(name);
            },
            "Could not remove the machine."
          );
        }}
      />
    </li>
  );
};

/**
 * "Add your machine": the kind and a name, then the one-line command and its
 * live status. `initial`: open straight on an existing pairing (a new command
 * for a machine still pairing).
 */
const AddMachineDialog: React.FC<{ initial: ByoPairingResponse | null; onClose: () => void }> = ({ initial, onClose }) => {
  const api = useAppStore((s) => s.api);
  const boxes = useBoxes();
  const now = useNow(TICK_MS);
  const [kind, setKind] = useState<ByoMachineKind>("macos");
  const [name, setName] = useState("");
  const [touched, setTouched] = useState(false);
  const [pairing, setPairing] = useState<ByoPairingResponse | null>(initial);
  const [busy, setBusy] = useState<"create" | "renew" | "cancel" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const problem = machineNameProblem(name);
  const live = pairing ? boxes.find((box) => box.id === pairing.box.id) : undefined;
  const phase = pairing ? pairingPhase(live, pairing.expiresAt, now) : null;

  const act = async (what: "create" | "renew" | "cancel", action: () => Promise<void>, fallback: string) => {
    if (!api) return;
    setBusy(what);
    setError(null);
    try {
      await action();
    } catch (err) {
      setError(errorText(err, fallback));
    } finally {
      setBusy(null);
    }
  };

  const create = () => {
    setTouched(true);
    if (problem) return;
    void act("create", async () => setPairing(await addByoMachine(api!, { kind, name: name.trim() })), "Could not add the machine.");
  };

  return (
    <Modal open onClose={onClose} className="max-w-xl">
      <div className="flex min-h-0 w-full flex-col">
        <div className="flex shrink-0 items-center justify-between gap-2 px-4 pb-1 pt-3">
          <span className="min-w-0 truncate text-read font-semibold text-neutral-50">
            {pairing ? `Pair ${pairing.box.byo?.name ?? "your machine"}` : "Add your machine"}
          </span>
          <ModalCloseButton onClose={onClose} />
        </div>
        {/* Scrolls inside the dialog: a landscape phone is shorter than the pairing steps. */}
        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto overscroll-contain p-4">
          {!pairing ? (
            <>
              <FormField label="Kind">
                <Segmented wrap label="Machine kind" value={kind} options={KINDS} onChange={setKind} />
              </FormField>
              <FormField
                label="Name"
                htmlFor="byo-machine-name"
                hint={touched && problem ? <span className="text-danger">{problem}</span> : "Shown in lists and on approval cards."}
              >
                <Input
                  id="byo-machine-name"
                  placeholder={NAME_PLACEHOLDERS[kind]}
                  maxLength={MACHINE_NAME_MAX}
                  value={name}
                  disabled={busy !== null}
                  aria-invalid={touched && problem ? true : undefined}
                  onChange={(e) => setName(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && !isComposingKey(e)) create();
                  }}
                />
              </FormField>
              <div className="flex justify-end gap-2">
                <Button size="sm" variant="ghost" onClick={onClose}>
                  Cancel
                </Button>
                <Button size="sm" disabled={busy !== null} onClick={create}>
                  {busy === "create" && <Loader2 size={12} className="animate-spin motion-reduce:animate-none" />} Create pairing command
                </Button>
              </div>
            </>
          ) : (
            <>
              <CopyBlock
                label={pairing.box.kind === "windows" ? "Run this in PowerShell as Administrator on the PC" : "Run this on the machine"}
                ariaLabel="Copy the pairing command"
                text={pairing.command}
              />
              <p className="text-xs text-pretty text-neutral-400">{pairingHint(byoKindOf(pairing.box.kind))}</p>
              {phase?.kind === "waiting" && (
                <p className="flex items-center gap-2 text-xs text-neutral-400" role="status">
                  <ActivityPulse size={10} /> Waiting for the machine. The command works once, for {phase.expiresInMinutes} more min.
                </p>
              )}
              {phase?.kind === "downloaded" && (
                <p className="flex items-center gap-2 text-xs text-neutral-400" role="status">
                  <ActivityPulse size={10} /> The machine fetched the script; waiting for orq-agent to connect.
                </p>
              )}
              {phase?.kind === "connected" && (
                <Notice tone="ok" title="Connected">
                  {pairing.box.byo?.name ?? "The machine"} is paired{phase.detail ? ` (${phase.detail})` : ""}. Its service starts with the machine.
                </Notice>
              )}
              {phase?.kind === "expired" && <Notice tone="warn" title="The command expired">Make a new one; the old one no longer works.</Notice>}
              {phase?.kind === "gone" && <Notice tone="warn" title="Cancelled">This machine was removed.</Notice>}
              <div className="flex flex-wrap justify-end gap-2">
                {(phase?.kind === "waiting" || phase?.kind === "downloaded" || phase?.kind === "expired") && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busy !== null}
                    onClick={() =>
                      void act(
                        "cancel",
                        async () => {
                          await removeByoMachine(api!, pairing.box.id);
                          onClose();
                        },
                        "Could not cancel the pairing."
                      )
                    }
                  >
                    {busy === "cancel" && <Loader2 size={12} className="animate-spin motion-reduce:animate-none" />} Cancel pairing
                  </Button>
                )}
                {phase?.kind === "expired" && (
                  <Button
                    size="sm"
                    disabled={busy !== null}
                    onClick={() => void act("renew", async () => setPairing(await newByoPairing(api!, pairing.box.id)), "Could not make a new command.")}
                  >
                    {busy === "renew" ? <Loader2 size={12} className="animate-spin motion-reduce:animate-none" /> : <RefreshCw size={12} />} New command
                  </Button>
                )}
                <Button size="sm" variant={phase?.kind === "connected" ? "default" : "secondary"} onClick={onClose}>
                  {phase?.kind === "connected" ? <Check size={12} /> : null} {phase?.kind === "connected" ? "Done" : "Close"}
                </Button>
              </div>
            </>
          )}
          {error && <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">{error}</p>}
        </div>
      </div>
    </Modal>
  );
};
