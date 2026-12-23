import React, { useEffect, useRef, useState } from "react";
import * as pdfjs from "pdfjs-dist";
// Vite bundles the worker for both apps/web and apps/desktop (both build the
// renderer with Vite and consume @orquester/ui as source).
import PdfWorker from "pdfjs-dist/build/pdf.worker.min.mjs?worker";
import { ViewerMessage } from "../FileHeader";

pdfjs.GlobalWorkerOptions.workerPort = new PdfWorker();

/** At 1.3 a page reads well at one device pixel each; a dense screen draws up to twice that. */
const BASE_SCALE = 1.3;
/**
 * Canvas pixels the whole document may hold at more than one per CSS pixel
 * (4 bytes each, so about 128 MB): every page stays drawn, and a phone drops
 * the tab that asks for more. A long document is drawn less sharp instead.
 */
const MAX_DENSE_PIXELS = 32_000_000;

export const PdfViewer: React.FC<{
  path: string;
  fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer>;
}> = ({ path, fetchBytes }) => {
  const containerRef = useRef<HTMLDivElement>(null);
  const [state, setState] = useState<"loading" | "ready" | "error">("loading");
  const [pages, setPages] = useState(0);

  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();
    if (containerRef.current) containerRef.current.replaceChildren();
    setState("loading");
    setPages(0);

    fetchBytes(path, controller.signal)
      .then(async (bytes) => {
        // pdf.js may detach the buffer; pass a copy so it can't disturb callers.
        const doc = await pdfjs.getDocument({ data: new Uint8Array(bytes.slice(0)) }).promise;
        if (cancelled) {
          void doc.destroy();
          return;
        }
        setPages(doc.numPages);
        const first = (await doc.getPage(1)).getViewport({ scale: BASE_SCALE });
        const affordable = Math.sqrt(MAX_DENSE_PIXELS / (first.width * first.height * doc.numPages));
        const density = Math.max(1, Math.min(2, window.devicePixelRatio || 1, affordable));
        for (let n = 1; n <= doc.numPages; n++) {
          const page = await doc.getPage(n);
          if (cancelled) break;
          const viewport = page.getViewport({ scale: BASE_SCALE * density });
          const canvas = document.createElement("canvas");
          canvas.width = viewport.width;
          canvas.height = viewport.height;
          canvas.style.width = `${Math.round(viewport.width / density)}px`;
          canvas.className = "mx-auto mb-4 block h-auto max-w-full rounded-sm bg-white shadow-md animate-fade-in motion-reduce:animate-none";
          canvas.setAttribute("role", "img");
          canvas.setAttribute("aria-label", `Page ${n} of ${doc.numPages}`);
          const ctx = canvas.getContext("2d");
          if (ctx && containerRef.current) {
            containerRef.current.appendChild(canvas);
            await page.render({ canvasContext: ctx, viewport }).promise;
          }
        }
        if (!cancelled) setState("ready");
        void doc.destroy();
      })
      .catch(() => {
        if (!cancelled && !controller.signal.aborted) setState("error");
      });

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [fetchBytes, path]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="relative min-h-0 flex-1 overflow-auto bg-neutral-900/60 p-3 sm:p-6">
        {state === "loading" && pages === 0 && <ViewerMessage>Opening PDF…</ViewerMessage>}
        {state === "error" && <ViewerMessage tone="error">Could not show this PDF. Download it to open it in another app.</ViewerMessage>}
        <div ref={containerRef} />
      </div>
      {pages > 0 && state !== "error" && (
        <p className="flex h-8 shrink-0 items-center gap-3 border-t border-neutral-800/80 px-4 text-micro tabular-nums text-neutral-400">
          {pages} {pages === 1 ? "page" : "pages"}
          {state === "loading" && <span role="status">Drawing the rest…</span>}
        </p>
      )}
    </div>
  );
};
