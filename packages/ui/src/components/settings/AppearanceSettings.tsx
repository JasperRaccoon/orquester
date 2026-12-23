import React from "react";
import { flushSync } from "react-dom";
import { Check, Clock, Minus, Monitor, Moon, Plus, Sun } from "lucide-react";
import { cn } from "../../lib/cn";
import {
  COLOR_SCHEMES,
  THEME_MODES,
  resolveMode,
  type ColorScheme,
  type ResolvedMode,
  type ThemeMode
} from "../../lib/theme";
import {
  TERMINAL_FONT_MAX,
  TERMINAL_FONT_MIN,
  TERMINAL_FONT_STEP,
  defaultTerminalFontSize
} from "../../lib/terminal-font";
import { ActivityPulse, Button, IconButton } from "../ui";
import { useAppStore } from "../../store/app";
import { ChoiceCard, RadioGroup, SettingRow, SettingsPage, SettingsSection } from "./primitives";

const MODE_ICON: Record<ThemeMode, React.ReactNode> = {
  system: <Monitor size={14} />,
  light: <Sun size={14} />,
  dark: <Moon size={14} />,
  dynamic: <Clock size={14} />
};

/** What each mode follows — shown under its name. */
const MODE_HINT: Record<ThemeMode, string> = {
  system: "Follows your device",
  light: "Always light",
  dark: "Always dark",
  dynamic: "Dark from 19:00 to 7:00"
};

/** A line of text at miniature scale. */
const Line: React.FC<{ className?: string }> = ({ className }) => <span className={cn("block h-[3px] rounded-full", className)} />;

/**
 * The app at miniature scale, painted with a theme's own variables: the same
 * `[data-scheme][data-mode]` selectors the real one uses, so it can never drift
 * from the theme it stands for. A running agent, a selected chat, a message and
 * the send button are where a scheme's accent shows.
 */
const Miniature: React.FC<{ scheme: ColorScheme; mode: ResolvedMode; alive?: boolean; className?: string; style?: React.CSSProperties }> = ({
  scheme,
  mode,
  alive = false,
  className,
  style
}) => (
  <span
    aria-hidden
    data-scheme={scheme}
    data-mode={mode}
    className={cn("flex h-full w-full bg-neutral-900", className)}
    style={style}
  >
    <span className="flex w-[10%] flex-col items-center gap-1 pt-2">
      <span className="h-2 w-2 rounded-[3px] bg-accent-solid" />
      <span className="h-1.5 w-1.5 rounded-[2px] bg-neutral-700" />
      <span className="h-1.5 w-1.5 rounded-[2px] bg-neutral-700" />
    </span>
    <span className="flex w-[27%] flex-col gap-1 pr-1.5 pt-2">
      <Line className="mb-0.5 w-1/2 bg-neutral-600" />
      <span className="flex h-3 items-center gap-1 rounded-[3px] bg-neutral-800 px-1">
        <ActivityPulse size={5} active={alive} />
        <Line className="flex-1 bg-neutral-300" />
      </span>
      <span className="flex h-2.5 items-center px-1">
        <Line className="w-4/5 bg-neutral-600" />
      </span>
      <span className="flex h-2.5 items-center px-1">
        <Line className="w-3/5 bg-neutral-600" />
      </span>
    </span>
    <span className="mb-1.5 mr-1.5 mt-1.5 flex flex-1 flex-col rounded-[5px] bg-neutral-950 p-2">
      <span className="flex h-3 w-[55%] items-center self-end rounded-[4px] bg-neutral-800 px-1.5">
        <Line className="w-full bg-neutral-400" />
      </span>
      <span className="mt-1.5 flex flex-col gap-1">
        <Line className="w-[88%] bg-neutral-300" />
        <Line className="w-[70%] bg-neutral-500" />
        <Line className="w-[35%] bg-accent" />
      </span>
      <span className="mt-auto flex h-3.5 items-center justify-between rounded-[4px] border border-neutral-700 pl-1.5 pr-0.5">
        <Line className="w-1/3 bg-neutral-600" />
        <span className="h-2 w-2 rounded-[2.5px] bg-accent-solid" />
      </span>
    </span>
  </span>
);

