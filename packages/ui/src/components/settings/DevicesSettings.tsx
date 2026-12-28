/**
 * Settings → Devices: the "Device simulators" plugin's own page.
 *
 * - **Simulator access**: the same per-machine permission as Settings → Machines.
 * - **Device hosts**: every host — this one, the owner's machines, rented ones — with its state,
 *   platforms, capacity (and what it was measured from), its place in placement and the problems
 *   its probes found with their fixes.
 * - **Android on this host**: the readiness checklist with Install all / Repair and per-item fixes,
 *   the live setup job (steps, percent, log line), the SDK licence notice, profiles, capacity.
 * - **iPhone & iPad (Mac hosts)**: the box provider (Blacksmith, set up in the Ephemeral AI VMs
 *   plugin), size with its price, lifetime, idle teardown, renting without asking with a monthly
 *   cap, profiles, and the Mac hosts running now with their cost and Destroy.
 * - **Agents**: the toolset, following the agent, lease idle time and devices per chat.
 * - **Tools**: the pinned tools' installed versions.
 * - **Fleet (preview)**: the phase 2 pool settings, collapsed.
 *
 * Device settings use `updateDevicesSettings` and machine permissions use `updateMachine`.
 * Only the control being saved is disabled until the daemon answers.
 */

import React from "react";
import {
  Apple,
  CheckCircle2,
  AlertTriangle,
  Circle,
  Laptop,
  ExternalLink,
  Loader2,
  MinusCircle,
  Server,
  Smartphone,
  Trash2,
  Wrench,
  XCircle
} from "lucide-react";

import {
  DEVICE_PLACEMENT_MODES,
  DEVICE_PLATFORM_LABELS,
  DEVICES_SETTINGS_LIMITS,
  MACHINE_OS_LABELS,
  deviceProfilesFor,
  isBoxProviderId,
  VPHONE_RESEARCH_LABEL,
  VPHONE_RESEARCH_NOTICE,
  type BoxSizeOffer,
  type DeviceHostSummary,
  type DevicePlacementMode,
  type DevicePlatform,
  type DevicesSettings as DevicesSettingsValue,
  type DevicesSettingsPatch,
  type MachineSummary
} from "@orquester/api";

import { cn } from "../../lib/cn";
import { boxesErrorText } from "../../lib/boxes/errors";
import { formatHourlyRate } from "../../lib/boxes/format";
import { useBoxesEnabled, useNow, useOpenBoxesSettings } from "../../lib/boxes/hooks";
import { loadBoxOffers, loadBoxProviders, useBoxProviders } from "../../lib/boxes/store";
import { useDeviceHosts, useDevicesEnabled, useDevicesLoaded, useDevicesSettings, useDevicesState, useDeviceSetupJob } from "../../lib/devices/hooks";
import { loadDevices, startDeviceSetup, updateDevicesSettings } from "../../lib/devices/store";
import { useSettingsMachines } from "../../lib/machines/hooks";
import { updateMachine } from "../../lib/machines/store";
import { useAppStore } from "../../store/app";
import { ActivityPulse, Button, ConfirmDialog, Input } from "../ui";
import {
  deviceHostRows,
  fixLabel,
  macHosts,
  macHostView,
  noMacHostText,
  nullableText,
  ownMacHosts,
  parseSettingNumber,
  PLACEMENT_HINTS,
  PLACEMENT_LABELS,
  profilesPatch,
  READINESS_BADGE,
  readinessSummary,
  setupJobView,
  toolRows,
  type NumberLimits,
  type SetupStepIcon
} from "./devices-settings.logic";
import { machineStateView } from "./machines-settings.logic";
import {
  Badge,
  EmptyState,
  Notice,
  RowsSkeleton,
  SegmentedControl,
  SelectField,
  SettingRow,
  SettingsFold,
  SettingsPage,
  SettingsSection,
  ToggleRow,
  useSave
} from "./primitives";

const ANDROID_LICENCE_URL = "https://developer.android.com/studio/terms";

/** What the page's controls share: the saver, and which control is saving now. */
interface SaveContext {
  saving: string | null;
  /** Rejects when the server refused, so the control that asked says so. */
  save: (key: string, patch: DevicesSettingsPatch) => Promise<unknown>;
}

// ---------------------------------------------------------------------------
// Fields
// ---------------------------------------------------------------------------

/** A number setting: typed freely, saved on blur or Enter once valid and changed. */
const NumberField: React.FC<{
  id: string;
  label: string;
  value: number;
  limits: NumberLimits;
  integer?: boolean;
  suffix?: string;
  prefix?: string;
  disabled?: boolean;
  ctx: SaveContext;
  patch: (value: number) => DevicesSettingsPatch;
}> = ({ id, label, value, limits, integer = true, suffix, prefix, disabled, ctx, patch }) => {
  const [text, setText] = React.useState(String(value));
  const [error, setError] = React.useState<string | null>(null);
  const editing = React.useRef(false);
  React.useEffect(() => {
    if (!editing.current) setText(String(value));
  }, [value]);
  const commit = () => {
    editing.current = false;
    const parsed = parseSettingNumber(text, limits, { integer });
    if (!parsed.ok) {
      setError(parsed.message);
      return;
    }
    setError(null);
    if (parsed.value !== value) ctx.save(id, patch(parsed.value)).catch((err) => setError(boxesErrorText(err)));
  };
  const busy = ctx.saving === id;
  return (
    <div className="flex flex-col items-end gap-1">
      <div className="flex items-center gap-1.5">
        {prefix && <span className="text-xs text-neutral-400">{prefix}</span>}
        <Input
          id={`devices-${id}`}
          aria-label={label}
          aria-invalid={error !== null}
          inputMode={integer ? "numeric" : "decimal"}
          className={cn("w-20 text-right tabular-nums", error && "border-danger")}
          value={text}
          disabled={disabled || busy}
          onChange={(event) => {
            editing.current = true;
            setText(event.target.value);
            setError(null);
          }}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === "Enter") commit();
            if (event.key === "Escape") {
              editing.current = false;
              setText(String(value));
              setError(null);
            }
          }}
        />
        {suffix && <span className="text-xs text-neutral-400">{suffix}</span>}
        {busy && <Loader2 size={12} className="animate-spin text-neutral-500" aria-label="Saving" />}
      </div>
      {error && (
        <span role="alert" className="max-w-60 text-pretty text-right text-xs text-danger">
          {error}
        </span>
      )}
    </div>
  );
};

