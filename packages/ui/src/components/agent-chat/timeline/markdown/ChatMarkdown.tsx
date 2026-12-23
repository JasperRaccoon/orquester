import React from "react";
import { Check, Image as ImageIcon } from "lucide-react";
import Markdown, { defaultUrlTransform, type Components, type UrlTransform } from "react-markdown";
import remarkGfm from "remark-gfm";
import { parseForgeLink, parseKnowledgeCitationHref } from "@orquester/api";
import { parseChatImageSource } from "@orquester/api/agent-chat";

import { cn } from "../../../../lib/cn";
import { useChatImageUrl, type ChatImageItem } from "../../images/chat-image";
import { ChatImageLightbox } from "../../images/ChatImageLightbox";
import { ChatImageView } from "../../images/ChatImageView";
import { isUrlText } from "../../../../lib/github-links/text-links";
import { ForgeLinkPill } from "../../forge-links/ForgeLinkPill";
import { useChatHost } from "../../chat-host";
import { useTimelineRowContext } from "../context";
import { CodeBlock } from "./CodeBlock";
import { extractFenceLanguage } from "./highlight-core";
import { createIncrementalMarkdownPlugin } from "./incremental";
import { resolveMarkdownImageSource } from "./local-image";
import { MarkdownMath } from "./MarkdownMath";
import { mathKind, mightContainMath, remarkChatMath } from "./math";
import { copyMathSelection } from "./math-clipboard";
import { MermaidBlock } from "./MermaidBlock";
import { isMermaidFence } from "./mermaid-engine";

/**
 * Assistant markdown (spec §7.3).
 *
 * `react-markdown` + `remark-gfm`, **never an HTML string**: provider text is
 * untrusted by construction, and `dangerouslySetInnerHTML` on it is stored XSS
 * in a single-user box whose sessions run shells. `react-markdown` also refuses
 * raw HTML by default, which is the behaviour we want and the reason no
 * `rehype-raw` appears anywhere near this file. Math (`math.ts`) arrives as
 * `code.language-math` elements and is typeset by `MarkdownMath`, which loads
 * KaTeX only once a message has a formula.
 *
 * Three rules, all of them T3's:
 *
 *  1. **The component map is a module constant and everything variable travels
 *     on a context.** `react-markdown` rebuilds its processor whenever the
 *     `components` or `remarkPlugins` identity changes, so a map rebuilt per
 *     render would re-derive the pipeline on every streamed token.
 *     *T3: `ChatMarkdown.tsx:2658-2727, 3345, 3366`.*
 *  2. **The incremental parser is armed narrowly**: only while streaming, only
 *     when the text already contains a fence, and only with the default plugin
 *     set. Outside those three conditions the cache cannot pay for itself and
 *     its bail-outs are not free. *T3: `ChatMarkdown.tsx:3318-3329`.*
 *  3. **Every message is `memo`ised on its text**, because the timeline
 *     re-renders on every frame of a stream and only one message changed.
 *
 * Type note: `mdast` and `unified` are transitive dependencies of
 * `react-markdown`, so their type packages are not resolvable from this
 * workspace package. The incremental plugin is typed structurally and cast to
 * `typeof remarkGfm` — the one shape in scope known to be a valid `Pluggable`.
 */

export interface ChatMarkdownProps {
  text: string;
  /** Arms the incremental parser and the per-block streaming fade. */
  streaming?: boolean;
  /**
   * Opens a workspace-relative link in an editor tab instead of navigating.
   * `null`: nothing can open one here (the embed), so such a link is its
   * plain text; absent: it navigates, as any link.
   */
  onOpenFile?: ((path: string) => void) | null | undefined;
  /**
   * Remote (`http(s):`) images: `"load"` (the default) shows them at once; `"click"` holds each back
   * behind a "Load image" button, so text saved from elsewhere cannot fire a tracking pixel on open.
   */
  remoteImages?: "load" | "click";
  className?: string;
}

