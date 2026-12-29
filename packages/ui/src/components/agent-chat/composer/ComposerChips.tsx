import React from "react";
import {
  AlertTriangle,
  ChevronDown,
  FilePen,
  Hand,
  ListTodo,
  LockOpen,
  Search,
  UserRound,
  WandSparkles,
  type LucideIcon
} from "lucide-react";
import { SYSTEM_ACCOUNT_ID } from "@orquester/api";
import type {
  InteractionMode,
  ModelSelection,
  ProviderModel,
  RuntimeMode,
  SelectProviderOptionDescriptor
} from "@orquester/api/agent-chat";
import {
  currentOptionValue,
  modelChipLabel,
  optionChoiceLabel,
  optionDescriptors,
  REASONING_OPTION_IDS,
  RUNTIME_MODE_LABELS,
  RUNTIME_MODE_SHORT_HINTS as RUNTIME_MODE_HINTS,
  RUNTIME_MODES
} from "@orquester/api/agent-chat";

import { cn } from "../../../lib/cn";
import { forgeLinksInText } from "../../../lib/github-links/text-links";
import { isComposingKey } from "../../../lib/ime";
import { useMediaQuery } from "../../../hooks/use-media-query";
import { useUsageNow } from "../../../hooks/use-usage-display";
import { LoginExpiryWarning } from "../../auth/LoginExpiryWarning";
import { loginExpiryWarning } from "../../../lib/login-expiry";
import type { ChatAccountOption } from "../../../lib/agent-chat/account-switch";
import { Glide } from "../../ui/glide";
import { ForgeLinkPill } from "../forge-links/ForgeLinkPill";
import { Kbd } from "../../ui/kbd";
import {
  ComposerMenuLabel,
  ComposerMenuNote,
  ComposerMenuRow,
  ComposerMenuSeparator,
  ComposerPopover
} from "../primitives/ComposerPopover";
import { COMPOSER_CHIP, COMPOSER_CHIP_ON, COMPOSER_CHIP_WIDE_ONLY, COMPOSER_CHIP_WORD } from "./chip";
import { applyModelSelection, applyOptionSelection } from "./composer-model";
import type { ComposerControlCommand } from "../../../lib/agent-chat/keybindings.logic";
import { shortcutLabelFor } from "./composer-shortcuts";

/**
 * The composer's controls that say how the next message runs: the
 * access level, plan mode, the account, and the model with its options.
 *
 * They read as a sentence of the current choices — "Full access … Opus 5.6
 * High" — and only what differs from the default takes a place in the row: plan
 * mode off, the Global profile and the System account live in the "+" menu
 * (`ComposerAddMenu`), and an option at its default lives in the model's menu.
 *
 * **Every one that does something is a `<button>` carrying a
 * `data-composer-shortcut` token**, which is what lets one keybinding handler
 * drive them all (see `composer-shortcuts.ts`); the model's button answers both
 * `model` and `effort`. The account's carries one too now that it is a picker,
 * but no chord is bound to it — a token makes a control addressable, a
 * chord is a separate decision.
 */

/** What `openControl` is opening right now; null for a click. Read in the click it causes. */
export type RequestedControl = React.MutableRefObject<ComposerControlCommand | null>;

export interface ModelChipProps {
  models: readonly ProviderModel[];
  selection: ModelSelection | null;
  selectedModel: ProviderModel | null;
  disabled?: boolean;
  onChange: (selection: ModelSelection) => void;
  /** Focus returns here when the popover closes — never to a vanished button. */
  returnFocusTo?: () => HTMLElement | null;
  requested: RequestedControl;
}

/** More models than this and the list gets a filter field. */
const MODEL_FILTER_MIN = 9;

const isReasoning = (descriptor: SelectProviderOptionDescriptor): boolean => REASONING_OPTION_IDS.includes(descriptor.id);

