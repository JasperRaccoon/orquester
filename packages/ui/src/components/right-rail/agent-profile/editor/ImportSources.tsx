/**
 * A skill or command from elsewhere: Git URL and
 * Upload scan into a checklist of what they found, and Import takes the ticked
 * ones — asking Replace or Keep both first when a ticked one already exists;
 * Copy from agent takes one of another agent's own items of the same kind.
 */

import React, { useEffect, useId, useRef, useState } from "react";
import { FileUp } from "lucide-react";

import type {
  AgentProfileAgentId,
  AgentProfileSnapshot,
  ProfileConflictPolicy,
  ProfileImportCandidate,
  ProfileImportScanResponse
} from "@orquester/api";

import { sanitizeAgentProfileSnapshot } from "../../../../lib/agent-profile/sanitize";
import { agentProfileStore } from "../../../../lib/agent-profile/store";
import { cn } from "../../../../lib/cn";
import { isComposingKey } from "../../../../lib/ime";
import { ActivityPulse } from "../../../ui/activity-pulse";
import { Badge } from "../../../ui/badge";
import { Skeleton } from "../../../ui/skeleton";
import { RailLoading } from "../../primitives";
import { useEditorEnv, useReportDirty, useTouch } from "./env";
import { EditorShell } from "./EditorShell";
import { Banner, ChoiceList, ChoiceRow, ExistsBadge, Field, SelectInput, SmallButton, TextInput, describedBy } from "./fields";
import { profileError, isAbort } from "./errors";
import {
  copyableItems,
  copySourceAgents,
  defaultCopySource,
  defaultPicks,
  gitUrlError,
  importSummary,
  pickedCollisions,
  toggleAllPicks,
  togglePick,
  UPLOAD_ACCEPT,
  uploadFileError,
  uploadPercent
} from "./import.logic";
import { agentLabel, kindTitle } from "./layout.logic";
import type { MarkdownKind } from "./markdown.logic";
import { SubmitStatus, useProfileSubmit } from "./use-submit";

// ---------------------------------------------------------------------------
// Scan → checklist → import (Git URL, Upload)
// ---------------------------------------------------------------------------

interface ScanState {
  scan: ProfileImportScanResponse;
  picks: string[];
}

function useImportStep() {
  const { agent, api } = useEditorEnv();
  const [state, setState] = useState<ScanState | null>(null);
  const [asking, setAsking] = useState(false);
  const submit = useProfileSubmit();
  const collisions = state ? pickedCollisions(state.scan.candidates, state.picks) : [];

  const accept = (scan: ProfileImportScanResponse) => {
    setAsking(false);
    submit.clear();
    setState({ scan, picks: defaultPicks(scan.candidates) });
  };
  const send = (onConflict?: ProfileConflictPolicy) => {
    if (!state) return;
    const { importId } = state.scan;
    const picks = state.picks;
    setAsking(false);
    void submit.run(
      (policy) => api.createAgentProfileItem(agent, { import: { importId, picks }, onConflict: policy }),
      onConflict
    );
  };
  const importSelected = () => {
    if (!state || state.picks.length === 0) return;
    if (collisions.length > 0) setAsking(true);
    else send();
  };
  const status = (
    <>
      {asking ? (
        <CollisionPrompt
          names={collisions.map((candidate) => candidate.name)}
          onResolve={(policy) => send(policy)}
          onCancel={() => setAsking(false)}
        />
      ) : null}
      <SubmitStatus state={submit} onResolveConflict={submit.resolveConflict} onDismiss={submit.clear} />
    </>
  );
  const setPicks = (picks: string[]) => {
    if (!state) return;
    setState({ ...state, picks });
    if (pickedCollisions(state.scan.candidates, picks).length === 0) setAsking(false);
  };
  const importAction = state
    ? {
        label: importLabel(state.picks.length),
        busyLabel: "Importing…",
        busy: submit.busy,
        disabled: state.picks.length === 0,
        title: state.picks.length === 0 ? "Tick what to import" : undefined,
        onClick: importSelected
      }
    : null;
  const checklist = state ? (
    <CandidateChecklist candidates={state.scan.candidates} picks={state.picks} notes={state.scan.notes} onChange={setPicks} />
  ) : null;
  return {
    state,
    reset: () => {
      setState(null);
      setAsking(false);
      submit.clear();
    },
    accept,
    /** The primary action once something was scanned, else `null`. */
    importAction,
    checklist,
    status
  };
}