/** A nullable text setting (blank: none), saved on blur or Enter. */
const TextField: React.FC<{
  id: string;
  label: string;
  value: string | null;
  placeholder: string;
  disabled?: boolean;
  ctx: SaveContext;
  patch: (value: string | null) => DevicesSettingsPatch;
}> = ({ id, label, value, placeholder, disabled, ctx, patch }) => {
  const [text, setText] = React.useState(value ?? "");
  const [error, setError] = React.useState<string | null>(null);
  React.useEffect(() => setText(value ?? ""), [value]);
  const commit = () => {
    const next = nullableText(text);
    setError(null);
    if (next !== value) ctx.save(id, patch(next)).catch((err) => setError(boxesErrorText(err)));
  };
  return (
    <div className="flex min-w-0 flex-col items-end gap-1">
      <Input
        aria-label={label}
        aria-invalid={error !== null}
        className="w-52 max-w-full"
        placeholder={placeholder}
        value={text}
        disabled={disabled || ctx.saving === id}
        onChange={(event) => setText(event.target.value)}
        onBlur={commit}
        onKeyDown={(event) => {
          if (event.key === "Enter") commit();
        }}
      />
      {error && (
        <span role="alert" className="max-w-60 text-pretty text-right text-xs text-danger">
          {error}
        </span>
      )}
    </div>
  );
};

/** An on/off device setting, its save shown at the switch. */
const DeviceToggle: React.FC<{
  id: string;
  label: string;
  /** The switch's own name, where the row's is not enough. */
  name?: string;
  description?: React.ReactNode;
  icon?: React.ReactNode;
  checked: boolean;
  ctx: SaveContext;
  patch: (on: boolean) => DevicesSettingsPatch;
}> = ({ id, ctx, patch, ...row }) => (
  <ToggleRow {...row} disabled={ctx.saving === id} onChange={(on) => ctx.save(id, patch(on))} />
);

/** The profiles a platform offers, each a switch-like chip. */
const ProfilesRow: React.FC<{ platform: DevicePlatform; settings: DevicesSettingsValue; disabled?: boolean; ctx: SaveContext }> = ({
  platform,
  settings,
  disabled,
  ctx
}) => {
  const chosen = new Set(settings[platform].profiles);
  const key = `${platform}.profiles`;
  const save = useSave();
  return (
    <SettingRow
      label="Profiles"
      description={platform === "android" ? "The models an emulator is prepared for." : "The models agents and you can pick from."}
      save={save.state}
      stacked
    >
      <div className="flex flex-wrap gap-1.5" role="group" aria-label={`${DEVICE_PLATFORM_LABELS[platform]} profiles`}>
        {deviceProfilesFor(platform).map((profile) => {
          const on = chosen.has(profile.id);
          return (
            <button
              key={profile.id}
              type="button"
              role="checkbox"
              aria-checked={on}
              disabled={disabled || ctx.saving === key}
              onClick={() => save.run(() => ctx.save(key, profilesPatch(settings, platform, profile.id, !on)))}
              className={cn(
                "inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs font-medium transition-colors duration-150 coarse:min-h-10 coarse:px-3",
                "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:opacity-50",
                on
                  ? "border-transparent bg-accent-solid/15 text-accent"
                  : "border-neutral-800 text-neutral-400 can-hover:hover:border-neutral-600 can-hover:hover:text-neutral-200"
              )}
            >
              {on ? <CheckCircle2 size={13} aria-hidden /> : <Circle size={13} aria-hidden />}
              {profile.label}
              <span className="font-normal text-neutral-400">{profile.os}</span>
            </button>
          );
        })}
      </div>
    </SettingRow>
  );
};

// ---------------------------------------------------------------------------
// Readiness and setup
// ---------------------------------------------------------------------------

const STEP_ICON: Readonly<Record<SetupStepIcon, React.ReactNode>> = {
  pending: <Circle size={12} className="text-neutral-500" />,
  spinner: <ActivityPulse size={12} />,
  done: <CheckCircle2 size={12} className="text-ok" />,
  failed: <XCircle size={12} className="text-danger" />,
  skipped: <MinusCircle size={12} className="text-neutral-500" />
};

