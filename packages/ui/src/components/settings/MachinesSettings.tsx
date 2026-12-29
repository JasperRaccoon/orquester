import React, { useId, useState } from "react";
import { ChevronDown, KeyRound, Loader2, Network, Power, RotateCw, ShieldAlert, Terminal, Trash2 } from "lucide-react";
import { EPHEMERAL_VMS_PLUGIN_ID, MACHINE_OS_LABELS, type MachineProblem, type MachineSshHostKey, type MachineSummary, type MachineVisibility } from "@orquester/api";

import { errorText } from "../../lib/error-text";
import { useNow } from "../../lib/boxes/hooks";
import { cn } from "../../lib/cn";
import { useSettingsMachines } from "../../lib/machines/hooks";
import { pairMachineOverSsh, removeMachine, restartMachine, updateMachine, useMachinesState, wakeMachine } from "../../lib/machines/store";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { useAppStore } from "../../store/app";
import { ActivityPulse, Button, ConfirmDialog, Input, Modal, ModalCloseButton, Segmented } from "../ui";
import {
  Badge,
  EmptyState,
  FormField,
  InfoRow,
  Notice,
  ProblemNotice,
  RowsSkeleton,
  SettingRow,
  SettingsCard,
  SettingsPage,
  SettingsSection,
  ToggleRow,
  Unfold
} from "./primitives";
import {
  CAPABILITY_OPTIONS,
  canPairOverSsh,
  canRemove,
  canRestart,
  canWake,
  connectionView,
  wakeResultView,
  wakeSenderName,
  machineStateView,
  pairFormOf,
  pairRequestOf,
  showsRootWarning,
  VISIBILITY_OPTIONS,
  type PairForm
} from "./machines-settings.logic";

/**
 * Settings → Machines: every machine on this server's tailnet and every paired
 * machine, with the owner's visibility and capability choices, Pair over SSH,
 * Wake and Remove. Discovery needs no plugin; pairing needs Ephemeral AI VMs.
 * Live through `machines.changed`; the daemon enforces every choice made here.
 */
export const MachinesSettings: React.FC = () => {
  const openSettings = useAppStore((s) => s.openSettings);
  const pairingOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, EPHEMERAL_VMS_PLUGIN_ID));
  const { machines, problems, loadError } = useSettingsMachines();

  const self = machines?.find((machine) => machine.self) ?? null;
  const others = machines?.filter((machine) => !machine.self) ?? [];
  /** A removed machine that kept its service. Held here: off the tailnet, its row leaves the list. */
  const [leftService, setLeftService] = useState<string | null>(null);
  /** What removing a machine could not clean up. Held here for the same reason. */
  const [removalProblems, setRemovalProblems] = useState<readonly MachineProblem[]>([]);

  return (
    <SettingsPage
      title="Machines"
      description="The computers on this server's tailnet, and what agents may do on each."
    >
      {problems.map((problem) => (
        <ProblemNotice key={`${problem.code}:${problem.message}`} problem={problem} tone="warn" />
      ))}
      {loadError && <Notice tone="danger" title="Could not load the machines">{loadError}</Notice>}
      {!pairingOn && (
        <Notice
          tone="info"
          title="Pairing needs the Ephemeral AI VMs plugin"
          action={
            <Button size="sm" variant="outline" onClick={() => openSettings("plugins")}>
              Open Plugins
            </Button>
          }
        >
          You can still choose who may use each machine.
        </Notice>
      )}
      {leftService && (
        <Notice tone="warn" title={`Removed ${leftService}, but its service is still installed`}>
          Run `orq-agent uninstall-service` on the machine to remove its service.
        </Notice>
      )}
      {removalProblems.map((problem) => (
        <ProblemNotice key={`${problem.code}:${problem.message}`} problem={problem} tone="warn" />
      ))}
      <SettingsSection
        title="Your tailnet"
        description="Hidden is not a security boundary: a chat you ask can still reach a machine over ssh. To isolate one, use Tailscale's access rules."
      >
        {machines === null ? (
          loadError ? null : (
            <RowsSkeleton rows={4} label="Loading machines" />
          )
        ) : others.length === 0 ? (
          <EmptyState
            icon={<Network size={22} />}
            title="No other machines"
            description="Machines on this server's Tailscale tailnet, and machines you pair, appear here."
          />
        ) : (
          <ul aria-label="Machines" className="divide-y divide-neutral-800/80">
            {others.map((machine) => (
              <MachineRow
                key={machine.id}
                machine={machine}
                pairingOn={pairingOn}
                onServiceLeft={() => setLeftService(machine.name)}
                onRemovalProblems={setRemovalProblems}
              />
            ))}
          </ul>
        )}
      </SettingsSection>
      {self && (
        <SettingsSection title="This server">
          <InfoRow label={self.name} value={[MACHINE_OS_LABELS[self.os], self.dnsName].filter(Boolean).join(" · ")} />
        </SettingsSection>
      )}
    </SettingsPage>
  );
};

