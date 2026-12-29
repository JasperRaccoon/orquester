/** The listeners of a module-level store. `emit` runs those present when it starts, so a listener may unsubscribe; `false` when there are none. */
export function listenerSet<Args extends unknown[] = []>() {
  const listeners = new Set<(...args: Args) => void>();
  return {
    subscribe: (listener: (...args: Args) => void): (() => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    emit: (...args: Args): boolean => {
      const present = [...listeners];
      for (const listener of present) listener(...args);
      return present.length > 0;
    },
    get size(): number {
      return listeners.size;
    }
  };
}
