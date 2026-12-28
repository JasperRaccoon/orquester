import type { KeyboardEvent } from "react";

/** The key belongs to an open input-method candidate; Safari marks the Enter that confirms one only by code 229. */
export const isComposingKey = (event: KeyboardEvent): boolean => event.nativeEvent.isComposing || event.keyCode === 229;
