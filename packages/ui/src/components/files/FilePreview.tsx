import React, { useCallback, useState } from "react";
import { Download, FileCode, PenTool, Save } from "lucide-react";
import { EXCALIDRAW_PLUGIN_ID } from "@orquester/api";
import { Button, IconButton } from "../ui";
import { Editor } from "./Editor";
import { DirtyDot, FileHeader, HeaderNote, SaveErrorNote, ViewerMessage } from "./FileHeader";
import { ImageViewer } from "./viewers/ImageViewer";
import { BinaryCard } from "./viewers/BinaryCard";
import { MediaViewer } from "./viewers/MediaViewer";
import { ArchiveViewer } from "./viewers/ArchiveViewer";
import { ParquetViewer } from "./viewers/ParquetViewer";
import { HtmlViewer } from "./viewers/HtmlViewer";
import { MarkdownViewer } from "./viewers/MarkdownViewer";
import { useApi } from "../../context/orquester-context";
import { useFileText } from "../../hooks";
import { detectFileKind, PREVIEW_CAP_BY_KIND, DOWNLOAD_MAX_BYTES } from "../../lib/file-kind";
import { downloadPath } from "../../lib/download";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { isWhiteboardFile } from "../../lib/whiteboard";
import { useAppStore } from "../../store/app";
import { LazyBoundary, lazyNamed } from "../ui/lazy";

// pdf.js loads with the first PDF opened.
const PdfViewer = lazyNamed(() => import("./viewers/PdfViewer"), "PdfViewer");

const baseName = (p: string) => p.slice(p.lastIndexOf("/") + 1);

/**
 * File viewer dispatcher: classifies the selected file and mounts the right
 * viewer. Text stays in CodeMirror (editable + saveable); binary kinds render
 * from raw bytes (or a download card when over their size cap).
 */
export const FilePreview: React.FC<{
  path: string | null;
  size: number;
  onBack: () => void;
  /** 1-based line to jump to (text files only), e.g. from a search-result click. */
  jumpToLine?: number;
  /** 0-based char offset within the jump line to select the match from. */
  jumpToColumn?: number;
  /** Length (chars) of the match to select. */
  jumpLength?: number;
  /** Bumped on every search-result open so re-clicking the same line re-jumps. */
  jumpNonce?: number;
  /** boxes: false when the project's box has no archive-listing tool. */
  archivePreview?: boolean;
}> = ({ path, size, onBack, jumpToLine, jumpToColumn, jumpLength, jumpNonce, archivePreview = true }) => {
  const api = useApi();
  const fetchBytes = useCallback((p: string, signal?: AbortSignal) => api.readFileBytes(p, signal), [api]);
  const whiteboardsOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, EXCALIDRAW_PLUGIN_ID));

  if (!path) {
    return (
      <div className="flex flex-1 items-center justify-center px-6 text-center text-sm text-neutral-600">
        Select a file to view its contents
      </div>
    );
  }

  const name = baseName(path);
  const { kind, mime } = detectFileKind(name);

  // An Excalidraw drawing, while the whiteboard plugin is on: offered in a whiteboard tab.
  if (whiteboardsOn && isWhiteboardFile(name)) {
    return (
      <WhiteboardFilePreview
        key={path}
        path={path}
        name={name}
        text={<TextPreview path={path} mime={mime} size={size} onBack={onBack} jumpToLine={jumpToLine} jumpToColumn={jumpToColumn} jumpLength={jumpLength} jumpNonce={jumpNonce} />}
        onBack={onBack}
      />
    );
  }

  // Text keeps its own header (Save button + dirty dot) — delegate wholesale.
  if (kind === "text") {
    return <TextPreview path={path} mime={mime} size={size} onBack={onBack} jumpToLine={jumpToLine} jumpToColumn={jumpToColumn} jumpLength={jumpLength} jumpNonce={jumpNonce} />;
  }

  // HTML renders in a sandboxed iframe with a Preview | Source toggle (text route).
  if (kind === "html") {
    return <HtmlViewer path={path} onBack={onBack} />;
  }

  // Markdown gets the same Preview | Source toggle, rendered via marked (text
  // route); search jumps pass through so a hit still lands on its source line.
  if (kind === "markdown") {
    return <MarkdownViewer path={path} onBack={onBack} jumpToLine={jumpToLine} jumpToColumn={jumpToColumn} jumpLength={jumpLength} jumpNonce={jumpNonce} />;
  }

  // Parquet is windowed from the daemon (no byte fetch) — size caps don't apply.
  if (kind === "parquet") {
    return (
      <>
        <PreviewHeader path={path} name={name} onBack={onBack} />
        <div className="min-h-0 flex-1 overflow-hidden">
          <ParquetViewer path={path} name={name} size={size} mime={mime} fetchBytes={fetchBytes} />
        </div>
      </>
    );
  }

  const isMedia = kind === "audio" || kind === "video";
  // Over HTTP, audio and video play straight from the download URL: the player
  // fetches byte ranges as it plays and seeks, so no size cap applies. The
  // desktop socket has no such URL and keeps the in-memory path below.
  const streamUrl = isMedia ? api.buildDownloadUrl(path) : null;
  const overCeiling = !streamUrl && size > DOWNLOAD_MAX_BYTES;
  const overPreview = !streamUrl && size > PREVIEW_CAP_BY_KIND[kind];

  let body: React.ReactNode;
  if (isMedia && streamUrl) {
    body = <MediaViewer kind={kind} src={streamUrl} />;
  } else if (overCeiling) {
    body = (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable={false} title="Too large to preview" fetchBytes={fetchBytes} />
    );
  } else if (overPreview) {
    body = (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable title="Too large to preview" fetchBytes={fetchBytes} />
    );
  } else if (kind === "image") {
    body = <ImageViewer path={path} mime={mime} fetchBytes={fetchBytes} />;
  } else if (isMedia) {
    body = <MediaViewer kind={kind} buffered={{ path, mime, fetchBytes }} />;
  } else if (kind === "archive") {
    body = (
      <ArchiveViewer path={path} name={name} size={size} mime={mime} fetchBytes={fetchBytes} previewable={archivePreview} />
    );
  } else if (kind === "pdf") {
    body = (
      <LazyBoundary>
        <PdfViewer path={path} fetchBytes={fetchBytes} />
      </LazyBoundary>
    );
  } else {
    body = (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable title="Preview" fetchBytes={fetchBytes} />
    );
  }

  return (
    <>
      <PreviewHeader path={path} name={name} onBack={onBack} />
      <div className="min-h-0 flex-1 overflow-hidden">{body}</div>
    </>
  );
};

