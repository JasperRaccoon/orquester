// Ported from T3 Code (MIT): apps/web/src/components/chat/ChatComposer.tsx,
// apps/web/src/components/ChatView.tsx (the composer overlay and its inset)
import React from "react";
import { flushSync } from "react-dom";
import { Paperclip } from "lucide-react";
import type {
  AttachmentRef,
  ComposerContextRecord,
  InteractionMode,
  ModelSelection,
  ScheduledPromptTurn,
  ThreadItem
} from "@orquester/api/agent-chat";
import { findReasoningDescriptor, MAX_TURN_ATTACHMENTS, resolveSelectedModel } from "@orquester/api/agent-chat";

import { cn } from "../../../lib/cn";
import { useMediaQuery } from "../../../hooks/use-media-query";
import { useSoftKeyboardOpen } from "../../../hooks/use-soft-keyboard-open";
import { insideKeyboardSurface } from "../../../lib/keyboard-surfaces";
import { useAppStore } from "../../../store/app";
import { attachmentPathOf, EMPTY_DRAFT as EMPTY_PERSISTED_DRAFT, type ComposerDraft } from "../../../lib/agent-chat/composer.logic";
import { useAgentChatDraft } from "../../../lib/agent-chat/hooks";
import { createEscapeSequence, type EscapeSequence } from "../../../lib/agent-chat/rewind.logic";
import type { ChatComposerProps } from "../contracts";
import { ComposerLinkChips } from "./ComposerChips";
import { useComposerVoice } from "./ComposerVoice";
import { insertTranscript } from "../../../lib/voice/preferences";
import { ComposerFooterControls } from "./ComposerFooterControls";
import { compactsBeforeSend } from "../../../lib/agent-chat/resume-compaction.logic";
import type { ProfileChipProps } from "./ProfileChip";
import { removeFilePath, textNamesPath } from "./composer-files";
import {
  imageOrdinal,
  imagePlaceholder,
  removeImagePlaceholder,
  revokeImagePreviews,
  withoutPreviews
} from "./composer-images";
import {
  REWIND_ESCAPE_HINT,
  REWIND_ESCAPE_HINT_MS,
  rewindPickerEnabled
} from "./RewindControl";
import { ComposerAttachments, type StagedAttachment } from "./ComposerAttachments";
import {
  composerDraftToPersist,
  createDraftPersistScheduler,
  draftAfterReturn,
  loadComposerDraft,
  persistedDraftsEqual,
  readyChip,
  type DraftPersistScheduler
} from "./composer-draft";
import { ComposerPrimaryActions } from "./ComposerPrimaryActions";
import { ComposerQuotes } from "./ComposerQuotes";
import { ComposerTokenMenu } from "./ComposerTokenMenu";
import {
  registerComposerHandle,
  type ComposerQuoteResult,
  type ComposerSubmitResult
} from "./composer-bridge";
import {
  addComposerQuote,
  composeQuotedPrompt,
  mergeQuotes,
  type ComposerQuote
} from "../../../lib/agent-chat/composer-quotes";
import { restoreFailedSendDraft } from "./composer-failed-send";
import { beginComposerSend, isComposerSending } from "./composer-sends";
import { useComposerSending } from "./use-composer-sending";
import {
  blockedProviderCommandMessage,
  buildSkillMenuItems,
  buildSlashMenuItems,
  compactCommandAvailable,
  menuItemAction,
  menuItemReplacement,
  workspaceSkills,
  type ComposerMenuItem
} from "./composer-menu";
import { applyEffortArgument } from "./composer-model";
import { isComposerCollapsedMobile, resolveComposerTimelineInset } from "./composer-inset";
import { anotherLayerOwnsTheKeyboard } from "../../attention/GlobalShortcutListener";
import { isChatTabListenerActive } from "../../../lib/agent-chat-active-tab";
import { composerEscapeAction, composerOwnsEscape } from "./tab-visibility";
import {
  findComposerShortcutTarget,
  resolveChatShortcut,
  type ComposerShortcutCommand
} from "./composer-shortcuts";
import {
  attachmentCountBlockSend,
  attachmentRejectionReason,
  attachmentSizeRejection,
  composerStatusText,
  composerSubmissionIntentForEnter,
  composerSubmissionValidationMessage,
  decideStagedAttachmentForRef,
  draftAfterSend,
  hasSendableContent,
  implementationTextResolver,
  isHostGoalCommandText,
  isPasteAsTextShortcut,
  nextPastedTextFileName,
  pastedTextDisposition,
  PENDING_REQUEST_REASON,
  pendingRequestBlocksSend,
  planExternalSend,
  planExternalSubmit,
  proposedPlanTitle,
  resolveFollowUpDisposition,
  resolvePlanFollowUpSubmission,
  REVERT_RUNNING_REASON,
  sendComposerTurn,
  submitIsNoOp,
  swallowsStandalonePlanCommand,
  uploadsBlockSend,
  type FailedSendRestore
} from "./composer-submission";
import {
  detectComposerTrigger,
  extendReplacementRangeForTrailingSpace,
  isTriggerAtPromptStart,
  replaceTextRange,
  type ComposerTrigger
} from "./composer-trigger";
import { useComposerPathSearch } from "./use-composer-path-search";
import { downscalableImageMimeType, prepareImageForUpload } from "./composer-image-fit";
import { planPendingRequestSend, pendingRequestWording } from "./composer-pending-send";
import {
  buildPromptRecallEntries,
  promptRecallDirection,
  stepPromptRecall,
  textareaCaretOnEdge,
  type PromptRecallPosition
} from "./composer-recall";
import { answerQuestionFromComposer } from "../banners/question-composer-bridge";

/**
 * The **live** draft: what is on screen, including uploads still in flight.
 *
 * The copy that survives this component is the thread store's persisted one
 * (`ComposerDraft`); this one is loaded from it and written back to it — see
 * "The draft is the store's" below.
 */
interface DraftState {
  text: string;
  attachments: StagedAttachment[];
  /** Passages quoted from the agent's replies, sent as blockquotes ahead of `text`. */
  quotes: ComposerQuote[];
}

const EMPTY_DRAFT: DraftState = { text: "", attachments: [], quotes: [] };

/** What goes on the wire for the staged chips: their uploaded references. */
function attachmentRefs(attachments: readonly StagedAttachment[]): AttachmentRef[] {
  return attachments
    .map((entry) => entry.ref)
    .filter((ref): ref is AttachmentRef => ref !== undefined);
}

/** Two lines at rest, about ten before it scrolls. */
const PROMPT_MIN_PX = 44;
const PROMPT_MAX_PX = 220;
/** The phone's resting row, before it is focused: one line. */
const PROMPT_COLLAPSED_MIN_PX = 24;
/**
 * The bounds on a short screen — a phone on its side, or any phone with its
 * keyboard up — where 200px of draft would leave no transcript above it.
 */
const PROMPT_SHORT_MIN_PX = 24;
const PROMPT_SHORT_MAX_PX = 120;
/** A new line opens by growing, not by jumping. */
const PROMPT_GROW = "height 160ms cubic-bezier(0.16, 1, 0.3, 1)";

/** `/effort <id>`: see the note on {@link effortArgumentFromDraft}. */
const EFFORT_ARGUMENT = /^\/effort\s+(\S+)$/i;

/**
 * `/effort <id>` "applies directly", and the trigger dies
 * at the first space — so an argument can never reach the menu through
 * `detectComposerTrigger`. This is the narrow bridge between the two: when the
 * whole draft is `/effort <id>`, the menu stays open with a single row that
 * applies it. The submit path is untouched, so typing it and pressing Enter
 * with the menu closed still sends ordinary text, as for
 * `/model` and `/effort`.
 */
function effortArgumentFromDraft(text: string): string | null {
  return EFFORT_ARGUMENT.exec(text.trim())?.[1] ?? null;
}

/**
 * Which chord sends. T3 makes this a setting; Orquester has no UI for it yet,
 * so it is pinned to the default rather than persisted behind a toggle nobody
 * can reach. `composerSubmissionIntentForEnter` already takes the other two.
 */
const SEND_SHORTCUT = "enter" as const;

