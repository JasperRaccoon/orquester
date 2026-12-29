import type { KeyboardEvent as ReactKeyboardEvent } from "react";

/** The key belongs to an open input-method candidate; Safari marks the Enter or Escape that closes one only by code 229. */
export const isComposingKey = (event: KeyboardEvent | ReactKeyboardEvent): boolean =>
  ("nativeEvent" in event ? event.nativeEvent : event).isComposing || event.keyCode === 229;
