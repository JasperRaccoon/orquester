/** The clock, log and timings the manual Android checks share; the clock starts when this module loads. */

const started = Date.now();
const t = () => `${((Date.now() - started) / 1000).toFixed(1)}s`;
export const log = (...parts: unknown[]) => console.log(`[${t()}]`, ...parts);
export const logger = { info: (...a: unknown[]) => log("info", ...a), warn: (...a: unknown[]) => log("warn", ...a), error: (...a: unknown[]) => log("error", ...a) };
/** Seconds per {@link timed} label. */
export const timings: Record<string, number> = {};

export async function timed<T>(label: string, fn: () => Promise<T>): Promise<T> {
  const at = Date.now();
  const result = await fn();
  timings[label] = Math.round((Date.now() - at) / 100) / 10;
  log(`${label}: ${timings[label]} s`);
  return result;
}