/** The options the button names after the model: how hard it thinks, and any other not at its default. */
function namedOptions(selection: ModelSelection | null, model: ProviderModel | null): string[] {
  const names: string[] = [];
  for (const descriptor of optionDescriptors(model)) {
    const value = currentOptionValue(selection, descriptor);
    if (descriptor.type === "boolean") {
      if (value === true) names.push(descriptor.label);
      continue;
    }
    const usual = descriptor.options.find((choice) => choice.isDefault)?.id;
    const label = optionChoiceLabel(descriptor, value);
    if (label !== null && (isReasoning(descriptor) || value !== usual)) names.push(label);
  }
  return names;
}

/**
 * The model and how it runs, as one control: "Opus 5.6 High".
 *
 * Its menu holds the models, then the chosen model's options — a select as a
 * row of choices with the chosen one explained under it, a boolean as a
 * switch — so one look answers "what will answer me, and how". A model closes
 * it; an option does not, unless the effort chord opened it for that one pick.
 */
export function ModelChip({
  models,
  selection,
  selectedModel,
  disabled,
  onChange,
  returnFocusTo,
  requested
}: ModelChipProps): React.ReactElement {
  const [openedFor, setOpenedFor] = React.useState<"model" | "effort">("model");
  const descriptors = optionDescriptors(selectedModel);
  const reasoning = descriptors.some((descriptor) => descriptor.type === "select" && isReasoning(descriptor));
  const name = modelChipLabel(selectedModel, selection);
  const options = namedOptions(selection, selectedModel);
  return (
    <ComposerPopover
      label="Model"
      width="w-80"
      align="end"
      returnFocusTo={returnFocusTo}
      renderTrigger={(triggerProps) => (
        <button
          {...triggerProps}
          onClick={() => {
            setOpenedFor(requested.current === "effort" ? "effort" : "model");
            triggerProps.onClick();
          }}
          type="button"
          disabled={disabled}
          // The effort chord and `/effort` open this same menu, at the effort.
          data-composer-shortcut={reasoning ? "model effort" : "model"}
          title={`Model for this thread: ${[name ?? "none", ...options].join(", ")}`}
          className={cn(COMPOSER_CHIP, "shrink [@container(max-width:18rem)]:px-1")}
        >
          {/* One line of whole words: an option that does not fit wraps out of
              sight instead of leaving a letter and an ellipsis. */}
          <span className="flex h-5 min-w-0 flex-wrap justify-end gap-x-1.5 overflow-hidden leading-5">
            <span className="min-w-0 max-w-full truncate font-medium text-neutral-200">{name ?? "Model"}</span>
            {options.map((option, index) => (
              <span key={index} className="whitespace-nowrap">
                {index > 0 ? "· " : null}
                {option}
              </span>
            ))}
          </span>
          <ChevronDown size={12} className="shrink-0 text-neutral-500 [@container(max-width:18rem)]:hidden" aria-hidden />
        </button>
      )}
    >
      {(close) => (
        <ModelMenu
          models={models}
          selection={selection}
          selectedModel={selectedModel}
          onChange={onChange}
          openedFor={openedFor}
          close={close}
        />
      )}
    </ComposerPopover>
  );
}