/** The live install / repair: a bar, the steps, the latest log line. */
const SetupProgress: React.FC<{ platform: DevicePlatform }> = ({ platform }) => {
  const view = setupJobView(useDeviceSetupJob(platform));
  if (!view) return null;
  return (
    <div className="space-y-2.5 px-4 py-3.5" aria-live="polite" data-device-setup={platform}>
      <div className="flex items-center justify-between gap-3">
        <p className={cn("text-ui font-medium", view.running ? "text-neutral-100" : "text-danger")}>{view.title}</p>
        {view.running && view.percent !== null && <span className="text-xs tabular-nums text-neutral-400">{view.percent}%</span>}
      </div>
      {view.running && (
        <div
          className="h-1.5 overflow-hidden rounded-full bg-neutral-800"
          role="progressbar"
          aria-label="Setup progress"
          aria-valuemin={0}
          aria-valuemax={100}
          {...(view.percent !== null ? { "aria-valuenow": view.percent } : {})}
        >
          <div
            className={cn("h-full rounded-full bg-accent-solid transition-[width] duration-500 motion-reduce:transition-none", view.percent === null && "w-1/3 animate-pulse")}
            style={view.percent !== null ? { width: `${view.percent}%` } : undefined}
          />
        </div>
      )}
      {view.steps.length > 0 && (
        <ol className="space-y-1">
          {view.steps.map((step) => (
            <li key={step.id} className="flex items-start gap-2 text-xs">
              <span className="mt-0.5 shrink-0">{STEP_ICON[step.icon]}</span>
              <span className={cn(step.icon === "pending" || step.icon === "skipped" ? "text-neutral-400" : "text-neutral-200")}>{step.label}</span>
              {step.detail && (
                <span className="min-w-0 truncate text-neutral-400" title={step.detail}>
                  {step.detail}
                </span>
              )}
            </li>
          ))}
        </ol>
      )}
      {view.logLine && (
        <p className="truncate rounded-lg bg-neutral-900/70 px-3 py-1.5 font-mono text-xs text-neutral-400" title={view.logLine}>
          {view.logLine}
        </p>
      )}
      {view.error && <Notice tone="danger">{view.error}</Notice>}
    </div>
  );
};

/** One host's checklist, with a fix per item that has one. */
const ReadinessList: React.FC<{ host: DeviceHostSummary; busy: boolean; onFix: (actionId: string) => void }> = ({ host, busy, onFix }) => (
  <>
    {host.readiness.checks
      .filter((check) => !check.id.startsWith("tool:"))
      .map((check) => {
        const badge = READINESS_BADGE[check.state];
        const fix = fixLabel(check);
        return (
          <SettingRow key={check.id} label={check.label} description={check.detail ?? undefined}>
            {fix && check.fixActionId && (
              <Button size="sm" variant="ghost" disabled={busy} onClick={() => onFix(check.fixActionId!)}>
                {fix}
              </Button>
            )}
            <Badge tone={badge.tone}>{badge.text}</Badge>
          </SettingRow>
        );
      })}
  </>
);

const HOST_STATUS_TONE: Readonly<Record<DeviceHostSummary["status"], "ok" | "warn" | "danger" | "info" | "neutral">> = {
  disabled: "neutral",
  "needs-setup": "warn",
  installing: "info",
  starting: "info",
  ready: "ok",
  unreachable: "warn",
  stopping: "neutral",
  failed: "danger"
};

const HOST_STATUS_TEXT: Readonly<Record<DeviceHostSummary["status"], string>> = {
  disabled: "Off",
  "needs-setup": "Needs setup",
  installing: "Installing",
  starting: "Starting",
  ready: "Ready",
  unreachable: "Unreachable",
  stopping: "Stopping",
  failed: "Failed"
};

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

const SimulatorMachineRow: React.FC<{ machine: MachineSummary }> = ({ machine }) => {
  const api = useAppStore((s) => s.api);
  return (
    <ToggleRow
      icon={<Laptop size={16} />}
      label={<span className="block truncate" title={machine.name}>{machine.name}</span>}
      name={`Device simulators on ${machine.name}`}
      description={
        machine.visibility === "hidden"
          ? "Hidden in Machines, so this takes effect once you unhide it."
          : `${MACHINE_OS_LABELS[machine.os]} · ${machine.state === "ready" ? "Connected" : machineStateView(machine).label}`
      }
      checked={machine.capabilities.devices}
      disabled={!api}
      onChange={(devices) => api && updateMachine(api, machine.id, { capabilities: { devices } })}
    />
  );
};

/** One permission per paired machine, even if it supplies several hosts or none. */
const SimulatorMachinesSection: React.FC<{ onMachines: () => void }> = ({ onMachines }) => {
  const { machines, loadError } = useSettingsMachines();
  const paired = machines?.filter((machine) => !machine.self && machine.boxId !== null);
  return (
    <SettingsSection
      title="Your machines"
      description="Where Orquester may set up and run simulators. Turning one off stops the simulators on it."
      actions={
        <Button size="sm" variant="ghost" onClick={onMachines}>
          Manage machines
        </Button>
      }
    >
      {loadError && (
        <div className="px-4 py-3">
          <Notice tone="danger">{loadError}</Notice>
        </div>
      )}
      {!paired && !loadError && <RowsSkeleton rows={2} icon label="Loading machines" />}
      {paired?.length === 0 && !loadError && (
        <EmptyState icon={<Laptop size={22} />} title="No paired machines" description="Pair a computer in Machines to run simulators on it." />
      )}
      {paired?.map((machine) => <SimulatorMachineRow key={machine.id} machine={machine} />)}
    </SettingsSection>
  );
};

