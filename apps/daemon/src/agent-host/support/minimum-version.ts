/**
 * Whether the dotted `version` is at least `minimum`, segment by segment. A
 * segment that is no number counts as 0, and a version that could not be read
 * (`null`) fails.
 */
export function meetsMinimumVersion(version: string | null, minimum: string): boolean {
  if (version === null) {
    return false;
  }
  const parse = (value: string): number[] =>
    value
      .split(/[.+-]/)
      .map((part) => Number.parseInt(part, 10))
      .map((part) => (Number.isFinite(part) ? part : 0));
  const left = parse(version);
  const right = parse(minimum);
  const length = Math.max(left.length, right.length);
  for (let index = 0; index < length; index += 1) {
    const a = left[index] ?? 0;
    const b = right[index] ?? 0;
    if (a !== b) {
      return a > b;
    }
  }
  return true;
}
