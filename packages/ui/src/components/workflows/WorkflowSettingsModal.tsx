/**
 * A workflow's settings (workflows spec §3.1, §5.10, §5.11, §7.2): where it
 * runs (an existing project, or a temporary one per run), what happens when a
 * trigger fires while it is still running, its time zone, run timeout,
 * notifications, how long a failed temporary project is kept, and its secrets.
 * Every change is an edit of the draft — autosaved and undoable like the rest.
 */

import React, { useEffect, useId, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, KeyRound, Search } from "lucide-react";

import { isValidTimeZone, type Workflow, type WorkflowProject, type WorkflowSettings } from "@orquester/api";

import { useMediaQuery } from "../../hooks/use-media-query";
import { cn } from "../../lib/cn";
import type { WorkflowEditor } from "../../lib/workflows/editor-store";
import { browserTimeZone } from "../../lib/workflows/templates";
import { useAppStore } from "../../store/app";
import { WorkspaceRepoPicker } from "./RepoPicker";
import { DialogHeader } from "../right-rail/workflows/dialog-parts";
import { Modal } from "../ui/modal";
import { Field, FOCUS_RING, INPUT_CLASS, NumberInput, Section, Segmented, SelectInput, SmallButton, TextArea, TextInput, ToggleRow } from "./ui/controls";
import { ProjectSelect } from "./ui/ProjectSelect";
import { usePhoneLayout } from "./phone/phone-context";

export { browserTimeZone };

/** Every IANA zone this runtime knows (a short list when it cannot say). */
export function timeZones(): string[] {
  const intl = Intl as unknown as { supportedValuesOf?: (key: string) => string[] };
  try {
    const all = intl.supportedValuesOf?.("timeZone");
    if (all && all.length > 0) return all.includes("UTC") ? all : ["UTC", ...all];
  } catch {
    // fall through
  }
  return ["UTC", "Europe/London", "Europe/Madrid", "Europe/Berlin", "America/New_York", "America/Los_Angeles", "Asia/Tokyo", "Australia/Sydney"];
}

/** The chosen zone, and under it, once asked for, every other one: a list of four hundred is not a setting to scroll past. */
const TimeZonePicker: React.FC<{ value: string; onChange: (zone: string) => void }> = ({ value, onChange }) => {
  const [open, setOpen] = useState(false);
  const local = browserTimeZone();
  return (
    <div className="space-y-1.5">
      <button
        type="button"
        aria-expanded={open}
        aria-label={`Time zone: ${value.replace(/_/g, " ")}`}
        onClick={() => setOpen(!open)}
        className={cn(INPUT_CLASS, "flex items-center gap-2 text-left", FOCUS_RING)}
      >
        <span className="min-w-0 flex-1 truncate">{value.replace(/_/g, " ")}</span>
        {value === local ? <span className="shrink-0 text-xs text-neutral-400">this device</span> : null}
        <ChevronDown size={14} aria-hidden className={cn("shrink-0 text-neutral-400 transition-transform duration-150 motion-reduce:transition-none", open && "rotate-180")} />
      </button>
      {open ? (
        <TimeZoneList
          value={value}
          onChange={(zone) => {
            onChange(zone);
            setOpen(false);
          }}
        />
      ) : null}
    </div>
  );
};

const TimeZoneList: React.FC<{ value: string; onChange: (zone: string) => void }> = ({ value, onChange }) => {
  const [query, setQuery] = useState("");
  const zones = useMemo(timeZones, []);
  const local = browserTimeZone();
  const listRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    // Open on the chosen zone, not on "Africa/Abidjan".
    const list = listRef.current;
    const chosen = list?.querySelector<HTMLElement>('[aria-selected="true"]');
    if (list && chosen) list.scrollTop = chosen.offsetTop - 48;
  }, []);
  const shown = useMemo(() => {
    const needle = query.trim().toLowerCase().replace(/\s+/g, "_");
    const list = needle ? zones.filter((zone) => zone.toLowerCase().includes(needle)) : zones;
    return list;
  }, [query, zones]);
  return (
    <div className="animate-fade-in rounded-lg border border-neutral-800 motion-reduce:animate-none">
      <div className="relative p-1.5 pb-0">
        <Search size={14} aria-hidden className="pointer-events-none absolute left-4 top-1/2 z-[1] -translate-y-1/2 text-neutral-500" />
        <TextInput value={query} onValue={setQuery} autoFocus placeholder="Search time zones" aria-label="Search time zones" className="pl-8" />
      </div>
      <div ref={listRef} role="listbox" aria-label="Time zones" className="relative max-h-48 overflow-y-auto overscroll-contain p-1.5">
        {!zones.includes(value) ? (
          <div className="px-2 py-1 text-xs text-danger">“{value}” is not a zone this browser knows.</div>
        ) : null}
        {shown.map((zone) => (
          <button
            key={zone}
            type="button"
            role="option"
            aria-selected={zone === value}
            onClick={() => onChange(zone)}
            className={cn(
              "flex w-full min-w-0 items-center justify-between gap-2 rounded-md px-2 py-1 text-left text-ui focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:min-h-10",
              zone === value ? "bg-neutral-800 text-neutral-50" : "text-neutral-300 can-hover:hover:bg-neutral-800/60"
            )}
          >
            <span className="min-w-0 flex-1 truncate">{zone.replace(/_/g, " ")}</span>
            {zone === local ? <span className="shrink-0 text-xs text-neutral-400">this device</span> : null}
            {zone === value ? <Check size={14} aria-hidden className="shrink-0 text-accent" /> : null}
          </button>
        ))}
        {shown.length === 0 ? <div className="px-2 py-1.5 text-ui text-neutral-400">No zone matches.</div> : null}
      </div>
    </div>
  );
};