/** Every device host in placement order, with its problems. */
const HostsSection: React.FC<{ hosts: readonly DeviceHostSummary[]; settings: DevicesSettingsValue }> = ({ hosts, settings }) => {
  const rows = deviceHostRows(hosts, settings);
  return (
    <SettingsSection
      title="Device hosts"
      description="Where devices run, in the order they are tried."
    >
      {rows.length === 0 ? (
        <EmptyState
          icon={<Server size={22} />}
          title="No device host yet"
          description="Turn on one of your machines above, or a platform below."
        />
      ) : (
        rows.map((row) => (
          <SettingRow
            key={row.id}
            label={
              <span className="inline-flex min-w-0 items-center gap-1.5">
                {row.order !== null ? <span className="shrink-0 text-xs tabular-nums text-neutral-400">{row.order}.</span> : null}
                <span className="truncate" title={row.label}>
                  {row.label}
                </span>
              </span>
            }
            icon={row.owner === "rented" ? <Server size={16} /> : <Laptop size={16} />}
            description={
              <span className="block space-y-1">
                <span className="block">{[row.ownerText, row.platformsText, row.capacityText, row.statusDetail].filter(Boolean).join(" · ")}</span>
                <span className="block">{row.placementText}</span>
                {row.problems.map((problem) => (
                  <span key={problem.code} className="flex items-start gap-1.5 text-neutral-300">
                    <AlertTriangle size={12} aria-hidden className="mt-0.5 shrink-0 text-warn" />
                    <span className="min-w-0 [overflow-wrap:anywhere]">
                      {problem.message}
                      {problem.fix ? (
                        <>
                          {" "}
                          <span className="text-neutral-400">Fix:</span> <span className="select-text font-mono text-neutral-200">{problem.fix}</span>
                        </>
                      ) : null}
                    </span>
                  </span>
                ))}
              </span>
            }
          >
            <Badge tone={HOST_STATUS_TONE[row.status]}>{HOST_STATUS_TEXT[row.status]}</Badge>
          </SettingRow>
        ))
      )}
    </SettingsSection>
  );
};

const AndroidSection: React.FC<{ settings: DevicesSettingsValue; host: DeviceHostSummary | undefined; ctx: SaveContext }> = ({
  settings,
  host,
  ctx
}) => {
  const api = useAppStore((s) => s.api);
  const job = useDeviceSetupJob("android");
  const [starting, setStarting] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const summary = readinessSummary(host?.readiness.checks ?? []);
  const jobRunning = job?.state === "running";
  const setup = (actions?: string[]) => {
    if (!api) return;
    setStarting(true);
    setError(null);
    void startDeviceSetup(api, "android", actions)
      .catch((err) => setError(boxesErrorText(err)))
      .finally(() => setStarting(false));
  };
  const busy = starting || jobRunning;
  const enabled = settings.android.enabled;
  return (
    <SettingsSection
      title="Android on this host"
      actions={
        enabled && host && (summary.canInstall || summary.canRepair) ? (
          <Button size="sm" variant="outline" disabled={busy} onClick={() => setup()}>
            {busy ? <Loader2 size={12} className="animate-spin" /> : <Wrench size={12} />}
            {summary.canInstall ? "Install all" : "Repair"}
          </Button>
        ) : undefined
      }
    >
      <DeviceToggle
        id="android.enabled"
        label="Android emulators"
        name="Enable Android"
        icon={<Smartphone size={16} />}
        description="Agents and the Device panel can open Android devices. Needs Linux with KVM."
        checked={enabled}
        ctx={ctx}
        patch={(on) => ({ android: { enabled: on } })}
      />
      {error && (
        <div className="px-4 py-3">
          <Notice tone="danger">{error}</Notice>
        </div>
      )}
      {enabled && host && (
        <SettingRow
          label={host.label}
          description={[host.statusDetail, summary.label, host.capacity.total > 0 ? `${host.capacity.used} of ${host.capacity.total} devices running` : null]
            .filter(Boolean)
            .join(" · ")}
          icon={<Server size={16} />}
        >
          <Badge tone={HOST_STATUS_TONE[host.status]}>{HOST_STATUS_TEXT[host.status]}</Badge>
        </SettingRow>
      )}
      {enabled && host && <ReadinessList host={host} busy={busy} onFix={(actionId) => setup([actionId])} />}
      {enabled && <SetupProgress platform="android" />}
      {enabled && (summary.canInstall || summary.canRepair || jobRunning) && (
        <p className="px-4 py-3 text-xs leading-relaxed text-neutral-400">
          Installing accepts the Android SDK licence.{" "}
          <a href={ANDROID_LICENCE_URL} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 text-neutral-200 underline decoration-neutral-600 underline-offset-2">
            Read the terms
            <ExternalLink size={11} aria-hidden />
          </a>
        </p>
      )}
      {enabled && <ProfilesRow platform="android" settings={settings} ctx={ctx} />}
      {enabled && (
        <SettingRow
          label="Most devices at once"
          description="Fewer when memory or cores run short."
          htmlFor="devices-android.maxLocalDevices"
        >
          <NumberField
            id="android.maxLocalDevices"
            label="Most devices at once"
            value={settings.android.maxLocalDevices}
            limits={DEVICES_SETTINGS_LIMITS.maxLocalDevices}
            ctx={ctx}
            patch={(value) => ({ android: { maxLocalDevices: value } })}
          />
        </SettingRow>
      )}
    </SettingsSection>
  );
};

/** One running Mac host: its cost so far and Destroy. */
const MacHostRow: React.FC<{ host: DeviceHostSummary; now: number; onDestroy: (host: DeviceHostSummary) => void; destroying: boolean }> = ({
  host,
  now,
  onDestroy,
  destroying
}) => {
  const view = macHostView(host, now);
  return (
    <SettingRow label={host.label} icon={<Apple size={16} />} description={[view.line, `${host.capacity.used} of ${host.capacity.total} simulators`].filter(Boolean).join(" · ")}>
      {view.countdown && <Badge>{view.countdown}</Badge>}
      <Badge tone={HOST_STATUS_TONE[host.status]}>{HOST_STATUS_TEXT[host.status]}</Badge>
      <Button size="sm" variant="ghost" className="-mr-2.5 coarse:-mr-3.5" disabled={destroying || host.status === "stopping"} onClick={() => onDestroy(host)} aria-label={`Destroy ${host.label}`}>
        {destroying ? <Loader2 size={12} className="animate-spin" /> : <Trash2 size={12} />}
        Destroy
      </Button>
    </SettingRow>
  );
};