// ---------------------------------------------------------------------------
// The context every component reads, so the component map can be a constant
// ---------------------------------------------------------------------------

interface MarkdownConfig {
  mode: "light" | "dark";
  streaming: boolean;
  onOpenFile: ((path: string) => void) | null | undefined;
  remoteImages: "load" | "click";
}

const DEFAULT_CONFIG: MarkdownConfig = { mode: "dark", streaming: false, onOpenFile: undefined, remoteImages: "load" };

const MarkdownConfigCtx = React.createContext<MarkdownConfig>(DEFAULT_CONFIG);

/**
 * A block's own spacing. What depends on its neighbours — the first and last
 * of a message, a heading over its section, a label line over its list, the
 * insides of a list item — is `.ac-prose`'s (`styles/agent-chat.css`).
 */
const BLOCK_SPACING = "my-3";

/** An agent's thinking: the same markdown a step back from its reply. Pass as `className`. */
export const REASONING_PROSE = "text-ui leading-[1.6] text-neutral-400";

/** A link target that may resolve to an editor tab rather than a navigation. */
function looksLikeWorkspacePath(href: string): boolean {
  if (href.length === 0) return false;
  if (/^[a-z][a-z0-9+.-]*:/i.test(href)) return false;
  if (href.startsWith("#")) return false;
  return true;
}

function nodeToText(children: React.ReactNode): string {
  if (typeof children === "string") return children;
  if (typeof children === "number") return String(children);
  if (Array.isArray(children)) return children.map((child) => nodeToText(child)).join("");
  if (React.isValidElement(children)) {
    const props = children.props as { children?: React.ReactNode };
    return nodeToText(props.children);
  }
  return "";
}

function MarkdownCode({
  className,
  children
}: {
  className?: string | undefined;
  children?: React.ReactNode;
}): React.ReactElement {
  const { mode, streaming } = React.useContext(MarkdownConfigCtx);
  const text = nodeToText(children);
  const math = mathKind(className);
  if (math) return <MarkdownMath tex={text} display={math === "display"} />;
  const language = extractFenceLanguage(className);
  // `react-markdown` marks a fenced block with `language-*`; a fence with no
  // info string arrives with no class but always with a trailing newline.
  const fenced = language.length > 0 || text.includes("\n");
  if (!fenced) {
    return (
      <code
        className={cn(
          // A wash and no outline, a step under the sentence's own size (em, so
          // it follows a heading or a table cell): it marks the word, no more.
          "rounded-[0.3em] bg-neutral-800/80 px-[0.35em] py-[0.12em] font-mono text-[0.86em] leading-none text-neutral-100",
          // A long path that wraps keeps its chip on every line it spans.
          "[-webkit-box-decoration-break:clone] [box-decoration-break:clone]"
        )}
      >
        {children}
      </code>
    );
  }
  const code = text.replace(/\n$/, "");
  if (isMermaidFence(language)) return <MermaidBlock code={code} streaming={streaming} mode={mode} />;
  return <CodeBlock code={code} info={language} streaming={streaming} mode={mode} />;
}

/**
 * `react-markdown`'s URL filter, which keeps relative URLs and http(s),
 * mailto, irc(s) and xmpp — plus exactly one more: a link to a knowledge
 * entry (`orquester-knowledge:entry/<id>`, the Knowledge Graph's citation),
 * which renders as a chip and never navigates. Nothing else of that scheme,
 * and nothing as an image source.
 */
export const chatUrlTransform: UrlTransform = (url, key) =>
  (key === "href" && parseKnowledgeCitationHref(url)) || (key === "src" && isChatImageSourceText(url))
    ? url
    : defaultUrlTransform(url);

/**
 * An image source naming a chat image (`attachment:<id>`, `recent:N`, design
 * 2026-11-10 §9.2), exactly as written: never a URL — `resolveMarkdownImageSource`
 * reads it, and only a well-formed attachment id ever loads anything.
 */