export interface WorkflowSettingsModalProps {
  open: boolean;
  onClose: () => void;
  editor: WorkflowEditor;
  workflow: Workflow;
  readOnly: boolean;
  onOpenSecrets: () => void;
  /** The project a switch back to "existing" starts with (the tab's). */
  defaultProjectPath: string;
}

export const WorkflowSettingsModal: React.FC<WorkflowSettingsModalProps> = ({
  open,
  onClose,
  editor,
  workflow,
  readOnly,
  onOpenSecrets,
  defaultProjectPath
}) => {
  const ids = useId();
  // The modal portals out of the editor's `wf-touch` box: on a phone — or any touch screen (a tablet
  // on its side gets the desktop layout) — its fields take the finger sizes here.
  const phone = usePhoneLayout();
  const coarse = useMediaQuery("(pointer: coarse)");
  const workspaces = useAppStore((state) => state.workspaces);
  const liveWorkspaces = useMemo(() => workspaces.filter((ws) => !ws.isArchived), [workspaces]);
  const settings = workflow.settings;
  const project = workflow.project;

  const setSettings = (patch: Partial<WorkflowSettings>, key: string): void => {
    if (readOnly) return;
    editor.change((draft) => ({ ...draft, settings: { ...draft.settings, ...patch } }), { coalesce: `settings:${key}` });
  };
  const setProject = (next: WorkflowProject, key: string): void => {
    if (readOnly) return;
    editor.change((draft) => ({ ...draft, project: next }), { coalesce: `project:${key}` });
  };
  const setDescription = (description: string): void => {
    if (readOnly) return;
    editor.change(
      (draft) => {
        const { description: _old, ...rest } = draft;
        return description ? { ...rest, description } : (rest as Workflow);
      },
      { coalesce: "description" }
    );
  };

  return (
    <Modal open={open} onClose={onClose} className="max-h-[calc(100dvh-1.5rem)] max-w-xl flex-col sm:max-h-[88vh]">
      <DialogHeader title="Workflow settings" subtitle={workflow.name} onClose={onClose} />
      <fieldset
        disabled={readOnly}
        // `min-w-0`: a fieldset is at least as wide as its widest child by default, which pushed a
        // segmented control's long options past a phone's edge.
        className={cn("min-h-0 min-w-0 flex-1 overflow-y-auto overscroll-contain", (phone || coarse) && "wf-touch", phone && "pb-[env(safe-area-inset-bottom)]")}
        data-keyboard-surface=""
      >
        <Section className="px-5" title="About">
          <Field label="Description" htmlFor={`${ids}-description`}>
            <TextArea
              id={`${ids}-description`}
              value={workflow.description ?? ""}
              onValue={setDescription}
              rows={2}
              placeholder="What this workflow is for"
            />
          </Field>
        </Section>

        <Section className="px-5" title="Where it runs">
          <Segmented
            label="Project kind"
            // Long labels flow onto a second row on a narrow phone instead of truncating.
            wrap
            value={project.kind}
            onChange={(kind) =>
              setProject(
                kind === "existing"
                  ? { kind: "existing", projectPath: defaultProjectPath }
                  : { kind: "temp", workspace: liveWorkspaces[0]?.name ?? "", source: { kind: "empty" } },
                "kind"
              )
            }
            options={[
              { id: "existing", label: "An existing project" },
              { id: "temp", label: "A temporary project per run" }
            ]}
          />
          {project.kind === "existing" ? (
            <Field label="Project" htmlFor={`${ids}-project`}>
              <ProjectSelect
                id={`${ids}-project`}
                value={project.projectPath}
                onChange={(projectPath) => setProject({ kind: "existing", projectPath }, "path")}
                ariaLabel="Project"
              />
            </Field>
          ) : (
            <div className="space-y-3">
              <Field label="Workspace" hint="Each run gets a fresh project here; it is deleted after a successful run.">
                <SelectInput value={project.workspace} aria-label="Workspace" onValue={(workspace) => setProject({ ...project, workspace }, "workspace")}>
                  {!liveWorkspaces.some((ws) => ws.name === project.workspace) ? <option value={project.workspace}>{project.workspace || "Choose a workspace"}</option> : null}
                  {liveWorkspaces.map((ws) => (
                    <option key={ws.name} value={ws.name}>
                      {ws.name}
                    </option>
                  ))}
                </SelectInput>
              </Field>
              <Segmented
                label="Starts from"
                size="sm"
                value={project.source.kind}
                onChange={(kind) => setProject({ ...project, source: kind === "empty" ? { kind: "empty" } : { kind: "clone", url: "" } }, "source")}
                options={[
                  { id: "empty", label: "An empty folder" },
                  { id: "clone", label: "A clone" }
                ]}
              />
              {project.source.kind === "clone" ? (
                <div className="space-y-3">
                  <WorkspaceRepoPicker
                    workspace={project.workspace}
                    value={project.source.url}
                    urlInputClassName="font-mono text-xs"
                    onChange={(url) => {
                      const source = project.source as { kind: "clone"; url: string; ref?: string };
                      setProject({ ...project, source: { ...source, url } }, "url");
                    }}
                  />
                  <Field label="Branch, tag or commit (optional)">
                    <TextInput
                      value={project.source.ref ?? ""}
                      placeholder="Default branch"
                      className="font-mono text-xs"
                      onValue={(ref) => {
                        const source = project.source as { kind: "clone"; url: string };
                        setProject({ ...project, source: ref ? { kind: "clone", url: source.url, ref } : { kind: "clone", url: source.url } }, "ref");
                      }}
                    />
                  </Field>
                </div>
              ) : null}
              <Field label="Keep a failed run's project for" hint="So you can look at what went wrong; 0 deletes it at once.">
                <NumberInput
                  value={settings.keepFailedTempDays}
                  onValue={(days) => setSettings({ keepFailedTempDays: Math.round(days ?? 3) }, "keep")}
                  min={0}
                  max={30}
                  suffix="days"
                  className="w-32"
                  allowEmpty={false}
                  aria-label="Days to keep a failed run's project"
                />
              </Field>
            </div>
          )}
        </Section>

        <Section className="px-5" title="When it is already running">
          <Segmented
            label="Overlap"
            // Long labels flow onto a second row on a narrow phone instead of truncating.
            wrap
            value={settings.overlap}
            onChange={(overlap) => setSettings({ overlap }, "overlap")}
            options={[
              { id: "skip", label: "Skip the new run" },
              { id: "queue", label: "Queue one" },
              { id: "parallel", label: "Run in parallel" }
            ]}
          />
          {settings.overlap === "parallel" ? (
            <Field label="At most, at once">
              <NumberInput
                value={settings.maxConcurrent}
                onValue={(maxConcurrent) => setSettings({ maxConcurrent: Math.round(maxConcurrent ?? 2) }, "concurrent")}
                min={1}
                max={8}
                suffix="runs"
                className="w-32"
                allowEmpty={false}
                aria-label="Maximum concurrent runs"
              />
            </Field>
          ) : (
            <p className="text-xs text-neutral-400">
              {settings.overlap === "skip"
                ? "A trigger that fires mid-run is recorded as skipped. Run now can still run it anyway."
                : "At most one fire waits; it starts when the running one ends."}
            </p>
          )}
        </Section>

        <Section className="px-5" title="Timing">
          <Field label="Time zone" hint="Schedules and Wait-until times are read in it.">
            <TimeZonePicker value={settings.timezone} onChange={(timezone) => isValidTimeZone(timezone) && setSettings({ timezone }, "timezone")} />
          </Field>
          <Field label="Stop a run after" hint="Empty: no limit for the whole run (each block still has its own).">
            <NumberInput
              value={settings.runTimeoutMinutes}
              onValue={(runTimeoutMinutes) => setSettings({ runTimeoutMinutes }, "timeout")}
              min={1}
              suffix="min"
              placeholder="No limit"
              className="w-36"
              aria-label="Run timeout"
            />
          </Field>
        </Section>

        <Section className="px-5" title="Notifications">
          <ToggleRow
            checked={settings.notify.onFailure}
            onChange={(onFailure) => setSettings({ notify: { ...settings.notify, onFailure } }, "notify-failure")}
            label="When a run fails"
          />
          <ToggleRow
            checked={settings.notify.onSuccess}
            onChange={(onSuccess) => setSettings({ notify: { ...settings.notify, onSuccess } }, "notify-success")}
            label="When a run succeeds"
          />
        </Section>

        <Section className="px-5" title="Secrets">
          <p className="text-xs text-neutral-400">
            Values the blocks read as <code className="font-mono text-neutral-200">{"{{ secrets.NAME }}"}</code>. Write-only, and hidden in every
            stored output and log.
          </p>
          <SmallButton icon={<KeyRound size={12} aria-hidden />} onClick={onOpenSecrets} className="coarse:h-10 coarse:px-3.5 coarse:text-ui">
            Manage this workflow's secrets
          </SmallButton>
        </Section>
      </fieldset>
    </Modal>
  );
};
