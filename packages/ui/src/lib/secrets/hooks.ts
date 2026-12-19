/**
 * Secrets — the React side of `store.ts`.
 */

import { useEffect, useState, useSyncExternalStore } from "react";

import { loadSecrets, secretsListKey, secretsStore, type SecretsApi, type SecretsList, type SecretsState } from "./store";
import { secretsErrorText } from "./errors";

const subscribe = (listener: () => void) => secretsStore.subscribe(listener);
const snapshot = (): SecretsState => secretsStore.getState();

export function useSecretsState(): SecretsState {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

/**
 * One scope's list — `projectPath`'s (with the global secrets), or the global ones only for
 * `null` — loaded while mounted and again whenever a secret changes anywhere. `error` is the last
 * load's refusal, in words; the list held (if any) stays shown under it.
 */
export function useSecretsList(api: SecretsApi | null, projectPath: string | null): { list: SecretsList | undefined; error: string | null } {
  const { revision, lists } = useSecretsState();
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!api) return;
    const controller = new AbortController();
    loadSecrets(api, projectPath, controller.signal).then(
      () => {
        if (!controller.signal.aborted) setError(null);
      },
      (failure: unknown) => {
        if (!controller.signal.aborted) setError(secretsErrorText(failure, "Could not load the secrets."));
      }
    );
    return () => controller.abort();
  }, [api, projectPath, revision]);
  return { list: lists.get(secretsListKey(projectPath)), error };
}