function ModelMenu({
  models,
  selection,
  selectedModel,
  onChange,
  openedFor,
  close
}: Pick<ModelChipProps, "models" | "selection" | "selectedModel" | "onChange"> & {
  openedFor: "model" | "effort";
  close: () => void;
}): React.ReactElement {
  const [query, setQuery] = React.useState("");
  // A finger did not come to type: the field waits for a tap there.
  const finePointer = useMediaQuery("(pointer: fine)");
  const descriptors = optionDescriptors(selectedModel);
  const filtering = models.length >= MODEL_FILTER_MIN;
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const shown = words.length === 0
    ? models
    : models.filter((model) => {
        const text = `${model.name} ${model.slug} ${model.subProvider ?? ""}`.toLowerCase();
        return words.every((word) => text.includes(word));
      });
  const combo = shortcutLabelFor("model");
  const pickModel = (model: ProviderModel): void => {
    close();
    onChange(applyModelSelection(selection, model));
  };
  const setOption = (id: string, value: string | boolean): void =>
    onChange(applyOptionSelection(selection ?? { model: selectedModel?.slug ?? "" }, id, value));

  return (
    <>
      <ComposerMenuLabel end={combo ? <Kbd>{combo}</Kbd> : null}>Model</ComposerMenuLabel>
      {filtering ? (
        <label className="relative mb-1 block">
          <span className="sr-only">Find a model</span>
          <Search size={14} aria-hidden className="pointer-events-none absolute left-2 top-1/2 -translate-y-1/2 text-neutral-500" />
          <input
            data-menu-filter=""
            autoFocus={finePointer && openedFor === "model"}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || isComposingKey(event)) return;
              event.preventDefault();
              if (shown[0]) pickModel(shown[0]);
            }}
            placeholder="Find a model"
            className="h-8 w-full rounded-lg bg-neutral-800/50 pl-8 pr-2 text-base text-neutral-100 placeholder:text-neutral-500 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent fine:sm:text-ui coarse:h-10"
          />
        </label>
      ) : null}
      {models.length === 0 ? (
        <p className="px-2 py-2 text-xs text-neutral-400">No models reported yet.</p>
      ) : shown.length === 0 ? (
        <p className="px-2 py-2 text-xs text-neutral-400">No model matches “{query.trim()}”.</p>
      ) : null}
      {/* A long list scrolls by itself, so the options under it stay in sight. */}
      <div className={cn(filtering && "ac-scroll-thin max-h-60 overflow-y-auto overscroll-contain")}>
        {shown.map((model) => (
          <ComposerMenuRow
            key={model.slug}
            selected={model.slug === selectedModel?.slug}
            hint={model.subProvider ?? (model.isLegacy ? "Legacy" : undefined)}
            onClick={() => pickModel(model)}
          >
            {model.name}
          </ComposerMenuRow>
        ))}
      </div>
      {descriptors.length > 0 ? <ComposerMenuSeparator /> : null}
      {descriptors.map((descriptor) =>
        descriptor.type === "select" ? (
          <OptionChoices
            key={descriptor.id}
            descriptor={descriptor}
            value={currentOptionValue(selection, descriptor)}
            focusOnOpen={openedFor === "effort" && isReasoning(descriptor)}
            onPick={(id) => {
              if (openedFor === "effort" && isReasoning(descriptor)) close();
              setOption(descriptor.id, id);
            }}
          />
        ) : (
          <ToggleRow
            key={descriptor.id}
            label={descriptor.label}
            hint={descriptor.description}
            on={currentOptionValue(selection, descriptor) === true}
            onToggle={(next) => setOption(descriptor.id, next)}
          />
        )
      )}
    </>
  );
}