/** Light and dark in one picture: a slant for "whatever the device says", halves for day and night. */
const DARK_HALF: Partial<Record<ThemeMode, string>> = {
  system: "polygon(62% 0, 100% 0, 100% 100%, 38% 100%)",
  dynamic: "polygon(50% 0, 100% 0, 100% 100%, 50% 100%)"
};

const ModePicture: React.FC<{ scheme: ColorScheme; mode: ThemeMode; alive: boolean }> = ({ scheme, mode, alive }) => {
  const half = DARK_HALF[mode];
  if (!half) return <Miniature scheme={scheme} mode={mode as ResolvedMode} alive={alive} />;
  return (
    <>
      <Miniature scheme={scheme} mode="light" alive={alive} />
      <Miniature scheme={scheme} mode="dark" alive={alive} className="absolute inset-0" style={{ clipPath: half }} />
    </>
  );
};

const PictureCard: React.FC<{
  selected: boolean;
  onSelect: (card: Element) => void;
  picture: React.ReactNode;
  icon?: React.ReactNode;
  label: string;
  hint?: string;
}> = ({ selected, onSelect, picture, icon, label, hint }) => {
  const ref = React.useRef<HTMLSpanElement>(null);
  return (
    <ChoiceCard selected={selected} onSelect={() => ref.current && onSelect(ref.current)} className="flex flex-col justify-start overflow-hidden p-1.5">
      <span ref={ref} className="relative block aspect-[16/10] w-full overflow-hidden rounded-md ring-1 ring-inset ring-neutral-500/20">
        {picture}
      </span>
      <span className="flex items-start gap-2 px-1.5 pb-1 pt-2">
        {icon && (
          <span aria-hidden className={cn("mt-[3px] shrink-0", selected ? "text-accent" : "text-neutral-500")}>
            {icon}
          </span>
        )}
        <span className="min-w-0 flex-1">
          <span className={cn("block text-ui font-medium", selected ? "text-neutral-50" : "text-neutral-200")}>{label}</span>
          {hint && <span className="block text-micro text-neutral-400">{hint}</span>}
        </span>
        {selected && (
          <Check size={14} strokeWidth={2.5} aria-hidden className="mt-[3px] shrink-0 animate-fade-in text-accent motion-reduce:animate-none" />
        )}
      </span>
    </ChoiceCard>
  );
};

const REVEAL_MS = 520;

/**
 * Applies a theme so that it spreads over the app from the card that was
 * picked. Where the browser has no view transitions, or motion is reduced, it
 * simply applies.
 */
function spreadFrom(card: Element, apply: () => void): void {
  const doc = document as unknown as { startViewTransition?: (update: () => void) => { ready: Promise<void> } };
  if (typeof doc.startViewTransition !== "function" || window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
    apply();
    return;
  }
  const box = card.getBoundingClientRect();
  const x = box.left + box.width / 2;
  const y = box.top + box.height / 2;
  const reach = Math.hypot(Math.max(x, window.innerWidth - x), Math.max(y, window.innerHeight - y));
  const { ready } = doc.startViewTransition(() => flushSync(apply));
  ready.then(
    () => {
      const root = document.documentElement;
      const timing = { duration: REVEAL_MS, easing: "cubic-bezier(0.3, 0, 0.1, 1)" };
      // The browser's own cross-fade would blend the two themes: hold both, and uncover the new one.
      const held = { opacity: [1, 1], mixBlendMode: ["normal", "normal"] };
      root.animate(held, { ...timing, pseudoElement: "::view-transition-old(root)" });
      root.animate(
        { ...held, clipPath: [`circle(0px at ${x}px ${y}px)`, `circle(${reach}px at ${x}px ${y}px)`] },
        { ...timing, pseudoElement: "::view-transition-new(root)" }
      );
    },
    // Superseded by the next pick: that one applies.
    () => undefined
  );
}