/** One own Mac's "Virtual iPhones (research)": the switch behind its notice, then its firmware and checklist. */
const ResearchMacRows: React.FC<{
  mac: DeviceHostSummary;
  research: DeviceHostSummary | undefined;
  settings: DevicesSettingsValue;
  busy: boolean;
  ctx: SaveContext;
  onFix: (hostId: string, actionId: string) => void;
}> = ({ mac, research, settings, busy, ctx, onFix }) => {
  const boxId = mac.box!.boxId;
  const entry = settings.research.vphoneHosts[boxId];
  const patch = (changes: { enabled?: boolean; iphoneSource?: string | null; cloudosSource?: string | null }): DevicesSettingsPatch => ({ research: { vphoneHosts: { [boxId]: changes } } });
  return (
    <>
      <DeviceToggle
        id={`research.${boxId}.enabled`}
        label={`${VPHONE_RESEARCH_LABEL} · ${mac.label}`}
        name={`${VPHONE_RESEARCH_LABEL} on ${mac.label}`}
        description={VPHONE_RESEARCH_NOTICE}
        checked={entry?.enabled === true}
        ctx={ctx}
        patch={(enabled) => patch({ enabled })}
      />
      {entry?.enabled === true && (
        <>
          <SettingRow label="iPhone firmware (IPSW)" description="A path on that Mac, or a download link.">
            <TextField
              id={`research.${boxId}.iphoneSource`}
              label={`iPhone firmware (IPSW) on ${mac.label}`}
              value={entry.iphoneSource}
              placeholder="/path/to/iPhone.ipsw"
              ctx={ctx}
              patch={(iphoneSource) => patch({ iphoneSource })}
            />
          </SettingRow>
          <SettingRow label="cloudOS firmware (IPSW)" description="A path on that Mac, or a download link.">
            <TextField
              id={`research.${boxId}.cloudosSource`}
              label={`cloudOS firmware (IPSW) on ${mac.label}`}
              value={entry.cloudosSource}
              placeholder="/path/to/cloudOS.ipsw"
              ctx={ctx}
              patch={(cloudosSource) => patch({ cloudosSource })}
            />
          </SettingRow>
          {research && <ReadinessList host={research} busy={busy} onFix={(actionId) => onFix(research.id, actionId)} />}
        </>
      )}
    </>
  );
};

