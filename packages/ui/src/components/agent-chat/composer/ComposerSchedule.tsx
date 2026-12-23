import React from "react";

import { useMediaQuery } from "../../../hooks/use-media-query";
import { cn } from "../../../lib/cn";
import { nextClockTime, parseDelay, sendsAtText } from "../../../lib/agent-chat/scheduled-prompts.logic";
import { Button } from "../../ui/button";
import { Input } from "../../ui/input";
import { Segmented } from "../../ui/segmented";

export interface ComposerSchedule {
  /** Non-null: the draft cannot be scheduled now, and this says why. */
  disabledReason: string | null;
  /** Schedule the draft at `sendAt`; resolves true once the daemon holds it (the draft is cleared then). */
  onSchedule: (sendAt: Date) => Promise<boolean>;
}

const QUICK_PICKS = ["5m", "30m", "1h", "2h", "4h", "8h"] as const;

/**
 * "Send later", a page of the "+" menu: a delay ("in 1h 24m", with quick picks) or a clock time
 * ("at 4:30"). It always says when the prompt will go out, and schedules the whole draft with the
 * daemon, which sends it at that time whether or not any window is open.
 */
export function SchedulePanel({
  onSchedule,
  close
}: Pick<ComposerSchedule, "onSchedule"> & { close: () => void }): React.ReactElement {
  // With a mouse the field takes focus so a delay can be typed at once. On a
  // touch screen that would raise the keyboard over the quick picks the user
  // most likely came for, so the field waits for a tap.
  const autoFocus = useMediaQuery("(pointer: fine)");
  const [mode, setMode] = React.useState<"in" | "at">("in");
  const [delayText, setDelayText] = React.useState("1h");
  const [clockText, setClockText] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  // Redrawn each minute, so the "Sends at … (in …)" line stays true while the panel is open.
  const [now, setNow] = React.useState(() => new Date());
  React.useEffect(() => {
    const id = setInterval(() => setNow(new Date()), 30_000);
    return () => clearInterval(id);
  }, []);

  const sendAt = React.useMemo((): Date | null => {
    if (mode === "at") return nextClockTime(clockText, now);
    const delay = parseDelay(delayText);
    return delay === null ? null : new Date(now.getTime() + delay);
  }, [clockText, delayText, mode, now]);

  const submit = async (): Promise<void> => {
    if (busy) return;
    // Measured from the click, not from the panel's last redraw.
    const at = mode === "at" ? nextClockTime(clockText, new Date()) : (() => {
      const delay = parseDelay(delayText);
      return delay === null ? null : new Date(Date.now() + delay);
    })();
    if (!at) return;
    setBusy(true);
    try {
      if (await onSchedule(at)) close();
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      className="flex flex-col gap-2.5 p-2"
      onSubmit={(event) => {
        event.preventDefault();
        event.stopPropagation();
        void submit();
      }}
    >
      <Segmented
        label="Schedule by"
        fill
        value={mode}
        onChange={setMode}
        options={[
          { value: "in", label: "Send in" },
          { value: "at", label: "Send at" }
        ]}
      />

      {mode === "in" ? (
        <>
          <Input
            aria-label="Send in"
            autoFocus={autoFocus}
            inputMode="text"
            enterKeyHint="done"
            value={delayText}
            onChange={(event) => setDelayText(event.target.value)}
            placeholder="1h 24m"
            // 16px text wherever a finger types: iOS Safari zooms into anything smaller.
            className="coarse:text-base"
          />
          <div className="grid grid-cols-6 gap-1">
            {QUICK_PICKS.map((pick) => {
              const chosen = delayText.trim() === pick;
              return (
                <button
                  key={pick}
                  type="button"
                  aria-pressed={chosen}
                  onClick={() => setDelayText(pick)}
                  className={cn(
                    "ac-press h-7 rounded-md text-xs tabular-nums coarse:h-10 coarse:text-ui",
                    "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                    chosen
                      ? "bg-accent-solid/15 font-medium text-accent"
                      : "bg-neutral-800/60 text-neutral-300 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100"
                  )}
                >
                  {pick}
                </button>
              );
            })}
          </div>
        </>
      ) : (
        <Input
          aria-label="Send at"
          type="time"
          autoFocus={autoFocus}
          value={clockText}
          onChange={(event) => setClockText(event.target.value)}
          className="coarse:text-base [color-scheme:dark] [[data-mode=light]_&]:[color-scheme:light]"
        />
      )}

      <p className="text-xs tabular-nums text-neutral-400" aria-live="polite">
        {sendAt ? sendsAtText(sendAt, now) : mode === "in" ? "Type a delay, like 45m or 1h 24m." : "Pick a time."}
      </p>

      <Button type="submit" disabled={!sendAt || busy}>
        {busy ? "Scheduling…" : "Schedule"}
      </Button>
    </form>
  );
}