export const AppearanceSettings: React.FC = () => {
  const scheme = useAppStore((s) => s.colorScheme);
  const themeMode = useAppStore((s) => s.themeMode);
  const resolvedMode = useAppStore((s) => s.resolvedMode);
  const setColorScheme = useAppStore((s) => s.setColorScheme);
  const setThemeMode = useAppStore((s) => s.setThemeMode);
  const setResolvedMode = useAppStore((s) => s.setResolvedMode);

  const pickMode = (mode: ThemeMode, card: Element) => {
    if (mode === themeMode) return;
    const apply = () => {
      setThemeMode(mode);
      setResolvedMode(resolveMode(mode));
    };
    // Only a change of light or dark repaints anything.
    if (resolveMode(mode) === resolvedMode) apply();
    else spreadFrom(card, apply);
  };

  return (
    <SettingsPage title="Appearance" description="Applied at once, and kept on this device.">
      <SettingsSection title="Mode" bare>
        <RadioGroup label="Colour mode" className="grid grid-cols-2 gap-3 sm:grid-cols-4">
          {THEME_MODES.map((m) => {
            const selected = m.id === themeMode;
            const follows = m.id === "system" || m.id === "dynamic";
            return (
              <PictureCard
                key={m.id}
                selected={selected}
                onSelect={(card) => pickMode(m.id, card)}
                picture={<ModePicture scheme={scheme} mode={m.id} alive={selected} />}
                icon={MODE_ICON[m.id]}
                label={m.label}
                hint={selected && follows ? `${MODE_HINT[m.id]} · now ${resolvedMode}` : MODE_HINT[m.id]}
              />
            );
          })}
        </RadioGroup>
      </SettingsSection>

      <SettingsSection title="Colour scheme" description="Each has its own accent, in light and dark. The terminal keeps its dark palette." bare>
        <RadioGroup label="Colour scheme" className="grid grid-cols-2 gap-3 sm:grid-cols-4">
          {COLOR_SCHEMES.map((s) => {
            const selected = s.id === scheme;
            return (
              <PictureCard
                key={s.id}
                selected={selected}
                onSelect={(card) => !selected && spreadFrom(card, () => setColorScheme(s.id))}
                picture={<Miniature scheme={s.id} mode={resolvedMode} alive={selected} />}
                label={s.label}
              />
            );
          })}
        </RadioGroup>
      </SettingsSection>

      <SettingsSection title="Terminal">
        <TerminalFontSizeRow />
      </SettingsSection>
    </SettingsPage>
  );
};

/**
 * Terminal font size stepper. The store only exposes a clamped, persisting
 * `nudgeTerminalFontSize(delta)`, so "Reset" nudges by the distance to this
 * device's default rather than writing an absolute value.
 */
const TerminalFontSizeRow: React.FC = () => {
  const size = useAppStore((s) => s.terminalFontSize);
  const nudge = useAppStore((s) => s.nudgeTerminalFontSize);
  // Device-dependent (phones default smaller), so read it per render.
  const fallback = defaultTerminalFontSize();

  return (
    <>
      <SettingRow label="Terminal text size" description={`${fallback} px is this device's default.`}>
        {size !== fallback && (
          <Button size="sm" variant="ghost" onClick={() => nudge(fallback - size)}>
            Reset
          </Button>
        )}
        <div className="inline-flex items-center rounded-lg bg-neutral-800/50 p-0.5">
          <IconButton
            label="Decrease terminal font size"
            disabled={size <= TERMINAL_FONT_MIN}
            onClick={() => nudge(-TERMINAL_FONT_STEP)}
          >
            <Minus size={14} />
          </IconButton>
          <span aria-live="polite" className="w-12 text-center text-ui font-medium tabular-nums text-neutral-100">
            {size} px
          </span>
          <IconButton
            label="Increase terminal font size"
            disabled={size >= TERMINAL_FONT_MAX}
            onClick={() => nudge(TERMINAL_FONT_STEP)}
          >
            <Plus size={14} />
          </IconButton>
        </div>
      </SettingRow>
      {/* Always the terminal's own dark palette, whatever the scheme. */}
      <div aria-hidden className="px-4 py-3 before:!hidden">
        <div
          data-scheme="mono"
          data-mode="dark"
          className="overflow-hidden whitespace-pre rounded-lg bg-neutral-950 px-3 py-2.5 font-mono leading-snug text-neutral-200 ring-1 ring-inset ring-neutral-500/20"
          style={{ fontSize: size }}
        >
          <span className="text-ok">~/sample-app</span> git status{"\n"}
          <span className="text-neutral-400">On branch main, nothing to commit</span>
        </div>
      </div>
    </>
  );
};