function prefersReducedMotion(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function isApplePlatform(): boolean {
  if (typeof navigator === "undefined") return false;
  return /mac|iphone|ipad/i.test(navigator.platform || navigator.userAgent || "");
}

export interface ChatComposerExtraProps {
  /**
   * `true` when the thread has something to compact — the `/compact` menu row
   * is hidden until it does. Defaults to `true` so a caller that has
   * not wired it cannot hide a command that would have worked.
   */
  threadHasContent?: boolean;
  /**
   * Idle compaction's "When you return" (`resume-compaction.logic.ts`): the context of a Claude
   * chat whose prompt cache expired, when compacting before the next message is offered; null or
   * absent otherwise. While offered, a send compacts first unless the chip says Full.
   */
  resumeCompactionTokens?: number | null;
  /** Overrides the root the `@` search walks; defaults to the session's cwd. */
  searchRoot?: string;
  /**
   * `false` while this tab is open but not the visible one. **Every global
   * keyboard listener gates on it** — `MainView` keeps hidden tabs mounted, so
   * without it one chord acts on every open thread at once.
   */
  active?: boolean;
  /**
   * Leaves the subagent drill-in — passed exactly while one is open.
   * Escape in the composer then goes back to the thread before it would stop
   * the turn, as it does everywhere else in the tab (`composerEscapeAction`);
   * the shell owns the drill-in, and this composer is its direct child.
   */
  onLeaveDrillIn?: (() => void) | undefined;
  /**
   * The Agent Profile chip, drawn between the
   * permission / plan controls and the account chip. Absent: no chip (a chat
   * whose agent no profile serves). Picking one calls `actions.setProfile`.
   */
  profileChip?: Omit<ProfileChipProps, "onChange" | "returnFocusTo"> | undefined;
  /**
   * The thread's items, read when an arrow key may recall a sent prompt
   * (`composer-recall.ts`) — a reader rather than the list, so the composer
   * does not re-render on every streamed token. Absent: no recall.
   */
  readRecallItems?: (() => readonly ThreadItem[]) | undefined;
  /**
   * "Send later": hand the draft to the daemon to send at `sendAt`. Resolves once it holds it;
   * rejects with the reason shown on the composer. Absent: no clock beside Send.
   */
  onScheduleTurn?: ((turn: ScheduledPromptTurn & { sendAt: Date }) => Promise<void>) | undefined;
}

/**
 * The composer.
 *
 * **A `<textarea>`, not a rich-text editor**:
 * T3's Tiptap document buys inline atom chips and costs three cursor
 * coordinate spaces. A textarea plus a token overlay buys `@` and `/` for a
 * fraction of that, at the cost of chips being plain text — which
 * is exactly the trade taken here.
 *
 * It is an overlay pinned to the bottom of the timeline and **it publishes its
 * measured height**, so the list uses it as a bottom content inset
 * (`composer-inset.ts` owns the policy — a resting composer keeps the taller
 * reservation so expanding again moves nothing above it).
 *
 * Focus never leaves it: the banners dock above it, the token menu is a
 * `listbox` the textarea owns through `aria-activedescendant`, and every
 * popover returns focus here on close. It goes `inert` for exactly one
 * reason — while a revert is running.
 *
 * *T3: `ChatView.tsx:9987-9998` (the overlay), `:5900-5917` (the republished
 * height), `ChatComposer.tsx:5880-5901` (`openControl`).*
 */
function ChatComposerView({
  sessionId,
  provider,
  modelSelection,
  runtimeMode,
  interactionMode,
  showPlanModeToggle,
  accountLabel,
  accountOptions,
  accountId,
  accountSwitchEnabled,
  accountSwitchRefusal = null,
  accountNote,
  isTurnActive,
  hasPendingRequest,
  pendingRequests,
  queue,
  actionableProposedPlan,
  reverting,
  rewindTargets,
  onRewind,
  actions,
  onHeightChange,
  onDraftAttachmentCountChange,
  threadHasContent = true,
  resumeCompactionTokens = null,
  searchRoot,
  active,
  onLeaveDrillIn,
  profileChip,
  readRecallItems,
  onScheduleTurn
}: ChatComposerProps & ChatComposerExtraProps): React.ReactElement {
  const isMobile = !useMediaQuery("(min-width: 640px)");
  // A landscape phone is wide (it gets the desktop layout) but only ~375px tall.
  const shortViewport = useMediaQuery("(max-height: 500px)");
  const keyboardOpen = useSoftKeyboardOpen();
  const sessionCwd = useAppStore(
    (state) => state.sessions.find((session) => session.id === sessionId)?.cwd ?? null
  );
  const root = searchRoot ?? sessionCwd;
  // The thread whose resume offer the user switched to Full; it lasts while the offer stands.
  const [fullHistoryThread, setFullHistoryThread] = React.useState<string | null>(null);
  const keepFullHistory = fullHistoryThread === sessionId;
  const toggleFullHistory = React.useCallback(
    () => setFullHistoryThread(keepFullHistory ? null : sessionId),
    [keepFullHistory, sessionId]
  );
  React.useEffect(() => {
    if (resumeCompactionTokens === null) setFullHistoryThread(null);
  }, [resumeCompactionTokens]);
  const sessionProjectPath = useAppStore(
    (state) => state.sessions.find((session) => session.id === sessionId)?.projectPath ?? null
  );
  /**
   * The thread store's persisted draft — the durable copy of everything the
   * user has not sent yet, and the only one that outlives this component.
   * Read on mount (and, defensively, on a thread swap), written back on every
   * change.
   */
  const { draft: storeDraft, actions: storeDraftActions } = useAgentChatDraft(sessionId);
  /**
   * The per-device composer preferences, read live from the app store.
   *
   * Deliberately NOT a local copy: Settings writes these (`setChatPrefs`), and
   * a snapshot taken once at mount would leave the two toggles apparently
   * broken until the tab was reopened. `lib/chat-prefs.ts` owns the persisted
   * shape and its default.
   */
  const chatPrefs = useAppStore((state) => state.chatPrefs);

  const shellRef = React.useRef<HTMLDivElement>(null);
  const textareaRef = React.useRef<HTMLTextAreaElement>(null);
  /** Where a footer chip's popover hands focus back: one function for the composer's life. */
  const returnFocusToField = React.useCallback(() => textareaRef.current, []);
  const draftRef = React.useRef<DraftState>(EMPTY_DRAFT);
  const caretRef = React.useRef(0);
  /** A caret `applyCaret` still owes the textarea; whichever lands last, its microtask or the commit, clears it. */
  const pendingCaretRef = React.useRef<{ at: number; focus: boolean } | null>(null);
  const storeDraftRef = React.useRef(storeDraft);
  storeDraftRef.current = storeDraft;
  /**
   * The context records a persisted draft carried in. The composer has
   * no context UI, so they ride along untouched — loaded with the draft,
   * persisted with it, cleared with it — rather than being dropped on the
   * floor the moment a draft is picked up.
   */
  const carriedContextRef = React.useRef<ComposerContextRecord[]>([]);
  const persistRef = React.useRef<DraftPersistScheduler | null>(null);
  /**
   * The thread whose draft the live draft holds, or `null` once this composer
   * is unmounted — what a send reads when it settles, to put a failure back
   * into the thread it was sent from (`runSend`). Written only by the draft
   * scheduler's layout effect, the same step that flushes that thread's writes.
   */
  const liveThreadRef = React.useRef<string | null>(null);
  const insetRef = React.useRef(0);
  /** The field's height once its growth settles; null until it is measured. */
  const promptHeightRef = React.useRef<number | null>(null);
  /** The control `openControl` is opening, read by the button it presses. */
  const requestedControlRef = React.useRef<ComposerShortcutCommand | null>(null);
  const restingRef = React.useRef(true);
  const retryFilesRef = React.useRef(new Map<string, File>());
  /**
   * Whether the last key pressed was the paste-as-text chord: a `paste` event carries no modifier
   * state, so its keydown says it. Any paste clears it, whatever it carried.
   */
  const bypassPasteRef = React.useRef(false);
  const menuId = React.useId();

  const [draft, setDraft] = React.useState<DraftState>(EMPTY_DRAFT);
  const [cursor, setCursor] = React.useState(0);
  const [focused, setFocused] = React.useState(false);
  /** Files are over the composer, about to be dropped. */
  const [dropping, setDropping] = React.useState(false);
  const [highlightedIndex, setHighlightedIndex] = React.useState(0);
  const [menuDismissed, setMenuDismissed] = React.useState(false);
  /** The sent prompt ArrowUp/ArrowDown recalled into the draft, while it stays unedited. */
  const [recallPosition, setRecallPosition] = React.useState<PromptRecallPosition | null>(null);
  const [notice, setNotice] = React.useState<string | null>(null);
  /**
   * A send from THIS thread is in flight — from this composer, or from one a
   * project switch unmounted while the post kept retrying. Read from
   * the registry (`composer-sends.ts`), never held here: a flag in component
   * state started every new instance at `false`, and the user could send the
   * same message twice.
   */
  const sending = useComposerSending(sessionId);

  /**
   * The CLI's double Escape — "press Esc twice to jump to a previous message"
   * — counted on THIS composer's own sequence for the Escapes its
   * textarea receives. The shell counts the ones landing outside the composer
   * on a sequence of its own (`resolveChatEscape`), so one Escape can never
   * advance both.
   */
  const escapeSequenceRef = React.useRef<EscapeSequence | null>(null);
  if (escapeSequenceRef.current === null) escapeSequenceRef.current = createEscapeSequence();
  const escapeSequence = escapeSequenceRef.current;
  /** Clears the "Press Esc again…" hint; its own, so it never wipes another notice. */
  const rewindHintTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);

  draftRef.current = draft;
  caretRef.current = cursor;

  // ---------------------------------------------------------------------
  // The draft is the store's
  // ---------------------------------------------------------------------
  // Each chat tab owns its composer: `MainView` mounts an `AgentChatView` per
  // tab, keyed by the tab id — the session id — and a tab switch only hides
  // it, so `sessionId` never changes under a mounted composer, and every
  // branch that handles a thread swap (the load below, a failed send's
  // restore) is defensive. But focusing a session of another project swaps
  // the whole tab set and unmounts it, and a reload destroys it outright. A
  // draft held in component state (as a hand-swapped per-tab map once was) is
  // lost to both.
  //
  // So the thread store's persisted draft is the owner: this loads it on mount
  // (and on a thread swap, should one come), and the two effects below write
  // it back. The load deliberately does NOT go through `stageAttachment` —
  // that one also writes an `[Image #N]` placeholder at the caret, and the
  // text being restored already contains the placeholders the user saw. The
  // same holds for a file's path: the restored text already carries it.
  const previousSessionRef = React.useRef<string | null>(null);
  React.useLayoutEffect(() => {
    if (previousSessionRef.current === sessionId) return;
    previousSessionRef.current = sessionId;
    // The previous thread's previews die with its live draft; the persisted one never held them.
    revokeImagePreviews(draftRef.current.attachments);
    const loaded = loadComposerDraft(storeDraftRef.current);
    carriedContextRef.current = loaded.context;
    const next: DraftState = {
      text: loaded.text,
      attachments: loaded.attachments,
      quotes: loaded.quotes
    };
    draftRef.current = next;
    setDraft(next);
    setCursor(next.text.length);
    // A restored draft loads in full even over the attachment limit. The status
    // line says why it cannot be sent — worked out from the draft itself
    // (`composerStatusText`). Nothing else is reset here: whether this thread
    // has a send in flight is the registry's to say, not this instance's.
    setNotice(null);
    setMenuDismissed(false);
    // A recall belongs to the thread it walked.
    setRecallPosition(null);
    // A half-finished double Escape belongs to the thread it was pressed in.
    escapeSequenceRef.current?.reset();
  }, [sessionId]);
  React.useEffect(() => () => revokeImagePreviews(draftRef.current.attachments), []);

  /**
   * One scheduler per thread, and its cleanup is the flush.
   *
   * The cleanup closes over the OUTGOING thread's actions, which is what makes
   * a swap safe: React runs every cleanup for a commit before any new effect,
   * so the tail of thread A is written to thread A even though `sessionId`
   * already names B. `pagehide`/`visibilitychange` cover what React never sees
   * at all — a reload or a backgrounded tab runs no cleanup.
   *
   * A LAYOUT effect, and the one writer of `liveThreadRef`: the cleanup that
   * stops this composer holding a thread's draft — a swap, an unmount — is the
   * one that flushes that thread's pending write, in the same commit as the
   * swap's draft load. So a send that settles afterwards (`runSend`) finds its
   * thread either still here or with its persisted draft complete: it never
   * reads that draft while its last keystrokes are in neither place.
   */
  React.useLayoutEffect(() => {
    const scheduler = createDraftPersistScheduler((draft) => storeDraftActions.saveDraft(draft));
    persistRef.current = scheduler;
    liveThreadRef.current = sessionId;
    const flush = (): void => scheduler.flush();
    const flushIfHidden = (): void => {
      if (document.visibilityState === "hidden") scheduler.flush();
    };
    window.addEventListener("pagehide", flush);
    document.addEventListener("visibilitychange", flushIfHidden);
    return () => {
      window.removeEventListener("pagehide", flush);
      document.removeEventListener("visibilitychange", flushIfHidden);
      scheduler.flush();
      if (persistRef.current === scheduler) persistRef.current = null;
      liveThreadRef.current = null;
    };
  }, [sessionId, storeDraftActions]);

  /**
   * Every change to the live draft schedules a write.
   *
   * Keyed on the local draft alone — never on the store's — so a write can
   * never feed back into a load: this component reads the persisted draft at
   * mount and at a thread swap, and at no other time. The equality check keeps
   * the mount itself (which loads, then renders, then lands here with exactly
   * what it read) from writing anything back.
   */
  React.useEffect(() => {
    const scheduler = persistRef.current;
    if (!scheduler) return;
    const next = composerDraftToPersist({
      text: draft.text,
      attachments: draft.attachments,
      context: carriedContextRef.current,
      quotes: draft.quotes
    });
    if (persistedDraftsEqual(next, storeDraftRef.current)) {
      scheduler.cancel();
      return;
    }
    scheduler.schedule(next);
  }, [draft]);

  /** Clear or overwrite the persisted draft now, ahead of the debounce. */
  const persistNow = React.useCallback((text: string, attachments: StagedAttachment[]) => {
    persistRef.current?.write(
      composerDraftToPersist({ text, attachments, context: carriedContextRef.current })
    );
  }, []);

  // ---------------------------------------------------------------------
  // Height publishing
  // ---------------------------------------------------------------------
  const resting =
    !focused &&
    draft.text.length === 0 &&
    draft.attachments.length === 0 &&
    draft.quotes.length === 0;
  // Only a phone's composer is shorter at rest (`isComposerCollapsedMobile`).
  restingRef.current = resting && isMobile;

  const publishHeight = React.useCallback(
    (measured: number) => {
      // The height the composer is growing to, so the timeline moves once per
      // growth and not once per frame of it.
      const growing =
        promptHeightRef.current === null || !textareaRef.current
          ? 0
          : promptHeightRef.current - textareaRef.current.getBoundingClientRect().height;
      const next = Math.ceil(measured + growing - 0.01);
      if (next <= 0) return;
      const inset = resolveComposerTimelineInset({
        currentInset: insetRef.current,
        overlayHeight: next,
        isResting: restingRef.current
      });
      if (inset === insetRef.current) return;
      insetRef.current = inset;
      onHeightChange(inset);
    },
    [onHeightChange]
  );

  React.useLayoutEffect(() => {
    const element = shellRef.current;
    if (!element) return;
    // A held reservation belongs to the previous thread's draft: rebuild it
    // from this thread's overlay so a tall draft elsewhere does not pad it.
    insetRef.current = 0;
    publishHeight(element.getBoundingClientRect().height);
  }, [publishHeight, sessionId]);

  React.useLayoutEffect(() => {
    const element = shellRef.current;
    if (!element) return;
    const update = () => publishHeight(element.getBoundingClientRect().height);
    update();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(update);
    observer.observe(element);
    return () => observer.disconnect();
  }, [publishHeight]);

  // ---------------------------------------------------------------------
  // The last plan-ready condition: an empty attachment tray
  // ---------------------------------------------------------------------
  // The shell owns every other term of `shouldShowPlanFollowUpPrompt` and
  // hands over `null` when one fails. This one it cannot evaluate — the draft
  // is state in here — so the count goes back out (the shell gates the docked
  // banner with it) and is applied here as well, which is what keeps the
  // primary action from reading "Implement" for the frame between the file
  // landing in the tray and the shell's re-render.
  //
  // Why it matters beyond the label: `submit` resolves the plan follow-up
  // BEFORE the emptiness guard, so an ungated Implement on a draft that is
  // empty *except for files* would send the plan prompt and leave plan mode
  // with the attachments riding along — a message the user never composed.
  const hasAttachments = draft.attachments.length > 0;
  const planFollowUp = hasAttachments ? null : actionableProposedPlan;

  React.useEffect(() => {
    onDraftAttachmentCountChange?.(draft.attachments.length);
  }, [draft.attachments.length, onDraftAttachmentCountChange]);

  const collapsed = isComposerCollapsedMobile({
    isMobileViewport: isMobile,
    isFocused: focused,
    hasMultilineDraft: draft.text.includes("\n"),
    // A quote is shown above the textarea as a chip is, so it un-collapses too.
    hasAttachments: hasAttachments || draft.quotes.length > 0,
    hasDockedBanner: hasPendingRequest || planFollowUp !== null
  });

  // Auto-grow. `field-sizing` would do this in CSS but is not in every engine
  // the web client ships to, and a textarea that does not grow is the single
  // most noticeable way a composer feels unfinished.
  React.useLayoutEffect(() => {
    const element = textareaRef.current;
    if (!element) return;
    const shown = promptHeightRef.current === null ? null : element.getBoundingClientRect().height;
    element.style.transition = "none";
    element.style.height = "auto";
    const content = element.scrollHeight;
    const min = shortViewport ? PROMPT_SHORT_MIN_PX : collapsed ? PROMPT_COLLAPSED_MIN_PX : PROMPT_MIN_PX;
    const max = shortViewport || keyboardOpen ? PROMPT_SHORT_MAX_PX : PROMPT_MAX_PX;
    const next = Math.min(max, Math.max(min, content));
    promptHeightRef.current = next;
    // No scrollbar while it opens: it only scrolls once it can grow no further.
    element.style.overflowY = content > max ? "auto" : "hidden";
    if (shown !== null && Math.abs(shown - next) > 1 && !prefersReducedMotion()) {
      element.style.height = `${shown}px`;
      // Commits the start height, so the next line animates from it.
      void element.offsetHeight;
      element.style.transition = PROMPT_GROW;
    }
    element.style.height = `${next}px`;
  }, [collapsed, draft.text, shortViewport, keyboardOpen]);

  // ---------------------------------------------------------------------
  // Draft insertion, shared with every other surface
  // ---------------------------------------------------------------------
  const focusAtEnd = React.useCallback(() => {
    const element = textareaRef.current;
    if (!element) return;
    element.focus({ preventScroll: true });
    const end = element.value.length;
    element.setSelectionRange(end, end);
    setCursor(end);
  }, []);

  /**
   * Whether the composer already owns focus. An insert that is not the
   * composer's own input — any bridge insert, user event or not, and a finished
   * upload's path — places the caret but never takes focus by itself.
   */
  const isTextareaFocused = React.useCallback(
    () => typeof document !== "undefined" && document.activeElement === textareaRef.current,
    []
  );

  // `focus: false` places the caret without taking focus. An insert that is not
  // the composer's own input never takes focus by itself — every bridge insert,
  // whether or not a user event triggered it (a queued row's X, a question
  // card's option click, an interrupt's drain, a delivered ref), and a finished
  // upload's path: focusing there pops the soft keyboard on a phone or pulls
  // focus out of the card, chip popover or modal the user is in. A surface that
  // wants the composer focused asks explicitly (`focusAtEnd`, the bridge's
  // `focusComposer`), as the queued row's return does.
  const applyCaret = React.useCallback((at: number, options?: { focus?: boolean }) => {
    const focus = options?.focus ?? true;
    pendingCaretRef.current = { at, focus };
    // After paint: the textarea's own value has to land before the caret does.
    queueMicrotask(() => {
      const element = textareaRef.current;
      if (!element) return;
      if (focus) element.focus({ preventScroll: true });
      element.setSelectionRange(at, at);
      // The value is already the draft's — the commit landed first, or the
      // text never moved — so the layout effect below owes nothing, and a
      // stale target must not fire on the next keystroke's commit. A caller
      // from a promise continuation must have written `draftRef.current.text`
      // before calling `applyCaret`, as `insertText` does, or this clears the
      // target too early.
      if (element.value === draftRef.current.text) pendingCaretRef.current = null;
    });
    setCursor(at);
  }, []);

  // The commit half of `applyCaret`, covering both orders. A commit that
  // PRECEDES the microtask — a discrete event's insert (a paste, a menu pick)
  // or `uploadOne`'s `flushSync` one — has the caret land here, and the
  // microtask then only confirms it. A default-lane commit that FOLLOWS the
  // microtask (a returned queued message, `appendToDraft` after an interrupt)
  // finds that the microtask placed the caret on the OLD value and the
  // commit's `node.value = …` threw it to the end, so it is placed again here.
  // Whichever lands last leaves the caret after the insert.
  React.useLayoutEffect(() => {
    const pending = pendingCaretRef.current;
    if (pending === null) return;
    pendingCaretRef.current = null;
    const element = textareaRef.current;
    if (!element) return;
    if (pending.focus) element.focus({ preventScroll: true });
    element.setSelectionRange(pending.at, pending.at);
  }, [draft.text]);

  /**
   * Insert text into the draft.
   *
   * **Batch-safe**, exactly as `stageAttachment` below is and for the same
   * reason: `draftRef.current` is refreshed in the render body, so several
   * calls in one synchronous tick would otherwise all read the same pre-batch
   * text and the last write would win. `drainQueueToComposer` calls this once
   * per queued message in a loop, so a non-batch-safe version silently drops
   * every returned message but the last — a data loss.
   *
   * The caret comes from `caretRef` — synced from state on render, advanced
   * optimistically here — never from the closure: a call that lands late (a
   * file's path arrives when its upload completes) inserts at the caret the
   * user has NOW, and two inserts in one tick land in order rather than both
   * at the pre-batch caret.
   *
   * `options.focus` is `applyCaret`'s: an insert that is not the composer's
   * own input passes `isTextareaFocused()`, so it places the caret without
   * taking focus unless the textarea already had it.
   */
  const insertText = React.useCallback(
    (text: string, mode: "cursor" | "append" = "cursor", options?: { focus?: boolean }) => {
      if (!text) return;
      const current = draftRef.current;
      const at =
        mode === "append" ? current.text.length : Math.min(caretRef.current, current.text.length);
      const gap =
        at > 0 && !/\s$/.test(current.text.slice(0, at)) && !/^\s/.test(text) ? " " : "";
      const applied = replaceTextRange(current.text, at, at, `${gap}${text}`);
      draftRef.current = { ...current, text: applied.text };
      caretRef.current = applied.cursor;
      setDraft((state) =>
        state.text === applied.text ? state : { ...state, text: applied.text }
      );
      applyCaret(applied.cursor, options);
    },
    [applyCaret]
  );

  const openControl = React.useCallback((command: ComposerShortcutCommand) => {
    // `flushSync` so the control exists in the DOM before we query for it: an
    // un-collapsing composer renders its chips in the same commit.
    flushSync(() => setFocused(true));
    const target = findComposerShortcutTarget(shellRef.current, command);
    if (!target) return;
    target.focus({ preventScroll: true });
    // A control that absorbed several opens at the one that was asked for.
    requestedControlRef.current = command;
    try {
      target.click();
    } finally {
      requestedControlRef.current = null;
    }
  }, []);

  /**
   * Stage a NEW attachment whose bytes are already on the daemon — a browser
   * element pick, a chat-targeted drop. It counts against the attachment limit; a file
   * coming BACK goes through `returnMessage` below instead.
   *
   * The optimistic write to `draftRef` is what makes a *batch* of these
   * correct: a delivery carrying three files calls this three times in one
   * tick, and without it every call would measure the budget against the same
   * pre-batch draft and exceed the attachment limit.
   */
  const stageAttachment = React.useCallback((ref: AttachmentRef): boolean => {
    const current = draftRef.current;
    const decision = decideStagedAttachmentForRef({ existing: current.attachments, ref });
    if (decision.kind === "duplicate") return true;
    if (decision.kind === "rejected") {
      setNotice(decision.reason);
      return false;
    }
    const entry = readyChip(decision, ref);
    draftRef.current = { ...current, attachments: [...current.attachments, entry] };
    setDraft((state) =>
      state.attachments.some((existing) => existing.key === entry.key)
        ? state
        : { ...state, attachments: [...state.attachments, entry] }
    );
    // An image gets its `[Image #N]` at the caret, as the CLI does on paste,
    // so the text can name it. A file gets its absolute path — unless the text
    // already names it, as a returned queued message's text does.
    const ordinal = imageOrdinal(draftRef.current.attachments, entry.key);
    const path = attachmentPathOf(ref);
    if (ordinal !== null) {
      insertText(imagePlaceholder(ordinal), "cursor", { focus: isTextareaFocused() });
    } else if (path !== undefined && !textNamesPath(draftRef.current.text, path)) {
      insertText(path, "cursor", { focus: isTextareaFocused() });
    }
    return true;
  }, [insertText, isTextareaFocused]);

  /**
   * A message coming BACK into this draft — a queued message returned,
   * the queue a Stop drained, a rewound message — through the bridge's
   * `returnMessage`: behind what the draft holds, its files staged as
   * returning chips (never refused for the count) and its `[Image #N]`
   * following its own images, never naming one of the draft's
   * (`draftAfterReturn`). Its context records ride with the draft.
   *
   * Batch-safe, like `insertText`: a Stop returns every queued message in one
   * tick, each merged over the draft the previous one left in `draftRef`.
   * Places the caret at the end without taking focus, as every bridge insert
   * does; a draft it takes over the attachment limit says so on the status line, worked
   * out from the draft. Answers the refs a bound still refused, which the
   * caller writes into the draft as their paths.
   */
  const returnMessage = React.useCallback(
    (message: ComposerDraft): AttachmentRef[] => {
      const current = draftRef.current;
      const next = draftAfterReturn({ draft: current, message });
      if (message.context.length > 0) {
        carriedContextRef.current = [...carriedContextRef.current, ...message.context];
      }
      const added = next.attachments.filter(
        (chip) => !current.attachments.some((entry) => entry.key === chip.key)
      );
      // Its quotes — the blockquotes it opened with, taken back out — go
      // after the draft's, as its text goes after the draft's text.
      const returnedQuotes = next.quotes;
      draftRef.current = {
        text: next.text,
        attachments: next.attachments,
        quotes: mergeQuotes(current.quotes, returnedQuotes)
      };
      caretRef.current = next.text.length;
      setDraft((state) => ({
        text: next.text,
        attachments: [
          ...state.attachments,
          ...added.filter((chip) => !state.attachments.some((entry) => entry.key === chip.key))
        ],
        quotes: mergeQuotes(state.quotes, returnedQuotes)
      }));
      applyCaret(next.text.length, { focus: isTextareaFocused() });
      return next.unstaged;
    },
    [applyCaret, isTextareaFocused]
  );

  /**
   * Autofocus is suppressed **on mobile only** — "a keyboard on every
   * navigation is worse than a tap". On a desktop viewport opening a thread
   * should put the caret in the composer, which is what T3 does; without this
   * every desktop tab switch cost a click. Skipped while a request is docked,
   * so the caret never lands behind a card the user has to read first.
   */
  React.useEffect(() => {
    if (isMobile || active === false || hasPendingRequest || reverting) return;
    textareaRef.current?.focus({ preventScroll: true });
    // One shot per thread, not per keystroke: `sessionId` is the identity.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, isMobile, active]);

  /**
   * Put a send that did not go out back into the LIVE draft: its text
   * and chips ahead of anything typed or staged since (`draftAfterSend`), its
   * notice with them — when this composer shows `thread`, the one the send
   * left from. Its own send, or one a composer that no longer shows the thread
   * hands over through the bridge. `false` when it does not show `thread`, so
   * the caller goes on to that thread's persisted draft.
   *
   * `flushSync`: the check and the write are one step, and the restore is
   * committed and its write scheduled before any later swap or unmount
   * renders. A promise continuation's update is not sync-lane: an unmount (a
   * project switch) rendered first would drop it with the component, and a
   * swap (defensive, above) would load the next thread's draft over it — the
   * restore would be on no screen and in no thread's store.
   */
  const restoreIntoLiveDraft = React.useCallback(
    (thread: string, restore: FailedSendRestore<StagedAttachment>): boolean => {
      if (liveThreadRef.current !== thread) return false;
      // Every chip comes back — the ones it carried ahead of any staged while
      // it was in flight — so the draft may be over the attachment limit; the status line
      // adds that to the failure's notice, worked out from the draft.
      flushSync(() => {
        setDraft((state) => {
          const next = draftAfterSend({ outcome: restore.outcome, sent: restore.sent, draft: state });
          // Its quotes come back with its text, ahead of any quoted meanwhile.
          return next === null
            ? state
            : { ...state, ...next, quotes: mergeQuotes(restore.quotes ?? [], state.quotes) };
        });
        setNotice(restore.outcome.notice);
      });
      return true;
    },
    []
  );

  /**
   * A passage of the agent's reply quoted from the timeline's selection
   * toolbar: added after the draft's other quotes, then the textarea focused
   * with the caret at the end, so what the user types next is their comment
   * on it. Unlike a bridge insert this one takes focus: the user asked for it
   * with a click on Quote, and typing about the quote is the next step. A
   * refusal (the draft holds as many quotes as it may, or the passage is too
   * long) is said on the status line and answered to the toolbar.
   *
   * Batch-safe, like `insertText`: the quote is appended to whatever the
   * state holds when the update runs, never to this render's snapshot.
   */
  const addQuote = React.useCallback(
    (text: string): ComposerQuoteResult => {
      const current = draftRef.current;
      const result = addComposerQuote(current.quotes, text);
      if (!result.ok) {
        setNotice(result.reason);
        return { ok: false, reason: result.reason };
      }
      const { quote } = result;
      draftRef.current = { ...current, quotes: result.quotes };
      setDraft((state) =>
        state.quotes.some((entry) => entry.id === quote.id)
          ? state
          : { ...state, quotes: [...state.quotes, quote] }
      );
      focusAtEnd();
      return { ok: true };
    },
    [focusAtEnd]
  );

  /** A quote's X: it leaves the draft, and focus goes back to the textarea, not to a vanished button. */
  const removeQuote = React.useCallback((id: string) => {
    const current = draftRef.current;
    draftRef.current = { ...current, quotes: current.quotes.filter((quote) => quote.id !== id) };
    setDraft((state) => ({ ...state, quotes: state.quotes.filter((quote) => quote.id !== id) }));
    textareaRef.current?.focus({ preventScroll: true });
  }, []);

  // A LAYOUT effect, as the draft load and the draft scheduler are: the handle
  // names this composer's thread from the commit that loads that thread's
  // draft to the one that lets it go, so a failed send that settles in between
  // finds the composer that shows its thread — never a stale handle,
  // and never nothing while a composer that has just mounted already shows it.
  React.useLayoutEffect(
    () =>
      registerComposerHandle(sessionId, {
        // A bridge insert never takes focus by itself, whether or not a user
        // event triggered it (a queued row's X, a card's option click, an
        // interrupt's drain, a delivered ref): place the caret, keep focus
        // where it is. A surface that wants the composer focused asks for it
        // explicitly (`options.focus`, `focusAtEnd` / `focusComposer`).
        insertText: (text, mode, options) =>
          insertText(text, mode, { focus: options?.focus ?? isTextareaFocused() }),
        stageAttachment,
        returnMessage,
        focusAtEnd,
        openControl,
        sendText: (text) => sendExternalTextRef.current(text),
        submitText: (text) => submitExternalTextRef.current(text),
        restoreFailedSend: (restore) => restoreIntoLiveDraft(sessionId, restore),
        addQuote
      }),
    [
      addQuote,
      focusAtEnd,
      insertText,
      isTextareaFocused,
      openControl,
      restoreIntoLiveDraft,
      returnMessage,
      sessionId,
      stageAttachment
    ]
  );

  // ---------------------------------------------------------------------
  // Provider catalog, scoped to this thread's cwd
  // ---------------------------------------------------------------------
  const workspaceSnapshot = React.useMemo(
    () => provider?.workspaceSnapshots?.find((snapshot) => snapshot.cwd === root),
    [provider, root]
  );
  /**
   * The per-cwd overlay wins, **per array and only when it is non-empty**
   * (defence in depth).
   *
   * `??` alone falls back on `undefined` but not on `[]`, and an adapter whose
   * overlay carries skills but drops `slashCommands` (Claude's did) therefore
   * blanked the provider half of the `/` menu from the first turn onward — no
   * `/init`, no `/review`, no user `.claude/commands`. The machine snapshot is
   * still the right answer for an array the overlay does not speak to, so the
   * two arrays fall back independently rather than as one object.
   */
  const slashCommands = workspaceSnapshot?.slashCommands?.length
    ? workspaceSnapshot.slashCommands
    : (provider?.slashCommands ?? []);
  const skills = workspaceSkills(provider, root);
  const models = provider?.models ?? [];
  // Where the host parses `/goal` (Codex) the menu advertises it;
  // a provider that parses its own lists it in the catalog above.
  const hostGoalCommand = provider?.capabilities?.goals?.command === "host";
  const selectedModel = resolveSelectedModel(models, modelSelection);
  const reasoningDescriptor = findReasoningDescriptor(selectedModel);

  const applyModelSelectionChange = React.useCallback(
    (selection: ModelSelection) => {
      void actions.setMode({ modelSelection: selection }).catch((error: unknown) => {
        setNotice(error instanceof Error ? error.message : "Could not change the model.");
      });
    },
    [actions]
  );

  const setPlanMode = React.useCallback(
    (mode: InteractionMode) => actions.setInteractionMode(mode),
    [actions]
  );

  // ---------------------------------------------------------------------
  // Trigger + menu
  // ---------------------------------------------------------------------
  const effortArgument = reasoningDescriptor ? effortArgumentFromDraft(draft.text) : null;
  const trigger: ComposerTrigger | null = !focused
    ? null
    : (detectComposerTrigger(draft.text, cursor) ??
      (effortArgument
        ? {
            kind: "slash-command",
            query: `effort ${effortArgument}`,
            rangeStart: 0,
            rangeEnd: draft.text.length
          }
        : null));

  const pathQuery = trigger?.kind === "path" ? trigger.query : null;
  const pathSearch = useComposerPathSearch(pathQuery === null ? null : root, pathQuery);

  const menuItems = React.useMemo<ComposerMenuItem[]>(() => {
    if (!trigger) return [];
    if (trigger.kind === "path") {
      return pathSearch.entries.map((entry) => ({
        id: `path:${entry.path}`,
        type: "path" as const,
        path: entry.path,
        pathKind: "file" as const,
        label: entry.name,
        description: entry.directory
      }));
    }
    if (trigger.kind === "skill") return buildSkillMenuItems(skills, trigger.query);
    if (effortArgument && reasoningDescriptor) {
      return [
        {
          id: "host:effort-argument",
          type: "host-command",
          command: "effort",
          label: `/effort ${effortArgument}`,
          description: `Set ${reasoningDescriptor.label.toLowerCase()} for this thread`
        }
      ];
    }
    return buildSlashMenuItems({
      slashCommands,
      skills,
      showPlanModeToggle,
      hasEffortOption: reasoningDescriptor !== null,
      compactAvailable: compactCommandAvailable({
        threadHasContent,
        textBeforeTrigger: draft.text.slice(0, trigger.rangeStart),
        textAfterTrigger: draft.text.slice(trigger.rangeEnd),
        attachmentCount: draft.attachments.length,
        contextCount: 0
      }),
      showSkillsInSlashMenu: chatPrefs.showSkillsInSlashMenu,
      isAtPromptStart: isTriggerAtPromptStart(trigger),
      query: trigger.query,
      hostGoalCommand
    });
  }, [
    draft.attachments.length,
    draft.text,
    effortArgument,
    hostGoalCommand,
    pathSearch.entries,
    chatPrefs.showSkillsInSlashMenu,
    reasoningDescriptor,
    showPlanModeToggle,
    skills,
    slashCommands,
    threadHasContent,
    trigger
  ]);

  const triggerKind = trigger?.kind ?? null;
  const triggerStart = trigger?.rangeStart ?? null;
  React.useEffect(() => setHighlightedIndex(0), [triggerKind, trigger?.query]);
  // A menu dismissed with Escape stays dismissed until the trigger moves, so
  // the user can finish typing `/not-a-command` in peace.
  React.useEffect(() => setMenuDismissed(false), [triggerKind, triggerStart]);

  const menuOpen = trigger !== null && (menuItems.length > 0 || pathSearch.loading);
  // An unedited recall is a sent prompt, not something being typed: its `/`
  // or `@` opens no menu, so the next arrow keeps walking the history (T3).
  const showingRecall = recallPosition !== null && recallPosition.recalled === draft.text;
  const showMenu = menuOpen && !menuDismissed && !showingRecall;

  const pickMenuItem = React.useCallback(
    (item: ComposerMenuItem) => {
      if (!trigger) return;
      const replacement = menuItemReplacement(item);
      const rangeEnd = extendReplacementRangeForTrailingSpace(
        draft.text,
        trigger.rangeEnd,
        replacement
      );
      const applied = replaceTextRange(draft.text, trigger.rangeStart, rangeEnd, replacement);
      setDraft((state) => ({ ...state, text: applied.text }));
      applyCaret(applied.cursor);

      // A host command never reaches the draft — the trigger is
      // erased above (its replacement is "") and the action happens here.
      // The host `/goal` is the exception — the replacement above
      // TYPED it, the host parses the sent text, and the caret already sits
      // after `/goal ` for the objective or subcommand: no action, nothing sent.
      const action = menuItemAction(item);
      if (action === null) return;
      if (action === "plan" || action === "default") {
        setPlanMode(action);
        return;
      }
      if (action === "effort" && effortArgument && reasoningDescriptor) {
        const next = applyEffortArgument(
          modelSelection ?? { model: selectedModel?.slug ?? "" },
          reasoningDescriptor,
          effortArgument
        );
        if (next) applyModelSelectionChange(next);
        else setNotice(`“${effortArgument}” is not one of this model's ${reasoningDescriptor.label.toLowerCase()} levels.`);
        return;
      }
      openControl(action === "effort" ? "effort" : "model");
    },
    [
      applyCaret,
      applyModelSelectionChange,
      draft.text,
      effortArgument,
      modelSelection,
      openControl,
      reasoningDescriptor,
      selectedModel?.slug,
      setPlanMode,
      trigger
    ]
  );

  // ---------------------------------------------------------------------
  // Attachments
  // ---------------------------------------------------------------------
  const uploadOne = React.useCallback(
    async (key: string, staged: File) => {
      try {
        // A large photo goes up at the provider's size, still as a binary
        // stream; a retry reuses the smaller file. Its byte limit is checked
        // here, after the shrink (`attachmentRejectionReason`'s `downscales`).
        const file = await prepareImageForUpload(staged);
        if (file !== staged && retryFilesRef.current.has(key)) retryFilesRef.current.set(key, file);
        const tooLarge = attachmentSizeRejection(file.name, file.size, file.type);
        if (tooLarge) throw new Error(tooLarge);
        if (!draftRef.current.attachments.some((entry) => entry.key === key)) return;
        let percent = 0;
        const ref: AttachmentRef = await actions.uploadAttachment(
          file,
          { name: file.name, type: file.type },
          (sent, total) => {
            // One render per whole percent, however often the transport reports.
            const next = total > 0 ? Math.floor((sent / total) * 100) : 0;
            if (next === percent) return;
            percent = next;
            setDraft((state) =>
              state.attachments.some((entry) => entry.key === key && entry.status === "uploading")
                ? {
                    ...state,
                    attachments: state.attachments.map((entry) =>
                      entry.key === key ? { ...entry, progress: next / 100 } : entry
                    )
                  }
                : state
            );
          }
        );
        // The chip may be gone — removed while the bytes were still going up.
        // A late success must neither resurrect it nor write its path.
        if (!draftRef.current.attachments.some((entry) => entry.key === key)) return;
        const ready = (entries: StagedAttachment[]): StagedAttachment[] =>
          entries.map((entry) =>
            entry.key === key
              ? { ...entry, status: "ready" as const, progress: 1, ref, name: file.name, sizeBytes: file.size }
              : entry
          );
        draftRef.current = { ...draftRef.current, attachments: ready(draftRef.current.attachments) };
        // A file's path is known only now, so this is where it reaches the
        // prompt — at the live caret, as the terminal-era upload typed it into
        // the PTY (`composer-files.ts`). Images already have `[Image #N]`.
        const path = attachmentPathOf(ref);
        const insertPath =
          !file.type.startsWith("image/") &&
          path !== undefined &&
          !textNamesPath(draftRef.current.text, path)
            ? path
            : undefined;
        // The caret is placed; focus is kept only where it already was.
        const focus = isTextareaFocused();
        // `flushSync`: a promise continuation's update is not sync-lane, so a
        // keystroke arriving before it committed would rebase over the insert
        // and drop the path. The status and the path land in ONE commit, so a
        // Remove can never see one without the other.
        flushSync(() => {
          setDraft((state) => ({ ...state, attachments: ready(state.attachments) }));
          if (insertPath !== undefined) insertText(insertPath, "cursor", { focus });
        });
      } catch (error) {
        setDraft((state) => ({
          ...state,
          attachments: state.attachments.map((entry) =>
            entry.key === key
              ? {
                  ...entry,
                  status: "failed" as const,
                  error: error instanceof Error ? error.message : "Upload failed"
                }
              : entry
          )
        }));
      }
    },
    [actions, insertText, isTextareaFocused]
  );

  /** A reloaded or delivered image chip has no local `File`; its preview comes from the read-back. */
  const resolvePreview = React.useCallback(
    async (attachment: StagedAttachment): Promise<string | null> => {
      if (!attachment.ref) return null;
      try {
        const bytes = await actions.fetchAttachmentBytes(attachment.ref.id);
        return URL.createObjectURL(new Blob([bytes], { type: attachment.mimeType }));
      } catch {
        return null;
      }
    },
    [actions]
  );

  const stageFiles = React.useCallback(
    (files: readonly File[]) => {
      if (files.length === 0) return;
      const existing = draftRef.current.attachments;
      // Staged and in-flight count together against the same budget, and the
      // running `preparing` tally is what makes a multi-file drop refuse the
      // first file over the limit.
      const staged = existing.filter((entry) => entry.status === "ready").length;
      let preparing = existing.filter((entry) => entry.status !== "ready").length;
      const accepted: Array<{ entry: StagedAttachment; file: File }> = [];
      let rejection: string | null = null;

      for (const file of files) {
        const reason = attachmentRejectionReason({
          name: file.name,
          sizeBytes: file.size,
          mimeType: file.type,
          stagedCount: staged,
          preparingCount: preparing,
          downscales: downscalableImageMimeType(file.type) !== null
        });
        if (reason) {
          rejection ??= reason;
          continue;
        }
        preparing += 1;
        accepted.push({
          file,
          entry: {
            key: `${file.name}:${file.size}:${Date.now()}:${accepted.length}:${Math.random()}`,
            name: file.name,
            sizeBytes: file.size,
            mimeType: file.type,
            status: "uploading",
            progress: 0,
            // The thumbnail and hover preview, from the bytes already in hand.
            ...(file.type.startsWith("image/") ? { previewUrl: URL.createObjectURL(file) } : {})
          }
        });
      }

      setNotice(rejection);
      if (accepted.length === 0) return;
      const attachments = [...draftRef.current.attachments, ...accepted.map(({ entry }) => entry)];
      draftRef.current = { ...draftRef.current, attachments };
      setDraft((state) => ({
        ...state,
        attachments: [...state.attachments, ...accepted.map(({ entry }) => entry)]
      }));
      // Every accepted image gets its `[Image #N]` at the caret, in order.
      for (const { entry } of accepted) {
        const ordinal = imageOrdinal(attachments, entry.key);
        if (ordinal !== null) insertText(imagePlaceholder(ordinal), "cursor");
      }
      for (const { entry, file } of accepted) retryFilesRef.current.set(entry.key, file);
      // Large drops must not decode every full-resolution photo at once. The chips and their
      // image numbers are already in drop order, independent of upload completion order.
      const pending = accepted.values();
      const uploadBatch = async () => {
        for (const { entry, file } of pending) {
          if (liveThreadRef.current !== sessionId) return;
          if (retryFilesRef.current.has(entry.key)) await uploadOne(entry.key, file);
        }
      };
      for (let i = 0; i < Math.min(4, accepted.length); i++) void uploadBatch();
    },
    [insertText, sessionId, uploadOne]
  );

  const removeAttachment = React.useCallback((key: string) => {
    retryFilesRef.current.delete(key);
    const current = draftRef.current;
    const entry = current.attachments.find((candidate) => candidate.key === key);
    if (entry?.previewUrl) URL.revokeObjectURL(entry.previewUrl);
    // Its `[Image #N]` — or, for a file, its path — leaves with it; the later
    // images close the gap.
    const ordinal = imageOrdinal(current.attachments, key);
    const path = attachmentPathOf(entry?.ref);
    const strip = (text: string): string =>
      ordinal !== null
        ? removeImagePlaceholder(text, ordinal)
        : path !== undefined
          ? removeFilePath(text, path)
          : text;
    draftRef.current = {
      ...current,
      text: strip(current.text),
      attachments: current.attachments.filter((candidate) => candidate.key !== key)
    };
    setDraft((state) => ({
      ...state,
      text: strip(state.text),
      attachments: state.attachments.filter((candidate) => candidate.key !== key)
    }));
  }, []);

  const retryAttachment = React.useCallback(
    (key: string) => {
      const file = retryFilesRef.current.get(key);
      if (!file) return;
      setDraft((state) => ({
        ...state,
        attachments: state.attachments.map((entry) =>
          entry.key === key ? { ...entry, status: "uploading" as const, progress: 0 } : entry
        )
      }));
      void uploadOne(key, file);
    },
    [uploadOne]
  );

  // ---------------------------------------------------------------------
  // Send
  // ---------------------------------------------------------------------
  const uploadBlock = uploadsBlockSend(draft.attachments);
  const sendable = hasSendableContent({
    text: draft.text,
    attachmentCount: draft.attachments.length,
    quoteCount: draft.quotes.length
  });
  // A restored draft can exceed the attachment limit. Keep every file
  // and it is neither sent nor queued until the user removes enough.
  const countBlock = attachmentCountBlockSend(draft.attachments);
  // Told what the dock holds, a card never disables Send: a message over an
  // approval redirects the agent and one over a question answers it, and what
  // refuses either is said on submit (`planPendingRequestSend`). Not told, an
  // open card holds a send back — but not a `/goal …` the host applies itself
  // (the same rule as the chip's actions).
  const cardBlocksSend =
    pendingRequests === undefined &&
    pendingRequestBlocksSend({
      hasPendingRequest,
      text: draft.text,
      hostParsesGoal: hostGoalCommand
    });
  // What a send does to the card in front of the user, said before they send.
  const pendingWording = pendingRequests === undefined ? null : pendingRequestWording(pendingRequests);
  const sendDisabledReason = reverting
    ? REVERT_RUNNING_REASON
    : cardBlocksSend
      ? PENDING_REQUEST_REASON
      : (uploadBlock ?? countBlock);
  // The count part is never held in `notice`: rendered from the draft, it can
  // never disagree with the button it disables.
  const statusText = composerStatusText({ notice, attachments: draft.attachments });

  const runSend = React.useCallback(
    async (
      text: string,
      mode: InteractionMode,
      attachments: readonly StagedAttachment[],
      options: {
        /** An Implement's prompt, resolved at send time (`implementationTextResolver`). */
        resolveText?: () => Promise<string>;
        /**
         * Where a failed send goes. The draft's own text goes back into the
         * draft; a message another surface handed over (a goal chip action)
         * never came from it, and writing it there would glue a command onto
         * whatever the user is typing — its failure is the notice alone.
         */
        returnToDraftOnFailure?: boolean;
        /**
         * The send opens with the draft's quotes (`composeQuotedPrompt`): a
         * failure puts back the user's own `text` and the quotes as quotes,
         * never the blockquotes glued into the textarea.
         */
        quoted?: { text: string; quotes: readonly ComposerQuote[] };
        /**
         * Idle compaction's "When you return": compact the chat first. The host queues the
         * message behind the compaction; a compaction it refuses does not hold the message.
         */
        compactFirst?: boolean;
        /** A redirect: the approvals the host declines before it steers this in. */
        declineApprovals?: string[];
      } = {}
    ) => {
      // The thread this message leaves FROM. A failure goes back into its
      // draft, whichever thread — if any — this composer shows by the time
      // the send settles.
      const sentFrom = sessionId;
      // Registered under that thread, synchronously — still inside the event
      // that submitted it — so every composer that shows the thread before the
      // send settles, a remounted one included, reads it as sending. Settled
      // (its own entry only) once any restore below has landed.
      const settle = beginComposerSend(sentFrom);
      try {
        const refs = attachmentRefs(attachments);
        const outcome = await sendComposerTurn({
          text,
          ...(options.resolveText ? { resolveText: options.resolveText } : {}),
          ...(options.returnToDraftOnFailure === false ? { returnToDraftOnFailure: false } : {}),
          send: (resolved, { generatedPrompt }) =>
            actions.sendTurn({
              text: resolved,
              ...(refs.length > 0 ? { attachments: refs } : {}),
              interactionMode: mode,
              ...(modelSelection ? { modelSelection } : {}),
              ...(generatedPrompt ? { generatedPrompt: true } : {}),
              ...(options.declineApprovals ? { declineApprovals: options.declineApprovals } : {}),
              // In the outbox before the compaction goes out (`sendTurn`).
              ...(options.compactFirst ? { compactFirst: true } : {})
            })
        });
        if (outcome.kind === "sent") {
          // The keyboard is worse than a lost second on mobile: dismiss it only
          // once the send actually succeeded.
          if (isMobile) textareaRef.current?.blur();
          return;
        }
        // A failed send comes back whole, its chips with its text, to the
        // FRONT of the draft: ahead of anything typed or staged since, so
        // nothing the user wrote while it was in flight is reordered behind it
        // (`draftAfterSend`). A refusal sent nothing and leaves the draft
        // alone: a plan that could not be read back, or read back over the
        // bound, is still actionable, so Implement is still there to press
        // again. A failed Implement (`text: null`) leaves the draft alone for
        // the same reason: its prompt is the composer's, and in the draft it
        // would read as a plan-mode Refine carrying the implementation prefix,
        // and so does a failed goal chip action (`returnToDraftOnFailure`):
        // it never came from the draft, so its failure is the notice alone.
        // `submit` revoked the sent chips' preview URLs; a restored image chip
        // resolves its preview again, as a reloaded one does.
        //
        // And it comes back to the thread it was sent FROM, never to the one
        // on screen when it settles: this live draft while this composer
        // still shows that thread, else the live draft of the composer that
        // shows it now, else that thread's persisted draft, where the next
        // composer to show it loads it (`restoreFailedSendDraft`). Its notice
        // goes only where its draft does.
        //
        // A quoted send comes back as it was composed: the user's words in
        // the text, the quotes as quotes.
        const quoted = options.quoted;
        const restore: FailedSendRestore<StagedAttachment> =
          quoted && outcome.kind === "failed" && outcome.text !== null
            ? {
                outcome: { ...outcome, text: quoted.text },
                sent: withoutPreviews(attachments),
                quotes: quoted.quotes
              }
            : { outcome, sent: withoutPreviews(attachments) };
        restoreFailedSendDraft({
          sentFrom,
          liveThread: liveThreadRef.current,
          restore,
          restoreLive: (next) => restoreIntoLiveDraft(sentFrom, next)
        });
      } finally {
        // After the restore: no frame shows an enabled, empty composer that is
        // about to be refilled.
        settle();
      }
    },
    [actions, isMobile, modelSelection, restoreIntoLiveDraft, sessionId]
  );

  /**
   * Send a message another surface hands over — a goal chip action
   * — through THIS send path: the same guards, the thread's mode and
   * model, the same `actions.sendTurn`, so it lands as the user's message and
   * reaches the host's `/turn`. The draft is left exactly as it is.
   *
   * It is never queued behind a running turn, whatever the follow-up
   * preference says: a provider-command adapter's actions only exist while no
   * turn runs, and the host acts on a host-parsed `/goal` without starting one
   * — queueing a Pause until the goal's own turn ends would defeat it.
   *
   * Read through a ref by the registered handle, so the handle stays one
   * object while the guards it reads change every render.
   */
  const sendExternalText = (text: string): boolean => {
    const plan = planExternalSend({
      text,
      reverting,
      // The live registry, as `submit` reads it: a send this thread has on its
      // way — from any composer, a reload's re-post included — refuses this one.
      sending: isComposerSending(sessionId),
      hasPendingRequest,
      pendingRequests,
      adapterId: provider?.id,
      hostParsesGoal: hostGoalCommand
    });
    // A refusal says why; an accepted send clears the notice, as `submit`
    // does — a stale "Answer the request above first." must not outlive it.
    setNotice(plan.notice);
    if (plan.text === null) return false;
    void runSend(plan.text, interactionMode, [], {
      returnToDraftOnFailure: false,
      ...(plan.declineApprovals ? { declineApprovals: plan.declineApprovals } : {})
    });
    return true;
  };
  const sendExternalTextRef = React.useRef(sendExternalText);
  sendExternalTextRef.current = sendExternalText;

  /**
   * Submit a message the right rail hands over — a saved prompt, a prompt from
   * the thread's history — exactly as Enter would submit it as the whole draft
   * (`planExternalSubmit`, pure and tested): the mode switch for a bare
   * `/plan` or `/default`, the send guards, then the follow-up preference, so
   * a running turn QUEUES it or is STEERED by it as the user chose. The draft
   * is left as it is, and a send that fails comes back into it (`runSend`'s
   * default): the text is the user's prompt.
   */
  const lastExternalQueueRef = React.useRef<{ text: string; at: number } | null>(null);
  const submitExternalText = (text: string): ComposerSubmitResult => {
    const now = Date.now();
    const plan = planExternalSubmit({
      text,
      reverting,
      // The live registry, as `submit` reads it: a send this thread has on its
      // way — from any composer, a reload's re-post included — refuses this one.
      sending: isComposerSending(sessionId),
      hasPendingRequest,
      pendingRequests,
      adapterId: provider?.id,
      hostParsesGoal: hostGoalCommand,
      showPlanModeToggle,
      followUpBehavior: chatPrefs.followUpBehavior,
      isTurnActive,
      lastQueued: lastExternalQueueRef.current,
      now
    });
    switch (plan.kind) {
      case "refuse":
        setNotice(plan.reason);
        return { ok: false, reason: plan.reason };
      case "plan-mode":
        setNotice(null);
        setPlanMode(plan.mode);
        return { ok: true, disposition: "mode", mode: plan.mode };
      case "queue":
        setNotice(null);
        lastExternalQueueRef.current = { text: plan.text, at: now };
        actions.queueMessage({
          text: plan.text,
          attachments: [],
          context: [],
          interactionMode,
          // As `submit`'s queue: the store re-anchors it to the current tool boundary.
          queuedAfterToolActivityId: null,
          holdUntilUserAction: false
        });
        return { ok: true, disposition: "queued" };
      case "send":
        setNotice(null);
        void runSend(
          plan.text,
          interactionMode,
          [],
          plan.declineApprovals ? { declineApprovals: plan.declineApprovals } : {}
        );
        return { ok: true, disposition: "sent" };
    }
  };
  const submitExternalTextRef = React.useRef(submitExternalText);
  submitExternalTextRef.current = submitExternalText;

  const submit = React.useCallback(
    (intent: "foreground" | "alternate") => {
      // The live registry, not this render's snapshot: a send another
      // composer of this thread started is in flight too.
      if (reverting || isComposerSending(sessionId)) return;
      const text = draft.text;
      const quotes = draft.quotes;
      // The quotes go ahead of the user's words as blockquotes; from here on
      // the message is this one text, measured, queued and sent as a whole.
      const composed = composeQuotedPrompt(quotes, text);

      // `/plan` and `/default` are re-recognised on submit, but only
      // when the whole trimmed draft is that command and nothing is attached.
      // Swallowed client-side ONLY where the toggle exists. On
      // OpenCode/Grok the provider may dispatch `/plan` natively, so with the
      // toggle hidden the draft is ordinary text and goes to the wire. A draft
      // with quotes is a message about them, never a bare command.
      const standalone =
        quotes.length > 0
          ? null
          : swallowsStandalonePlanCommand({
              text,
              showPlanModeToggle,
              attachmentCount: draft.attachments.length
            });
      if (standalone) {
        setPlanMode(standalone);
        setDraft((state) => ({ ...state, text: "" }));
        // Immediately, not on the debounce: a command that never became a
        // message must not come back on the next mount. (`swallowsStandalone…`
        // already guarantees the tray is empty.)
        persistNow("", []);
        applyCaret(0);
        return;
      }

      // The plan is resolved BEFORE the emptiness guard, because an
      // empty draft is exactly the input "Implement" is defined on — the plan
      // supplies the text. Guarding first made the enabled Implement button a
      // silent no-op. Quotes count as the draft's text here: quoting part of
      // the plan and sending it is a Refine about that part.
      const plan = planFollowUp
        ? resolvePlanFollowUpSubmission({
            draftText: composed,
            planMarkdown: planFollowUp.planMarkdown
          })
        : null;

      if (submitIsNoOp({ hasSendableContent: sendable, hasActionablePlan: plan !== null })) {
        return;
      }
      if (sendDisabledReason) {
        // The count gate is on the status line already, worked out from the
        // draft; every other reason is said here, once.
        if (sendDisabledReason !== countBlock) setNotice(sendDisabledReason);
        return;
      }

      // Grok's `/always-approve` would desynchronise the host's
      // runtime mode. Refuse on the SEND path, not just in the menu — the user
      // can type it by hand.
      const blocked = blockedProviderCommandMessage(provider?.id, composed);
      if (blocked) {
        setNotice(blocked);
        return;
      }
      const outgoing = plan?.text ?? composed.trim();
      const outgoingMode = plan?.interactionMode ?? interactionMode;
      // Implement resolves its prompt at send time through the store's read:
      // as is when intact, read back whole when the wire cap cut it at 16 KiB.
      // It sends nothing when the plan cannot be read, or when the whole prompt
      // is over the bound the cut one passed below. A failed Implement never
      // writes its prompt into the draft (`sendComposerTurn`).
      const implementationText = implementationTextResolver({
        action: plan?.action ?? null,
        proposal: planFollowUp,
        read: (proposal) => actions.readFullPlanMarkdown(proposal)
      });

      const validation = composerSubmissionValidationMessage({
        prompt: outgoing,
        submissionTarget: "provider-turn"
      });
      if (validation) {
        setNotice(validation);
        return;
      }

      const sentAttachments = draft.attachments;
      // The card in front of the user decides what this send is: a redirect
      // over an approval, the open question's answer, or an ordinary send.
      const pendingPlan =
        pendingRequests === undefined
          ? ({ kind: "send" } as const)
          : planPendingRequestSend({
              pending: pendingRequests,
              text: outgoing,
              attachmentCount: sentAttachments.length,
              hostParsesGoal: hostGoalCommand
            });
      if (pendingPlan.kind === "refuse") {
        setNotice(pendingPlan.reason);
        return;
      }
      if (pendingPlan.kind === "answer-question") {
        const answered = answerQuestionFromComposer(sessionId, outgoing);
        if (answered === null || !answered.ok) {
          setNotice(answered?.reason ?? PENDING_REQUEST_REASON);
          return;
        }
        // The card took it: the text is an answer now, not a draft.
        setDraft(EMPTY_DRAFT);
        carriedContextRef.current = [];
        persistRef.current?.write(EMPTY_PERSISTED_DRAFT);
        applyCaret(0);
        setNotice(null);
        return;
      }
      const declineApprovals = pendingPlan.kind === "redirect" ? pendingPlan.declineApprovals : undefined;
      const disposition = resolveFollowUpDisposition({
        followUpBehavior: chatPrefs.followUpBehavior,
        intent,
        // A plan follow-up is the answer to a settled turn: never queued.
        isRunning: isTurnActive && plan === null,
        // Nor is a `/goal …` the host applies itself: it starts
        // no turn, so holding it behind the running one only delays it.
        hostCommand: isHostGoalCommandText(outgoing, hostGoalCommand),
        // Nor a redirect: it answers the card the running turn waits on.
        redirect: declineApprovals !== undefined
      });

      revokeImagePreviews(draft.attachments);
      setDraft(EMPTY_DRAFT);
      // The persisted draft is cleared NOW rather than on the debounce: a
      // reload between the send and the next window would otherwise resurrect
      // a message that is already on its way. From here the message is
      // the thread store's — sent or queued, it is kept in the tab's outbox
      // until it settles, and a reload finishes it from there
      // (`composer-outbox.ts`), never from the draft.
      carriedContextRef.current = [];
      persistRef.current?.write(EMPTY_PERSISTED_DRAFT);
      applyCaret(0);
      setNotice(null);
      // The retry map holds the original `File` objects; a sent draft can no
      // longer be retried, so let them go rather than pinning every file the
      // session ever attached in memory.
      retryFilesRef.current.clear();

      if (disposition === "queue") {
        actions.queueMessage({
          text: outgoing,
          attachments: attachmentRefs(sentAttachments),
          context: [],
          interactionMode: outgoingMode,
          // The client store owns the tool boundary a queued message anchors
          // to — the composer does not observe activities, so it anchors to
          // "whatever is current" and lets the queue re-anchor it.
          queuedAfterToolActivityId: null,
          holdUntilUserAction: false
        });
        return;
      }
      void runSend(outgoing, outgoingMode, sentAttachments, {
        resolveText: implementationText,
        // Never ahead of a typed `/compact`: that message is the compaction (`compactsBeforeSend`).
        ...(compactsBeforeSend({ offered: resumeCompactionTokens !== null, keepFullHistory, text: outgoing })
          ? { compactFirst: true }
          : {}),
        // A failure puts the quotes back as quotes and the user's words as
        // they typed them (`runSend`), not the composed blockquotes.
        ...(quotes.length > 0 ? { quoted: { text: text.trim(), quotes } } : {}),
        ...(declineApprovals !== undefined ? { declineApprovals } : {})
      });
    },
    [
      planFollowUp,
      actions,
      applyCaret,
      countBlock,
      draft.attachments,
      draft.quotes,
      draft.text,
      hostGoalCommand,
      interactionMode,
      isTurnActive,
      keepFullHistory,
      resumeCompactionTokens,
      chatPrefs.followUpBehavior,
      pendingRequests,
      persistNow,
      reverting,
      runSend,
      sendDisabledReason,
      sendable,
      sessionId,
      setPlanMode
    ]
  );

  // Send after transcription must see the committed draft and the current queue/card gates.
  const submitRef = React.useRef(submit);
  submitRef.current = submit;
  const voice = useComposerVoice({
    // Not `sending`: a message from another surface must not cost the user a running dictation.
    sessionId, active, shell: shellRef, disabled: reverting, submit, draft,
    sendTarget: () => JSON.stringify([isTurnActive, hasPendingRequest, pendingRequests, planFollowUp?.id]),
    accept(transcript, intent) {
      const field = textareaRef.current;
      if (!field) return;
      const current = draftRef.current;
      const applied = insertTranscript(current.text, field.selectionStart, field.selectionEnd, transcript);
      flushSync(() => {
        draftRef.current = { ...current, text: applied.text };
        caretRef.current = applied.cursor;
        setDraft(state => ({ ...state, text: applied.text }));
        applyCaret(applied.cursor, { focus: !isMobile });
      });
      if (intent) submitRef.current(intent);
    }
  });
  const voiceShortcut = React.useRef(voice.shortcut);
  voiceShortcut.current = voice.shortcut;

  /**
   * "Send later" (`SchedulePanel`): the whole draft — its quotes, text and uploaded
   * attachments, with the mode and model it would be sent with now — handed to the daemon to send
   * at `sendAt`. The draft is cleared only once the daemon holds it; a refusal leaves it as it was,
   * with the reason on the status line. Resolves whether it was scheduled.
   */
  const scheduleDraft = async (sendAt: Date): Promise<boolean> => {
    if (!onScheduleTurn || reverting) return false;
    const current = draftRef.current;
    const composed = composeQuotedPrompt(current.quotes, current.text).trim();
    if (!sendable) return false;
    if (sendDisabledReason) {
      setNotice(sendDisabledReason);
      return false;
    }
    const blocked = blockedProviderCommandMessage(provider?.id, composed);
    const validation = blocked ?? composerSubmissionValidationMessage({ prompt: composed, submissionTarget: "provider-turn" });
    if (validation) {
      setNotice(validation);
      return false;
    }
    const sent = current.attachments;
    const refs = attachmentRefs(sent);
    try {
      await onScheduleTurn({
        input: composed,
        ...(refs.length > 0 ? { attachments: refs } : {}),
        interactionMode,
        ...(modelSelection ? { modelSelection } : {}),
        sendAt
      });
    } catch (error) {
      setNotice(error instanceof Error && error.message ? error.message : "The prompt could not be scheduled. Try again.");
      return false;
    }
    // Only what was scheduled leaves: anything typed while the request was out stays.
    if (draftRef.current === current) {
      revokeImagePreviews(sent);
      setDraft(EMPTY_DRAFT);
      carriedContextRef.current = [];
      persistRef.current?.write(EMPTY_PERSISTED_DRAFT);
      applyCaret(0);
      retryFilesRef.current.clear();
    }
    setNotice(null);
    return true;
  };

  const scheduleDraftRef = React.useRef(scheduleDraft);
  scheduleDraftRef.current = scheduleDraft;
  /** {@link scheduleDraft} held stable, so typing does not re-render the footer. */
  const scheduleLater = React.useCallback((sendAt: Date) => scheduleDraftRef.current(sendAt), []);

  /**
   * Escape interrupts a running turn — and **returns every queued message to
   * the composer first**, because a Stop that silently discards what the user
   * queued is indistinguishable from losing it.
   */
  const interrupt = React.useCallback(() => {
    // The store's own `interrupt()` drains the queue back into the composer,
    // one `appendToDraft` per message, each routed through the bridge
    // into `insertText` above. This used to ALSO join the queue locally and
    // then call `drainQueueToComposer()` itself — two writers for one draft,
    // where the store's per-message writes landed a microtask later and
    // clobbered the local join. One path only.
    void actions.interrupt().catch((error: unknown) => {
      setNotice(error instanceof Error ? error.message : "Could not stop the turn.");
    });
  }, [actions]);

  // ---------------------------------------------------------------------
  // Esc Esc — the rewind picker (the CLI's "jump to a previous message")
  // ---------------------------------------------------------------------
  /** The picker can act — the same gate its button renders with. */
  const rewindEnabled = rewindPickerEnabled({
    targetCount: rewindTargets.length,
    isTurnActive,
    reverting,
    hasPendingRequest,
    isSending: sending
  });

  /** Drop the "Press Esc again…" hint — only that hint, never another notice. */
  const clearRewindHint = React.useCallback(() => {
    if (rewindHintTimerRef.current !== null) {
      clearTimeout(rewindHintTimerRef.current);
      rewindHintTimerRef.current = null;
    }
    setNotice((current) => (current === REWIND_ESCAPE_HINT ? null : current));
  }, []);

  // The hint's timer never outlives the composer.
  React.useEffect(
    () => () => {
      if (rewindHintTimerRef.current !== null) clearTimeout(rewindHintTimerRef.current);
    },
    []
  );

  /**
   * One idle Escape in the textarea. The first of two says what a second one
   * will do — and only when it will do it, so the hint never promises a picker
   * that is disabled — and the second opens the picker through the same
   * `openControl` the keybinding handler drives every control with.
   */
  const pressRewindEscape = (): void => {
    if (escapeSequence.press(Date.now())) {
      clearRewindHint();
      if (rewindEnabled) openControl("rewind");
      return;
    }
    if (!rewindEnabled) return;
    if (rewindHintTimerRef.current !== null) clearTimeout(rewindHintTimerRef.current);
    setNotice(REWIND_ESCAPE_HINT);
    rewindHintTimerRef.current = setTimeout(clearRewindHint, REWIND_ESCAPE_HINT_MS);
  };

  // ---------------------------------------------------------------------
  // Keyboard
  // ---------------------------------------------------------------------
  React.useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      // Every open chat tab keeps this listener alive (MainView hides
      // inactive tabs with a class, it does not unmount them), so without this
      // gate one chord fires on every thread at once.
      if (!isChatTabListenerActive(active, shellRef.current)) return;
      // An Escape a layer takes — a modal, a sheet, the rail's dock — is
      // nobody's first press: the textarea never sees it, and the surface gate
      // below returns before the interrupt arm's own reset.
      if (event.key === "Escape" && anotherLayerOwnsTheKeyboard()) escapeSequence.reset();
      // A key typed into the right rail's panel, its sheet, the prompt editor
      // or any modal dialog is that surface's, never a chord of this chat
      // (`lib/keyboard-surfaces.ts`).
      if (insideKeyboardSurface(event.target)) return;
      const shortcut = resolveChatShortcut(event);
      if (!shortcut) return;
      if (shortcut.kind === "steer-queued") {
        const head = queue[0];
        if (!head) return;
        event.preventDefault();
        void actions.sendQueuedNow(head.id).catch((error: unknown) => {
          setNotice(error instanceof Error ? error.message : "Could not send the queued message.");
        });
        return;
      }
      /*
       * Escape is SHARED with the shell, by scope — never by order.
       *
       * Two capture-phase `window` listeners exist for this key and exactly
       * one may act. They cannot be ordered: this effect's deps include
       * `queue`, so it re-registers on every queue mutation and changes place
       * with the shell's, and `stopPropagation()` does not silence a sibling
       * on the same node. Whichever ran first won — two interrupts when both
       * fired, and a stopped turn instead of a closed drill-in when this one
       * went first.
       *
       * So the scopes are disjoint and target-based: the shell
       * (`resolveChatEscape`) owns every Escape whose target is OUTSIDE this
       * composer shell, and this arm owns the inside, minus the textarea,
       * whose own handler gives an open token menu first refusal. All three
       * leave an open drill-in before they would stop the turn — this arm
       * claims an idle Escape for that too. `scroll-to-end` stays the
       * timeline's.
       *
       * Neither owns it while a layer is up (`anotherLayerOwnsTheKeyboard`):
       * this arm runs before any layer's own listener, so under an open
       * composer popover — whose trigger keeps focus inside this shell — one
       * Escape stopped the turn and closed the popover too.
       */
      if (shortcut.kind === "interrupt") {
        // The shell registers a second window Escape listener. It
        // owns everything OUTSIDE this composer shell; we own inside it, minus
        // the textarea (whose own handler gives the token menu first refusal).
        // `stopPropagation` cannot silence a sibling on the same node, so both
        // sides gate on `defaultPrevented` and on disjoint scopes — otherwise
        // one Escape sent two interrupts.
        const target = event.target;
        const insideComposerShell =
          target instanceof Node && shellRef.current?.contains(target) === true;
        const layerOpen = anotherLayerOwnsTheKeyboard();
        const drillInOpen = onLeaveDrillIn !== undefined;
        // An Escape a layer takes is nobody's first press. The textarea resets
        // its own count when it sees one, but a composer popover stops the key
        // in the capture phase — the textarea never sees that one.
        if (layerOpen) escapeSequence.reset();
        if (
          !composerOwnsEscape({
            defaultPrevented: event.defaultPrevented,
            insideComposerShell,
            isTextarea: target === textareaRef.current,
            isTurnActive,
            drillInOpen,
            layerOpen
          })
        ) {
          return;
        }
        event.preventDefault();
        // It left the drill-in or stopped the turn: nobody's first press.
        escapeSequence.reset();
        // The token menu is the textarea's, never this arm's, and the table
        // never answers a held key's repeat.
        if (
          composerEscapeAction({
            repeat: false,
            menuOpen: false,
            layerOpen,
            drillInOpen,
            isTurnActive
          }) === "leave-drill-in"
        ) {
          onLeaveDrillIn?.();
          return;
        }
        interrupt();
        return;
      }
      if (shortcut.kind !== "control") return;
      // Only swallow the chord when a control actually answers to it, so a
      // composer without a plan toggle leaves its key to whoever wants it.
      if (!findComposerShortcutTarget(shellRef.current, shortcut.command)) return;
      event.preventDefault();
      event.stopPropagation();
      if (shortcut.command === "dictate") {
        if (!event.isComposing) voiceShortcut.current();
        return;
      }
      openControl(shortcut.command);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [actions, active, interrupt, isTurnActive, onLeaveDrillIn, openControl, queue]);

  const onTextareaKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
    bypassPasteRef.current = isPasteAsTextShortcut(event, isApplePlatform());
    // An IME candidate window is open: Enter COMMITS the candidate and Escape
    // CANCELS the composition. Acting on either here sends a half-converted
    // prompt or kills the composition. `composerSubmissionIntentForEnter` also
    // refuses on its own (tested there); this early return additionally keeps
    // Escape and the menu keys out of a live composition.
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    // Esc Esc is two CONSECUTIVE Escapes: any other key in between starts the
    // count over (and so does an Escape something else consumes, below).
    if (event.key !== "Escape") escapeSequence.reset();
    if (showMenu) {
      const count = Math.max(1, menuItems.length);
      if (event.key === "ArrowDown") {
        event.preventDefault();
        setHighlightedIndex((index) => (index + 1) % count);
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        setHighlightedIndex((index) => (index - 1 + count) % count);
        return;
      }
      if (event.key === "Enter" || event.key === "Tab") {
        const item = menuItems[highlightedIndex];
        if (item) {
          event.preventDefault();
          pickMenuItem(item);
          return;
        }
      }
    }

    // ArrowUp / ArrowDown walk this chat's sent prompts from an empty
    // composer, and only from the edge line — otherwise they move the caret.
    const recallDirection =
      readRecallItems === undefined
        ? null
        : promptRecallDirection({
            key: event.key,
            shiftKey: event.shiftKey,
            altKey: event.altKey,
            metaKey: event.metaKey,
            ctrlKey: event.ctrlKey,
            isComposing: event.nativeEvent.isComposing,
            menuOpen: showMenu,
            questionPending: pendingRequests?.hasQuestion === true,
            draftHasExtras: draft.attachments.length > 0 || draft.quotes.length > 0,
            caretOnEdge: (edge) => textareaCaretOnEdge(event.currentTarget, edge)
          });
    if (recallDirection !== null && readRecallItems !== undefined) {
      const step = stepPromptRecall({
        direction: recallDirection,
        entries: buildPromptRecallEntries(readRecallItems()),
        position: recallPosition,
        currentPrompt: draft.text
      });
      if (step !== null) {
        event.preventDefault();
        setRecallPosition(step.position);
        setDraft((state) => ({ ...state, text: step.prompt }));
        applyCaret(step.prompt.length);
        return;
      }
    }

    if (event.key === "Escape") {
      // Which of these it is — a held key's repeat, the menu's, an open
      // layer's, the drill-in's, the turn's or half of Esc Esc — is
      // `composerEscapeAction`'s call, pure and tested beside the ownership
      // rules; this keeps what touches the event.
      switch (
        composerEscapeAction({
          repeat: event.repeat,
          menuOpen: showMenu,
          layerOpen: anotherLayerOwnsTheKeyboard(),
          drillInOpen: onLeaveDrillIn !== undefined,
          isTurnActive
        })
      ) {
        case "hold":
          // A held key is one press, and its first keydown already acted.
          return;
        case "close-menu":
          // The menu takes Escape before the turn does: closing a menu the
          // user just opened must not also stop the agent — nor count as the
          // first half of a rewind.
          event.preventDefault();
          event.stopPropagation();
          setMenuDismissed(true);
          escapeSequence.reset();
          return;
        case "yield-to-layer":
          // The layer's own listener closes it after this handler; touching
          // the event here would be acting under it. Nobody's first press.
          escapeSequence.reset();
          return;
        case "leave-drill-in":
          // Back to the thread; the caret stays here. Nobody's first press.
          event.preventDefault();
          escapeSequence.reset();
          onLeaveDrillIn?.();
          return;
        case "interrupt":
          event.preventDefault();
          // This Escape stopped the turn; it is nobody's first press.
          escapeSequence.reset();
          interrupt();
          return;
        case "rewind-press":
          // Idle, no menu: the CLI's double Escape opens the rewind picker.
          event.preventDefault();
          pressRewindEscape();
          return;
      }
    }
    if (event.key !== "Enter") return;

    const intent = composerSubmissionIntentForEnter({
      isMobileViewport: isMobile,
      shiftKey: event.shiftKey,
      modifierKey: event.metaKey || event.ctrlKey,
      isRunning: isTurnActive,
      sendShortcut: SEND_SHORTCUT,
      prompt: draft.text,
      isComposing: event.nativeEvent.isComposing,
      keyCode: event.keyCode
    });
    if (intent === null) return;
    event.preventDefault();
    voice.submit(intent);
  };

  // ---------------------------------------------------------------------
  // Paste and drop
  // ---------------------------------------------------------------------
  const onPaste = (event: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const bypass = bypassPasteRef.current;
    bypassPasteRef.current = false;
    const files = Array.from(event.clipboardData.files ?? []);
    if (files.length > 0) {
      event.preventDefault();
      stageFiles(files);
      return;
    }
    const text = event.clipboardData.getData("text/plain");
    if (!text) return;
    const macPlatform = isApplePlatform();
    const disposition = pastedTextDisposition({
      text,
      canAttach: draft.attachments.length < MAX_TURN_ATTACHMENTS,
      bypassAutoAttachment: bypass
    });
    if (disposition === "inline") return;
    event.preventDefault();
    const name = nextPastedTextFileName(draft.attachments.map((entry) => entry.name));
    stageFiles([new File([text], name, { type: "text/plain" })]);
    setNotice(
      `Long paste attached as ${name}. Paste with ${macPlatform ? "⌘" : "Ctrl"}+Shift+V to keep it in the message instead.`
    );
  };

  const planTitle = planFollowUp ? proposedPlanTitle(planFollowUp.planMarkdown) : null;
  const willQueue =
    resolveFollowUpDisposition({
      followUpBehavior: chatPrefs.followUpBehavior,
      intent: "foreground",
      isRunning: isTurnActive,
      hostCommand: isHostGoalCommandText(draft.text, hostGoalCommand),
      redirect: (pendingRequests?.approvalIds.length ?? 0) > 0
    }) === "queue";

  return (
    <div
      ref={shellRef}
      // The ONE reason the composer goes inert.
      {...(reverting ? { inert: "" } : {})}
      data-agent-chat-composer-shell={sessionId}
      data-slot="composer-shell"
      // No side inset of its own: the column's padding is the gutter, so the
      // composer spans exactly the transcript it answers, and the banner dock
      // over it is measured from the same edges.
      className="pointer-events-auto w-full min-w-0 pb-2 sm:pb-3 short:sm:pb-1.5"
      onDragOver={(event) => {
        if (!event.dataTransfer.types.includes("Files")) return;
        event.preventDefault();
        setDropping(true);
      }}
      onDragLeave={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropping(false);
      }}
      onDrop={(event) => {
        setDropping(false);
        const files = Array.from(event.dataTransfer.files ?? []);
        if (files.length === 0) return;
        event.preventDefault();
        stageFiles(files);
      }}
    >
      <div className="relative mx-auto w-full min-w-0 max-w-3xl">
        {showMenu && trigger ? (
          <ComposerTokenMenu
            id={menuId}
            items={menuItems}
            query={trigger.query}
            highlightedIndex={highlightedIndex}
            onHighlight={setHighlightedIndex}
            onPick={pickMenuItem}
            loading={pathSearch.loading}
            emptyLabel={
              triggerKind === "path" ? "No matching files." : "No matching commands or skills."
            }
          />
        ) : null}

        <form
          data-chat-composer-form="true"
          onSubmit={(event) => {
            event.preventDefault();
            voice.submit("foreground");
          }}
          className={cn(
            // Opaque on purpose: the timeline scrolls BEHIND this overlay, and
            // a translucent surface would show rows sliding through the draft.
            "relative rounded-2xl border bg-neutral-900 p-[7px] shadow-md",
            "transition-[border-color,box-shadow] duration-200 ease-out motion-reduce:transition-none",
            focused ? "border-neutral-600 shadow-lg" : "border-neutral-700/70 can-hover:hover:border-neutral-700"
          )}
        >
          {dropping ? (
            <div
              aria-hidden
              className="pointer-events-none absolute -inset-px z-10 flex animate-fade-in items-center justify-center gap-2 rounded-2xl border-2 border-dashed border-accent-solid bg-neutral-900/95 text-ui font-medium text-accent motion-reduce:animate-none"
            >
              <Paperclip size={16} aria-hidden />
              Drop to attach
            </div>
          ) : null}
          {voice.notice}
          <ComposerQuotes quotes={draft.quotes} onRemove={removeQuote} disabled={reverting} />

          <ComposerAttachments
            attachments={draft.attachments}
            onRemove={removeAttachment}
            onRetry={retryAttachment}
            disabled={reverting}
            resolvePreview={resolvePreview}
          />

          <label className="sr-only" htmlFor={`${menuId}-input`}>
            Message
          </label>
          <textarea
            id={`${menuId}-input`}
            ref={textareaRef}
            value={draft.text}
            rows={1}
            spellCheck
            role="combobox"
            aria-expanded={showMenu}
            aria-controls={showMenu ? menuId : undefined}
            aria-activedescendant={showMenu ? `${menuId}-option-${highlightedIndex}` : undefined}
            aria-autocomplete="list"
            placeholder={
              pendingWording?.placeholder ??
              (isTurnActive
                ? willQueue
                  ? "Queue a follow-up…"
                  : "Steer the agent…"
                : draft.quotes.length > 0
                  ? draft.quotes.length === 1
                    ? "Say what to do with the quote…"
                    : "Say what to do with the quotes…"
                  : planTitle
                  ? `Refine “${planTitle}” — or press Implement`
                  : "Ask, or describe the change…")
            }
            onChange={(event) => {
              // An edited recall is a fresh draft: the arrows are the caret's again.
              if (recallPosition !== null && recallPosition.recalled !== event.target.value) {
                setRecallPosition(null);
              }
              setDraft((state) => ({ ...state, text: event.target.value }));
              setCursor(event.target.selectionStart ?? event.target.value.length);
              if (notice) setNotice(null);
            }}
            onSelect={(event) =>
              setCursor((event.target as HTMLTextAreaElement).selectionStart ?? 0)
            }
            onKeyDown={onTextareaKeyDown}
            onPaste={onPaste}
            onFocus={() => setFocused(true)}
            onBlur={() => setFocused(false)}
            className={cn(
              "ac-scroll-thin mt-1 block w-full resize-none bg-transparent px-2 [scrollbar-gutter:stable]",
              "text-neutral-100 placeholder:text-neutral-500 focus:outline-none",
              // ≥16px on a coarse pointer is not a style choice: iOS Safari
              // zooms the viewport on focus of anything smaller, and the zoom
              // does not undo itself.
              // That is the pointer's rule, not the width's: a phone on its
              // side and a tablet are past `sm` and zoom all the same.
              "text-base fine:sm:text-sm"
            )}
          />

          {statusText ? (
            <p className="px-2 pt-1 text-xs text-warn-300 [overflow-wrap:anywhere]" role="status">
              {statusText}
            </p>
          ) : pendingWording ? (
            <p
              data-composer-pending-hint="true"
              className="px-2 pt-1 text-xs text-neutral-400"
              role="status"
            >
              {pendingWording.hint}
            </p>
          ) : null}

          <ComposerLinkChips text={draft.text} projectPath={sessionProjectPath} />

          {/* A size container: the row's words give way to its icons where it is narrow, whatever the viewport. */}
          <div className="flex min-w-0 items-center gap-1 pt-2 [container-type:inline-size] short:pt-1">
            <ComposerFooterControls
              reverting={reverting}
              attachmentsFull={draft.attachments.length >= MAX_TURN_ATTACHMENTS}
              onPickFiles={stageFiles}
              rewindTargets={rewindTargets}
              isTurnActive={isTurnActive}
              hasPendingRequest={hasPendingRequest}
              isSending={sending}
              onRewind={onRewind}
              returnFocusTo={returnFocusToField}
              provider={provider}
              modelSelection={modelSelection}
              onModelSelectionChange={applyModelSelectionChange}
              runtimeMode={runtimeMode}
              showPlanModeToggle={showPlanModeToggle}
              interactionMode={interactionMode}
              onPlanModeChange={setPlanMode}
              profileChip={profileChip}
              accountLabel={accountLabel}
              accountOptions={accountOptions}
              accountId={accountId}
              accountSwitchEnabled={accountSwitchEnabled}
              accountSwitchRefusal={accountSwitchRefusal}
              accountNote={accountNote}
              resumeCompactionTokens={resumeCompactionTokens}
              keepFullHistory={keepFullHistory}
              onToggleFullHistory={toggleFullHistory}
              actions={actions}
              onNotice={setNotice}
              requested={requestedControlRef}
              scheduleBlocked={
                voice.recording || voice.waiting
                  ? "Finish dictation first"
                  : reverting
                    ? REVERT_RUNNING_REASON
                    : !sendable
                      ? "Write a message to send later"
                      : (uploadBlock ?? countBlock)
              }
              onSchedule={onScheduleTurn && planFollowUp === null ? scheduleLater : undefined}
            />

            <div className="flex shrink-0 items-center gap-1">
            {voice.button}
            <ComposerPrimaryActions
              isRunning={isTurnActive}
              showPlanFollowUp={planFollowUp !== null}
              // Quotes are part of the prompt: with a plan waiting they make it a Refine.
              promptHasText={voice.recording || draft.text.trim().length > 0 || draft.quotes.length > 0}
              hasSendableContent={sendable || voice.recording}
              isSendBusy={sending}
              sendDisabledReason={voice.waiting ? "Waiting for dictation" : sendDisabledReason}
              willQueue={willQueue}
              pendingSendLabel={pendingWording?.sendLabel ?? null}
              onInterrupt={interrupt}
            />
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}

/**
 * Memoised: the chat view re-renders for the thread's own changes (a turn
 * starting, a usage update), and every prop it hands the composer is held
 * stable across those, so the composer — its draft, menu and footer — renders
 * only for what it shows.
 */
export const ChatComposer = React.memo(ChatComposerView);

export default ChatComposer;