/** An `.excalidraw` file: open it in a whiteboard tab, or edit its JSON as text (`text`). */
const WhiteboardFilePreview: React.FC<{ path: string; name: string; text: React.ReactNode; onBack: () => void }> = ({
  path,
  name,
  text,
  onBack
}) => {
  const openWhiteboard = useAppStore((s) => s.openWhiteboard);
  const [asText, setAsText] = useState(false);
  if (asText) return <>{text}</>;
  return (
    <>
      <PreviewHeader path={path} name={name} onBack={onBack} />
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 overflow-y-auto px-6 py-4 text-center text-sm text-neutral-400">
        <PenTool size={22} className="text-neutral-500" aria-hidden />
        <span>An Excalidraw drawing.</span>
        <div className="flex flex-wrap justify-center gap-2">
          <Button size="sm" onClick={() => openWhiteboard(path)}>
            <PenTool size={13} /> Open in Whiteboard
          </Button>
          <Button size="sm" variant="outline" onClick={() => setAsText(true)}>
            <FileCode size={13} /> Edit as text
          </Button>
        </div>
      </div>
    </>
  );
};

/** Shared header for non-text viewers (filename + mobile back + download). */
const PreviewHeader: React.FC<{ path: string; name: string; onBack: () => void }> = ({ path, name, onBack }) => {
  const api = useApi();
  return (
    <FileHeader
      path={path}
      onBack={onBack}
      actions={() => (
        <IconButton label="Download" onClick={() => void downloadPath(api, { path, name, kind: "file" })}>
          <Download size={14} />
        </IconButton>
      )}
    />
  );
};

/** Text files: CodeMirror editor with save — plus a null-byte -> binary card
 *  guard so an unknown-extension binary never renders as mojibake. */
const TextPreview: React.FC<{ path: string; mime: string; size: number; onBack: () => void; jumpToLine?: number; jumpToColumn?: number; jumpLength?: number; jumpNonce?: number }> = ({ path, mime, size, onBack, jumpToLine, jumpToColumn, jumpLength, jumpNonce }) => {
  const api = useApi();
  const fetchBytes = useCallback((p: string, signal?: AbortSignal) => api.readFileBytes(p, signal), [api]);
  const { content, setContent, original, truncated, state, saving, saveError, save } = useFileText(path);

  const name = baseName(path);
  // Same NUL-byte guard the original viewer used to force read-only;
  // written via fromCharCode to keep the source copy-paste-safe (no literal NUL).
  const isBinary = content.includes(String.fromCharCode(0));
  const readOnly = truncated || isBinary;
  const dirty = !readOnly && content !== original;

  return (
    <>
      <FileHeader
        path={path}
        onBack={onBack}
        status={(compact) => (
          <>
            {dirty && <DirtyDot />}
            {dirty && saveError && <SaveErrorNote compact={compact} message={saveError} />}
            {truncated && (
              <HeaderNote compact={compact} short="read-only">
                truncated · read-only
              </HeaderNote>
            )}
          </>
        )}
        actions={(compact) => (
          <>
            <IconButton label="Download" onClick={() => void downloadPath(api, { path, name, kind: "file" })}>
              <Download size={14} />
            </IconButton>
            {!readOnly && state === "idle" && (
              <Button
                size="sm"
                variant="outline"
                disabled={!dirty || saving}
                onClick={() => void save()}
                aria-label={saving ? "Saving…" : "Save"}
                title="Save (Ctrl+S / ⌘S)"
                className="shrink-0"
              >
                <Save size={13} aria-hidden />
                {!compact && (saving ? "Saving…" : "Save")}
              </Button>
            )}
          </>
        )}
      />
      <div className="min-h-0 flex-1 overflow-hidden">
        {state === "loading" && <ViewerMessage>Loading…</ViewerMessage>}
        {state === "error" && <ViewerMessage tone="error">Could not read this file. It may have been moved or deleted.</ViewerMessage>}
        {state === "idle" && isBinary && (
          <BinaryCard path={path} name={name} size={size} mime={mime} downloadable title="Binary file" fetchBytes={fetchBytes} />
        )}
        {state === "idle" && !isBinary && (
          <Editor filename={name} value={content} readOnly={readOnly} jumpToLine={jumpToLine} jumpToColumn={jumpToColumn} jumpLength={jumpLength} jumpNonce={jumpNonce} onChange={setContent} onSave={() => void save()} />
        )}
      </div>
    </>
  );
};
