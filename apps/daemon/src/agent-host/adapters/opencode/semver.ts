/**
 * Agent host — the tiny semver comparison
 * the OpenCode version gate needs.
 *
 * No dependency is added for this: the gate compares two
 * `major.minor.patch` triples and nothing else. Pre-release and build metadata
 * are parsed off and ignored — `1.18.5-rc.1` is treated as `1.18.5`, which is
 * the permissive direction and matches T3's `compareSemverVersions`.
 *
 * The gate matters more than it looks: `1.18.5` vs `1.18.31` is exactly the
 * case a lexicographic compare gets wrong.
 */

interface Semver {
  major: number;
  minor: number;
  patch: number;
}

const SEMVER_RE = /(\d+)\.(\d+)\.(\d+)/;

/** `null` when no `x.y.z` can be read — which the gate treats as unsupported. */
export function parseSemver(value: string | null | undefined): Semver | null {
  if (typeof value !== "string") {
    return null;
  }
  const match = SEMVER_RE.exec(value.trim());
  if (match === null) {
    return null;
  }
  return {
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3])
  };
}

/**
 * The minimum this adapter was validated against. An out-of-range CLI
 * is **refused with the required version in the message**, never started and
 * allowed to fail on the first unrecognised frame.
 */
export const MINIMUM_OPENCODE_VERSION = "1.14.19";

export function meetsMinimumOpenCodeVersion(version: string | null | undefined): boolean {
  const found = parseSemver(version);
  if (found === null) {
    return false;
  }
  const minimum = parseSemver(MINIMUM_OPENCODE_VERSION)!;
  return (
    (found.major - minimum.major || found.minor - minimum.minor || found.patch - minimum.patch) >= 0
  );
}

export function tooOldMessage(version: string | null): string {
  return version === null
    ? `Could not read an OpenCode version. Orquester requires OpenCode v${MINIMUM_OPENCODE_VERSION} or newer.`
    : `OpenCode v${version} is too old. Upgrade to v${MINIMUM_OPENCODE_VERSION} or newer.`;
}