function isChatImageSourceText(url: string): boolean {
  const source = parseChatImageSource(url);
  return (
    source !== null &&
    url === (source.kind === "attachment" ? `attachment:${source.attachmentId}` : `recent:${source.n}`)
  );
}

function MarkdownLink({
  href,
  children
}: {
  href?: string | undefined;
  children?: React.ReactNode;
}): React.ReactElement {
  const { onOpenFile } = React.useContext(MarkdownConfigCtx);
  // The host's citation chip; with none, a citation is its link's plain text.
  const { KnowledgeCitation } = useChatHost();
  const target = href ?? "";
  const citation = parseKnowledgeCitationHref(target);
  return (
    <InsideLinkCtx.Provider value={true}>
      {citation ? (
        KnowledgeCitation ? (
          <KnowledgeCitation entryId={citation.id}>{children}</KnowledgeCitation>
        ) : (
          <span data-knowledge-citation-text={citation.id}>{children}</span>
        )
      ) : (
        <MarkdownAnchor target={target} onOpenFile={onOpenFile}>{children}</MarkdownAnchor>
      )}
    </InsideLinkCtx.Provider>
  );
}

/**
 * Inside a link's content: an image there is the link's, so it is a plain
 * image — no enlarge button and no actions, which would nest buttons in the
 * link, and one click would both open the lightbox and follow the link.
 */
const InsideLinkCtx = React.createContext(false);

function MarkdownAnchor({
  target,
  onOpenFile,
  children
}: {
  target: string;
  onOpenFile: ((path: string) => void) | null | undefined;
  children?: React.ReactNode;
}): React.ReactElement {
  const forge = React.useMemo(() => parseForgeLink(target), [target]);
  // A GitHub (or GitLab/Bitbucket change request) link is a pill: an autolink shows the short
  // label, a link with the author's own words keeps them. An image-only link (a badge) stays a
  // plain link around its image.
  const text = forge ? nodeToText(children) : "";
  if (forge && text.trim().length > 0) {
    return <ForgeLinkPill link={forge}>{isUrlText(text, target) ? undefined : children}</ForgeLinkPill>;
  }
  // The accent, over a faint underline of it that fills in under the pointer:
  // a link is told apart by more than its colour. In a quote inside the user's
  // bubble restyled by a host (`--orq-user-bubble-fg`), the bubble's colour.
  const linkClass =
    "text-[color:var(--ac-ub-fg,rgb(var(--accent)))] " +
    "[text-decoration:var(--ac-ub-link-decoration,underline_1px_rgb(var(--accent)/0.35))] " +
    "underline-offset-[0.2em] transition-[text-decoration-color] duration-150 can-hover:hover:[text-decoration-color:currentColor] " +
    "rounded-sm focus:outline-none focus-visible:ring-1 focus-visible:ring-accent";
  if (onOpenFile !== undefined && looksLikeWorkspacePath(target)) {
    // With no opener, a workspace path is not a link: there is nowhere to go.
    if (onOpenFile === null) return <span data-workspace-link-text={target}>{children}</span>;
    return (
      <button type="button" onClick={() => onOpenFile(target)} className={cn("inline cursor-pointer text-left", linkClass)}>
        {children}
      </button>
    );
  }
  return (
    <a href={target} target="_blank" rel="noreferrer noopener" className={linkClass}>
      {children}
    </a>
  );
}

const IMAGE_CLASS = "my-3 max-h-80 max-w-full rounded-lg";

function MissingImage({ label }: { label: string }): React.ReactElement {
  return <span className="text-xs text-neutral-500">Image unavailable: {label}</span>;
}

/**
 * A file on the daemon's host, read through the file API (`local-image.ts`),
 * or a stored image of the chat being viewed (`attachment:<id>`, design
 * 2026-11-10 §9.2), read through its attachment route — an id of another
 * chat is not found there, and shows as unavailable. Either enlarges on
 * click, with the chat image's actions.
 */
