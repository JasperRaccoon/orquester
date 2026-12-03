/**
 * Agent Profiles × Knowledge Graph plugin (specs
 * docs/superpowers/specs/2026-10-23-knowledge-graph-plugin-design.md, "Collections and profiles",
 * and docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Who sees what"): the
 * reads the plugin makes of `settings.knowledgeCollections` (ticked collections) and
 * `settings.knowledgeGraphs` (graphs seen whole). Fresh on every call — a profile edit takes
 * effect on the next tool call, nothing is cached here.
 */

import { SessionProfileError } from "./errors.ts";
import { knowledgeCollectionsOf, knowledgeGraphsOf } from "./resolve.ts";
import type { SessionProfileStore } from "./store.ts";

/** What one profile selects of the knowledge graphs. */
export interface ProfileKnowledgeSelection {
  /** Ticked collection ids (of any graph: collection ids are unique across graphs). */
  collections: string[];
  /** Graph ids seen whole. */
  graphs: string[];
}

/**
 * Per selected id — a collection a profile ticks, or a graph it selects whole — the profiles that
 * select it (`{id, name}`, by profile name): the list view's "SEO · SaaS expert, Mobile expert" and
 * a graph's "seen whole by". Unreadable profiles are left out; ids of deleted collections and
 * graphs appear as keys too (the caller looks up what it has).
 */
export async function profilesForCollection(store: Pick<SessionProfileStore, "list">): Promise<Map<string, { id: string; name: string }[]>> {
  const { profiles } = await store.list();
  const bySelected = new Map<string, { id: string; name: string }[]>();
  for (const profile of [...profiles].sort((a, b) => a.manifest.name.localeCompare(b.manifest.name))) {
    const selected = new Set([...(knowledgeCollectionsOf(profile.manifest.settings) ?? []), ...(knowledgeGraphsOf(profile.manifest.settings) ?? [])]);
    for (const id of selected) {
      const list = bySelected.get(id) ?? [];
      list.push({ id: profile.manifest.id, name: profile.manifest.name });
      bySelected.set(id, list);
    }
  }
  return bySelected;
}

/**
 * What one profile selects (nothing when absent, or a value this build cannot read); `"missing"`
 * when there is no such profile (deleted: its chats fall back to Global at their next start).
 * Throws when the profile exists but cannot be read.
 */
export async function profileKnowledgeSelection(store: Pick<SessionProfileStore, "read">, profileId: string): Promise<ProfileKnowledgeSelection | "missing"> {
  try {
    const profile = await store.read(profileId);
    return { collections: knowledgeCollectionsOf(profile.manifest.settings) ?? [], graphs: knowledgeGraphsOf(profile.manifest.settings) ?? [] };
  } catch (error) {
    if (error instanceof SessionProfileError && error.code === "PROFILE_NOT_FOUND") return "missing";
    throw error;
  }
}

/** The collection ids one profile ticks ({@link profileKnowledgeSelection}'s `collections`). */
export async function profileKnowledgeCollections(store: Pick<SessionProfileStore, "read">, profileId: string): Promise<string[] | "missing"> {
  const selection = await profileKnowledgeSelection(store, profileId);
  return selection === "missing" ? "missing" : selection.collections;
}
