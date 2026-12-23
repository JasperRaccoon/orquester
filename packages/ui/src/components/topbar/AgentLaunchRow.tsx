import React from "react";
import { History, SlidersHorizontal } from "lucide-react";
import { RUNTIME_MODES, SYSTEM_ACCOUNT_ID, type CreateAgentChatSessionFields, type RegistryEntry } from "@orquester/api";
import { DropdownItem, IconButton, Input, SkeletonRows } from "../ui";
import { getRegistryIcon } from "../../icons";
import { useAppStore } from "../../store/app";
import { cn } from "../../lib/cn";
import { shortAccountLabel } from "../../lib/account-label";
import { relativeTime } from "../../lib/relative-time";
import { launchWithNotice } from "../../lib/launch-notice";
import { resumeAccountId } from "../../lib/resume-account";
import { isResumableByAgent } from "../../lib/session-kind";
import { RUNTIME_MODE_HINTS, RUNTIME_MODE_LABELS, runtimeModeForAgent } from "../../lib/chat-prefs";
import { useProviderSnapshot } from "../../lib/agent-chat/hooks";
import { launchModelList, resolveLaunchModel } from "../../lib/launch-models";
// boxes:
import { BOX_MANAGED_ACCOUNTS_NOTE, boxAccountOptions, launchAccountFor } from "../boxes/surfaces/box-surfaces.logic";
import { Choice, ChoiceGroup, LaunchRow } from "./launch-parts";

/** Past conversations listed inline per agent before the "…and N more" cutoff. */
const MAX_INLINE_CONVERSATIONS = 10;

/**
 * The past conversations of one agent, unfolded under its row.
 *
 * Deliberately inline rather than a hover flyout: the "+" menu renders as a
 * bottom sheet on mobile, where a nested submenu has nowhere to go, and the row
 * already unfolds inline for its launch options — so one pattern serves both
 * viewports. Mounted only while unfolded, which is what kicks off the (slow-ish)
 * scan; the store caches it per project for the other agents' lists.
 */
const ResumeList: React.FC<{
  agent: RegistryEntry;
  projectPath: string;
  /** The exact account the row's own click would launch with — a resume must
   *  run under the same identity, or the agent looks for the conversation in
   *  the wrong home and finds nothing. */
  accountId?: string;
  /** The row's own launch block; the picked conversation becomes its cursor. */
  chat: CreateAgentChatSessionFields;
}> = ({ agent, projectPath, accountId, chat }) => {
  const loadAgentConversations = useAppStore((s) => s.loadAgentConversations);
  const cached = useAppStore((s) => s.agentConversationsByProject[projectPath]);
  const openTab = useAppStore((s) => s.openTab);

  React.useEffect(() => {
    void loadAgentConversations(projectPath);
  }, [projectPath, loadAgentConversations]);

  // `undefined` (key absent) is "not fetched yet"; `[]` is "fetched, none".
  // Chat resumes under the conversation's own HOME instead of going through the
  // launcher's `resumeArgs` (§5.3).
  const mine = cached?.filter((c) => isResumableByAgent(c, agent.id));
  const shown = mine?.slice(0, MAX_INLINE_CONVERSATIONS) ?? [];
  const hidden = (mine?.length ?? 0) - shown.length;

  if (cached === undefined) {
    return <SkeletonRows rows={3} icon={false} label="Loading conversations" />;
  }
  if (shown.length === 0) {
    return <p className="px-2 py-1.5 text-xs text-neutral-500">No past conversations with {agent.name} in this project.</p>;
  }
  return (
    <>
      {shown.map((conversation) => (
        <DropdownItem
          key={conversation.id}
                    title={`${conversation.title}${
            conversation.preview ? `\n${conversation.preview}` : ""
          }`}
          onClick={() =>
            launchWithNotice(
              openTab({
                kind: "agent-chat",
                refId: agent.id,
                // Seeded from the conversation the user picked, so the tab
                // reads as the thread it continues rather than "Claude Code".
                title: conversation.title || agent.name,
                // account-attributed rows force their home (only it sees
                // the transcript); system rows honor the selected chip —
                // every managed home symlinks back to the system history.
                accountId: resumeAccountId(conversation, accountId),
                chat: {
                  ...chat,
                  accountId: resumeAccountId(conversation, accountId),
                  resume: {
                    home: conversation.home ?? "system",
                    conversationId: conversation.id
                  }
                }
              }),
              agent.name
            )
          }
        >
          <span className="flex min-w-0 items-baseline gap-2">
            <span className="min-w-0 flex-1 truncate">{conversation.title || "Untitled conversation"}</span>
            <span className="shrink-0 text-xs tabular-nums text-neutral-500">
              {relativeTime(conversation.updatedAt)}
            </span>
          </span>
        </DropdownItem>
      ))}
      {hidden > 0 && (
        <p className="px-2 py-1 text-xs text-neutral-500">…and {hidden} more</p>
      )}
    </>
  );
};

