/**
 * The triggers' forms: a schedule built from presets —
 * shown back in words and as its next five fire times, computed here with
 * croner and confirmed by the daemon — a git event (which repository, which
 * event, which branches), and the manual trigger's typed inputs (`InputsEditor`)
 * or, without them, its example input.
 *
 * Every field validation can point at has an anchor and shows its own
 * messages: `config.preset` / `config.cron` in every schedule mode,
 * `config.repo.*` and `config.event.*` for git, `config.inputs.*` and
 * `config.inputExample` for the manual trigger. A problem on a group path that no field in view shows (a
 * release on a non-GitHub host lands on `config.event` itself) shows under the
 * group ("leftover" messages), so none is lost.
 */

import React, { useEffect, useMemo, useState } from "react";
import { AlertCircle, Check } from "lucide-react";

import {
  describeSchedule,
  nextRuns,
  presetToCron,
  repoDisplayName,
  SCHEDULE_HOUR_STEPS,
  SCHEDULE_MINUTE_STEPS,
  validateCron,
  type GitPullRequestAction,
  type GitTriggerEvent,
  type SchedulePreset,
  type Workflow,
  type WorkflowProblem
} from "@orquester/api";
import { GIT_PR_ACTIONS } from "@orquester/config";

import { useApi } from "../../../context/orquester-context";
import { cn } from "../../../lib/cn";
import { formatAgo } from "../../../lib/workflows/format";
import { useWorkflowsState } from "../../../lib/workflows/hooks";
import {
  cronInWords,
  eventForKind,
  formatJsonExample,
  gitEventText,
  gitPollingText,
  gitRepoText,
  hourlyStartsText,
  jsonExampleProblem,
  lastDayOfMonthCron,
  monthlySkipNote,
  presetForKind,
  PR_ACTION_TEXT,
  pullRequestWithBases,
  repoForKind,
  repoWithAccount,
  sameDays,
  scheduleHeadline,
  splitList,
  tagWithPattern,
  WEEKDAY_OPTIONS,
  WEEKDAY_QUICK_PICKS,
  zoneOffsetLabel
} from "../../../lib/workflows/trigger-text";
import { useAppStore } from "../../../store/app";
import { RepoPicker } from "../RepoPicker";
import { InputsSection } from "./InputsEditor";
import {
  Callout,
  ChipGroup,
  CopyChip,
  Field,
  NumberInput,
  Segmented,
  SelectInput,
  SmallButton,
  TextArea,
  TextInput,
  TimeInput,
  ToggleRow
} from "../ui/controls";
import { ASIDE_BUTTON, GroupLabel, Hint, Messages, useTouchForm } from "./form";
import {
  ConfigField,
  FieldAnchor,
  fieldCovered,
  fieldMessages,
  InspectorSection,
  problemsAt,
  useConfigSetter,
  useFieldMessages,
  useInspector
} from "./inspector-context";

export { cronInWords };

// ---------------------------------------------------------------------------
// Shared
// ---------------------------------------------------------------------------

/** The first error and warning on `field` or under it that none of the `covered` fields (shown elsewhere) holds. */
function leftoverMessages(
  problems: readonly WorkflowProblem[],
  field: string,
  covered: readonly string[]
): { error: string | null; warning: string | null } {
  return fieldMessages(
    problems.filter((problem) => problem.field === undefined || !fieldCovered(problem.field, covered)),
    field
  );
}

const Code: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <code className="rounded bg-neutral-800 px-1 font-mono text-micro text-neutral-200">{children}</code>
);

// ---------------------------------------------------------------------------
// Schedule
// ---------------------------------------------------------------------------

type PresetKind = SchedulePreset["kind"];

const FREQUENCIES: readonly { id: PresetKind; label: string; title?: string }[] = [
  { id: "minutes", label: "Minutes", title: "Every few minutes" },
  { id: "hours", label: "Hourly" },
  { id: "daily", label: "Daily" },
  { id: "weekly", label: "Weekly", title: "On certain weekdays" },
  { id: "monthly", label: "Monthly" },
  { id: "cron", label: "Cron", title: "Your own cron expression" }
];

