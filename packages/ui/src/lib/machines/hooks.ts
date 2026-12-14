import { useEffect, useState } from "react";

import { useAppStore } from "../../store/app";
import { boxesErrorText } from "../boxes/errors";
import { loadMachines, useMachinesState } from "./store";

/** Both settings pages use the same live list, including machines that are not device hosts. */
export function useSettingsMachines() {
  const api = useAppStore((s) => s.api);
  const state = useMachinesState();
  const [loadError, setLoadError] = useState<string | null>(null);

  useEffect(() => {
    if (!api) return;
    const controller = new AbortController();
    setLoadError(null);
    loadMachines(api, controller.signal).catch((err) => {
      if (!controller.signal.aborted) setLoadError(boxesErrorText(err, "Could not load the machines."));
    });
    return () => controller.abort();
  }, [api]);

  return { ...state, loadError };
}
