// Ported from T3 Code (MIT): apps/web/src/components/chat/ComposerPendingUserInputPanel.tsx
import React from "react";
import { Check, ChevronLeft, MessageCircleQuestion, Paperclip, X } from "lucide-react";
import type { AttachmentRef, PendingUserInput, UserInputQuestion } from "@orquester/api/agent-chat";
import { MAX_TURN_ATTACHMENTS } from "@orquester/api/agent-chat";

import { useElementWidth } from "../../../hooks/use-element-width";
import { isChatTabListenerActive } from "../../../lib/agent-chat-active-tab";
import { cn } from "../../../lib/cn";
import { insideKeyboardOwner } from "../../../lib/keyboard-surfaces";
import { isAnyLayerOpen } from "../../../lib/open-layers";
import { useChatHost } from "../chat-host";
import { BannerCard, ChatIconButton, DisclosureChevron, DisclosurePanel, Kbd } from "../primitives";
import { ChatInlineMarkdown, ChatMarkdown } from "../timeline/markdown/ChatMarkdown";
import {
  allowsAnswerAttachments,
  allowsCustomAnswer,
  applyComposerAnswer,
  buildPendingUserInputAnswers,
  carryDisplacedCustomAnswerIntoPrompt,
  customAnswerSubmitsOnEnter,
  derivePendingUserInputProgress,
  isOtherOption,
  isSecretQuestion,
  previewOptionFor,
  questionAttachmentKey,
  questionOptionValue,
  questionShortcutOption,
  setPendingUserInputCustomAnswer,
  togglePendingUserInputOptionSelection,
  type PendingAnswerDraft
} from "./pending-answer";
import { QuestionOptionPreview } from "./QuestionOptionPreview";
import { registerQuestionComposerAnswer, type QuestionComposerAnswer } from "./question-composer-bridge";
import { CARD_INPUT_CLASS, SECRET_INPUT_ATTRIBUTES } from "./secret-input";

/** A file staged against one question, with the upload's own state. */
export interface QuestionAttachment {
  key: string;
  name: string;
  status: "uploading" | "ready" | "failed";
  ref?: AttachmentRef;
}

export interface QuestionCardProps {
  request: PendingUserInput;
  isResponding: boolean;
  /**
   * Per-question attachment drafts, keyed by {@link questionAttachmentKey}.
   * Absent: none (a host without attachments also passes no `onAttachFiles`).
   */
  attachments?: Record<string, QuestionAttachment[]>;
  onAttachFiles?: (questionId: string, files: File[]) => void;
  onRemoveAttachment?: (questionId: string, key: string) => void;
  onSubmit: (input: {
    answers: Record<string, string | string[]>;
    attachmentsByQuestionId: Record<string, AttachmentRef[]>;
  }) => void;
  /** Offered only when the request carries `dismissible` (§4.2, §6.2). */
  onDismiss: (() => void) | null;
  /**
   * Text an option click displaced, carried back rather than discarded.
   * Absent (a host with no draft to carry it to): the text is dropped.
   */
  onCarryTextToDraft?: (text: string) => void;
  /** The compact layout used while the mobile composer is collapsed (§7.8). */
  compact?: boolean;
  /** `false` while this tab is open but not visible — gates the digit keys. */
  active?: boolean;
  /**
   * Opens a workspace-relative link of the question's markdown in an editor
   * tab, as the timeline's messages do. Without it such a link navigates;
   * `null`: nothing opens files here, so such a link is its plain text.
   */
  onOpenFile?: ((path: string) => void) | null | undefined;
  /**
   * The chat whose composer answers this card: a message sent there while the
   * card is up is the active question's typed answer (`applyComposerAnswer`,
   * through `question-composer-bridge.ts`). Absent: the composer cannot.
   */
  composerSessionId?: string | undefined;
}

const NO_ATTACHMENTS: Record<string, QuestionAttachment[]> = {};

/** 200 ms: long enough to see the tick land, short enough not to feel slow. */
const AUTO_ADVANCE_MS = 200;

/**
 * The free-text answer grows with what is typed up to about six lines, then
 * scrolls — a long answer must not push the options out of the card.
 */
const CUSTOM_ANSWER_MAX_PX = 136;