/**
 * The "every N" choice: only the intervals a cron step keeps evenly (divisors of 60 / 24). A stored
 * value outside them (saved before the rule) is still shown, marked, until another is picked.
 */
function StepSelect({ value, steps, onValue, label }: { value: number; steps: readonly number[]; onValue: (value: number) => void; label: string }) {
  return (
    <SelectInput value={String(value)} onValue={(next) => onValue(Number(next))} aria-label={label} className="w-20">
      {steps.includes(value) ? null : <option value={String(value)}>{value} (uneven)</option>}
      {steps.map((step) => (
        <option key={step} value={String(step)}>
          {step}
        </option>
      ))}
    </SelectInput>
  );
}

function formatFireTime(iso: string, timeZone: string): string {
  const date = new Date(iso);
  try {
    return new Intl.DateTimeFormat(undefined, {
      timeZone,
      weekday: "short",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23"
    }).format(date);
  } catch {
    return date.toLocaleString();
  }
}

/** One muted line of the schedule's status, with its icon. */
const StatusLine: React.FC<{ tone?: "neutral" | "danger"; icon?: React.ReactNode; children: React.ReactNode }> = ({ tone = "neutral", icon, children }) => (
  <p className={cn("flex items-start gap-1.5 text-xs [overflow-wrap:anywhere]", tone === "danger" ? "text-danger" : "text-neutral-400")}>
    {icon ? <span className="mt-[2px] shrink-0">{icon}</span> : null}
    <span className="min-w-0">{children}</span>
  </p>
);

/** The cron cheat sheet (croner's syntax, as `validateCron` accepts it). */
const CronHelp: React.FC = () => (
  <>
    <p>
      Five fields, separated by spaces: <strong>minute</strong> (0–59), <strong>hour</strong> (0–23), <strong>day of the month</strong>{" "}
      (1–31), <strong>month</strong> (1–12) and <strong>weekday</strong> (0–6, Sunday is 0 or 7).
    </p>
    <p>
      <Code>*</Code> any · <Code>1,5</Code> a list · <Code>1-5</Code> a range · <Code>*/15</Code> every 15th · <Code>L</Code> the last day
      of the month. Names work too: <Code>MON-FRI</Code>, <Code>JAN</Code>.
    </p>
    <ul className="space-y-0.5">
      <li>
        <Code>*/15 * * * *</Code> every 15 minutes
      </li>
      <li>
        <Code>0 9 * * 1-5</Code> weekdays at 09:00
      </li>
      <li>
        <Code>30 18 * * 5</Code> Fridays at 18:30
      </li>
      <li>
        <Code>0 0 1 * *</Code> the 1st of every month at 00:00
      </li>
      <li>
        <Code>0 9 L * *</Code> the last day of every month at 09:00
      </li>
    </ul>
    <p>With both a day of the month and a weekday set, it runs on either.</p>
    <p>An optional sixth field in front sets the second — one fixed value: a workflow runs at most once a minute.</p>
  </>
);