const IosSection: React.FC<{ settings: DevicesSettingsValue; hosts: readonly DeviceHostSummary[]; ctx: SaveContext }> = ({
  settings,
  hosts,
  ctx
}) => {
  const api = useAppStore((s) => s.api);
  const boxesOn = useBoxesEnabled();
  const providers = useBoxProviders();
  const openBoxes = useOpenBoxesSettings();
  const ios = settings.ios;
  const providerId = ios.provider;
  const provider = providers?.find((entry) => entry.id === providerId);
  const providerReady = boxesOn && provider?.status === "connected";
  const [sizes, setSizes] = React.useState<readonly BoxSizeOffer[] | null>(null);
  const [destroyTarget, setDestroyTarget] = React.useState<DeviceHostSummary | null>(null);
  const [destroying, setDestroying] = React.useState<string | null>(null);
  const running = macHosts(hosts);
  const now = useNow(30_000, running.length > 0);
  const ownMacs = ownMacHosts(hosts);
  const setupRunning = useDeviceSetupJob("ios")?.state === "running";
  const [settingUp, setSettingUp] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const sizeSave = useSave();
  const setUpResearchHost = (hostId: string, actionId: string) => {
    if (!api) return;
    setSettingUp(true);
    setError(null);
    void startDeviceSetup(api, "ios", [actionId], hostId)
      .catch((err) => setError(boxesErrorText(err)))
      .finally(() => setSettingUp(false));
  };

  React.useEffect(() => {
    if (api && boxesOn && providers === null) void loadBoxProviders(api).catch(() => undefined);
  }, [api, boxesOn, providers]);

  React.useEffect(() => {
    if (!api || !providerReady || !isBoxProviderId(providerId)) return;
    const controller = new AbortController();
    void loadBoxOffers(api, providerId, "macos", { signal: controller.signal })
      .then((offers) => setSizes(offers.sizes))
      .catch(() => {
        if (!controller.signal.aborted) setSizes(null);
      });
    return () => controller.abort();
  }, [api, providerReady, providerId]);

  const sizeOffer = sizes?.find((size) => size.id === ios.size);
  const hourly = sizeOffer?.hourlyUsd ?? null;
  const destroy = (host: DeviceHostSummary) => {
    if (!api) return;
    setDestroyTarget(null);
    setDestroying(host.id);
    setError(null);
    void api
      .destroyDeviceHost(host.id)
      .catch((err) => setError(boxesErrorText(err)))
      .finally(() => setDestroying(null));
  };
  const enabled = ios.enabled;
  const rentDisabled = !providerReady;

  return (
    <SettingsSection title="iPhone and iPad" description="On your own Mac, or on a rented one that every chat shares.">
      <DeviceToggle
        id="ios.enabled"
        label="iOS simulators"
        name="Enable iPhone & iPad"
        icon={<Apple size={16} />}
        description="Agents and the Device panel can open iPhones and iPads."
        checked={enabled}
        ctx={ctx}
        patch={(on) => ({ ios: { enabled: on } })}
      />
      {error && (
        <div className="px-4 py-3">
          <Notice tone="danger">{error}</Notice>
        </div>
      )}
      {enabled && !providerReady && (
        <div className="px-4 py-3">
          <Notice
            tone="warn"
            title={!boxesOn ? "Ephemeral AI VMs is off" : `${provider?.label ?? "Blacksmith"} is not set up`}
            action={
              <Button size="sm" variant="outline" onClick={openBoxes}>
                Set up in Plugins
              </Button>
            }
          >
            Macs are rented through Ephemeral AI VMs. Connect {provider?.label ?? "Blacksmith"} there first.
          </Notice>
        </div>
      )}
      {enabled && (
        <>
          <SettingRow
            label="Provider"
            description={provider ? `${provider.label}${provider.status === "connected" ? " · connected" : ""}` : "Blacksmith"}
          >
            <Badge tone={providerReady ? "ok" : "warn"}>{providerReady ? "Ready" : "Not set up"}</Badge>
          </SettingRow>
          <SettingRow
            label="Size"
            description={hourly !== null ? `About ${formatHourlyRate(hourly)} while a host runs.` : "The macOS box each host rents."}
            save={sizeSave.state}
          >
            {sizes && sizes.length > 0 ? (
              <SelectField
                aria-label="Mac host size"
                value={ios.size}
                disabled={rentDisabled || ctx.saving === "ios.size"}
                onChange={(event) => {
                  const size = event.target.value;
                  sizeSave.run(() => ctx.save("ios.size", { ios: { size } }));
                }}
              >
                {!sizeOffer && <option value={ios.size}>{ios.size}</option>}
                {sizes.map((size) => (
                  <option key={size.id} value={size.id}>
                    {size.label} · {size.vcpu} vCPU · {size.ramGb} GB{size.hourlyUsd !== null ? ` · ${formatHourlyRate(size.hourlyUsd)}` : ""}
                  </option>
                ))}
              </SelectField>
            ) : (
              <TextField
                id="ios.size"
                label="Mac host size"
                value={ios.size}
                placeholder="blacksmith-6vcpu-macos-26"
                disabled={rentDisabled}
                ctx={ctx}
                patch={(value) => ({ ios: { size: value ?? ios.size } })}
              />
            )}
          </SettingRow>
          <SettingsFold label="Limits" description="How long a rented Mac lives, and how many simulators it runs.">
            <SettingRow label="Lifetime" description="A Mac host is destroyed at this age, in use or not.">
              <NumberField
                id="ios.lifetimeMinutes"
                label="Lifetime in minutes"
                suffix="min"
                value={ios.lifetimeMinutes}
                limits={DEVICES_SETTINGS_LIMITS.lifetimeMinutes}
                disabled={rentDisabled}
                ctx={ctx}
                patch={(value) => ({ ios: { lifetimeMinutes: value } })}
              />
            </SettingRow>
            <SettingRow
              label="Idle teardown"
              description="Any rented host with no device for this long is destroyed, Mac or Linux."
            >
              <NumberField
                id="ios.idleTeardownMinutes"
                label="Idle teardown in minutes"
                suffix="min"
                value={settings.pool.idleTeardownMinutes}
                limits={DEVICES_SETTINGS_LIMITS.idleTeardownMinutes}
                disabled={rentDisabled}
                ctx={ctx}
                patch={(value) => ({ pool: { idleTeardownMinutes: value } })}
              />
            </SettingRow>
            <SettingRow label="Simulators per host" description="At most. Beyond that a second host is rented.">
              <NumberField
                id="ios.maxSimulatorsPerHost"
                label="Simulators per host"
                value={ios.maxSimulatorsPerHost}
                limits={DEVICES_SETTINGS_LIMITS.maxSimulatorsPerHost}
                disabled={rentDisabled}
                ctx={ctx}
                patch={(value) => ({ ios: { maxSimulatorsPerHost: value } })}
              />
            </SettingRow>
          </SettingsFold>
          <SettingRow
            label="Renting Mac hosts"
            description={
              settings.pool.rentWithoutAsking
                ? `Without asking, up to $${settings.pool.monthlyCapUsd} a month. Change it under Fleet.`
                : "An agent asks you in its chat before renting one. Change it under Fleet."
            }
          />
          <ProfilesRow platform="ios" settings={settings} ctx={ctx} />
        </>
      )}
      {(enabled || running.length > 0) &&
        (running.length === 0 ? (
          providerReady ? (
            <EmptyState icon={<Apple size={22} />} title="No Mac host running" description={noMacHostText(hourly).replace(/^No Mac host running — /, "")} className="py-5" />
          ) : null
        ) : (
          running.map((host) => <MacHostRow key={host.id} host={host} now={now} destroying={destroying === host.id} onDestroy={setDestroyTarget} />)
        ))}
      {enabled &&
        ownMacs.map((mac) => (
          <ResearchMacRows
            key={mac.id}
            mac={mac}
            research={hosts.find((host) => host.research === true && host.box?.boxId === mac.box?.boxId)}
            settings={settings}
            busy={settingUp || setupRunning}
            ctx={ctx}
            onFix={setUpResearchHost}
          />
        ))}
      {enabled && ownMacs.length > 0 && <SetupProgress platform="ios" />}
      <ConfirmDialog
        open={destroyTarget !== null}
        title="Destroy this Mac host?"
        message={
          destroyTarget
            ? `${destroyTarget.label} and its ${destroyTarget.capacity.used === 1 ? "simulator" : `${destroyTarget.capacity.used} simulators`} go away; chats using them see their devices as lost.`
            : ""
        }
        confirmLabel="Destroy"
        onConfirm={() => destroyTarget && destroy(destroyTarget)}
        onCancel={() => setDestroyTarget(null)}
      />
    </SettingsSection>
  );
};

