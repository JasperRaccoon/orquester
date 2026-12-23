import React from "react";

/**
 * The body of a disclosure whose content is mounted only while it is open.
 *
 * Always rendered by its row (with `open: false` it draws nothing), because it
 * has to know one thing: whether it was already open when the row mounted. A
 * body the user opens unfolds — its height grows and what is under it slides
 * down. One that was remembered as open (a tab switched back to, a page of
 * history landing) is simply there at its full height, so a restored scroll
 * position is never measured against a row that is still growing.
 */
export function Unfold({
  open,
  className,
  children,
  ...props
}: { open: boolean } & React.HTMLAttributes<HTMLDivElement>): React.ReactElement | null {
  const restored = React.useRef(open);
  if (!open) {
    restored.current = false;
    return null;
  }
  return (
    <div className={restored.current ? undefined : "ac-unfold-grow"}>
      <div>
        <div className={restored.current ? className : `ac-unfold ${className ?? ""}`} {...props}>
          {children}
        </div>
      </div>
    </div>
  );
}