/** One machine: who may use it on the row; what for, how to reach it and unpairing under it. */
const MachineRow: React.FC<{
  machine: MachineSummary;
  pairingOn: boolean;
  onServiceLeft: () => void;
  onRemovalProblems: (problems: readonly MachineProblem[]) => void;
}> = ({ machine, pairingOn, onServiceLeft, onRemovalProblems }) => {
  const api = useAppStore((s) => s.api);
  const { machines } = useMachinesState();
  const wakeVia = wakeSenderName(machine.wake.via, machines);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [pairing, setPairing] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [confirmRestart, setConfirmRestart] = useState(false);
  const [open, setOpen] = useState(false);
  const detailsId = useId();
  // Re-reads "Last seen …" each minute.
  useNow(60_000);
  const connection = connectionView(machine);
  const state = machineStateView(machine);
  const visibility = VISIBILITY_OPTIONS.find((option) => option.value === machine.visibility)!;
  const tailnetName = machine.dnsName ?? machine.hostname;
  const hidden = machine.visibility === "hidden";

  const run = async (what: string, action: () => Promise<void>, fallback: string) => {
    if (!api) return;
    setBusy(what);
    setError(null);
    setNotice(null);
    try {
      await action();
    } catch (err) {
      setError(errorText(err, fallback));
    } finally {
      setBusy(null);
    }
  };

  return (
    <li aria-label={machine.name} data-fold={open ? "open" : "closed"} className="py-4">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-3">
        <div className="min-w-0 flex-1 basis-56">
          <p className="flex flex-wrap items-center gap-x-2 gap-y-1">
            {/* Phones wrap the name (nothing can hover for its tooltip); wider screens keep one line. */}
            <span
              data-setting=""
              title={machine.name}
              className="min-w-0 text-ui font-medium text-neutral-50 [overflow-wrap:anywhere] max-sm:text-sm sm:truncate"
            >
              {machine.name}
            </span>
            {/* "Not paired" needs no badge: the row offers Pair, or the machine can't be paired. */}
            {machine.state !== "not-paired" && (
              <Badge tone={state.tone} icon={machine.state === "pairing" ? <ActivityPulse size={8} /> : undefined}>
                {state.label}
              </Badge>
            )}
          </p>
          <p
            className="mt-1 flex items-center gap-1.5 text-xs text-neutral-400"
            title={!connection.connected && machine.lastSeenAt ? new Date(machine.lastSeenAt).toLocaleString() : undefined}
          >
            <span aria-hidden className={cn("h-1.5 w-1.5 shrink-0 rounded-full", connection.connected ? "bg-ok" : "bg-neutral-600")} />
            {connection.label} · {MACHINE_OS_LABELS[machine.os]}
          </p>
        </div>
        <div className="flex max-w-full flex-wrap items-center gap-2">
          {canWake(machine) && (
            <Button
              size="sm"
              variant="outline"
              disabled={busy !== null}
              aria-label={`Wake ${machine.name}`}
              title={wakeVia ? `Sends a Wake-on-LAN packet through ${wakeVia}, on the same network.` : "Sends a Wake-on-LAN packet from another machine on the same network."}
              onClick={() =>
                void run(
                  "wake",
                  async () => {
                    const view = wakeResultView(await wakeMachine(api!, machine.id), machine, machines);
                    if (view.sent) setNotice(view.text);
                    else setError(view.text);
                  },
                  "Could not wake the machine."
                )
              }
            >
              {busy === "wake" ? <Loader2 size={12} className="animate-spin" /> : <Power size={12} />} Wake
            </Button>
          )}
          {canPairOverSsh(machine) && (
            <Button
              size="sm"
              variant="outline"
              disabled={busy !== null || !pairingOn}
              title={pairingOn ? undefined : "Turn on Ephemeral AI VMs in Settings → Plugins to pair machines."}
              aria-label={`Pair ${machine.name} over SSH`}
              onClick={() => setPairing(true)}
            >
              <Terminal size={12} /> Pair
            </Button>
          )}
          <Segmented<MachineVisibility>
            wrap
            label={`Who may use ${machine.name}`}
            value={machine.visibility}
            options={VISIBILITY_OPTIONS.map((option) => ({ value: option.value, label: option.label, title: option.explanation }))}
            onChange={(next) => {
              if (next !== machine.visibility) void run("visibility", () => updateMachine(api!, machine.id, { visibility: next }), "Could not change who may use it.");
            }}
          />
          <button
            type="button"
            aria-expanded={open}
            aria-controls={detailsId}
            aria-label={`Settings of ${machine.name}`}
            onClick={() => setOpen((value) => !value)}
            className="flex h-7 w-7 items-center justify-center rounded-md text-neutral-400 transition-colors duration-150 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10 coarse:w-10"
          >
            <ChevronDown
              size={16}
              aria-hidden
              className={cn("transition-transform duration-200 ease-out-expo motion-reduce:transition-none", open && "rotate-180")}
            />
          </button>
        </div>
      </div>

      {(showsRootWarning(machine) || machine.problems.length > 0 || notice || error) && (
        <div className="mt-3 space-y-2">
          {showsRootWarning(machine) && (
            <p className="flex items-start gap-1.5 text-xs leading-relaxed text-warn">
              <ShieldAlert size={13} className="mt-0.5 shrink-0" /> Passwordless sudo is on here: agents with SSH on {machine.name} are effectively root.
            </p>
          )}
          {machine.problems.map((problem) => (
            <ProblemNotice key={`${problem.code}:${problem.message}`} problem={problem} />
          ))}
          {notice && (
            <p role="status" className="break-words text-xs text-neutral-300">
              {notice}
            </p>
          )}
          {error && (
            <p role="alert" className="break-words text-xs text-danger">
              {error}
            </p>
          )}
        </div>
      )}

      {/* As wide as the rows' highlight, so it is not cut off at the text's edge. */}
      <div className="-mx-4">
        <Unfold open={open} id={detailsId} className="px-4">
          <p className="pb-2 pt-3 text-xs leading-relaxed text-neutral-400">
            {visibility.explanation}
            {hidden && " None of these is used while it is Hidden."}
          </p>
          <SettingsCard>
            {CAPABILITY_OPTIONS.map((option) => (
              <ToggleRow
                key={option.value}
                label={option.label}
                name={`${option.label} on ${machine.name}`}
                description={option.description}
                className={hidden ? "opacity-60" : undefined}
                checked={machine.capabilities[option.value]}
                disabled={busy !== null}
                onChange={(on) => api && updateMachine(api, machine.id, { capabilities: { [option.value]: on } })}
              />
            ))}
            {tailnetName && <InfoRow label="Tailnet name" mono value={tailnetName} />}
            {machine.sshAlias && <InfoRow label="Agents reach it with" mono value={machine.sshCommand ?? `ssh ${machine.sshAlias}`} />}
            {canRestart(machine) && (
              <SettingRow label="Restart" description="Closes the programs open on it.">
                <Button size="sm" variant="outline" disabled={busy !== null} aria-label={`Restart ${machine.name}`} onClick={() => setConfirmRestart(true)}>
                  {busy === "restart" ? <Loader2 size={12} className="animate-spin" /> : <RotateCw size={12} />} Restart
                </Button>
              </SettingRow>
            )}
            {canRemove(machine) && (
              <SettingRow label="Remove" description="Unpairs it. It stays in this list while it is on the tailnet, Hidden.">
                <Button
                  size="sm"
                  variant="outline"
                  className="text-danger"
                  disabled={busy !== null}
                  aria-label={`Remove ${machine.name}`}
                  onClick={() => setConfirmRemove(true)}
                >
                  {busy === "remove" ? <Loader2 size={12} className="animate-spin" /> : <Trash2 size={12} />} Remove
                </Button>
              </SettingRow>
            )}
          </SettingsCard>
        </Unfold>
      </div>

      {pairing && <PairOverSshDialog machine={machine} onClose={() => setPairing(false)} />}
      <ConfirmDialog
        open={confirmRestart}
        title={`Restart ${machine.name}?`}
        message={`${machine.name} restarts now: programs open on it close, and chats, shells and emulators running there stop. It comes back Ready on its own once it has started.`}
        confirmLabel="Restart"
        onCancel={() => setConfirmRestart(false)}
        onConfirm={() => {
          setConfirmRestart(false);
          void run(
            "restart",
            async () => {
              const result = await restartMachine(api!, machine.id);
              if (result.restarting) setNotice(`${machine.name} is restarting. It shows Ready again once it is back.`);
              else setError(result.problem ? `${result.problem.message}${result.problem.fix ? ` Fix: ${result.problem.fix}` : ""}` : "Could not restart the machine.");
            },
            "Could not restart the machine."
          );
        }}
      />
      <ConfirmDialog
        open={confirmRemove}
        title={`Remove ${machine.name}?`}
        message={
          machine.state === "ready"
            ? "Its orq-agent removes its own service and stops, its credential is revoked and every key or alias Orquester added for it goes. Its tailnet entry stays here, Hidden."
            : "It is not connected, so it can't uninstall itself: its credential is revoked now. Run `orq-agent uninstall-service` on it to remove the service."
        }
        confirmLabel="Remove"
        onCancel={() => setConfirmRemove(false)}
        onConfirm={() => {
          setConfirmRemove(false);
          void run(
            "remove",
            async () => {
              const result = await removeMachine(api!, machine.id);
              if (!result.uninstalled) onServiceLeft();
              onRemovalProblems(result.problems);
            },
            "Could not remove the machine."
          );
        }}
      />
    </li>
  );
};

