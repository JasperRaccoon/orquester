/**
 * What xterm says by itself through `onData`, the same path as keystrokes:
 * answers to a program's queries (colours, device attributes, modes, cursor
 * position) and focus reports.
 */
const ESC = "\u001b";
const COLOUR_REPORT = new RegExp(`^${ESC}\\](?:4;\\d+|5;\\d+|1\\d);rgba?:`);
const OTHER_REPORT = new RegExp(`^${ESC}(?:\\[[IO]$|\\[[?>]?[\\d;]*c$|\\[\\??\\d+;\\d+(?:;\\d+)?R$|\\[0n$|\\[\\?[\\d;]*\\$y$|P[\\d>!])`);
/**
 * F3 with a modifier (Shift is 2, all four are 16) is spelled as a cursor on
 * row 1. It is read as the key: a report taken for one is still sent whole and
 * only clears the tab's attention mark, while a key taken for a report would
 * be the user typing with nothing noticing.
 */
const MODIFIED_F3 = new RegExp(`^${ESC}\\[1;(?:[2-9]|1[0-6])R$`);

/** An answer to "what colour is …?" (OSC 4, 5 and 10–19). */
export const isColourReport = (data: string): boolean => COLOUR_REPORT.test(data);

/** Anything xterm wrote rather than the user typed. */
export const isTerminalReport = (data: string): boolean => isColourReport(data) || (OTHER_REPORT.test(data) && !MODIFIED_F3.test(data));