const CollisionPrompt: React.FC<{
  names: string[];
  onResolve: (policy: "replace" | "keep-both") => void;
  onCancel: () => void;
}> = ({ names, onResolve, onCancel }) => (
  <Banner
    tone="warn"
    title={names.length === 1 ? `${names[0]} already exists` : `${names.length} of these already exist`}
    actions={
      <>
        <SmallButton onClick={() => onResolve("replace")}>Replace</SmallButton>
        <SmallButton onClick={() => onResolve("keep-both")}>Keep both</SmallButton>
        <SmallButton onClick={onCancel}>Cancel</SmallButton>
      </>
    }
  >
    {names.length > 1 ? <span className="font-mono">{names.join(", ")}. </span> : null}
    Replace what is there, or keep both (the imported one gets a suffix)?
  </Banner>
);

export const CandidateChecklist: React.FC<{
  candidates: readonly ProfileImportCandidate[];
  picks: readonly string[];
  notes: readonly string[];
  onChange: (picks: string[]) => void;
}> = ({ candidates, picks, notes, onChange }) => {
  const ids = useId();
  if (candidates.length === 0) {
    return (
      <Banner tone="info" title="Nothing to import there">
        It holds no SKILL.md folders and no command .md files.
        {notes.length > 0 ? <NotesList notes={notes} /> : null}
      </Banner>
    );
  }
  const all = candidates.every((candidate) => picks.includes(candidate.ref));
  const mixed = new Set(candidates.map((candidate) => candidate.kind)).size > 1;
  return (
    <div role="group" aria-labelledby={`${ids}-legend`} className="min-w-0 animate-rise space-y-1.5 motion-reduce:animate-none">
      <ChoiceLegend id={`${ids}-legend`} label="Found" count={candidates.length} all={all} onToggleAll={() => onChange(toggleAllPicks(candidates, picks))} />
      <ChoiceList>
        {candidates.map((candidate, index) => (
          <ChoiceRow
            key={candidate.ref}
            type="checkbox"
            id={`${ids}-c${index}`}
            name={candidate.name}
            checked={picks.includes(candidate.ref)}
            onPick={() => onChange(togglePick(picks, candidate.ref))}
            badge={
              mixed || candidate.exists ? (
                <>
                  {mixed ? <Badge>{candidate.kind}</Badge> : null}
                  {candidate.exists ? <ExistsBadge /> : null}
                </>
              ) : undefined
            }
            description={candidate.description}
            detail={candidate.ref}
          />
        ))}
      </ChoiceList>
      {notes.length > 0 ? <NotesList notes={notes} /> : null}
    </div>
  );
};

/** Over a list to tick: what it is, how many, and all or none at once. */
export const ChoiceLegend: React.FC<{ id: string; label: string; count: number; all: boolean; onToggleAll?: () => void }> = ({
  id,
  label,
  count,
  all,
  onToggleAll
}) => (
  <div className="flex min-h-7 items-center justify-between gap-2">
    <p id={id} className="min-w-0 text-xs font-medium text-neutral-300 [overflow-wrap:anywhere]">
      {label} <span className="font-normal tabular-nums text-neutral-500">{count}</span>
    </p>
    {onToggleAll ? (
      <SmallButton tone="ghost" className="-mr-2" onClick={onToggleAll}>
        {all ? "Select none" : "Select all"}
      </SmallButton>
    ) : null}
  </div>
);

const NotesList: React.FC<{ notes: readonly string[] }> = ({ notes }) => (
  <ul className="mt-1 list-disc space-y-0.5 pl-4 text-xs leading-4 text-neutral-500 [overflow-wrap:anywhere]">
    {notes.map((note) => (
      <li key={note}>{note}</li>
    ))}
  </ul>
);