/** What an agent's row unfolds: its launch options, or its past conversations. */
export type AgentFold = "options" | "resume";

/**
 * One installed agent. Clicking the row launches it under the account, mode and
 * model its second line names; two buttons beside it unfold what changes those,
 * and the conversations to resume. The choices are remembered per launcher id
 * (client-local) so opening several tabs doesn't re-prompt. "System" carries the
 * SYSTEM_ACCOUNT_ID sentinel (not an omitted value) so it forces the host
 * identity over any per-agent default.
 */
export const AgentLaunchRow: React.FC<{
  /** The launcher entry's id. */
  id: string;
  agent: RegistryEntry;
  projectPath?: string;
  inBox?: boolean;
  /** Which of the row's two folds is open. One in the whole launcher, so its owner keeps it. */
  fold: AgentFold | null;
  onFold: (fold: AgentFold | null) => void;
}> = ({ id, agent, projectPath, inBox = false, fold, onFold }) => {
  const openTab = useAppStore((s) => s.openTab);
  const agentAccounts = useAppStore((s) => s.agentAccounts);
  const preferred = useAppStore((s) => s.preferredAccountByAgent[agent.id]);
  const setPreferredAccount = useAppStore((s) => s.setPreferredAccount);
  const preferredModel = useAppStore((s) => s.preferredModelByAgent[agent.id]);
  const setPreferredModel = useAppStore((s) => s.setPreferredModel);
  const launchSelectionFor = useAppStore((s) => s.launchSelectionFor);
  const setNotice = useAppStore((s) => s.setNotice);
  const chatPrefs = useAppStore((s) => s.chatPrefs);
  const setPreferredRuntimeMode = useAppStore((s) => s.setPreferredRuntimeMode);
  // The adapter's live catalog, once the host has published one. `null` until
  // then, which is exactly the state a fresh daemon is in — the row degrades to
  // "launch with the provider's own default model" rather than blocking.
  const providerSnapshot = useProviderSnapshot(agent.id);

  const managed = (agentAccounts?.accounts ?? []).filter((a) => a.agent === agent.id);

  // boxes: a chat in a box project runs under a managed account only (spec 2026-10-19
  // §17.16) — no System chip, and the first managed account when the wanted one is System.
  const options = boxAccountOptions(
    [
      { id: SYSTEM_ACCOUNT_ID, label: "System" },
      ...managed.map((a) => ({ id: a.id, label: shortAccountLabel(a.label) }))
    ],
    inBox
  );
  const fallback = agentAccounts?.defaults[agent.id as "claude" | "codex" | "grok"] ?? SYSTEM_ACCOUNT_ID;
  const wanted = preferred ?? fallback;
  const launchAccount = launchAccountFor(options, wanted, inBox);
  const selectedAccount = launchAccount ?? SYSTEM_ACCOUNT_ID;

  // The models come from the adapter's own catalog once the host has published
  // a snapshot.
  const catalogModelsForAgent = React.useMemo(
    () => (providerSnapshot?.models ?? []).filter((m) => !m.isLegacy),
    [providerSnapshot]
  );
  // The catalogue resolves the selection, and it is NEVER empty when a
  // catalogue exists — the host rejects a blank model at thread creation.
  const selectedModel =
    resolveLaunchModel({
      snapshot: catalogModelsForAgent.length ? { models: catalogModelsForAgent } : null,
      preferred: preferredModel
    }) ?? undefined;
  // A catalogue of 378 models is not a picker: show a short, stable subset and
  // put the rest behind a search rather than rendering the whole wall.
  const [modelQuery, setModelQuery] = React.useState("");
  const catalogList = React.useMemo(
    () =>
      launchModelList({
        models: catalogModelsForAgent,
        selected: selectedModel ?? null,
        query: modelQuery
      }),
    [catalogModelsForAgent, selectedModel, modelQuery]
  );
  // Two versions of one model share a short name; those chips show what tells them apart.
  const chipLabel = (choice: { slug: string; label: string }) => {
    if (catalogList.shown.filter((other) => other.label === choice.label).length < 2) return choice.label;
    const name = catalogModelsForAgent.find((m) => m.slug === choice.slug)?.name;
    return name && name !== choice.label ? name : choice.slug;
  };
  // Chips are offered wherever there is more than one thing to pick.
  const showModelChips = catalogModelsForAgent.length > 1;
  const runtimeMode = runtimeModeForAgent(chatPrefs, agent.id);
  const selectedModelLabel = selectedModel
    ? (catalogModelsForAgent.find((m) => m.slug === selectedModel)?.shortName ??
      catalogModelsForAgent.find((m) => m.slug === selectedModel)?.name ??
      selectedModel)
    : null;

  // The §6.1 launch block, shared by the row's own click and its resume rows so
  // a resumed thread starts under exactly the settings the row advertises.
  //
  // `modelSelection.model` is REQUIRED by the host — a blank is refused at
  // thread creation — so a row with no resolvable model does not post a launch
  // it knows will fail; `launchModel` being null is what disables it.
  const launchModel = selectedModel ?? null;
  const chatFields: CreateAgentChatSessionFields | null = launchModel
    ? {
        accountId: selectedAccount,
        modelSelection: launchSelectionFor(agent.id, launchModel),
        runtimeMode
      }
    : null;

  const launch = () => {
    // boxes: nothing to launch a box chat with until a managed account exists.
    if (launchAccount === null) {
      setNotice({
        title: agent.name,
        message: `${BOX_MANAGED_ACCOUNTS_NOTE}: add a ${agent.name} account in Settings → Agents to start one here.`
      });
      return;
    }
    if (!chatFields) {
      // The catalogue has not arrived, so there is no model to name and
      // the host would refuse the create. Say that instead of firing a
      // request that comes back as "modelSelection.model is required".
      setNotice({
        title: agent.name,
        message: "Still loading this agent's models — try again in a moment."
      });
      return;
    }
    launchWithNotice(
      // Agent tabs are chat only (§1): the terminal launch path for agents
      // is gone, and a row without an adapter is never rendered.
      openTab({
        kind: "agent-chat",
        refId: agent.id,
        title: agent.name,
        accountId: selectedAccount,
        chat: chatFields
      }),
      agent.name
    );
  };

  // Resume is offered inside a project (conversations are scoped to one), and
  // only where the row itself could launch: no resolvable model means no launch
  // block, so its conversations would be offered and refused. Chat resumes under
  // the conversation's HOME rather than through the launcher's `resumeArgs` (§5.3).
  const resumable = projectPath !== undefined && chatFields !== null && launchAccount !== null;
  const summary = [
    managed.length > 0
      ? (options.find((o) => o.id === selectedAccount)?.label ?? "System")
      : inBox
        ? "No managed account"
        : null,
    selectedModelLabel,
    RUNTIME_MODE_LABELS[runtimeMode]
  ]
    .filter((part): part is string => Boolean(part))
    .join(" · ");
  const foldButton = (kind: AgentFold, label: string, icon: React.ReactNode) => (
    <IconButton
      label={label}
      aria-expanded={fold === kind}
      className={cn(fold === kind && "bg-neutral-700 text-neutral-50")}
      onClick={() => onFold(fold === kind ? null : kind)}
    >
      {icon}
    </IconButton>
  );

  return (
    <>
      <LaunchRow
        id={id}
        icon={getRegistryIcon("agent", agent.id, 18)}
        label={agent.name}
        detail={summary}
        onLaunch={launch}
        aside={
          <span className="flex shrink-0">
            {resumable && foldButton("resume", "Resume a conversation", <History size={14} />)}
            {foldButton("options", "Launch options", <SlidersHorizontal size={14} />)}
          </span>
        }
      />
      {fold === "resume" && resumable ? (
        <div className="mb-1 ml-8 animate-rise motion-reduce:animate-none">
          <ResumeList agent={agent} projectPath={projectPath} accountId={selectedAccount} chat={chatFields} />
        </div>
      ) : null}
      {fold === "options" ? (
        <div className="mb-2 ml-10 mr-2 mt-1.5 flex animate-rise flex-col gap-3 motion-reduce:animate-none">
          {managed.length > 0 ? (
            // First: the one choice the composer cannot change afterwards.
            <ChoiceGroup label="Account">
              {options.map((o) => (
                <Choice key={o.id} selected={o.id === selectedAccount} title={o.label} onSelect={() => setPreferredAccount(agent.id, o.id)}>
                  {o.label}
                </Choice>
              ))}
            </ChoiceGroup>
          ) : null}
          {/* boxes: why the System chip is missing. */}
          {inBox ? (
            <p className="text-xs text-neutral-500" title="The System account's login lives on this host and cannot be lent to a VM">
              {BOX_MANAGED_ACCOUNTS_NOTE}
            </p>
          ) : null}
          {showModelChips ? (
            <ChoiceGroup label="Model">
              {/* A catalogue is not a picker: OpenCode reports 378 models, and
                  rendering them inline made this menu a multi-screen wall that
                  every open paid for. Search appears only once there is more than
                  a screenful to search. */}
              {catalogList.searchable ? (
                <Input
                  type="search"
                  value={modelQuery}
                  onChange={(event) => setModelQuery(event.target.value)}
                  placeholder="Search models…"
                  aria-label={`Search ${agent.name} models`}
                  className="mb-0.5 h-7 basis-full text-xs"
                />
              ) : null}
              {catalogList.shown.map((choice) => (
                <Choice
                  key={choice.slug}
                  selected={choice.slug === selectedModel}
                  onSelect={() => setPreferredModel(agent.id, choice.slug)}
                  // The friendly name reads on the chip; the slug is what the
                  // launch actually sends, so it stays available on hover.
                  title={choice.provider ? `${choice.slug} · ${choice.provider}` : choice.slug}
                >
                  {chipLabel(choice)}
                </Choice>
              ))}
              {catalogList.hidden > 0 ? (
                <span className="flex h-6 items-center px-1 text-xs text-neutral-500 coarse:h-9">…and {catalogList.hidden} more</span>
              ) : null}
            </ChoiceGroup>
          ) : null}
          {/* Permission mode (§4.4). Every provider expresses it as launch
              configuration, so it is picked BEFORE the session exists; changing it
              later restarts the session, which the composer's own chip owns. */}
          <ChoiceGroup label="Permissions" hint={RUNTIME_MODE_HINTS[runtimeMode]}>
            {RUNTIME_MODES.map((mode) => (
              <Choice
                key={mode}
                selected={mode === runtimeMode}
                tone={mode === "full-access" ? "danger" : "accent"}
                title={RUNTIME_MODE_HINTS[mode]}
                onSelect={() => setPreferredRuntimeMode(agent.id, mode)}
              >
                {RUNTIME_MODE_LABELS[mode]}
              </Choice>
            ))}
          </ChoiceGroup>
        </div>
      ) : null}
    </>
  );
};
