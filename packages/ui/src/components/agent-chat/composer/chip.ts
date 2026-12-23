/**
 * The composer row's one control look: plain words that take a surface under
 * the pointer, so the row reads as a sentence of the current choices. Its
 * corner nests inside the composer's own.
 */
export const COMPOSER_CHIP =
  "ac-press inline-flex h-8 min-w-0 items-center gap-1.5 rounded-lg px-2 text-xs " +
  // A fingertip's height on touch; the dense row is unchanged with a mouse.
  "coarse:h-10 coarse:px-2.5 coarse:text-ui " +
  "text-neutral-400 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 active:bg-neutral-800 " +
  "aria-expanded:bg-neutral-800 aria-expanded:text-neutral-100 " +
  "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent " +
  "disabled:pointer-events-none disabled:opacity-40";

/** A chip for something switched on that is off by default: the accent wash of a chosen thing. */
export const COMPOSER_CHIP_ON =
  "bg-accent-solid/15 text-accent can-hover:hover:bg-accent-solid/25 can-hover:hover:text-accent active:bg-accent-solid/25";

/** An icon-only control of the row. */
export const COMPOSER_ICON_BUTTON =
  "ac-press inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-neutral-400 coarse:h-10 coarse:w-10 " +
  "can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 active:bg-neutral-800 " +
  "aria-expanded:bg-neutral-800 aria-expanded:text-neutral-100 " +
  "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent " +
  "disabled:pointer-events-none disabled:opacity-40";

/**
 * A word that gives way to its chip's icon where the row is narrow (a phone, a
 * grid pane, a squeezed split). The footer row is the size container; the word
 * stays in the accessibility tree.
 */
export const COMPOSER_CHIP_WORD = "truncate [@container(max-width:30rem)]:sr-only";

/** A chip that leaves the row where it is narrow; the "+" menu still says and changes it. */
export const COMPOSER_CHIP_WIDE_ONLY = "[@container(max-width:30rem)]:hidden";