/** Below this card width the preview sits under the options, not beside them. */
const PREVIEW_SIDE_BY_SIDE_MIN_PX = 520;
const fitsPreviewBeside = (width: number): boolean => width >= PREVIEW_SIDE_BY_SIDE_MIN_PX;

/** Arrow keys move between the options, so a preview can be browsed from the keyboard. */
function focusSiblingOption(event: React.KeyboardEvent<HTMLElement>): void {
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
  const target = event.target;
  if (!(target instanceof HTMLElement) || !target.hasAttribute("data-question-option")) return;
  const options = Array.from(
    event.currentTarget.querySelectorAll<HTMLButtonElement>("[data-question-option]:not(:disabled)")
  );
  const index = options.indexOf(target as HTMLButtonElement);
  const next = options[index + (event.key === "ArrowDown" ? 1 : -1)];
  if (!next) return;
  event.preventDefault();
  next.focus();
}

/**
 * The question card.
 *
 * Five behaviours are load-bearing and each one was learned by T3 the hard way:
 *
 *  - **Collapse is keyed by the QUESTION id, not by a bare flag.** A tall
 *    prompt must stop covering the thread the user is reading, but the next
 *    question must not arrive already hidden — and the prompt can advance
 *    without a click.
 *  - **Digit shortcuts are suppressed while collapsed**, since the numbers
 *    they refer to are off screen.
 *  - **Single-select commits optimistically and advances after 200 ms**;
 *    multi-select toggles in place and never advances on its own.
 *  - **A non-empty custom answer beats selected options**, so clicking an
 *    option carries the typed text back into the thread draft instead of
 *    dropping it (§7.5) — except a secret answer, which is never echoed
 *    anywhere.
 *  - **The card never steals focus.** No autofocus, no modal, no focus trap:
 *    the user can keep typing in the composer with a question sitting there.
 *    On mobile the one exception is explicit — the "Write a custom answer"
 *    button.
 *
 * The question is the chat's markdown, like T3's: links, workspace images,
 * code, tables. An option's label and description wrap rather than truncate
 * ("Move them (Recommended)" and its trade-off are the answer), and the
 * description is inline markdown — it sits inside the option's button. When
 * options carry a `preview` (Claude), the one being looked at is shown in a
 * pane beside the options, or under them on a narrow card.
 *
 * *T3: `ComposerPendingUserInputPanel.tsx:75-82, 118-135, 137-166, 247-272`.*
 */
