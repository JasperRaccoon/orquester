/**
 * What xterm says by itself through `onData`, the same path as keystrokes:
 * answers to a program's queries (colours, device attributes, modes, cursor
 * position) and focus reports.
 */
const ESC = "\u001b";
const COLOUR_REPORT = new RegExp(`^${ESC}\\](?:4;\\d+|5;\\d+|1\\d);rgba?:`);
const OTHER_REPORT = new RegExp(`^${ESC}(?:\\[[IO]$|\\[[?>]?[\\d;]*c$|\\[\\??\\d+;\\d+(?:;\\d+)?R$|\\[0n$|\\[\\?[\\d;]*\\$y$|P)`);

/** An answer to "what colour is …?" (OSC 4, 5 and 10–19). */
export const isColourReport = (data: string): boolean => COLOUR_REPORT.test(data);

/** Anything xterm wrote rather than the user typed. */
export const isTerminalReport = (data: string): boolean => isColourReport(data) || OTHER_REPORT.test(data);
