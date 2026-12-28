/**
 * A run view reports what it shows: the run on screen
 * gets no toast when it finishes, and a finished run the user actually looks
 * at has its toast and Attention entry cleared. "On screen" means the tab is
 * in Runs mode (only then is a run view mounted), the tab is shown, and the
 * document is visible — never a hidden tab, and never a live run glanced at
 * once: a live run is judged when it finishes.
 */

import { useEffect, useState } from "react";

import { useDocumentVisible } from "../../../hooks/use-document-visible";
import { markWorkflowRunViewed, setRunOnScreen } from "../../../lib/workflows/notifications";

export function useRunOnScreen(runId: string | null, shown: boolean, finished: boolean): void {
  const [owner] = useState(() => ({}));
  const visible = useDocumentVisible();
  useEffect(() => {
    setRunOnScreen(owner, shown && runId ? runId : null);
    return () => setRunOnScreen(owner, null);
  }, [owner, runId, shown]);
  useEffect(() => {
    if (runId && shown && visible && finished) markWorkflowRunViewed(runId, { finished: true });
  }, [runId, shown, visible, finished]);
}