function ChatMarkdownImage({ item }: { item: ChatImageItem }): React.ReactElement {
  const [open, setOpen] = React.useState(false);
  if (React.useContext(InsideLinkCtx)) return <LinkedChatMarkdownImage item={item} />;
  return (
    <>
      <ChatImageView item={item} layout="inline" onOpen={() => setOpen(true)} />
      {open ? <ChatImageLightbox items={[item]} index={0} onIndexChange={() => {}} onClose={() => setOpen(false)} /> : null}
    </>
  );
}

/** A file or chat image inside a link: the link's own plain image, as it was before images enlarged. */
function LinkedChatMarkdownImage({ item }: { item: ChatImageItem }): React.ReactElement {
  const { url, error } = useChatImageUrl(item);
  if (error) return <MissingImage label={item.alt} />;
  if (!url) return <span className="text-xs text-neutral-500">Loading image…</span>;
  return <img src={url} alt={item.alt} title={item.path} className={IMAGE_CLASS} />;
}

/** A remote image held back until clicked (`remoteImages: "click"`): nothing is requested before. */
function ClickToLoadImage({ src, alt }: { src: string; alt: string }): React.ReactElement {
  const [load, setLoad] = React.useState(false);
  if (load) return <img src={src} alt={alt} className={IMAGE_CLASS} />;
  let host = "";
  try {
    host = new URL(src, "http://invalid").host;
  } catch {
    // Unparseable: the button just says "Load image".
  }
  const label = [alt.trim(), host && host !== "invalid" ? `(${host})` : ""].filter(Boolean).join(" ");
  return (
    <button
      type="button"
      title={src}
      onClick={() => setLoad(true)}
      className="inline-flex h-7 max-w-full items-center gap-1.5 rounded-md bg-neutral-800/80 px-2 align-middle text-xs text-neutral-300 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:h-10 coarse:px-3"
    >
      <ImageIcon size={13} strokeWidth={1.8} aria-hidden className="shrink-0" />
      <span className="truncate">Load image{label ? `: ${label}` : ""}</span>
    </button>
  );
}

function MarkdownImage({ src, alt }: { src?: string | undefined; alt?: string | undefined }): React.ReactElement {
  const { workspaceRoot, sessionId } = useTimelineRowContext();
  const { remoteImages } = React.useContext(MarkdownConfigCtx);
  const source = resolveMarkdownImageSource(src ?? "", workspaceRoot);
  if (source.kind === "local") {
    return (
      <ChatMarkdownImage
        key={source.path}
        item={{ key: source.path, source: { kind: "file", path: source.path }, alt: alt || source.path, path: source.path }}
      />
    );
  }
  if (source.kind === "attachment") {
    // Outside a chat's timeline there is no chat to read it from.
    if (sessionId === undefined) return <MissingImage label={alt || `attachment:${source.attachmentId}`} />;
    return (
      <ChatMarkdownImage
        key={source.attachmentId}
        item={{
          key: source.attachmentId,
          source: { kind: "attachment", sessionId, attachmentId: source.attachmentId },
          alt: alt ?? "",
          ...(alt ? { caption: alt } : {})
        }}
      />
    );
  }
  if (source.kind === "unresolved") return <MissingImage label={alt || source.src} />;
  if (remoteImages === "click") return <ClickToLoadImage key={source.src} src={source.src} alt={alt ?? ""} />;
  return <img src={source.src} alt={alt ?? ""} className={IMAGE_CLASS} />;
}

