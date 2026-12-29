import React from "react";

/**
 * Split a text at its backticks: `a \`b\` c` → plain "a ", code "b",
 * plain " c". A backtick without a partner stays in the text as written.
 */
export function splitCodeSpans(text: string): { code: boolean; text: string }[] {
  return text
    .split(/`([^`]*)`/)
    .map((part, index) => ({ code: index % 2 === 1, text: part }))
    .filter((span) => span.text !== "");
}

const CODE_CLASS = "rounded bg-neutral-800/70 px-1 font-mono text-[0.95em] text-neutral-200 [overflow-wrap:anywhere] box-decoration-clone";

/** A text, its `backtick` spans as code. */
export const CodeText: React.FC<{ text: string }> = ({ text }) => (
  <>
    {splitCodeSpans(text).map((span, index) =>
      span.code ? (
        <code key={index} className={CODE_CLASS}>
          {span.text}
        </code>
      ) : (
        <React.Fragment key={index}>{span.text}</React.Fragment>
      )
    )}
  </>
);