const AgentsSection: React.FC<{ settings: DevicesSettingsValue; ctx: SaveContext }> = ({ settings, ctx }) => {
  const openSettings = useAppStore((s) => s.openSettings);
  return (
    <SettingsSection title="Agents">
      <DeviceToggle
        id="agents.enabled"
        label="Let agents use devices"
        description={
          <>
            Chats get tools to open, drive and screenshot a device.{" "}
            <button
              type="button"
              className="rounded text-neutral-300 underline decoration-neutral-600 underline-offset-2 can-hover:hover:text-neutral-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:-my-2.5 coarse:py-2.5"
              onClick={() => openSettings("agent-tools")}
            >
              Agent tools settings
            </button>
          </>
        }
        checked={settings.agents.enabled}
        ctx={ctx}
        patch={(on) => ({ agents: { enabled: on } })}
      />
      <DeviceToggle
        id="agents.followAgentDevices"
        label="Show the device when an agent opens one"
        description="Opens the Device panel, unless you closed it for that chat."
        checked={settings.agents.followAgentDevices}
        ctx={ctx}
        patch={(on) => ({ agents: { followAgentDevices: on } })}
      />
      <SettingRow label="Release idle devices after" description="When neither the agent nor you have used it for this long.">
        <NumberField
          id="leaseIdleMinutes"
          label="Release idle devices after, in minutes"
          suffix="min"
          value={settings.leaseIdleMinutes}
          limits={DEVICES_SETTINGS_LIMITS.leaseIdleMinutes}
          ctx={ctx}
          patch={(value) => ({ leaseIdleMinutes: value })}
        />
      </SettingRow>
      <SettingRow label="Devices per chat" description="The most one chat may hold at once.">
        <NumberField
          id="maxLeasesPerChat"
          label="Devices per chat"
          value={settings.maxLeasesPerChat}
          limits={DEVICES_SETTINGS_LIMITS.maxLeasesPerChat}
          ctx={ctx}
          patch={(value) => ({ maxLeasesPerChat: value })}
        />
      </SettingRow>
    </SettingsSection>
  );
};

const ToolsSection: React.FC<{ hosts: readonly DeviceHostSummary[] }> = ({ hosts }) => {
  const rows = toolRows(hosts);
  const multiHost = new Set(rows.map((row) => row.hostLabel)).size > 1;
  return (
    <SettingsSection title="Tools" description="What each host runs to drive its devices.">
      {rows.length === 0 ? (
        <p className="px-4 py-3 text-xs text-neutral-400">Shown once the host has been checked.</p>
      ) : (
        rows.map((row) => {
          const badge = READINESS_BADGE[row.state];
          return (
            <SettingRow
              key={row.id}
              label={row.label}
              description={[row.detail, multiHost ? row.hostLabel : null].filter(Boolean).join(" · ") || undefined}
            >
              <Badge tone={badge.tone}>{row.state === "ok" ? "Installed" : badge.text}</Badge>
            </SettingRow>
          );
        })
      )}
    </SettingsSection>
  );
};