/** Module constant: its identity never changes, so neither does the processor. */
const COMPONENTS: Components = {
  p: ({ children }) => <p className={BLOCK_SPACING}>{children}</p>,
  // Four steps from the scale: a heading in a chat is structure, not a
  // billboard, so its weight and the room above it say more than its size.
  h1: ({ children }) => <h1 className="text-title">{children}</h1>,
  h2: ({ children }) => <h2 className="text-title">{children}</h2>,
  h3: ({ children }) => <h3 className="text-base">{children}</h3>,
  h4: ({ children }) => <h4 className="text-read">{children}</h4>,
  h5: ({ children }) => <h5 className="text-sm">{children}</h5>,
  h6: ({ children }) => <h6 className="text-sm">{children}</h6>,
  ul: ({ children, className }) => (
    <ul className={cn(BLOCK_SPACING, className?.includes("contains-task-list") ? "list-none" : "list-disc pl-6")}>{children}</ul>
  ),
  // `start`: a list the agent resumes after a code block keeps its count.
  ol: ({ children, start }) => (
    <ol start={start} className={cn(BLOCK_SPACING, "list-decimal pl-6")}>
      {children}
    </ol>
  ),
  li: ({ children, className }) => (
    <li className={cn("pl-0.5 [&+li]:mt-1.5", className?.includes("task-list-item") && "relative list-none pl-6")}>{children}</li>
  ),
  // The one input GFM writes: a task's box, drawn (it is a record, not a control).
  input: ({ checked }) => (
    <span
      role="img"
      aria-label={checked ? "Done" : "Not done"}
      className={cn(
        "absolute left-0 top-[0.3em] flex size-[1.05em] items-center justify-center rounded",
        checked ? "bg-neutral-300 text-neutral-950" : "border border-neutral-600"
      )}
    >
      {checked ? <Check size="0.8em" strokeWidth={3} aria-hidden /> : null}
    </span>
  ),
  blockquote: ({ children }) => (
    <blockquote className={cn(BLOCK_SPACING, "border-l-2 border-neutral-700 pl-4 text-neutral-400")}>{children}</blockquote>
  ),
  hr: () => <hr className="my-7 border-neutral-800" />,
  // `pre` is a pass-through: the fenced block builds its own chrome, and a
  // `<div>` of chrome may not be nested inside a `<pre>`.
  pre: ({ children }) => <>{children}</>,
  code: MarkdownCode,
  a: MarkdownLink,
  img: ({ src, alt }) => <MarkdownImage src={typeof src === "string" ? src : undefined} alt={alt} />,
  // The table scrolls inside its own box. Cells wrap at word boundaries only
  // (`break-words`, not the message's `anywhere`, which would let every column
  // shrink to one character and stack "Dura / tion" in a header); a column too
  // wide for the column scrolls instead. `overscroll-x-contain`: a sideways
  // flick at either edge does not swipe the page.
  table: ({ children }) => (
    <div className="ac-scroll-thin my-4 overflow-x-auto overscroll-x-contain">
      <table className="w-full border-collapse text-ui tabular-nums [overflow-wrap:normal]">{children}</table>
    </div>
  ),
  thead: ({ children }) => <thead className="[&>tr]:border-neutral-700">{children}</thead>,
  // Row separators only, no zebra; the first and last columns start and end on
  // the text's own edges (`.ac-prose`). `style` is the column's alignment.
  tr: ({ children }) => <tr className="border-b border-neutral-800 last:border-b-0 [thead>&]:last:border-b">{children}</tr>,
  th: ({ children, style }) => (
    <th style={style} className="min-w-[6ch] px-3 py-2 text-left align-bottom text-xs font-medium text-neutral-400">
      {children}
    </th>
  ),
  td: ({ children, style }) => (
    <td style={style} className="min-w-[10ch] break-words px-3 py-2 align-top text-neutral-200">
      {children}
    </td>
  )
};

// ---------------------------------------------------------------------------
// The component
// ---------------------------------------------------------------------------

const STATIC_PLUGINS = [remarkGfm];
const MATH_PLUGINS = [remarkGfm, remarkChatMath as unknown as typeof remarkGfm];

/**
 * Arms the incremental parser: streaming, and the text already contains a
 * fence. Below that there is nothing expensive to skip, and the cache's
 * bail-out checks are not free. *T3: `ChatMarkdown.tsx:3318-3329`.*
 */
function shouldArmIncrementalParser(text: string, streaming: boolean): boolean {
  return streaming && (text.includes("```") || text.includes("~~~"));
}