/** One select descriptor — effort, context, service tier, agent — as a row of choices. */
function OptionChoices({
  descriptor,
  value,
  focusOnOpen,
  onPick
}: {
  descriptor: SelectProviderOptionDescriptor;
  value: string | boolean | undefined;
  focusOnOpen: boolean;
  onPick: (id: string) => void;
}): React.ReactElement {
  const row = React.useRef<HTMLDivElement>(null);
  React.useEffect(() => {
    if (!focusOnOpen) return;
    const chosen = row.current?.querySelector<HTMLElement>('[data-selected="true"]') ?? row.current?.querySelector("button");
    chosen?.focus({ preventScroll: true });
    chosen?.scrollIntoView?.({ block: "nearest" });
    // On open only: a pick must not pull focus back here.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  // Only the reasoning select answers to `/effort` and the effort chord.
  const combo = isReasoning(descriptor) ? shortcutLabelFor("effort") : null;
  const chosen = descriptor.options.find((choice) => choice.id === value);
  const note = chosen?.description || descriptor.description;
  return (
    <div className="pb-1 pt-0.5">
      <ComposerMenuLabel end={combo ? <Kbd>{combo}</Kbd> : null}>{descriptor.label}</ComposerMenuLabel>
      <div ref={row} data-menu-inline="" role="group" aria-label={descriptor.label} className="relative flex flex-wrap gap-x-0.5">
        <Glide active={typeof value === "string" ? value : null} className="rounded-lg bg-neutral-700/70" />
        {descriptor.options.map((choice) => (
          <button
            key={choice.id}
            type="button"
            role="menuitem"
            data-selected={choice.id === value ? "true" : undefined}
            data-glide={choice.id === value ? "" : undefined}
            aria-current={choice.id === value ? "true" : undefined}
            title={choice.description || undefined}
            onClick={() => onPick(choice.id)}
            className={cn(
              "ac-press relative inline-flex h-7 max-w-full items-center rounded-lg px-2 text-ui coarse:h-10",
              "focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent",
              choice.id === value ? "font-medium text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-100"
            )}
          >
            <span className="truncate">{choice.label}</span>
          </button>
        ))}
      </div>
      {note ? <p className="px-2 pt-1 text-xs text-neutral-400">{note}</p> : null}
    </div>
  );
}

/** A menu row that switches something on and off, with the switch drawn at its end. */
export function ToggleRow({
  label,
  hint,
  icon,
  on,
  disabled,
  onToggle
}: {
  label: string;
  hint?: string;
  icon?: React.ReactNode;
  on: boolean;
  disabled?: boolean;
  onToggle: (next: boolean) => void;
}): React.ReactElement {
  return (
    <ComposerMenuRow
      icon={icon}
      hint={hint}
      disabled={disabled}
      role="menuitemcheckbox"
      aria-checked={on}
      trailing={
        <span
          aria-hidden
          className={cn(
            "relative h-4 w-7 rounded-full transition-colors duration-150",
            on ? "bg-accent-solid" : "bg-neutral-700 [[data-mode=light]_&]:bg-neutral-500"
          )}
        >
          <span
            className={cn(
              "absolute left-0.5 top-0.5 h-3 w-3 rounded-full bg-white shadow-sm transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
              on && "translate-x-3"
            )}
          />
        </span>
      }
      onClick={() => onToggle(!on)}
    >
      {label}
    </ComposerMenuRow>
  );
}

export interface RuntimeModeChipProps {
  mode: RuntimeMode;
  disabled?: boolean;
  onChange: (mode: RuntimeMode) => void;
  returnFocusTo?: () => HTMLElement | null;
}

/** One shape per level, from "asks you" to "open": told apart before the word is read. */
export const RUNTIME_MODE_ICONS: Record<RuntimeMode, LucideIcon> = {
  "approval-required": Hand,
  "auto-accept-edits": FilePen,
  auto: WandSparkles,
  "full-access": LockOpen
};

/** The access level's choices: its chip's menu, and a page of the "+" while the row has no room for the chip. */
export function RuntimeModeRows({
  mode,
  onChange,
  close
}: Pick<RuntimeModeChipProps, "mode" | "onChange"> & { close: () => void }): React.ReactElement {
  return (
    <>
      {RUNTIME_MODES.map((candidate) => {
        const CandidateIcon = RUNTIME_MODE_ICONS[candidate];
        return (
          <ComposerMenuRow
            key={candidate}
            icon={<CandidateIcon size={14} aria-hidden />}
            selected={candidate === mode}
            hint={RUNTIME_MODE_HINTS[candidate]}
            onClick={() => {
              close();
              if (candidate !== mode) onChange(candidate);
            }}
          >
            {RUNTIME_MODE_LABELS[candidate]}
          </ComposerMenuRow>
        );
      })}
      <ComposerMenuNote>Changing this restarts the agent session. The conversation is kept.</ComposerMenuNote>
    </>
  );
}

/**
 * The access level.
 *
 * Its menu says out loud that a change restarts the session — every provider
 * expresses the mode as launch configuration, so this is not a setting
 * that quietly takes effect next turn.
 */
export function RuntimeModeChip({
  mode,
  disabled,
  onChange,
  returnFocusTo
}: RuntimeModeChipProps): React.ReactElement {
  const combo = shortcutLabelFor("mode");
  const Icon = RUNTIME_MODE_ICONS[mode];
  return (
    <ComposerPopover
      label="Permissions"
      width="w-72"
      returnFocusTo={returnFocusTo}
      renderTrigger={(triggerProps) => (
        <button
          {...triggerProps}
          type="button"
          disabled={disabled}
          data-composer-shortcut="mode"
          title={`${RUNTIME_MODE_LABELS[mode]}: ${RUNTIME_MODE_HINTS[mode]}. Changing it restarts the session.`}
          className={cn(COMPOSER_CHIP, "shrink-0")}
        >
          <Icon size={14} aria-hidden className="shrink-0" />
          <span className={COMPOSER_CHIP_WORD}>{RUNTIME_MODE_LABELS[mode]}</span>
        </button>
      )}
    >
      {(close) => (
        <>
          <ComposerMenuLabel end={combo ? <Kbd>{combo}</Kbd> : null}>Permissions</ComposerMenuLabel>
          <RuntimeModeRows mode={mode} onChange={onChange} close={close} />
        </>
      )}
    </ComposerPopover>
  );
}

export interface PlanChipProps {
  disabled?: boolean;
  onChange: (mode: InteractionMode) => void;
}

/** Plan mode while it is on; a press turns it off. Off, it is a row of the "+" menu. */
export function PlanChip({ disabled, onChange }: PlanChipProps): React.ReactElement {
  return (
    <button
      type="button"
      disabled={disabled}
      data-composer-shortcut="plan"
      aria-pressed
      title="Plan mode — the agent proposes before it acts. Click to turn it off."
      onClick={() => onChange("default")}
      className={cn(COMPOSER_CHIP, COMPOSER_CHIP_ON, "shrink-0 font-medium")}
    >
      <ListTodo size={14} aria-hidden className="shrink-0" />
      <span className={COMPOSER_CHIP_WORD}>Plan mode</span>
    </button>
  );
}

/** How long the draft must rest before its links become chips: typing `/pull/123` reads one PR, not three. */
export const LINK_CHIPS_SETTLE_MS = 400;

export interface ComposerLinkChipsProps {
  /** The live draft. */
  text: string;
  /** The thread's project, whose workspace account reads previews. */
  projectPath: string | null;
}

/**
 * The GitHub (and GitLab/Bitbucket change-request) links in the draft, as the
 * same pills the timeline draws, so the user sees what a message references
 * before sending it. The draft itself stays plain text in the `<textarea>`;
 * a chip is a real link that opens the page, with the hover card on hover or
 * focus. Renders nothing while the draft names no forge link.
 */
export function ComposerLinkChips({ text, projectPath }: ComposerLinkChipsProps): React.ReactElement | null {
  const [settled, setSettled] = React.useState(text);
  React.useEffect(() => {
    // A cleared draft (a send) clears the row at once; anything else waits for the typing to rest.
    if (text.length === 0) {
      setSettled(text);
      return;
    }
    const timer = setTimeout(() => setSettled(text), LINK_CHIPS_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [text]);
  const links = React.useMemo(() => forgeLinksInText(settled), [settled]);
  if (links.length === 0) return null;
  return (
    <ul aria-label="Links in this message" className="flex min-w-0 flex-wrap items-center gap-1 pt-2">
      {links.map((link) => (
        <li key={link.url} className="min-w-0 max-w-full">
          <ForgeLinkPill link={link} variant="chip" projectPath={projectPath} />
        </li>
      ))}
    </ul>
  );
}

export interface AccountChipProps {
  label: string;
  /** Absent (or empty) means there is nothing to pick — see {@link accountPickable}. */
  options?: readonly ChatAccountOption[];
  /** The id currently selected; matched against `options`. */
  selectedId?: string;
  /** False while what even a busy switch cannot clear is in flight (`chatAccountSwitchGate`). */
  canSwitch?: boolean;
  /**
   * Why a closed chip is closed: a running compaction in the host's words, or
   * a busy switch in flight. Absent ⇒ the chip's own "available when idle".
   */
  disabledReason?: string | null;
  onChange?: (accountId: string) => void;
  returnFocusTo?: () => HTMLElement | null;
  /** boxes: why some accounts are not offered ("Box chats use managed accounts only"). */
  note?: string;
}

/** Why the chip is inert, in the one place the copy lives. */
const ACCOUNT_BUSY_TITLE = "Available when the agent is idle";

/**
 * Whether there is an account to pick. An OpenCode thread runs under its
 * server's identity: a control there could only refuse, so it stays a line of
 * the "+" menu.
 */
export function accountPickable(props: Pick<AccountChipProps, "onChange" | "options">): boolean {
  return props.onChange !== undefined && props.options !== undefined && props.options.length > 0;
}

/** Why the account cannot be switched now; null when it can. */
export function accountBlockedReason(props: Pick<AccountChipProps, "canSwitch" | "disabledReason">): string | null {
  return props.canSwitch === false ? (props.disabledReason ?? ACCOUNT_BUSY_TITLE) : null;
}

/**
 * Whether the account takes a place in the row: it is not the System login, it
 * is changing, or its login is about to run out. Otherwise the "+" menu names it.
 */
export function accountShownInRow(props: AccountChipProps, now: number): boolean {
  if (!accountPickable(props)) return false;
  const selected = props.options?.find((option) => option.id === props.selectedId);
  return (
    props.selectedId !== SYSTEM_ACCOUNT_ID ||
    selected === undefined ||
    selected.label !== props.label ||
    loginExpiryWarning(selected, now) !== null
  );
}

/**
 * The account chip.
 *
 * It is a **picker** (account switch): the switch is applied on the
 * next message by restarting the provider child. On a busy chat the pick goes
 * through the view's warning modal, which has the daemon stop the work first.
 * It carries a `data-composer-shortcut`
 * token so the one keybinding handler can
 * address it, but deliberately **no chord**.
 */
export function AccountChip(props: AccountChipProps): React.ReactElement {
  const { label, options, selectedId, returnFocusTo, note } = props;
  const now = useUsageNow();
  const selected = options?.find((option) => option.id === selectedId);
  const warning = selected ? loginExpiryWarning(selected, now) : null;
  const blocked = accountBlockedReason(props);
  return (
    <>
      <ComposerPopover
        label="Account"
        width="w-72"
        returnFocusTo={returnFocusTo}
        renderTrigger={(triggerProps) => (
          <button
            {...triggerProps}
            type="button"
            disabled={blocked !== null}
            data-composer-shortcut="account"
            title={[blocked ?? `Running as ${label} — click to switch`, warning, note].filter(Boolean).join(" — ")}
            className={cn(COMPOSER_CHIP, "max-w-40", COMPOSER_CHIP_WIDE_ONLY)}
          >
            {warning ? (
              <AlertTriangle size={14} aria-hidden className="shrink-0 text-warn" />
            ) : (
              <UserRound size={14} aria-hidden className="shrink-0" />
            )}
            <span className="truncate">{label}</span>
          </button>
        )}
      >
        {(close) => (
          <>
            <ComposerMenuLabel>Account</ComposerMenuLabel>
            <AccountMenu {...props} close={close} />
          </>
        )}
      </ComposerPopover>
      {selected && warning ? (
        <LoginExpiryWarning login={selected} now={now} className="min-w-0 px-1 [@container(max-width:40rem)]:hidden" />
      ) : null}
    </>
  );
}

/** The choices themselves: the chip's menu, and a page of the "+" menu. */
export function AccountMenu({
  options = [],
  selectedId,
  onChange,
  note,
  close
}: AccountChipProps & { close: () => void }): React.ReactElement {
  const now = useUsageNow();
  return (
    <>
      {options.map((option) => (
        <ComposerMenuRow
          key={option.id}
          selected={option.id === selectedId}
          hint={loginExpiryWarning(option, now) ? <LoginExpiryWarning login={option} now={now} /> : undefined}
          onClick={() => {
            close();
            if (option.id !== selectedId) onChange?.(option.id);
          }}
        >
          {option.label}
        </ComposerMenuRow>
      ))}
      {note ? (
        <ComposerMenuNote title="The System account's login lives on this host and cannot be lent to a VM" data-account-note="">
          {note}
        </ComposerMenuNote>
      ) : null}
      <ComposerMenuNote>Applies to your next message. The conversation is kept.</ComposerMenuNote>
    </>
  );
}