/** What Import will add, for the ticked candidates. */
function stepSummary({ scan, picks }: ScanState): string | undefined {
  return importSummary(scan.candidates.filter((candidate) => picks.includes(candidate.ref))) ?? undefined;
}

function importLabel(count: number): string {
  return count === 0 ? "Import" : `Import ${count}`;
}

// ---------------------------------------------------------------------------
// Git URL
// ---------------------------------------------------------------------------

export const GitSource: React.FC<{
  kind: MarkdownKind;
  toolbar: React.ReactNode;
  /** Unsaved work under another source (the Write draft). */
  carriedDirty?: boolean;
}> = ({ kind, toolbar, carriedDirty = false }) => {
  const { agent, api } = useEditorEnv();
  const ids = useId();
  const touch = useTouch();
  const [url, setUrl] = useState("");
  const [scanning, setScanning] = useState(false);
  const [scanError, setScanError] = useState<string | null>(null);
  const [showErrors, setShowErrors] = useState(false);
  const step = useImportStep();
  useReportDirty(carriedDirty || url.trim() !== "" || step.state !== null);
  const urlProblem = gitUrlError(url);
  const urlMessage = showErrors ? urlProblem : undefined;

  const scan = async () => {
    if (urlProblem) {
      setShowErrors(true);
      return;
    }
    setScanning(true);
    setScanError(null);
    try {
      step.accept(await api.scanAgentProfileGitImport(agent, { url: url.trim() }));
    } catch (error) {
      setScanError(profileError(error).message);
    } finally {
      setScanning(false);
    }
  };

  const scanned = step.state;
  return (
    <EditorShell
      title={kindTitle("create", kind)}
      toolbar={toolbar}
      status={
        <>
          {scanError ? <Banner tone="error" title="Couldn't read the repository">{scanError}</Banner> : null}
          {step.status}
        </>
      }
      summary={scanned ? stepSummary(scanned) : undefined}
      secondary={scanned ? <SmallButton tone="ghost" onClick={step.reset}>Scan another</SmallButton> : undefined}
      primary={step.importAction ?? { label: "Scan", busyLabel: "Cloning…", busy: scanning, onClick: () => void scan() }}
    >
      <Field
        id={`${ids}-url`}
        label="Repository URL"
        required
        error={urlMessage}
        hint="A …/tree/<branch>/<folder> URL reads just that folder. You pick what to import; files are copied, not linked."
      >
        <TextInput
          id={`${ids}-url`}
          mono
          type="url"
          inputMode="url"
          value={url}
          placeholder="https://github.com/owner/repo"
          readOnly={scanning || scanned !== null}
          autoFocus={!touch}
          invalid={Boolean(urlMessage)}
          aria-required
          aria-describedby={describedBy(`${ids}-url`, urlMessage, true)}
          onChange={(event) => {
            setUrl(event.target.value);
            setScanError(null);
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !isComposingKey(event) && scanned === null && !scanning) {
              event.preventDefault();
              void scan();
            }
          }}
        />
      </Field>
      {scanning ? <Progress label="Cloning and scanning…" /> : null}
      {step.checklist}
    </EditorShell>
  );
};

// ---------------------------------------------------------------------------
// Upload
// ---------------------------------------------------------------------------