export function QuestionCard({
  request,
  isResponding,
  attachments = NO_ATTACHMENTS,
  onAttachFiles,
  onRemoveAttachment,
  onSubmit,
  onDismiss,
  onCarryTextToDraft,
  compact = false,
  active,
  onOpenFile,
  composerSessionId
}: QuestionCardProps): React.ReactElement | null {
  const [draftAnswers, setDraftAnswers] = React.useState<Record<string, PendingAnswerDraft>>({});
  const [questionIndex, setQuestionIndex] = React.useState(0);
  const [collapsedQuestionId, setCollapsedQuestionId] = React.useState<string | null>(null);
  const [optimisticSelection, setOptimisticSelection] = React.useState<{
    questionId: string;
    optionValue: string;
  } | null>(null);
  const advanceTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const cardRef = React.useRef<HTMLDivElement | null>(null);
  const [measureCard, previewBeside] = useElementWidth<HTMLDivElement, boolean>(fitsPreviewBeside);
  const setCardRef = React.useCallback(
    (node: HTMLDivElement | null) => {
      cardRef.current = node;
      measureCard(node);
    },
    [measureCard]
  );
  /** Compact layout only: the custom field starts behind a tap (R8-B2). */
  const [customFieldOpen, setCustomFieldOpen] = React.useState(false);
  const customAnswerRef = React.useRef<HTMLInputElement | HTMLTextAreaElement | null>(null);
  const fileInputRef = React.useRef<HTMLInputElement>(null);
  /**
   * The option the user is looking at — focused, hovered or just picked — and
   * so whose preview is shown. Keyed by question, like the collapse: the next
   * question opens on its own options, not on a stale value.
   */
  const [inspected, setInspected] = React.useState<{ questionId: string; optionValue: string } | null>(null);

  // A new request is a new card: everything about the old one is gone.
  const requestId = request.requestId;
  React.useEffect(() => {
    setDraftAnswers({});
    setQuestionIndex(0);
    setCollapsedQuestionId(null);
    setOptimisticSelection(null);
    setCustomFieldOpen(false);
    setInspected(null);
  }, [requestId]);

  React.useEffect(
    () => () => {
      if (advanceTimerRef.current !== null) clearTimeout(advanceTimerRef.current);
    },
    []
  );

  const progress = derivePendingUserInputProgress(request.questions, draftAnswers, questionIndex);
  const activeQuestion = progress.activeQuestion;
  const isCollapsed = collapsedQuestionId !== null && collapsedQuestionId === activeQuestion?.id;

  const attachmentsFor = React.useCallback(
    (question: UserInputQuestion): QuestionAttachment[] =>
      attachments[questionAttachmentKey(requestId, question.id)] ?? [],
    [attachments, requestId]
  );

  // Staged files and in-flight preparations count together, and an unfinished
  // upload blocks the answer rather than silently dropping the file.
  const activeAttachments = activeQuestion ? attachmentsFor(activeQuestion) : [];
  const attachmentsBlocked = activeAttachments.some((entry) => entry.status !== "ready");

  const effectiveDraftAnswers = React.useMemo(() => {
    const merged: Record<string, PendingAnswerDraft> = {};
    for (const question of request.questions) {
      const staged = attachmentsFor(question);
      merged[question.id] = {
        ...draftAnswers[question.id],
        attachmentCount: staged.length,
        attachmentsBlocked: staged.some((entry) => entry.status !== "ready")
      };
    }
    return merged;
  }, [attachmentsFor, draftAnswers, request.questions]);

  const mergedProgress = derivePendingUserInputProgress(
    request.questions,
    effectiveDraftAnswers,
    questionIndex
  );

  const advance = React.useCallback(() => {
    setQuestionIndex((index) => Math.min(index + 1, Math.max(0, request.questions.length - 1)));
  }, [request.questions.length]);

  const selectOption = React.useCallback(
    (question: UserInputQuestion, optionValue: string) => {
      const existing = draftAnswers[question.id];
      // A custom answer outranks a selection, so the click would discard it.
      const displaced = carryDisplacedCustomAnswerIntoPrompt("", existing?.customAnswer, {
        isSecret: isSecretQuestion(question)
      });
      if (displaced.length > 0) onCarryTextToDraft?.(displaced);

      const option = question.options.find((entry) => questionOptionValue(entry) === optionValue);
      // A digit picks without focusing: the preview follows the pick anyway.
      setInspected({ questionId: question.id, optionValue });
      setDraftAnswers((current) => ({
        ...current,
        [question.id]: togglePendingUserInputOptionSelection(question, current[question.id], optionValue)
      }));

      // "Other…" is a request for the text field, not an answer: it must not
      // auto-advance past a question the user has not answered yet.
      if (option && isOtherOption(option)) {
        setOptimisticSelection(null);
        customAnswerRef.current?.focus();
        return;
      }
      if (question.multiSelect) {
        setOptimisticSelection(null);
        return;
      }
      setOptimisticSelection({ questionId: question.id, optionValue });
      if (advanceTimerRef.current !== null) clearTimeout(advanceTimerRef.current);
      advanceTimerRef.current = setTimeout(() => {
        advanceTimerRef.current = null;
        advance();
      }, AUTO_ADVANCE_MS);
    },
    [advance, draftAnswers, onCarryTextToDraft]
  );

  // A layer outside the chat (the app's settings, palette, dialogs) owns the
  // keys while it is up; a host that names none leaves it to the open layers.
  const keyboardLayerOpen = useChatHost().keyboardLayerOpen ?? isAnyLayerOpen;

  // Digits 1–9 pick an option. Whether one does is `questionShortcutOption`'s
  // call, pure and tested: never from a hidden tab (Q2-2 — one `1` answered
  // the question in EVERY open chat tab), under an open layer, while typing or
  // under a modifier — and the listener's first line keeps a digit typed inside
  // a surface, a menu or a listbox for its owner. This gathers the facts. The collapsed opt-out is
  // deliberate: those numbers are off screen.
  React.useEffect(() => {
    if (!activeQuestion || isResponding || isCollapsed) return;
    const handler = (event: KeyboardEvent) => {
      // A digit typed inside a surface that owns its keys — a modal dialog or
      // sheet, a menu or listbox, the right rail's panel — is that surface's:
      // a button focused there must never answer this question, which cannot
      // be undone (`lib/keyboard-surfaces.ts`). The union with the layer gate
      // below: a layer whose focus stayed outside it (a menu's trigger) and a
      // non-modal dialog panel (the goal popover) are caught by the layer, a
      // surface that holds no layer by its target.
      if (insideKeyboardOwner(event.target)) return;
      const target = event.target;
      const index = questionShortcutOption({
        key: event.key,
        modified: event.metaKey || event.ctrlKey || event.altKey,
        tabActive: isChatTabListenerActive(active, cardRef.current),
        layerOpen: keyboardLayerOpen(),
        typing:
          target instanceof HTMLInputElement ||
          target instanceof HTMLTextAreaElement ||
          (target instanceof HTMLElement &&
            target.closest('[contenteditable]:not([contenteditable="false"])') !== null),
        optionCount: activeQuestion.options.length
      });
      const option = index === null ? undefined : activeQuestion.options[index];
      if (!option) return;
      event.preventDefault();
      selectOption(activeQuestion, questionOptionValue(option));
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, [active, activeQuestion, isCollapsed, isResponding, keyboardLayerOpen, selectOption]);

  React.useEffect(() => {
    if (!optimisticSelection || !activeQuestion) return;
    if (optimisticSelection.questionId !== activeQuestion.id) setOptimisticSelection(null);
  }, [activeQuestion, optimisticSelection]);

  // Auto-grow, as the composer's own field does (`field-sizing` is not in
  // every engine the web client ships to): to the content, capped, then it
  // scrolls. Unlaid-out (a hidden tab) measures 0 and is left alone.
  const customAnswerText = mergedProgress.customAnswer;
  const activeQuestionId = activeQuestion?.id;
  React.useLayoutEffect(() => {
    const element = customAnswerRef.current;
    if (!(element instanceof HTMLTextAreaElement)) return;
    element.style.height = "auto";
    if (element.scrollHeight === 0) {
      element.style.removeProperty("height");
      return;
    }
    const borders = element.offsetHeight - element.clientHeight;
    element.style.height = `${Math.min(CUSTOM_ANSWER_MAX_PX, element.scrollHeight + borders)}px`;
  }, [customAnswerText, activeQuestionId, customFieldOpen, isCollapsed]);

  // The composer's send while this card is up: its text answers the question
  // on screen, as a typed answer here would (T3's composer is this field). Read
  // through a ref, so the one registration always sees this render's drafts.
  const answerFromComposerRef = React.useRef<(text: string) => QuestionComposerAnswer>(() => ({
    ok: false,
    reason: ""
  }));
  answerFromComposerRef.current = (text) => {
    const step = applyComposerAnswer({
      questions: request.questions,
      drafts: effectiveDraftAnswers,
      questionIndex,
      text,
      isResponding
    });
    if (step.kind === "refuse") return { ok: false, reason: step.reason };
    if (advanceTimerRef.current !== null) {
      clearTimeout(advanceTimerRef.current);
      advanceTimerRef.current = null;
    }
    setOptimisticSelection(null);
    setDraftAnswers(step.drafts);
    if (step.kind === "advance") {
      advance();
      return { ok: true };
    }
    const attachmentsByQuestionId: Record<string, AttachmentRef[]> = {};
    for (const question of request.questions) {
      const refs = attachmentsFor(question)
        .map((entry) => entry.ref)
        .filter((ref): ref is AttachmentRef => ref !== undefined);
      if (refs.length > 0) attachmentsByQuestionId[question.id] = refs;
    }
    onSubmit({ answers: step.answers, attachmentsByQuestionId });
    return { ok: true };
  };
  React.useEffect(
    () =>
      composerSessionId === undefined
        ? undefined
        : registerQuestionComposerAnswer(composerSessionId, (text) => answerFromComposerRef.current(text)),
    [composerSessionId]
  );

  if (!activeQuestion) return null;

  const customAllowed = allowsCustomAnswer(activeQuestion);
  const attachAllowed = allowsAnswerAttachments(activeQuestion) && Boolean(onAttachFiles);
  const secret = isSecretQuestion(activeQuestion);
  const customAnswerActive = mergedProgress.customAnswer.trim().length > 0;
  const total = request.questions.length;
  const previewOption = previewOptionFor(activeQuestion, {
    inspectedValue: inspected?.questionId === activeQuestion.id ? inspected.optionValue : null,
    selectedValues: customAnswerActive ? [] : mergedProgress.selectedOptionValues
  });
  // The phone keeps the preview under the options whatever the card measures.
  const sideBySide = previewOption !== null && !compact && previewBeside === true;
  const inspect = (optionValue: string) => setInspected({ questionId: activeQuestion.id, optionValue });

  const submit = () => {
    const answers = buildPendingUserInputAnswers(request.questions, effectiveDraftAnswers);
    if (!answers) return;
    const attachmentsByQuestionId: Record<string, AttachmentRef[]> = {};
    for (const question of request.questions) {
      const refs = attachmentsFor(question)
        .map((entry) => entry.ref)
        .filter((ref): ref is AttachmentRef => ref !== undefined);
      if (refs.length > 0) attachmentsByQuestionId[question.id] = refs;
    }
    onSubmit({ answers, attachmentsByQuestionId });
  };

  const primaryDisabled =
    isResponding ||
    attachmentsBlocked ||
    (mergedProgress.isLastQuestion ? !mergedProgress.isComplete : !mergedProgress.canAdvance);

  const setCustomAnswer = (value: string) =>
    setDraftAnswers((current) => ({
      ...current,
      [activeQuestion.id]: setPendingUserInputCustomAnswer(current[activeQuestion.id], value)
    }));

  // Enter answers, Shift+Enter is a newline — the composer's convention, IME
  // and phone rules included (`customAnswerSubmitsOnEnter`).
  const onCustomAnswerKeyDown = (event: React.KeyboardEvent<HTMLInputElement | HTMLTextAreaElement>) => {
    const submits = customAnswerSubmitsOnEnter({
      key: event.key,
      shiftKey: event.shiftKey,
      isComposing: event.nativeEvent.isComposing,
      keyCode: event.keyCode,
      multiline: !secret,
      isMobile: compact
    });
    if (!submits) return;
    event.preventDefault();
    if (primaryDisabled) return;
    if (mergedProgress.isLastQuestion) submit();
    else advance();
  };

  return (
    <BannerCard
      variant="info"
      density="spacious"
      icon={<MessageCircleQuestion size={14} aria-hidden />}
      title={
        <button
          type="button"
          aria-expanded={!isCollapsed}
          title={isCollapsed ? "Show the question and its options" : "Hide the question and its options"}
          data-pending-user-input-toggle={isCollapsed ? "collapsed" : "expanded"}
          onClick={() => setCollapsedQuestionId(isCollapsed ? null : activeQuestion.id)}
          className={cn(
            "-mx-0.5 flex min-w-0 items-center gap-1 rounded px-0.5 text-left",
            "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
          )}
        >
          {/* R8-m2: without this, nothing signals the header is a toggle. */}
          <DisclosureChevron open={!isCollapsed} />
          <span className="min-w-0">{activeQuestion.header}</span>
        </button>
      }
      description={isCollapsed ? activeQuestion.question : undefined}
      counter={total > 1 ? `${mergedProgress.questionIndex + 1}/${total}` : undefined}
      onDismiss={onDismiss && !isResponding ? onDismiss : undefined}
      dismissLabel="Dismiss question without answering"
    >
      <DisclosurePanel open={!isCollapsed}>
        {/*
         * R8-M1: the dock is anchored to the bottom of an `overflow-hidden`
         * overlay, so an uncapped card grows UPWARD past the top of the chat
         * area and clips its own header and first options with no scrollbar.
         * A dozen options is normal for both Claude and Codex.
         */}
        <div
          ref={setCardRef}
          className="ac-scroll-thin max-h-[min(24rem,40dvh)] min-w-0 overflow-y-auto pb-0.5"
        >
          <ChatMarkdown
            text={activeQuestion.question}
            onOpenFile={onOpenFile}
            className="text-neutral-200"
          />
          {activeQuestion.multiSelect ? (
            <p className="mt-1 text-[11px] text-neutral-500">Select one or more options.</p>
          ) : null}

          <div
            className={cn(
              "mt-2",
              sideBySide && "grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] items-start gap-3"
            )}
          >
            <div className="min-w-0 space-y-0.5" onKeyDown={focusSiblingOption}>
              {activeQuestion.options.map((option, index) => {
                const optionValue = questionOptionValue(option);
                const optimistic =
                  optimisticSelection?.questionId === activeQuestion.id &&
                  optimisticSelection.optionValue === optionValue;
                const selected =
                  optimistic ||
                  (!customAnswerActive && mergedProgress.selectedOptionValues.includes(optionValue));
                const previewed =
                  previewOption !== null && questionOptionValue(previewOption) === optionValue;
                const shortcut = index < 9 ? index + 1 : null;
                return (
                  <button
                    key={`${activeQuestion.id}:${optionValue}`}
                    type="button"
                    disabled={isResponding}
                    data-question-option=""
                    aria-pressed={selected}
                    onClick={() => selectOption(activeQuestion, optionValue)}
                    onFocus={() => inspect(optionValue)}
                    onMouseEnter={() => inspect(optionValue)}
                    className={cn(
                      "group flex w-full items-start gap-2 rounded-md px-2.5 py-2 text-left",
                      "transition-colors duration-150 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500",
                      selected
                        ? "bg-neutral-800/60 text-neutral-100"
                        : previewed
                          ? "bg-neutral-800/30 text-neutral-200"
                          : "bg-transparent text-neutral-300 hover:bg-neutral-800/40",
                      isResponding ? "cursor-not-allowed opacity-50" : "cursor-pointer"
                    )}
                  >
                    <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                      <span className="break-words text-sm font-medium [overflow-wrap:anywhere]">
                        {option.label}
                      </span>
                      {option.description && option.description !== option.label ? (
                        <ChatInlineMarkdown
                          text={option.description}
                          className="text-[11px] leading-snug text-neutral-500"
                        />
                      ) : null}
                    </span>
                    {/* `mt-0.5` sits the mark on the label's first line when it wraps. */}
                    {selected ? (
                      <Check size={14} className="mt-0.5 shrink-0 text-info" aria-hidden />
                    ) : shortcut !== null ? (
                      <Kbd variant="plain" className="mt-px">
                        {shortcut}
                      </Kbd>
                    ) : null}
                  </button>
                );
              })}
            </div>
            {previewOption ? (
              <QuestionOptionPreview
                option={previewOption}
                onOpenFile={onOpenFile}
                // Beside the options it stays in view while they scroll.
                className={sideBySide ? "sticky top-0" : "mt-2"}
              />
            ) : null}
          </div>

          {customAllowed ? (
            <div className="mt-2">
              {compact && !customFieldOpen && !secret ? (
                /*
                 * R8-B2: this must open the card's OWN field, never the
                 * composer. Our ownership is inverted from T3's — the card
                 * owns Submit and the custom field, and `ChatComposer` has no
                 * answer path at all — so focusing the composer left a
                 * free-text question permanently unanswerable on mobile. It is
                 * never rendered for a secret question: a credential typed
                 * into the thread draft would be rendered, persisted as a user
                 * message and sent to the model.
                 */
                <button
                  type="button"
                  aria-label="Write a custom answer"
                  onClick={() => {
                    setCustomFieldOpen(true);
                    // After the field exists.
                    queueMicrotask(() => customAnswerRef.current?.focus());
                  }}
                  className={cn(
                    "w-full truncate rounded-lg border border-neutral-800 bg-neutral-900/60 px-3 py-2",
                    "text-left text-sm text-neutral-500 transition-colors hover:bg-neutral-900"
                  )}
                >
                  {mergedProgress.customAnswer || "Write a custom answer"}
                </button>
              ) : secret ? (
                /*
                 * A secret stays a masked, single-line `<input>`: a textarea
                 * cannot be masked, and its value would sit on screen.
                 */
                <input
                  ref={customAnswerRef as React.RefObject<HTMLInputElement>}
                  {...SECRET_INPUT_ATTRIBUTES}
                  value={mergedProgress.customAnswer}
                  disabled={isResponding}
                  placeholder="Enter the value (hidden)"
                  aria-label="Custom answer (hidden)"
                  onChange={(event) => setCustomAnswer(event.target.value)}
                  onKeyDown={onCustomAnswerKeyDown}
                  className={CARD_INPUT_CLASS}
                />
              ) : (
                <textarea
                  ref={customAnswerRef as React.RefObject<HTMLTextAreaElement>}
                  rows={1}
                  value={mergedProgress.customAnswer}
                  disabled={isResponding}
                  placeholder="Write a custom answer"
                  aria-label="Custom answer"
                  onChange={(event) => setCustomAnswer(event.target.value)}
                  onKeyDown={onCustomAnswerKeyDown}
                  className={cn(CARD_INPUT_CLASS, "ac-scroll-thin block resize-none overflow-y-auto leading-5")}
                  style={{ maxHeight: CUSTOM_ANSWER_MAX_PX }}
                />
              )}
            </div>
          ) : null}

          {attachAllowed ? (
            <div className="mt-2 flex flex-wrap items-center gap-1.5">
              <input
                ref={fileInputRef}
                type="file"
                multiple
                className="hidden"
                onChange={(event) => {
                  const files = Array.from(event.target.files ?? []);
                  event.target.value = "";
                  if (files.length > 0) onAttachFiles?.(activeQuestion.id, files);
                }}
              />
              <button
                type="button"
                disabled={isResponding || activeAttachments.length >= MAX_TURN_ATTACHMENTS}
                onClick={() => fileInputRef.current?.click()}
                className={cn(
                  "ac-press inline-flex h-6 items-center gap-1 rounded-md border border-neutral-800 coarse:h-9 coarse:px-3",
                  "px-2 text-[11px] text-neutral-400 hover:bg-neutral-800 hover:text-neutral-100",
                  "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
                  "disabled:pointer-events-none disabled:opacity-40"
                )}
              >
                <Paperclip size={11} aria-hidden />
                Attach
              </button>
              {activeAttachments.map((attachment) => (
                <span
                  key={attachment.key}
                  className={cn(
                    "inline-flex h-6 min-w-0 max-w-48 items-center gap-1 rounded-md border px-2 text-[11px] coarse:h-9 coarse:pe-0.5",
                    attachment.status === "failed"
                      ? "border-danger-900/50 bg-danger-soft/40 text-danger-300"
                      : "border-neutral-800 bg-neutral-900/60 text-neutral-300"
                  )}
                >
                  <span className="truncate">{attachment.name}</span>
                  {attachment.status === "uploading" ? (
                    <span className="ac-tabular shrink-0 text-neutral-500">…</span>
                  ) : null}
                  {onRemoveAttachment ? (
                    <ChatIconButton
                      label={`Remove ${attachment.name}`}
                      size="micro"
                      onClick={() => onRemoveAttachment(activeQuestion.id, attachment.key)}
                    >
                      <X size={10} aria-hidden />
                    </ChatIconButton>
                  ) : null}
                </span>
              ))}
            </div>
          ) : null}

          <div className="mt-3 flex items-center justify-end gap-2">
            {mergedProgress.questionIndex > 0 ? (
              <button
                type="button"
                disabled={isResponding}
                onClick={() => setQuestionIndex((index) => Math.max(0, index - 1))}
                className={cn(
                  "ac-press inline-flex h-7 items-center gap-1 rounded-full border border-neutral-700 coarse:h-10 coarse:px-4",
                  "px-3 text-xs text-neutral-200 hover:bg-neutral-800",
                  "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
                  "disabled:pointer-events-none disabled:opacity-50"
                )}
              >
                <ChevronLeft size={12} aria-hidden />
                Previous
              </button>
            ) : null}
            <button
              type="button"
              disabled={primaryDisabled}
              onClick={() => (mergedProgress.isLastQuestion ? submit() : advance())}
              className={cn(
                "ac-press inline-flex h-7 items-center rounded-full bg-neutral-200 px-4 coarse:h-10 coarse:px-5",
                "text-xs font-medium text-neutral-900 hover:bg-neutral-50",
                "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
                "disabled:pointer-events-none disabled:opacity-50"
              )}
            >
              {isResponding
                ? "Submitting…"
                : !mergedProgress.isLastQuestion
                  ? compact
                    ? "Next"
                    : "Next question"
                  : mergedProgress.questionIndex > 0
                    ? "Submit answers"
                    : "Submit answer"}
            </button>
          </div>
        </div>
      </DisclosurePanel>
    </BannerCard>
  );
}
