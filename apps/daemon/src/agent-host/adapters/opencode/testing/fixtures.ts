/** OpenCode adapter: the reader of the captures under `apps/daemon/test/fixtures/opencode/`, shared by the replay tests. */

import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const FIXTURE_DIR = join(dirname(fileURLToPath(import.meta.url)), "../../../../../test/fixtures/opencode");

export interface FixtureRecord {
  t: number;
  kind: "sse" | "http" | "stdout" | "note";
  data: unknown;
}

/** The `data` of an `http` record. */
export interface HttpRecord {
  method: string;
  path: string;
  status: number;
  requestBody?: unknown;
  responseBody?: unknown;
}

export function readFixture(name: string): FixtureRecord[] {
  return readFileSync(join(FIXTURE_DIR, name), "utf8")
    .split("\n")
    .filter((line) => line.trim().length > 0)
    .map((line) => JSON.parse(line) as FixtureRecord);
}

export function fixtureNames(): string[] {
  return readdirSync(FIXTURE_DIR)
    .filter((name) => name.endsWith(".ndjson"))
    .sort();
}