export const UploadSource: React.FC<{
  kind: MarkdownKind;
  toolbar: React.ReactNode;
  carriedDirty?: boolean;
}> = ({ kind, toolbar, carriedDirty = false }) => {
  const { agent, api, variant } = useEditorEnv();
  const ids = useId();
  const inputRef = useRef<HTMLInputElement | null>(null);
  const [fileName, setFileName] = useState<string | null>(null);
  const [progress, setProgress] = useState<number | null>(null);
  const [uploadError, setUploadError] = useState<string | null>(null);
  const step = useImportStep();
  const uploading = progress !== null;
  useReportDirty(carriedDirty || uploading || step.state !== null);

  const upload = async (file: File) => {
    const problem = uploadFileError(file.name);
    setFileName(file.name);
    step.reset();
    if (problem) {
      setUploadError(problem);
      return;
    }
    setUploadError(null);
    setProgress(0);
    try {
      step.accept(
        await api.scanAgentProfileUpload(agent, file.name, file, (sent, total) => setProgress(uploadPercent(sent, total)))
      );
    } catch (error) {
      if (!isAbort(error)) setUploadError(profileError(error).message);
    } finally {
      setProgress(null);
    }
  };

  const pick = () => inputRef.current?.click();
  const scanned = step.state;
  const desktop = variant === "desktop";

  return (
    <EditorShell
      title={kindTitle("create", kind)}
      toolbar={toolbar}
      status={
        <>
          {uploadError ? <Banner tone="error" title="Couldn't use that file">{uploadError}</Banner> : null}
          {step.status}
        </>
      }
      summary={scanned ? stepSummary(scanned) : undefined}
      primary={step.importAction ?? { label: "Choose a file", busyLabel: "Uploading…", busy: uploading, onClick: pick }}
    >
      <input
        ref={inputRef}
        id={`${ids}-file`}
        type="file"
        accept={UPLOAD_ACCEPT}
        className="sr-only"
        tabIndex={-1}
        aria-hidden
        onChange={(event) => {
          const file = event.target.files?.[0];
          event.target.value = "";
          if (file) void upload(file);
        }}
      />
      <FileDrop
        fileName={fileName}
        busy={uploading}
        what={desktop ? "Drop a .zip or .md file here" : "A .zip or one .md file"}
        hint="A zip may hold several skill folders and commands; you pick which to import."
        onPick={pick}
        onFile={desktop ? (file) => void upload(file) : undefined}
      />
      {uploading ? <Progress label={`Uploading ${fileName ?? "file"}…`} value={progress} /> : null}
      {step.checklist}
    </EditorShell>
  );
};

/** Where a file goes: dropped (desktop) or chosen, then named. One target for the whole box. */
export const FileDrop: React.FC<{
  fileName: string | null;
  busy: boolean;
  /** "Drop a .zip or .md file here". */
  what: string;
  hint?: string;
  onPick: () => void;
  /** A dropped file; absent where nothing can be dragged (a phone). */
  onFile?: (file: File) => void;
}> = ({ fileName, busy, what, hint, onPick, onFile }) => {
  const [dragging, setDragging] = useState(false);
  // Before a file, the whole box chooses one (the dialog's own button does the same from the keyboard).
  const waiting = fileName === null && !busy;
  return (
    <div
      onClick={waiting ? onPick : undefined}
      onDragOver={
        onFile
          ? (event) => {
              event.preventDefault();
              setDragging(true);
            }
          : undefined
      }
      onDragLeave={
        onFile
          ? (event) => {
              // Moving onto the box's own icon or button is not leaving it.
              if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDragging(false);
            }
          : undefined
      }
      onDrop={
        onFile
          ? (event) => {
              event.preventDefault();
              setDragging(false);
              const file = event.dataTransfer.files?.[0];
              if (file && !busy) onFile(file);
            }
          : undefined
      }
      className={cn(
        "flex min-w-0 flex-col items-center justify-center rounded-lg border border-dashed px-4 py-8 text-center transition-colors duration-150 short:py-4",
        dragging ? "border-accent bg-accent-solid/10" : "border-neutral-700 bg-neutral-800/20",
        waiting && "cursor-pointer can-hover:hover:border-neutral-600 can-hover:hover:bg-neutral-800/40"
      )}
    >
      <FileUp
        size={22}
        aria-hidden
        className={cn(
          "transition-[color,transform] duration-200 ease-out-expo motion-reduce:transition-none",
          dragging ? "-translate-y-0.5 text-accent" : "text-neutral-500"
        )}
      />
      <p className="mt-3 max-w-full text-ui font-medium text-neutral-200 [overflow-wrap:anywhere]" title={fileName ?? undefined}>
        {fileName ?? what}
      </p>
      {hint ? (
        <p className="mt-1 max-w-sm text-pretty text-xs leading-4 text-neutral-500">
          {hint}
        </p>
      ) : null}
      {fileName !== null ? (
        <SmallButton onClick={onPick} disabled={busy} className="mt-4">
          Choose another file
        </SmallButton>
      ) : null}
    </div>
  );
};