const FleetSection: React.FC<{ settings: DevicesSettingsValue; ctx: SaveContext }> = ({ settings, ctx }) => {
  const placementSave = useSave();
  const poolSummary = useDevicesState((s) => s.pool);
  const pool = settings.pool;
  const L = DEVICES_SETTINGS_LIMITS;
  return (
    <SettingsSection>
      <SettingsFold label="Fleet (preview)" description="Rent hosts as a pool, with caps on how many and how much.">
        {poolSummary && (
          <SettingRow
            label="Pool now"
            description={`${poolSummary.hosts} host${poolSummary.hosts === 1 ? "" : "s"} · ${poolSummary.capacity.used} of ${poolSummary.capacity.total} devices · ${formatHourlyRate(poolSummary.hourlyUsd)}${poolSummary.queue > 0 ? ` · ${poolSummary.queue} waiting` : ""}`}
          />
        )}
        <SettingRow label="Placement" description={PLACEMENT_HINTS[pool.placement]} save={placementSave.state} stacked>
          <SegmentedControl<DevicePlacementMode>
            ariaLabel="Placement"
            value={pool.placement}
            options={DEVICE_PLACEMENT_MODES.map((mode) => ({ value: mode, label: PLACEMENT_LABELS[mode] }))}
            onChange={(mode) => placementSave.run(() => ctx.save("pool.placement", { pool: { placement: mode } }))}
          />
        </SettingRow>
        <SettingRow label="Pool provider" description="The box provider pool hosts are rented from; blank: none.">
          <TextField id="pool.provider" label="Pool provider" value={pool.provider} placeholder="none" ctx={ctx} patch={(value) => ({ pool: { provider: value } })} />
        </SettingRow>
        <SettingRow label="Android host size" description="Linux (KVM) size; blank: the provider's default.">
          <TextField
            id="pool.androidSize"
            label="Android host size"
            value={pool.androidSize}
            placeholder="provider default"
            ctx={ctx}
            patch={(value) => ({ pool: { androidSize: value } })}
          />
        </SettingRow>
        <SettingRow label="Android host lifetime" description="A rented Linux host is destroyed at this age, devices or not.">
          <NumberField
            id="pool.androidLifetimeMinutes"
            label="Android host lifetime in minutes"
            suffix="min"
            value={pool.androidLifetimeMinutes}
            limits={L.lifetimeMinutes}
            ctx={ctx}
            patch={(value) => ({ pool: { androidLifetimeMinutes: value } })}
          />
        </SettingRow>
        <SettingRow label="iOS host size" description="macOS size; blank: the Mac host size above.">
          <TextField id="pool.iosSize" label="iOS host size" value={pool.iosSize} placeholder="same as Mac hosts" ctx={ctx} patch={(value) => ({ pool: { iosSize: value } })} />
        </SettingRow>
        <SettingRow label="Most pool hosts">
          <NumberField id="pool.maxHosts" label="Most pool hosts" value={pool.maxHosts} limits={L.maxHosts} ctx={ctx} patch={(value) => ({ pool: { maxHosts: value } })} />
        </SettingRow>
        <SettingRow label="Hourly cap" description="The pool's summed cost per hour.">
          <NumberField
            id="pool.maxHourlyUsd"
            label="Hourly cap in US dollars"
            prefix="$"
            suffix="/h"
            integer={false}
            value={pool.maxHourlyUsd}
            limits={L.maxHourlyUsd}
            ctx={ctx}
            patch={(value) => ({ pool: { maxHourlyUsd: value } })}
          />
        </SettingRow>
        <SettingRow label="Warm Android hosts" description="Ready hosts kept running for fast opens.">
          <NumberField
            id="pool.minWarmHosts.android"
            label="Warm Android hosts"
            value={pool.minWarmHosts.android}
            limits={L.minWarmHosts}
            ctx={ctx}
            patch={(value) => ({ pool: { minWarmHosts: { android: value } } })}
          />
        </SettingRow>
        <SettingRow label="Warm iOS hosts">
          <NumberField
            id="pool.minWarmHosts.ios"
            label="Warm iOS hosts"
            value={pool.minWarmHosts.ios}
            limits={L.minWarmHosts}
            ctx={ctx}
            patch={(value) => ({ pool: { minWarmHosts: { ios: value } } })}
          />
        </SettingRow>
        <SettingRow label="Idle teardown" description="A rented host with no device for this long is destroyed, except warm ones. The same setting as under iPhone and iPad.">
          <NumberField
            id="pool.idleTeardownMinutes"
            label="Idle teardown in minutes"
            suffix="min"
            value={pool.idleTeardownMinutes}
            limits={L.idleTeardownMinutes}
            ctx={ctx}
            patch={(value) => ({ pool: { idleTeardownMinutes: value } })}
          />
        </SettingRow>
        <SettingRow label="Wait for room" description="How long a request above the caps waits before failing.">
          <NumberField
            id="pool.capacityWaitSeconds"
            label="Wait for room in seconds"
            suffix="s"
            value={pool.capacityWaitSeconds}
            limits={L.capacityWaitSeconds}
            ctx={ctx}
            patch={(value) => ({ pool: { capacityWaitSeconds: value } })}
          />
        </SettingRow>
        <DeviceToggle
          id="pool.rentWithoutAsking"
          label="Rent device hosts without asking"
          description="Within the caps, for Mac and Linux hosts alike."
          checked={pool.rentWithoutAsking}
          ctx={ctx}
          patch={(on) => ({ pool: { rentWithoutAsking: on } })}
        />
        <SettingRow label="Monthly cap" description="Counts this month's spend and all the time running and new hosts are booked for. Above it, renting asks again.">
          <NumberField
            id="pool.monthlyCapUsd"
            label="Monthly cap in US dollars"
            prefix="$"
            integer={false}
            value={pool.monthlyCapUsd}
            limits={L.monthlyCapUsd}
            disabled={!pool.rentWithoutAsking}
            ctx={ctx}
            patch={(value) => ({ pool: { monthlyCapUsd: value } })}
          />
        </SettingRow>
      </SettingsFold>
    </SettingsSection>
  );
};

// ---------------------------------------------------------------------------
// The page
// ---------------------------------------------------------------------------

export const DevicesSettings: React.FC = () => {
  const api = useAppStore((s) => s.api);
  const openSettings = useAppStore((s) => s.openSettings);
  const enabled = useDevicesEnabled();
  const loaded = useDevicesLoaded();
  const settings = useDevicesSettings();
  const hosts = useDeviceHosts();
  const [error, setError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (enabled && api && !loaded) void loadDevices(api).catch((err) => setError(boxesErrorText(err)));
  }, [enabled, api, loaded]);

  const ctx = React.useMemo<SaveContext>(
    () => ({
      saving,
      save: (key, patch) => {
        if (!api) return Promise.resolve();
        setSaving(key);
        return updateDevicesSettings(api, patch).finally(() => setSaving((current) => (current === key ? null : current)));
      }
    }),
    [api, saving]
  );

  if (!enabled) {
    return (
      <SettingsPage title="Devices" description="iOS simulators and Android emulators beside your chats.">
        <EmptyState
          icon={<Smartphone size={22} />}
          title="Device simulators is off"
          description="Turn the plugin on, and agents can open an iPhone or an Android phone beside your chat."
          action={
            <Button size="sm" onClick={() => openSettings("plugins")}>
              Open Plugins
            </Button>
          }
          className="py-14"
        />
      </SettingsPage>
    );
  }

  const localHost = hosts.find((host) => host.kind === "local" && host.platforms.includes("android"));

  return (
    <SettingsPage title="Devices" description="iOS simulators and Android emulators beside your chats.">
      {error && <Notice tone="danger" title="Could not load the device settings">{error}</Notice>}
      <SimulatorMachinesSection onMachines={() => openSettings("machines")} />
      {!settings ? (
        !error && <RowsSkeleton rows={6} icon label="Loading device settings" />
      ) : (
        <>
          <HostsSection hosts={hosts} settings={settings} />
          <AndroidSection settings={settings} host={localHost} ctx={ctx} />
          <IosSection settings={settings} hosts={hosts} ctx={ctx} />
          <AgentsSection settings={settings} ctx={ctx} />
          <ToolsSection hosts={hosts} />
          <FleetSection settings={settings} ctx={ctx} />
        </>
      )}
    </SettingsPage>
  );
};
