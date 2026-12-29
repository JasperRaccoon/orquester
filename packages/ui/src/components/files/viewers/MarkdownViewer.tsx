import React, { useEffect, useState } from "react";
import { useAppStore } from "../../../store/app";
import { markdownPage } from "./markdown-page";
import { PreviewSourceViewer, usePreviewSource } from "./PreviewSourceViewer";
import type { TextViewerProps } from "./text-viewer";

/**
 * Markdown viewer with a Preview | Source toggle: the preview renders the markdown (GFM) into a
 * themed HTML document, in which embedded raw HTML is inert.
 */
export const MarkdownViewer: React.FC<TextViewerProps> = (props) => {
  const source = usePreviewSource(props);
  const { name, previewing } = source;
  const { content } = source.file;
  const resolvedMode = useAppStore((s) => s.resolvedMode);
  const colorScheme = useAppStore((s) => s.colorScheme);

  const [blobUrl, setBlobUrl] = useState<string | null>(null);
  useEffect(() => {
    if (!previewing) return undefined;
    let url: string | null = null;
    let active = true;
    void markdownPage(content, name, resolvedMode, document.documentElement).then((html) => {
      if (!active) return;
      url = URL.createObjectURL(new Blob([html], { type: "text/html" }));
      setBlobUrl(url);
    });
    return () => {
      active = false;
      setBlobUrl(null);
      if (url) URL.revokeObjectURL(url);
    };
  }, [previewing, content, name, resolvedMode, colorScheme]);

  return (
    <PreviewSourceViewer
      source={source}
      blobUrl={blobUrl}
      frameClassName="bg-neutral-950 animate-fade-in motion-reduce:animate-none"
    />
  );
};
