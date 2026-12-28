import { useEffect, useRef } from "react";

/**
 * Forward what the user types into the hidden input that holds the keyboard of a remote screen
 * (a browser, a desktop): text and IME output go to `onText`.
 *
 * Native listeners, not React's: its `onBeforeInput` is a polyfill without `InputEvent.inputType`
 * and drops Android soft-keyboard letters, which arrive as input/composition events only. The
 * field is cleared after every forward, so Backspace on an empty field is always a real keydown.
 */
export function useHiddenInputText(inputRef: React.RefObject<HTMLInputElement | null>, onText: (text: string) => void): void {
  const textRef = useRef(onText);
  textRef.current = onText;

  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    let composing = false;
    const input = (e: Event) => {
      if (composing || (e as InputEvent).isComposing) return;
      if (el.value) {
        textRef.current(el.value);
        el.value = "";
      }
    };
    const compStart = () => {
      composing = true;
    };
    const compEnd = (e: CompositionEvent) => {
      composing = false;
      const text = e.data || el.value;
      if (text) textRef.current(text);
      el.value = "";
    };
    const blur = () => {
      el.value = "";
      composing = false;
    };
    el.addEventListener("input", input);
    el.addEventListener("compositionstart", compStart);
    el.addEventListener("compositionend", compEnd);
    el.addEventListener("blur", blur);
    return () => {
      el.removeEventListener("input", input);
      el.removeEventListener("compositionstart", compStart);
      el.removeEventListener("compositionend", compEnd);
      el.removeEventListener("blur", blur);
    };
  }, [inputRef]);
}
