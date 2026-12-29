/** The listeners of a module-level store. `emit` runs those present when it starts, so a listener may unsubscribe. */
export function listenerSet<Args extends unknown[] = []>() {
  const listeners = new Set<(...args: Args) => void>();
  return {
    subscribe: (listener: (...args: Args) => void): (() => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    emit: (...args: Args): void => {
      for (const listener of [...listeners]) listener(...args);
    },
    get size(): number {
      return listeners.size;
    }
  };
}
