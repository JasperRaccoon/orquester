import React from "react";
import { Check, ChevronRight, Copy, RotateCw } from "lucide-react";
import { copyText } from "../lib/clipboard";
import { resetLocalData } from "../lib/reset-local-data";
import { Mascot } from "./ui/mascot";

interface ErrorBoundaryState {
  error: Error | null;
  copied: boolean;
}

// Self-contained on purpose: this renders when the tree around it is broken,
// so it leans on nothing beyond plain markup, an icon set, the mascot (a bare
// drawing), the clipboard and the browser's storage.
const BUTTON =
  "inline-flex h-8 items-center justify-center gap-2 rounded-md px-3 text-ui font-medium transition-colors duration-150 " +
  "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent focus-visible:ring-offset-2 focus-visible:ring-offset-neutral-950 " +
  "coarse:h-11 motion-reduce:transition-none";

/**
 * Root-level render-crash guard. Without it, one throwing component unmounts
 * the entire React tree and the app dies to a blank page with the only clue
 * buried in the console (a stale-localStorage crash shipped exactly that way).
 * Instead: show the actual error and offer a recovery path — clearing local
 * data fixes the "poisoned persisted state" class outright, and keeps what the
 * user wrote and has not sent.
 */
export class ErrorBoundary extends React.Component<React.PropsWithChildren, ErrorBoundaryState> {
  state: ErrorBoundaryState = { error: null, copied: false };

  private copiedTimer: ReturnType<typeof setTimeout> | undefined;

  static getDerivedStateFromError(error: Error): Partial<ErrorBoundaryState> {
    return { error, copied: false };
  }

  componentWillUnmount(): void {
    clearTimeout(this.copiedTimer);
  }

  private resetAndReload = (): void => {
    resetLocalData();
    window.location.reload();
  };

  private copyDetails = async (): Promise<void> => {
    const { message, stack } = describe(this.state.error);
    const text = stack && stack.includes(message) ? stack : [message, stack].filter(Boolean).join("\n");
    if (!(await copyText(text))) return;
    this.setState({ copied: true });
    clearTimeout(this.copiedTimer);
    this.copiedTimer = setTimeout(() => this.setState({ copied: false }), 1600);
  };

  render(): React.ReactNode {
    if (!this.state.error) {
      return this.props.children;
    }
    const { message, stack } = describe(this.state.error);
    const copied = this.state.copied;
    return (
      // The page scrolls as a whole, so a long error or a short landscape
      // phone never pushes the recovery buttons out of reach.
      <div
        role="alert"
        className="h-dvh w-full overflow-y-auto overscroll-contain bg-neutral-950 text-neutral-200"
      >
        <div
          className={
            "mx-auto flex min-h-full w-full max-w-xl flex-col items-center justify-center gap-4 " +
            "px-[max(1rem,env(safe-area-inset-left),env(safe-area-inset-right))] " +
            "pb-[max(2rem,env(safe-area-inset-bottom))] pt-[max(2rem,env(safe-area-inset-top))] " +
            "sm:px-[max(2rem,env(safe-area-inset-left),env(safe-area-inset-right))] " +
            "short:gap-3 short:pb-[max(1rem,env(safe-area-inset-bottom))] short:pt-[max(1rem,env(safe-area-inset-top))]"
          }
        >
          <div className="mb-1 short:hidden">
            <Mascot mood="alert" size={80} />
          </div>
          <div className="space-y-1.5 text-center">
            <h1 className="text-title font-semibold text-neutral-50">Something broke</h1>
            <p className="text-ui text-neutral-400">
              Your sessions and files are safe on the server. Reloading usually fixes this.
            </p>
          </div>

          <div className="relative w-full min-w-0">
            <pre
              className={
                "max-h-[40dvh] min-h-11 w-full select-text overflow-auto whitespace-pre-wrap rounded-lg " +
                "bg-neutral-900 p-3 pr-11 font-mono coarse:min-h-[3.25rem] coarse:pr-12 text-xs leading-5 text-neutral-200 [overflow-wrap:anywhere] short:max-h-[30dvh]"
              }
            >
              {message}
            </pre>
            <button
              type="button"
              onClick={() => void this.copyDetails()}
              aria-label={copied ? "Error copied" : "Copy error details"}
              title={copied ? "Copied" : "Copy error details"}
              className={
                "absolute right-1.5 top-1.5 flex h-8 w-8 items-center justify-center rounded-md text-neutral-400 " +
                "transition-colors duration-150 hover:bg-neutral-800 hover:text-neutral-100 focus:outline-none " +
                "focus-visible:ring-2 focus-visible:ring-accent coarse:h-10 coarse:w-10 motion-reduce:transition-none"
              }
            >
              {copied ? <Check size={15} className="text-ok" /> : <Copy size={15} />}
            </button>
          </div>

          {stack && (
            <details className="group -mt-2 w-full min-w-0 text-xs text-neutral-400">
              <summary className="flex cursor-pointer list-none items-center gap-1.5 [&::-webkit-details-marker]:hidden select-none rounded px-1 py-1 hover:text-neutral-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:py-2.5">
                <ChevronRight
                  size={13}
                  aria-hidden
                  className="transition-transform duration-150 group-open:rotate-90 motion-reduce:transition-none"
                />
                Stack trace
              </summary>
              <pre className="mt-2 max-h-[30dvh] select-text overflow-auto whitespace-pre rounded-lg bg-neutral-900 p-3 font-mono text-micro leading-relaxed text-neutral-400">
                {stack}
              </pre>
            </details>
          )}

          <div className="flex w-full flex-col gap-2 sm:w-auto sm:flex-row sm:justify-center">
            <button
              type="button"
              autoFocus
              onClick={() => window.location.reload()}
              className={`${BUTTON} bg-accent-solid text-accent-ink hover:bg-accent-solid-hover`}
            >
              <RotateCw size={14} aria-hidden />
              Reload
            </button>
            <button
              type="button"
              onClick={this.resetAndReload}
              className={`${BUTTON} border border-neutral-700 text-neutral-200 hover:border-neutral-600 hover:bg-neutral-800`}
            >
              Reset local data &amp; reload
            </button>
          </div>
          <p className="max-w-md text-balance text-center text-xs text-neutral-500">
            If it keeps happening, reset: this browser forgets its layout, preferences and sign-in. Drafts and queued messages are kept.
          </p>
        </div>
      </div>
    );
  }
}

/** What was thrown, as text: a render can throw anything, not only an `Error`. */
function describe(error: unknown): { message: string; stack: string | undefined } {
  if (error instanceof Error) {
    return { message: error.message || String(error), stack: error.stack || undefined };
  }
  return { message: String(error), stack: undefined };
}