export const ScheduleSettings: React.FC = () => {
  const api = useApi();
  const { node, workflow, problems } = useInspector();
  const setConfig = useConfigSetter<{ preset: SchedulePreset; cron: string }>();
  const config = node.config as { preset: SchedulePreset; cron: string };
  const timezone = workflow.settings.timezone;
  const cronMessages = useFieldMessages("config.cron");
  const preset = config.preset;
  const [cronText, setCronText] = useState(config.cron);

  // The box saves its text trimmed: only an outside change (undo, a preset) rewrites what is typed.
  useEffect(() => setCronText((text) => (text.trim() === config.cron ? text : config.cron)), [config.cron]);

  const apply = (next: SchedulePreset, typedCron?: string): void => {
    const cron = presetToCron(next) ?? typedCron ?? config.cron;
    setConfig({ preset: next, cron }, "schedule");
  };
  /** Switch to "Custom (cron)" with `cron`. */
  const switchToCron = (cron: string): void => setConfig({ preset: { kind: "cron" }, cron }, "schedule");

  const localError = validateCron(config.cron, timezone);
  const next = useMemo(() => (localError ? [] : nextRuns(config.cron, timezone, 5)), [config.cron, timezone, localError]);
  const fromPreset = !describeSchedule(preset, config.cron).startsWith("Cron ");
  const headline = scheduleHeadline(preset, config.cron);
  // Under a preset's own words, the cron's reading adds detail; a custom cron's headline already is it.
  const words = useMemo(() => (fromPreset ? cronInWords(config.cron) : null), [fromPreset, config.cron]);
  const offset = zoneOffsetLabel(timezone);

  // The daemon's own reading, after the edits settle.
  const [confirmed, setConfirmed] = useState<{ cron: string; ok: boolean; error?: string } | null>(null);
  useEffect(() => {
    if (localError) return;
    const controller = new AbortController();
    const timer = setTimeout(() => {
      api
        .previewWorkflowSchedule({ cron: config.cron, tz: timezone, count: 5 }, controller.signal)
        .then((answer) =>
          setConfirmed({ cron: config.cron, ok: answer.valid, ...(answer.error ? { error: answer.error } : {}) })
        )
        .catch(() => undefined);
    }, 500);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [api, config.cron, timezone, localError]);

  // What the preset's own fields show; the rest of `config.preset`'s problems show under the group.
  const covered =
    preset.kind === "weekly"
      ? ["config.preset.days", "config.preset.time"]
      : preset.kind === "monthly"
        ? ["config.preset.day", "config.preset.time"]
        : [];
  const presetMessages = leftoverMessages(problems, "config.preset", covered);
  const mismatch = problemsAt(problems, "config.cron").some((problem) => problem.code === "schedule_preset_mismatch");
  // A cleared cron box is not written (a schedule always has a cron): say which one still counts.
  const typedBlank = preset.kind === "cron" && cronText.trim() === "" && config.cron.trim() !== "";

  const serverError = confirmed && confirmed.cron === config.cron && !confirmed.ok ? (confirmed.error ?? "The server can't schedule this.") : null;
  const serverAgrees = confirmed !== null && confirmed.cron === config.cron && confirmed.ok;

  // What the settings come to: the next times it fires, then where they count and who checked them.
  const preview = (
    <div className="space-y-3 border-t border-neutral-800/70 pt-4">
      <div className="space-y-1">
        <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5">
          <p className="min-w-0 text-ui font-medium text-neutral-100">{headline}</p>
          <CopyChip text={config.cron} label={`Copy the cron expression ${config.cron}`} />
        </div>
        {words && words !== headline ? <Hint>{words}</Hint> : null}
      </div>
      {next.length > 0 ? (
        <div className="space-y-1">
          <GroupLabel>Next runs</GroupLabel>
          <ol className="space-y-1 text-xs tabular-nums" aria-label="Next runs">
            {next.map((iso, index) => (
              <li key={iso} className={index === 0 ? "text-neutral-100" : "text-neutral-400"}>
                {formatFireTime(iso, timezone)}
              </li>
            ))}
          </ol>
        </div>
      ) : null}
      <div className="space-y-1">
        {localError ? (
          <StatusLine tone="danger" icon={<AlertCircle size={12} aria-hidden />}>
            {localError}
          </StatusLine>
        ) : serverError ? (
          <StatusLine tone="danger" icon={<AlertCircle size={12} aria-hidden />}>
            {serverError}
          </StatusLine>
        ) : null}
        <StatusLine icon={!localError && serverAgrees ? <Check size={12} aria-hidden className="text-ok" /> : undefined}>
          {!localError && serverAgrees ? "Checked by the server. " : ""}Times are in <span className="text-neutral-300">{timezone}</span>
          {offset ? ` (${offset})` : ""}, set in Workflow settings.
        </StatusLine>
        {!workflow.enabled ? <StatusLine>The workflow is off: nothing runs on this schedule until you turn it on.</StatusLine> : null}
      </div>
    </div>
  );

  return (
    <InspectorSection anchors={["config.preset", "config.cron"]} collapsible={false}>
      <Segmented<PresetKind>
        label="How often it runs"
        size="sm"
        wrap
        value={preset.kind}
        onChange={(kind) => {
          // Re-picking the current frequency keeps its settings (and the cron) as they are.
          if (kind !== preset.kind) apply(presetForKind(kind, preset), kind === "cron" ? config.cron : undefined);
        }}
        options={FREQUENCIES}
      />

      <FieldAnchor field="config.preset" className="space-y-4">
        {preset.kind === "minutes" ? (
          <Field
            label="Interval"
            error={presetMessages.error}
            warning={presetMessages.warning}
            help="Only intervals that divide an hour evenly are offered, so the runs stay evenly spaced."
          >
            <div className="flex items-center gap-2 text-ui text-neutral-300">
              Every
              <StepSelect
                value={preset.every}
                steps={SCHEDULE_MINUTE_STEPS}
                onValue={(every) => apply({ ...preset, every })}
                label="Minutes between runs"
              />
              {preset.every === 1 ? "minute" : "minutes"}
            </div>
          </Field>
        ) : null}
        {preset.kind === "hours" ? (
          <Field
            label="Interval"
            error={presetMessages.error}
            warning={presetMessages.warning}
            hint={`Counted from midnight: ${hourlyStartsText(preset.every, preset.atMinute ?? 0)}`}
          >
            <div className="flex flex-wrap items-center gap-2 text-ui text-neutral-300">
              Every
              <StepSelect value={preset.every} steps={SCHEDULE_HOUR_STEPS} onValue={(every) => apply({ ...preset, every })} label="Hours between runs" />
              {preset.every === 1 ? "hour" : "hours"}, at minute
              <NumberInput
                value={preset.atMinute}
                onValue={(atMinute) => apply({ ...preset, atMinute: Math.round(atMinute ?? 0) })}
                min={0}
                max={59}
                className="w-16"
                allowEmpty={false}
                aria-label="Minutes past the hour"
              />
            </div>
          </Field>
        ) : null}
        {preset.kind === "daily" ? (
          <Field label="Time" error={presetMessages.error} warning={presetMessages.warning}>
            <TimeInput value={preset.time} onValue={(time) => apply({ ...preset, time })} ariaLabel="Time of day" />
          </Field>
        ) : null}
        {preset.kind === "weekly" ? (
          <>
            <ConfigField path="config.preset.days" label="Days">
              <div className="space-y-1.5">
                <ChipGroup
                  ariaLabel="Days of the week"
                  min={1}
                  values={preset.days.map(String)}
                  options={WEEKDAY_OPTIONS}
                  onValues={(values) => apply({ ...preset, days: values.map(Number) })}
                />
                <div className="flex flex-wrap gap-0.5" role="group" aria-label="Quick picks">
                  {WEEKDAY_QUICK_PICKS.map((pick) => {
                    const active = sameDays(preset.days, pick.days);
                    return (
                      <SmallButton
                        key={pick.label}
                        variant="ghost"
                        aria-pressed={active}
                        onClick={() => apply({ ...preset, days: [...pick.days] })}
                        className={cn("h-6 px-2", active && "bg-neutral-800 text-neutral-50")}
                      >
                        {pick.label}
                      </SmallButton>
                    );
                  })}
                </div>
              </div>
            </ConfigField>
            <ConfigField path="config.preset.time" label="Time">
              <TimeInput value={preset.time} onValue={(time) => apply({ ...preset, time })} ariaLabel="Time of day" />
            </ConfigField>
          </>
        ) : null}
        {preset.kind === "monthly" ? (
          <>
            <ConfigField path="config.preset.day" label="Day of the month">
              <NumberInput
                value={preset.day}
                onValue={(day) => apply({ ...preset, day: Math.round(day ?? 1) })}
                min={1}
                max={31}
                className="w-20"
                allowEmpty={false}
                aria-label="Day of the month"
              />
            </ConfigField>
            {monthlySkipNote(preset.day) ? (
              <Callout
                tone="info"
                action={
                  <SmallButton onClick={() => switchToCron(lastDayOfMonthCron(preset.time))}>Use the last day of every month</SmallButton>
                }
              >
                {monthlySkipNote(preset.day)} The last day of every month needs a custom cron (<Code>L</Code>).
              </Callout>
            ) : null}
            <ConfigField path="config.preset.time" label="Time">
              <TimeInput value={preset.time} onValue={(time) => apply({ ...preset, time })} ariaLabel="Time of day" />
            </ConfigField>
          </>
        ) : null}
        {preset.kind === "weekly" || preset.kind === "monthly" || preset.kind === "cron" ? (
          <Messages {...presetMessages} />
        ) : null}
      </FieldAnchor>

      {preset.kind === "cron" ? (
        <>
          <FieldAnchor field="config.cron">
            <Field
              label="Cron expression"
              help={<CronHelp />}
              hint={
                <>
                  Minute, hour, day, month, weekday: <Code>0 16 * * 1,5</Code>
                </>
              }
              error={typedBlank ? `Type a cron expression. Until you do, the last one (${config.cron}) is kept.` : (localError ?? cronMessages.error)}
              warning={cronMessages.warning}
            >
              <TextInput
                value={cronText}
                onValue={(text) => {
                  setCronText(text);
                  if (text.trim()) setConfig({ preset: preset.kind === "cron" ? preset : { kind: "cron" }, cron: text.trim() }, "cron");
                }}
                className="font-mono"
                invalid={typedBlank || localError !== null}
                placeholder="0 9 * * 1-5"
                autoCapitalize="off"
                autoCorrect="off"
              />
            </Field>
          </FieldAnchor>
          {preview}
        </>
      ) : (
        <FieldAnchor field="config.cron" className="space-y-4">
          {mismatch ? (
            <Callout
              tone="warn"
              title="The cron doesn't match these settings"
              action={
                <>
                  <SmallButton onClick={() => apply(preset)}>Use these settings</SmallButton>
                  <SmallButton variant="ghost" onClick={() => switchToCron(config.cron)}>
                    Keep the cron
                  </SmallButton>
                </>
              }
            >
              It runs on the saved cron, <Code>{config.cron}</Code>. Write a new one from these settings, or keep it as a custom cron.
            </Callout>
          ) : null}
          <Messages
            error={localError ? null : cronMessages.error}
            warning={mismatch ? null : cronMessages.warning}
          />
          {preview}
        </FieldAnchor>
      )}
    </InspectorSection>
  );
};

// ---------------------------------------------------------------------------
// Git
// ---------------------------------------------------------------------------

type GitConfig = { repo: { kind: "project" } | { kind: "url"; url: string; accountId?: string }; event: GitTriggerEvent };

/** A comma-separated list field that keeps what is being typed. */
const ListInput: React.FC<{ value: readonly string[]; onChange: (value: string[]) => void; placeholder: string; label: string }> = ({
  value,
  onChange,
  placeholder,
  label
}) => {
  const [text, setText] = useState(value.join(", "));
  useEffect(() => {
    if (splitList(text).join(",") !== value.join(",")) setText(value.join(", "));
    // Only an outside change (undo, another tab) rewrites what is typed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [value]);
  return (
    <TextInput
      value={text}
      aria-label={label}
      placeholder={placeholder}
      className="font-mono text-xs"
      onValue={(next) => {
        setText(next);
        onChange(splitList(next));
      }}
    />
  );
};

/** The anchored branch / tag globs (apps/daemon triggers/glob.ts). */
const GlobHelp: React.FC<{ example: string; matches: string; misses: string }> = ({ example, matches, misses }) => (
  <>
    <p>
      <Code>*</Code> matches any characters except <Code>/</Code>, <Code>**</Code> any characters including <Code>/</Code>, <Code>?</Code> one
      character. No brackets or braces.
    </p>
    <p>
      A pattern matches the whole name: <Code>{example}</Code> matches {matches} but not {misses}. A name without wildcards matches only
      itself.
    </p>
  </>
);

const EVENTS: readonly { id: GitTriggerEvent["kind"]; label: string }[] = [
  { id: "push", label: "Push" },
  { id: "tag", label: "New tag" },
  { id: "release", label: "Release" },
  { id: "pull_request", label: "Pull request" }
];

/** Where "This workflow's project" points, from the workflow's project (apps/daemon triggers/repo-resolve.ts). */
const ProjectRepoNote: React.FC<{ project: Workflow["project"] }> = ({ project }) => {
  if (project.kind === "existing") {
    return <Hint>The project's origin remote, read with its workspace's git account.</Hint>;
  }
  if (project.source.kind === "clone") {
    return (
      <Hint>
        <span className="text-neutral-300">{repoDisplayName(project.source.url)}</span>, which this workflow clones, read with the{" "}
        {project.workspace} workspace's git account.
      </Hint>
    );
  }
  return <Messages warning="This workflow starts in an empty folder, so there is nothing to watch. Choose Another repository." />;
};

export const GitSettings: React.FC = () => {
  const { node, workflow, problems } = useInspector();
  const setConfig = useConfigSetter<GitConfig>();
  const config = node.config as GitConfig;
  const touch = useTouchForm();
  const accounts = useAppStore((state) => state.accounts);
  const summary = useWorkflowsState().summaries.get(workflow.id);
  const status = summary?.triggers.find((trigger) => trigger.nodeId === node.id);
  const urlMessages = useFieldMessages("config.repo.url");
  const event = config.event;
  const [now] = useState(() => Date.now());

  const setEvent = (next: GitTriggerEvent): void => setConfig({ event: next }, "event");

  const repo = config.repo;
  const accountId = repo.kind === "url" ? repo.accountId : undefined;
  const account = accountId ? (accounts.find((candidate) => candidate.id === accountId) ?? null) : null;
  const repoLeftover = leftoverMessages(problems, "config.repo", ["config.repo.accountId", "config.repo.url"]);
  const eventCovered =
    event.kind === "push"
      ? ["config.event.branches"]
      : event.kind === "tag"
        ? ["config.event.pattern"]
        : event.kind === "pull_request"
          ? ["config.event.actions", "config.event.baseBranches"]
          : [];
  const eventLeftover = leftoverMessages(problems, "config.event", eventCovered);

  const lastError = status?.lastError ?? null;
  const lastPollAt = status?.lastPollAt ?? null;
  const polling = gitPollingText(event.kind);

  return (
    <>
      <InspectorSection title="Event" anchors={["config.event"]} defaultOpen summary={gitEventText(event)}>
        <Segmented<GitTriggerEvent["kind"]>
          label="Event"
          size="sm"
          wrap
          value={event.kind}
          onChange={(kind) => {
            // Re-picking the current event keeps its branches, pattern or actions.
            if (kind !== event.kind) setEvent(eventForKind(kind, event));
          }}
          options={EVENTS}
        />
        <FieldAnchor field="config.event" className="space-y-4">
          {event.kind === "push" ? (
            <ConfigField
              path="config.event.branches"
              label="Branches"
              optional
              help={
                <>
                  <GlobHelp example="release/*" matches="release/1.2" misses="release/1.2/hotfix" />
                  <p>A new branch that matches counts as a push.</p>
                </>
              }
              hint="Separate with commas. Empty: the default branch."
            >
              <ListInput value={event.branches} onChange={(branches) => setEvent({ ...event, branches })} placeholder="main, release/*" label="Branches" />
            </ConfigField>
          ) : null}
          {event.kind === "tag" ? (
            <ConfigField
              path="config.event.pattern"
              label="Tag pattern"
              optional
              help={<GlobHelp example="v*" matches="v1.2.0" misses="release/v1" />}
              hint="Empty: any new tag. Moving or deleting one starts nothing."
            >
              <TextInput
                value={event.pattern ?? ""}
                placeholder="v*"
                aria-label="Tag pattern"
                className="font-mono text-xs"
                onValue={(pattern) => setEvent(tagWithPattern(event, pattern))}
              />
            </ConfigField>
          ) : null}
          {event.kind === "release" ? (
            <>
              <ToggleRow
                checked={event.includePrereleases}
                onChange={(includePrereleases) => setEvent({ ...event, includePrereleases })}
                label="Include pre-releases"
                description="Drafts never start a run; a release counts once it is published."
              />
              {eventLeftover.warning || eventLeftover.error ? null : (
                <Hint>Releases exist on GitHub only; for Bitbucket, use New tag.</Hint>
              )}
            </>
          ) : null}
          {event.kind === "pull_request" ? (
            <>
              <ConfigField
                path="config.event.actions"
                label="Pull request events"
                help={
                  <>
                    <ul className="space-y-0.5">
                      {GIT_PR_ACTIONS.map((action) => (
                        <li key={action}>
                          <strong>{PR_ACTION_TEXT[action].label}</strong>: {PR_ACTION_TEXT[action].description}
                        </li>
                      ))}
                    </ul>
                    <p>Reopening a pull request starts nothing. One opened and merged between two checks starts both.</p>
                  </>
                }
              >
                <ChipGroup<GitPullRequestAction>
                  ariaLabel="Pull request actions"
                  min={1}
                  values={event.actions}
                  options={GIT_PR_ACTIONS.map((action) => ({
                    value: action,
                    label: PR_ACTION_TEXT[action].label,
                    title: PR_ACTION_TEXT[action].description
                  }))}
                  onValues={(actions) => setEvent({ ...event, actions })}
                />
              </ConfigField>
              <ConfigField
                path="config.event.baseBranches"
                label="Into branches"
                optional
                help={<GlobHelp example="release/*" matches="release/1.2" misses="release/1.2/hotfix" />}
                hint="Separate with commas. Empty: any branch."
              >
                <ListInput
                  value={event.baseBranches ?? []}
                  onChange={(baseBranches) => setEvent(pullRequestWithBases(event, baseBranches))}
                  placeholder="main"
                  label="Base branches"
                />
              </ConfigField>
            </>
          ) : null}
          <Messages {...eventLeftover} />
          {event.kind === "pull_request" || event.kind === "release" ? (
            <Callout tone="warn" title="Treat its text as untrusted">
              {event.kind === "pull_request"
                ? "Whoever opens a pull request writes its title and description"
                : "Whoever publishes a release writes its notes"}
              , and can steer an agent whose prompt includes them.
            </Callout>
          ) : null}
        </FieldAnchor>
      </InspectorSection>

      <InspectorSection title="Repository" anchors={["config.repo"]} defaultOpen summary={gitRepoText(repo, account?.label ?? null)}>
        <Segmented
          label="Which repository"
          value={repo.kind}
          onChange={(kind) => {
            // Re-picking the current choice keeps the URL and account.
            if (kind !== repo.kind) setConfig((current) => ({ ...current, repo: repoForKind(kind, current.repo) }), "repo-kind");
          }}
          options={[
            { id: "project", label: "This project" },
            { id: "url", label: "Another repository" }
          ]}
        />
        {repo.kind === "url" ? (
          <>
            <ConfigField
              path="config.repo.accountId"
              label="Access"
              help={
                <>
                  <p>The git account the daemon reads this repository with. A public repository needs none.</p>
                  <p>An account with an API token also lists its repositories below.</p>
                </>
              }
            >
              <SelectInput
                value={accountId ?? ""}
                onValue={(next) =>
                  setConfig(
                    (current) => ({ ...current, repo: current.repo.kind === "url" ? repoWithAccount(current.repo, next) : current.repo }),
                    "repo-account"
                  )
                }
              >
                <option value="">Public repository (no sign-in)</option>
                {accounts.map((candidate) => (
                  <option key={candidate.id} value={candidate.id}>
                    {candidate.label} · {candidate.host}
                  </option>
                ))}
                {accountId && !account ? <option value={accountId}>Unknown account ({accountId})</option> : null}
              </SelectInput>
            </ConfigField>
            <FieldAnchor field="config.repo.url" className="space-y-1.5">
              <RepoPicker
                account={account}
                value={repo.url}
                label="Repository"
                touch={touch}
                noAccountHint={
                  account
                    ? "This account has no API token, so its repositories can't be listed: paste the URL."
                    : "To pick from a list, choose an account under Access."
                }
                urlInputClassName="font-mono text-xs"
                onChange={(url) => setConfig((current) => ({ ...current, repo: { ...(current.repo as { kind: "url"; url: string }), url } }), "repo-url")}
              />
              <Messages
                error={repo.url.trim() === "" ? "Pick a repository or paste its URL." : urlMessages.error}
                warning={urlMessages.warning}
              />
            </FieldAnchor>
          </>
        ) : (
          <ProjectRepoNote project={workflow.project} />
        )}
        <Messages {...repoLeftover} />
        {lastError ? (
          <Callout tone="danger" title="The last check failed">
            {lastError} It is retried less and less often: up to 15 minutes apart, or an hour when the host asks to wait.
          </Callout>
        ) : (
          <Hint>
            {polling}{" "}
            {!workflow.enabled
              ? "Nothing is checked while the workflow is off."
              : lastPollAt
                ? `Last checked ${formatAgo(lastPollAt, now)}.`
                : "The first check only notes what is there; later changes start runs."}
          </Hint>
        )}
      </InspectorSection>
    </>
  );
};

// ---------------------------------------------------------------------------
// Manual
// ---------------------------------------------------------------------------

export const ManualSettings: React.FC = () => {
  const { node } = useInspector();
  const typed = ((node.config as { inputs?: unknown[] }).inputs ?? []).length > 0;
  return (
    <>
      <InputsSection />
      {/* The example prefills Run now only while no inputs are declared (a form replaces it). */}
      {typed ? null : <ExampleInputSection />}
    </>
  );
};

const ExampleInputSection: React.FC = () => {
  const { node } = useInspector();
  const setConfig = useConfigSetter<{ inputExample?: string }>();
  const config = node.config as { inputExample?: string };
  const messages = useFieldMessages("config.inputExample");
  const text = config.inputExample ?? "";
  const error = jsonExampleProblem(text);
  const formatted = formatJsonExample(text);
  return (
    <InspectorSection
      title="Example input"
      anchors={["config.inputExample"]}
      defaultOpen
      summary={text.trim() ? text.trim() : "None"}
      help="Run now, in the toolbar or the rail, starts with this JSON; you can change it there. It works even while the workflow is off."
    >
      <FieldAnchor field="config.inputExample">
        <Field
          label="JSON"
          optional
          error={error ?? messages.error}
          warning={messages.warning}
          aside={
            <SmallButton
              variant="ghost"
              disabled={formatted === null || formatted === text}
              onClick={() => formatted !== null && setConfig({ inputExample: formatted }, "example")}
              className={ASIDE_BUTTON}
            >
              Format
            </SmallButton>
          }
          hint={
            <>
              Later blocks read it as <CopyChip text="{{ trigger.input }}" className="align-middle" />
            </>
          }
        >
          <TextArea
            value={text}
            onValue={(value) => setConfig({ inputExample: value || undefined }, "example")}
            mono
            rows={6}
            autosize
            maxRows={16}
            invalid={error !== null}
            placeholder={'{ "ticket": "PROJ-123" }'}
          />
        </Field>
      </FieldAnchor>
    </InspectorSection>
  );
};