type PairStep = { kind: "form"; problem?: MachineProblem } | { kind: "confirm"; hostKey: MachineSshHostKey } | { kind: "pairing" };

/**
 * Pair over SSH: the connection overrides (blank: this server's SSH setup), then — only when the
 * machine is not reached straight over the tailnet — the host key to confirm, then the bootstrap's
 * progress. A failure goes back to the form with its named problem, so the fix is one edit away.
 * The machine turns Ready live once its orq-agent connects.
 */
const PairOverSshDialog: React.FC<{ machine: MachineSummary; onClose: () => void }> = ({ machine, onClose }) => {
  const api = useAppStore((s) => s.api);
  const [form, setForm] = useState<PairForm>(() => pairFormOf(machine.sshOverrides));
  const [step, setStep] = useState<PairStep>({ kind: "form" });
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState<{ error: string; field: keyof PairForm } | null>(null);
  const live = useMachinesState().machines?.find((entry) => entry.id === machine.id) ?? machine;

  const submit = async (acceptHostKeyFingerprint?: string) => {
    if (!api) return;
    const parsed = pairRequestOf(form);
    if ("error" in parsed) {
      setFormError(parsed);
      return;
    }
    setFormError(null);
    setBusy(true);
    try {
      const answer = await pairMachineOverSsh(api, machine.id, { ...parsed.request, ...(acceptHostKeyFingerprint ? { acceptHostKeyFingerprint } : {}) });
      if (answer.status === "confirm-host-key") setStep({ kind: "confirm", hostKey: answer.hostKey });
      else if (answer.status === "pairing") setStep({ kind: "pairing" });
      else setStep({ kind: "form", problem: answer.problem });
    } catch (err) {
      setStep({ kind: "form", problem: { code: "pair-bootstrap-failed", machineId: machine.id, message: errorText(err, "Pairing could not start.") } });
    } finally {
      setBusy(false);
    }
  };

  const field = (key: keyof PairForm, label: string, hint: string, placeholder: string) => (
    <FormField label={label} hint={formError?.field === key ? <span className="text-danger">{formError.error}</span> : hint} htmlFor={`pair-${key}`}>
      <Input
        id={`pair-${key}`}
        value={form[key]}
        placeholder={placeholder}
        aria-invalid={formError?.field === key}
        disabled={busy}
        onChange={(event) => setForm({ ...form, [key]: event.target.value })}
      />
    </FormField>
  );

  return (
    <Modal
      open
      onClose={onClose}
      className="max-w-xl flex-col"
    >
      <div className="flex shrink-0 items-start justify-between gap-3 px-5 pt-5 max-sm:px-4 max-sm:pt-4 short:pt-3">
        <div className="min-w-0">
          <h3 className="text-base font-medium text-neutral-50 [overflow-wrap:anywhere]">Pair {machine.name} over SSH</h3>
          <p className="mt-1 text-pretty text-xs leading-relaxed text-neutral-400">Orquester connects over SSH and installs orq-agent there. Nothing is asked on the machine.</p>
        </div>
        <ModalCloseButton onClose={onClose} />
      </div>
      {/* The body scrolls between the pinned header and actions (a landscape phone has ~350px). */}
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto overscroll-contain px-5 py-4 max-sm:px-4">
        {step.kind === "form" && (
          <>
            {step.problem && <ProblemNotice problem={step.problem} tone="danger" />}
            <p className="text-xs leading-relaxed text-neutral-400">Leave a field blank to use this server's own SSH setup. What you enter is kept for this machine.</p>
            {machine.os === "windows" && (
              <p className="text-xs text-neutral-400">
                Log in as an administrator of {machine.name}: orq-agent installs a Windows service for shells and files, and a helper that runs in the signed-in user's desktop
                for programs that need the screen or the GPU (Android emulators). Turn on automatic sign-in there so the helper is back after a restart.
              </p>
            )}
            <div className="grid gap-3 sm:grid-cols-2">
              {field(
                "user",
                "User",
                machine.os === "windows" ? "An administrator account on the machine." : "The account orq-agent runs as there.",
                "your login on the machine"
              )}
              {field("port", "Port", "SSH port on the machine.", "22")}
              {field("identityFile", "Identity file", "Private key path on the Orquester server.", "/home/you/.ssh/id_ed25519")}
              {field("sshAlias", "SSH alias", "A Host from ~/.ssh/config on the Orquester server.", "minipc")}
            </div>
          </>
        )}
        {step.kind === "confirm" && (
          <div className="space-y-2" role="group" aria-label="Confirm the host key">
            <p className="text-sm text-neutral-200">This server has not seen {step.hostKey.host}'s host key before. Pair only if it is the key the machine shows.</p>
            <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 rounded-lg bg-neutral-950 px-3 py-2.5 text-xs">
              <dt className="text-neutral-400">Type</dt>
              <dd className="text-neutral-200">{step.hostKey.keyType}</dd>
              <dt className="text-neutral-400">Fingerprint</dt>
              <dd className="break-all font-mono text-neutral-100">{step.hostKey.fingerprint}</dd>
            </dl>
            <p className="text-xs leading-relaxed text-neutral-400">
              On the machine,{" "}
              <code className="break-all">
                ssh-keygen -lf {machine.os === "windows" ? "C:\\ProgramData\\ssh\\" : "/etc/ssh/"}ssh_host_{step.hostKey.keyType.replace(/^ssh-|-.*$/g, "") || "ed25519"}_key.pub
              </code>{" "}
              prints it.
            </p>
          </div>
        )}
        {step.kind === "pairing" && (
          <div role="status" className="space-y-2">
            {live.state === "ready" ? (
              <Notice tone="ok" title={`${machine.name} is paired`}>
                It is Ask first until you choose otherwise.
              </Notice>
            ) : (
              <p className="flex items-center gap-2 text-sm text-neutral-300">
                <ActivityPulse size={10} /> orq-agent is starting on {machine.name}; it turns Ready when it connects.
              </p>
            )}
            {live.problems.map((problem) => (
              <ProblemNotice key={`${problem.code}:${problem.message}`} problem={problem} />
            ))}
          </div>
        )}
      </div>
      <div className="flex shrink-0 flex-wrap justify-end gap-2 px-5 pb-5 pt-1 max-sm:px-4 max-sm:pb-4">
        {step.kind === "form" && (
          <>
            <Button size="sm" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button size="sm" disabled={busy} onClick={() => void submit()}>
              {busy ? <Loader2 size={12} className="animate-spin" /> : <Terminal size={12} />} {step.problem ? "Retry" : "Connect"}
            </Button>
          </>
        )}
        {step.kind === "confirm" && (
          <>
            <Button size="sm" variant="ghost" disabled={busy} onClick={() => setStep({ kind: "form" })}>
              Back
            </Button>
            <Button size="sm" disabled={busy} onClick={() => void submit(step.hostKey.fingerprint)}>
              {busy ? <Loader2 size={12} className="animate-spin" /> : <KeyRound size={12} />} Trust this key and pair
            </Button>
          </>
        )}
        {step.kind === "pairing" && (
          <Button size="sm" onClick={onClose}>
            {live.state === "ready" ? "Done" : "Close"}
          </Button>
        )}
      </div>
    </Modal>
  );
};