/** Something running now (a clone, an upload): what, and how far when it is known. */
export const Progress: React.FC<{ label: string; value?: number | null }> = ({ label, value }) => (
  <div className="space-y-2" role="status">
    <div className="flex items-center gap-2.5 text-xs text-neutral-300">
      <ActivityPulse size={11} />
      <span className="min-w-0 flex-1 truncate">{label}</span>
      {typeof value === "number" ? <span className="tabular-nums text-neutral-400">{value}%</span> : null}
    </div>
    {typeof value === "number" ? (
      <div
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={value}
        className="h-1 overflow-hidden rounded-full bg-neutral-800"
      >
        <div className="h-full rounded-full bg-accent-solid transition-[width] duration-200" style={{ width: `${value}%` }} />
      </div>
    ) : null}
  </div>
);

/** A form on its way: a label over a field, a few times. */
export const FormLoading: React.FC<{ label: string }> = ({ label }) => (
  <div role="status" aria-label={label} className="animate-pulse space-y-6 motion-reduce:animate-none">
    {["w-16", "w-24", "w-20"].map((width) => (
      <div key={width} className="space-y-2">
        <Skeleton className={cn("h-2.5", width)} />
        <Skeleton className="h-8 rounded-md opacity-70" />
      </div>
    ))}
  </div>
);

/** A text on its way, in an editor's box. */
export const TextLoading: React.FC<{ label: string }> = ({ label }) => (
  <div role="status" aria-label={label} className="min-h-[20rem] flex-1 animate-pulse space-y-3 rounded-md bg-neutral-800/20 p-4 motion-reduce:animate-none">
    {["w-1/3", "w-4/5", "w-3/5", "w-2/3", "w-1/4", "w-3/4"].map((width) => (
      <Skeleton key={width} className={width} />
    ))}
  </div>
);

/** The rows of a list being read. */
export const ListLoading: React.FC<{ label: string }> = ({ label }) => <RailLoading label={label} rows={5} className="-mx-2" />;

// ---------------------------------------------------------------------------
// Copy from agent
// ---------------------------------------------------------------------------

type SnapshotLoad =
  | { status: "loading" }
  | { status: "error"; message: string }
  | { status: "loaded"; snapshot: AgentProfileSnapshot };

