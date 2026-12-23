import React from "react";
import { ArrowRightLeft, GitFork, LoaderCircle } from "lucide-react";
import { SYSTEM_ACCOUNT_ID, type ForkSessionRequest } from "@orquester/api";
import type { ForkHandoffSummary, ModelSelection, ProviderModel } from "@orquester/api/agent-chat";

import { cn } from "../../lib/cn";
import { getRegistryIcon } from "../../icons";
import { useAppStore } from "../../store/app";
import { shortAccountLabel } from "../../lib/account-label";
import { buildChatAccountOptions, chatAccountSwitchSupported } from "../../lib/agent-chat/account-switch";
import { useProviderSnapshots } from "../../lib/agent-chat/hooks";
import { providerForRefId } from "../../lib/agent-chat/providers";
import { launchModelList, resolveLaunchModel } from "../../lib/launch-models";
import {
  continueActionLabel,
  continueAgentOptions,
  continueMode,
  continueRequestFields,
  continueSummaryText,
  sourceAccountChip,
  type ContinueHandoffTarget,
  type ContinueSource
} from "../../lib/agent-chat/continue-in.logic";
import { Button, Input, Modal, ModalCloseButton } from "../ui";
import {
  applyModelSelection,
  applyOptionSelection,
  currentOptionValue,
  optionDescriptors,
  resolveSelectedModel
} from "./composer/composer-model";

/** Stable while a provider has published no catalogue. */
const NO_MODELS: readonly ProviderModel[] = [];

/** One choice in a row of them: the accent wash marks the picked one. */
function choiceClass(selected: boolean): string {
  return cn(
    "ac-press inline-flex h-7 max-w-full items-center gap-1.5 rounded-md px-2.5 text-xs font-medium transition-colors duration-150 coarse:h-10 coarse:px-3.5 coarse:text-ui",
    "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
    selected
      ? "bg-accent-solid/15 text-accent"
      : "bg-neutral-800 text-neutral-300 can-hover:hover:bg-neutral-700 can-hover:hover:text-neutral-100"
  );
}

function ChoiceChip({
  selected,
  onSelect,
  title,
  children
}: {
  selected: boolean;
  onSelect: () => void;
  title?: string;
  children: React.ReactNode;
}): React.ReactElement {
  return (
    <button type="button" role="radio" aria-checked={selected} onClick={onSelect} title={title} className={choiceClass(selected)}>
      <span className="min-w-0 truncate">{children}</span>
    </button>
  );
}

function Section({ label, children }: { label: string; children: React.ReactNode }): React.ReactElement {
  const id = React.useId();
  return (
    <section aria-labelledby={id} className="flex flex-col gap-1.5">
      <h3 id={id} className="text-xs font-medium text-neutral-400">
        {label}
      </h3>
      <div role="radiogroup" aria-labelledby={id} className="flex flex-wrap gap-1.5">
        {children}
      </div>
    </section>
  );
}

/** A handoff's count for one pick: its budget, and what it carries (null: the window cannot tell). */
export interface ContinueHandoffPreview {
  budgetBytes: number;
  preview: ForkHandoffSummary | null;
}

export interface ContinueInAgentDialogProps {
  open: boolean;
  onClose: () => void;
  /** The chat being continued, as its tab and head know it. */
  source: ContinueSource & { title: string };
  /** Where the fork is cut, in words: "from this reply", "through the latest finished turn". */
  pointLabel: string;
  /**
   * What a transcript handoff into the picked agent and model would carry, counted over this
   * client's window, and its budget.
   */
  previewFor: (target: ContinueHandoffTarget) => ContinueHandoffPreview;
  /** The client's window does not hold the oldest turns. */
  moreOlder: boolean;
  /** Fork with these target fields; rejects with the daemon's refusal (said in the dialog). */
  onSubmit: (fields: Pick<ForkSessionRequest, "refId" | "accountId" | "modelSelection">) => Promise<void>;
  /** A refusal's words, as the view says them elsewhere. */
  errorText: (error: unknown) => string;
}

/**
 * "Continue in another agent…" (thread lineage, spec 2026-10-14 §6): pick the agent, model,
 * effort and account a fork runs on. The source's own agent comes first as the native fork; any
 * other agent — or another account — is a continuation, handed a budgeted transcript of this
 * chat with its first message. The summary line says what will be carried over before anything
 * is created.
 *
 * Inline chips, as the new-chat menu has them (no nested popovers inside the dialog), and the
 * composer's model maths, so a model switch drops options the new model does not take.
 */
export function ContinueInAgentDialog(props: ContinueInAgentDialogProps): React.ReactElement | null {
  if (!props.open) return null;
  return <ContinueInAgentPanel {...props} />;
}