export const ChatMarkdown = React.memo(function ChatMarkdown({
  text,
  streaming = false,
  onOpenFile,
  remoteImages = "load",
  className
}: ChatMarkdownProps): React.ReactElement {
  const { mode } = useChatHost().useAppearance();

  // One cache per renderer instance, as the port requires: it must survive the
  // whole streamed message, so it is a ref rather than a memo.
  const incrementalPlugin = React.useRef<typeof remarkGfm | null>(null);
  incrementalPlugin.current ??= createIncrementalMarkdownPlugin() as unknown as typeof remarkGfm;

  const armed = shouldArmIncrementalParser(text, streaming);
  // Math is armed per message by a delimiter (`mightContainMath`), so the
  // common message pays nothing for it; the arrays are memoised so a stream's
  // tokens keep the processor unless one of the two switches flips.
  const math = mightContainMath(text);
  const plugins = React.useMemo(() => {
    const base = math ? MATH_PLUGINS : STATIC_PLUGINS;
    return armed ? [...base, incrementalPlugin.current as typeof remarkGfm] : base;
  }, [armed, math]);

  const config = React.useMemo<MarkdownConfig>(
    () => ({ mode, streaming, onOpenFile, remoteImages }),
    [mode, streaming, onOpenFile, remoteImages]
  );

  return (
    <MarkdownConfigCtx.Provider value={config}>
      <div
        className={cn(
          "ac-prose ac-stream min-w-0 text-read text-neutral-200 [overflow-wrap:anywhere]",
          className
        )}
        {...(streaming ? { "data-streaming": "true" } : {})}
        onCopy={math ? copyMathSelection : undefined}
      >
        <Markdown remarkPlugins={plugins} components={COMPONENTS} urlTransform={chatUrlTransform}>
          {text}
        </Markdown>
      </div>
    </MarkdownConfigCtx.Provider>
  );
});

// ---------------------------------------------------------------------------
// Inline markdown, for text that lives inside a control
// ---------------------------------------------------------------------------

/**
 * Emphasis, code, math and links only; everything else is unwrapped to its text. A
 * question option's description sits inside the option's `<button>`, where a
 * block (`<div>`, `<p>`, `<pre>`) or a second interactive element is invalid
 * markup — and a link that navigated would swallow the click that picks the
 * option — so a link reads as one and nothing more.
 */
const INLINE_ELEMENTS = ["p", "strong", "em", "del", "code", "a", "br"];

const INLINE_COMPONENTS: Components = {
  // A `<span>`, not a `<p>`: phrasing content only inside a button.
  p: ({ children }) => <span className="block [&:not(:first-child)]:mt-1">{children}</span>,
  code: ({ className, children }) => {
    const math = mathKind(className);
    if (math) return <MarkdownMath tex={nodeToText(children)} display={math === "display"} focusable={false} />;
    return (
      <code className="rounded-[0.3em] bg-neutral-800/80 px-[0.35em] py-[0.12em] font-mono text-[0.9em] text-neutral-200">
        {children}
      </code>
    );
  },
  a: ({ children }) => <span className="text-accent">{children}</span>
};

export interface ChatInlineMarkdownProps {
  text: string;
  className?: string;
}

/** {@link ChatMarkdown}'s inline subset, as phrasing content (see `INLINE_ELEMENTS`). */
export const ChatInlineMarkdown = React.memo(function ChatInlineMarkdown({
  text,
  className
}: ChatInlineMarkdownProps): React.ReactElement {
  return (
    <span className={cn("min-w-0 [overflow-wrap:anywhere]", className)}>
      <Markdown
        remarkPlugins={mightContainMath(text) ? MATH_PLUGINS : STATIC_PLUGINS}
        allowedElements={INLINE_ELEMENTS}
        unwrapDisallowed
        components={INLINE_COMPONENTS}
      >
        {text}
      </Markdown>
    </span>
  );
});

export default ChatMarkdown;