export const CopySource: React.FC<{
  kind: MarkdownKind;
  toolbar: React.ReactNode;
  carriedDirty?: boolean;
}> = ({ kind, toolbar, carriedDirty = false }) => {
  const { agent, api } = useEditorEnv();
  const ids = useId();
  const choices = copySourceAgents(agent);
  // What the panel's overview knows: an agent not installed is offered, but not first.
  const [installedOf] = useState(() => {
    const known = agentProfileStore.getState().overview.agents;
    return (other: AgentProfileAgentId): boolean | null => known?.find((entry) => entry.agent === other)?.installed ?? null;
  });
  const [from, setFrom] = useState<AgentProfileAgentId>(() => defaultCopySource(agent, installedOf));
  const [load, setLoad] = useState<SnapshotLoad>({ status: "loading" });
  const [selected, setSelected] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const loadedRef = useRef<string | null>(null);
  const submit = useProfileSubmit();
  useReportDirty(carriedDirty);

  useEffect(() => {
    // The client is replaced on every reconnect: a loaded list stays on screen.
    const wanted = `${api.connection.id} ${from} ${attempt}`;
    if (loadedRef.current === wanted) return undefined;
    loadedRef.current = null;
    const controller = new AbortController();
    setLoad({ status: "loading" });
    api.getAgentProfile(from, controller.signal).then(
      (raw) => {
        if (controller.signal.aborted) return;
        const snapshot = sanitizeAgentProfileSnapshot(raw);
        if (snapshot) loadedRef.current = wanted;
        setLoad(snapshot ? { status: "loaded", snapshot } : { status: "error", message: "The daemon's answer could not be read." });
      },
      (error) => {
        if (!controller.signal.aborted && !isAbort(error)) setLoad({ status: "error", message: profileError(error).message });
      }
    );
    return () => controller.abort();
  }, [api, from, attempt]);

  const items = load.status === "loaded" ? copyableItems(load.snapshot, kind) : [];
  const copy = () => {
    if (!selected) return;
    void submit.run((onConflict) => api.copyAgentProfileItem(from, selected, { toAgent: agent, onConflict }));
  };
  const noun = kind === "skill" ? "skills" : "commands";

  return (
    <EditorShell
      title={kindTitle("create", kind)}
      toolbar={toolbar}
      status={<SubmitStatus state={submit} onResolveConflict={submit.resolveConflict} onDismiss={submit.clear} />}
      primary={{
        label: "Copy",
        busyLabel: "Copying…",
        busy: submit.busy,
        disabled: selected === null,
        title: selected === null ? `Pick one of ${agentLabel(from)}'s ${noun}` : undefined,
        onClick: copy
      }}
    >
      <Field id={`${ids}-from`} label="Copy from" hint={`Frontmatter keys ${agentLabel(agent)} does not know are dropped, and the copy says which.`}>
        <SelectInput
          id={`${ids}-from`}
          value={from}
          describedBy={`${ids}-from-hint`}
          options={choices.map((choice) => ({
            value: choice,
            label: installedOf(choice) === false ? `${agentLabel(choice)} (not installed)` : agentLabel(choice)
          }))}
          onChange={(value) => {
            setFrom(value as AgentProfileAgentId);
            setSelected(null);
            submit.clear();
          }}
        />
      </Field>
      {load.status === "loading" ? <ListLoading label={`Reading ${agentLabel(from)}'s config…`} /> : null}
      {load.status === "error" ? (
        <Banner tone="error" title={`Couldn't read ${agentLabel(from)}'s config`} actions={<SmallButton onClick={() => setAttempt((n) => n + 1)}>Retry</SmallButton>}>
          {load.message}
        </Banner>
      ) : null}
      {load.status === "loaded" && !load.snapshot.installed ? (
        <Banner tone="info">{agentLabel(from)} is not installed.</Banner>
      ) : null}
      {load.status === "loaded" && load.snapshot.installed && items.length === 0 ? (
        <Banner tone="info">{agentLabel(from)} has no {noun} of its own to copy.</Banner>
      ) : null}
      {items.length > 0 ? (
        <CopyItemList
          name={`${ids}-item`}
          items={items.map((item) => ({ id: item.id, name: item.name, description: item.description }))}
          selected={selected}
          onSelect={(id) => {
            setSelected(id);
            submit.clear();
          }}
          legend={`${agentLabel(from)}'s ${noun}`}
        />
      ) : null}
    </EditorShell>
  );
};

const CopyItemList: React.FC<{
  name: string;
  legend: string;
  items: { id: string; name: string; description?: string }[];
  selected: string | null;
  onSelect: (id: string) => void;
}> = ({ name, legend, items, selected, onSelect }) => (
  <div role="radiogroup" aria-labelledby={`${name}-legend`} className="min-w-0 animate-rise space-y-1.5 motion-reduce:animate-none">
    <p id={`${name}-legend`} className="text-xs font-medium text-neutral-300">
      {legend} <span className="font-normal tabular-nums text-neutral-500">{items.length}</span>
    </p>
    <ChoiceList>
      {items.map((item, index) => (
        <ChoiceRow
          key={item.id}
          type="radio"
          id={`${name}-${index}`}
          group={name}
          name={item.name}
          checked={selected === item.id}
          onPick={() => onSelect(item.id)}
          description={item.description}
        />
      ))}
    </ChoiceList>
  </div>
);