function ContinueInAgentPanel({
  onClose,
  source,
  pointLabel,
  previewFor,
  moreOlder,
  onSubmit,
  errorText
}: ContinueInAgentDialogProps): React.ReactElement {
  const registry = useAppStore((state) => state.registry);
  const agentAccounts = useAppStore((state) => state.agentAccounts);
  const preferredAccountByAgent = useAppStore((state) => state.preferredAccountByAgent);
  const preferredModelByAgent = useAppStore((state) => state.preferredModelByAgent);
  const launchSelectionFor = useAppStore((state) => state.launchSelectionFor);
  const providers = useProviderSnapshots();

  const agents = React.useMemo(() => continueAgentOptions(registry.agents, source.refId), [registry.agents, source.refId]);
  const [refId, setRefId] = React.useState(source.refId);
  // Each agent keeps what was picked for it, so switching back and forth loses nothing.
  const [selections, setSelections] = React.useState<Record<string, ModelSelection>>({});
  const [accounts, setAccounts] = React.useState<Record<string, string>>({});
  const [modelQuery, setModelQuery] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);

  const agent = agents.find((option) => option.refId === refId) ?? null;
  const sameAgent = refId === source.refId;
  const provider = providerForRefId(providers, refId);
  const catalogue = provider?.models ?? NO_MODELS;
  const defaultSelection = React.useMemo<ModelSelection | null>(() => {
    if (sameAgent && source.modelSelection) return source.modelSelection;
    const current = catalogue.filter((model) => !model.isLegacy);
    const slug = resolveLaunchModel({
      snapshot: current.length > 0 ? { models: current } : null,
      preferred: preferredModelByAgent[refId]
    });
    return slug ? launchSelectionFor(refId, slug) : null;
  }, [sameAgent, source.modelSelection, catalogue, preferredModelByAgent, refId, launchSelectionFor]);
  const selection = selections[refId] ?? defaultSelection;
  // The legacy models stay out of the chips, except the one the chat already runs on.
  const models = React.useMemo<ProviderModel[]>(
    () => catalogue.filter((model) => !model.isLegacy || model.slug === selection?.model),
    [catalogue, selection?.model]
  );
  const selectedModel = resolveSelectedModel(models, selection);
  const modelList = React.useMemo(
    () => launchModelList({ models, selected: selectedModel?.slug ?? null, query: modelQuery }),
    [models, selectedModel?.slug, modelQuery]
  );
  const descriptors = optionDescriptors(selectedModel);

  const accountOptions = React.useMemo(
    () =>
      !chatAccountSwitchSupported({ refId, adapterId: agent?.adapter })
        ? []
        : buildChatAccountOptions({ refId, accounts: agentAccounts?.accounts, shortLabel: shortAccountLabel }),
    [agent?.adapter, refId, agentAccounts?.accounts]
  );
  const defaultAccount = (() => {
    if (sameAgent) return sourceAccountChip(source);
    const familyDefault = (agentAccounts?.defaults as Partial<Record<string, string | null>> | undefined)?.[refId];
    const wanted = preferredAccountByAgent[refId] ?? familyDefault ?? SYSTEM_ACCOUNT_ID;
    return accountOptions.some((option) => option.id === wanted) ? wanted : SYSTEM_ACCOUNT_ID;
  })();
  const accountId = accounts[refId] ?? defaultAccount;

  const pick = { refId, modelSelection: selection, accountId };
  const mode = continueMode(source, pick, agent?.adapter ?? null);
  const targetName = agent?.name ?? refId;
  const loadingModels = mode === "handoff" && selection === null;
  const handoff = React.useMemo(
    () =>
      mode === "handoff"
        ? previewFor({ sameAgent: agent !== null && agent.adapter === source.adapter, modelSelection: selection, catalog: catalogue })
        : null,
    [mode, previewFor, agent, source.adapter, selection, catalogue]
  );
  const summary = continueSummaryText({
    mode,
    targetName,
    preview: handoff?.preview ?? null,
    moreOlder,
    ...(handoff !== null ? { budgetBytes: handoff.budgetBytes } : {})
  });

  const setSelection = (next: ModelSelection): void => setSelections((current) => ({ ...current, [refId]: next }));

  const submit = (): void => {
    if (busy || loadingModels || agent === null) return;
    setBusy(true);
    setError(null);
    onSubmit(continueRequestFields(source, pick))
      .then(() => onClose())
      .catch((failure: unknown) => setError(errorText(failure)))
      .finally(() => setBusy(false));
  };

  return (
    <Modal open onClose={busy ? () => undefined : onClose} className="max-w-lg flex-col">
      <div
        className="flex min-h-0 w-full flex-col"
        data-continue-in-agent=""
        onKeyDown={(event) => {
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            submit();
          }
        }}
      >
        <header className="flex items-start justify-between gap-3 px-5 pb-3 pt-4">
          <div className="min-w-0">
            <h2 className="text-base font-medium text-neutral-50">Continue in another agent</h2>
            <p className="mt-0.5 truncate text-xs text-neutral-400" title={source.title}>
              “{source.title}”, {pointLabel}
            </p>
          </div>
          <ModalCloseButton onClose={onClose} />
        </header>

        <div className="ac-scroll-thin flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto px-5 pb-4 pt-1">
          <Section label="Agent">
            {agents.length === 0 ? (
              <p className="text-xs text-neutral-400">No agent with a chat is installed.</p>
            ) : null}
            {agents.map((option) => (
              <button
                key={option.refId}
                type="button"
                role="radio"
                aria-checked={option.refId === refId}
                autoFocus={option.refId === refId}
                onClick={() => {
                  setRefId(option.refId);
                  setModelQuery("");
                  setError(null);
                }}
                className={choiceClass(option.refId === refId)}
              >
                <span className="flex h-4 w-4 shrink-0 items-center justify-center">
                  {getRegistryIcon("agent", option.refId, 13)}
                </span>
                <span className={option.same ? "shrink-0" : "truncate"}>{option.name}</span>
                {option.same ? (
                  <span className="min-w-0 truncate text-xs font-normal text-neutral-400">
                    same agent{option.adapter === "grok" || option.adapter === "antigravity" ? "" : " · native fork"}
                  </span>
                ) : null}
              </button>
            ))}
          </Section>

          <section className="flex flex-col gap-1.5" aria-label="Model">
            <h3 className="text-xs font-medium text-neutral-400">Model</h3>
            {models.length === 0 ? (
              <p className="flex items-center gap-1.5 text-xs text-neutral-400">
                <LoaderCircle size={12} className="animate-spin" aria-hidden />
                Loading {targetName}'s models…
              </p>
            ) : (
              <>
                {modelList.searchable ? (
                  <Input
                    type="search"
                    value={modelQuery}
                    onChange={(event) => setModelQuery(event.target.value)}
                    placeholder="Search models…"
                    aria-label={`Search ${targetName} models`}
                  />
                ) : null}
                <div role="radiogroup" aria-label="Model" className="flex flex-wrap gap-1.5">
                  {modelList.shown.map((choice) => {
                    const model = models.find((candidate) => candidate.slug === choice.slug);
                    return (
                      <ChoiceChip
                        key={choice.slug}
                        selected={choice.slug === selectedModel?.slug}
                        title={choice.provider ? `${choice.slug} · ${choice.provider}` : choice.slug}
                        onSelect={() => model && setSelection(applyModelSelection(selection, model))}
                      >
                        {choice.label}
                      </ChoiceChip>
                    );
                  })}
                  {modelList.hidden > 0 ? (
                    <span className="px-1 py-0.5 text-micro text-neutral-500">…and {modelList.hidden} more</span>
                  ) : null}
                </div>
              </>
            )}
          </section>

          {descriptors.map((descriptor) =>
            descriptor.type === "select" ? (
              <Section key={descriptor.id} label={descriptor.label}>
                {descriptor.options.map((choice) => (
                  <ChoiceChip
                    key={choice.id}
                    selected={currentOptionValue(selection, descriptor) === choice.id}
                    title={choice.description}
                    onSelect={() =>
                      setSelection(applyOptionSelection(selection ?? { model: selectedModel?.slug ?? "" }, descriptor.id, choice.id))
                    }
                  >
                    {choice.label}
                  </ChoiceChip>
                ))}
              </Section>
            ) : (
              <Section key={descriptor.id} label={descriptor.label}>
                {[true, false].map((value) => (
                  <ChoiceChip
                    key={String(value)}
                    selected={(currentOptionValue(selection, descriptor) === true) === value}
                    title={descriptor.description}
                    onSelect={() =>
                      setSelection(applyOptionSelection(selection ?? { model: selectedModel?.slug ?? "" }, descriptor.id, value))
                    }
                  >
                    {value ? "On" : "Off"}
                  </ChoiceChip>
                ))}
              </Section>
            )
          )}

          {accountOptions.length > 1 ? (
            <Section label="Account">
              {accountOptions.map((option) => (
                <ChoiceChip
                  key={option.id}
                  selected={option.id === accountId}
                  title={option.needsReauth ? `${option.label} — needs to sign in again` : option.label}
                  onSelect={() => setAccounts((current) => ({ ...current, [refId]: option.id }))}
                >
                  {option.label}
                  {option.needsReauth ? " ⚠" : ""}
                </ChoiceChip>
              ))}
            </Section>
          ) : null}

          <div
            role="status"
            data-continue-summary={mode}
            className="flex items-start gap-2 rounded-lg bg-neutral-800/50 px-3 py-2.5 text-xs text-neutral-200"
          >
            {mode === "handoff" ? (
              <ArrowRightLeft size={14} aria-hidden className="mt-px shrink-0 text-neutral-400" />
            ) : (
              <GitFork size={14} aria-hidden className="mt-px shrink-0 text-neutral-400" />
            )}
            <span>{summary}</span>
          </div>
          {error !== null ? (
            <p role="alert" className="text-xs text-danger-300 [overflow-wrap:anywhere]">
              {error}
            </p>
          ) : null}
        </div>

        <footer className="flex flex-wrap items-center justify-end gap-2 px-5 pb-4 pt-2">
          <Button variant="ghost" onClick={onClose} disabled={busy}>
            Cancel
          </Button>
          <Button onClick={submit} disabled={busy || loadingModels || agent === null} aria-busy={busy || undefined}>
            {busy ? <LoaderCircle size={12} className="animate-spin" aria-hidden /> : null}
            {continueActionLabel(mode, targetName)}
          </Button>
        </footer>
      </div>
    </Modal>
  );
}
