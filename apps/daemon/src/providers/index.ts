import type { GitProviderId } from "@orquester/api";

import { AccountError } from "../account-error";
import { bitbucketCloudProvider } from "./bitbucket-cloud";
import { bitbucketServerProvider } from "./bitbucket-server";
import { githubProvider } from "./github";
import type { GitProvider } from "./types";

/** Registry of implemented git-hosting providers. */
const REGISTRY: Record<GitProviderId, GitProvider> = {
  github: githubProvider,
  "bitbucket-cloud": bitbucketCloudProvider,
  "bitbucket-server": bitbucketServerProvider
};

/** Resolve a provider by id; throws a route-mapped 400 for unknown ids. */
export function providerFor(id: GitProviderId): GitProvider {
  const provider = Object.hasOwn(REGISTRY, id) ? REGISTRY[id] : undefined;
  if (!provider) {
    throw new AccountError(400, `Unknown git provider: ${id}`);
  }
  return provider;
}
