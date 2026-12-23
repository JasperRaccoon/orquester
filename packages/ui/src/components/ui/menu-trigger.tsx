import React from "react";
import { cn } from "../../lib/cn";
import { Button } from "./button";
import { IconButton } from "./icon-button";

export interface MenuTriggerProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  trigger: React.ReactNode;
}

type AnyProps = Record<string, unknown>;

/** Both sides' handlers run, the element's own first; anything else the menu sets wins. */
function mergeProps(own: AnyProps, added: AnyProps): AnyProps {
  const merged: AnyProps = {};
  for (const [name, value] of Object.entries(added)) {
    if (value === undefined) continue;
    const mine = own[name];
    merged[name] =
      typeof mine === "function" && typeof value === "function"
        ? (...args: unknown[]) => {
            mine(...args);
            value(...args);
          }
        : value;
  }
  return merged;
}

function setRef<T>(ref: React.Ref<T> | undefined, node: T | null): void {
  if (typeof ref === "function") ref(node);
  else if (ref) (ref as React.MutableRefObject<T | null>).current = node;
}

/**
 * What opens a menu. A trigger that is a button already (`IconButton`,
 * `Button`, a plain `<button>`) becomes the menu's button itself, keeping its
 * look; anything else is wrapped in one, since a button cannot hold another.
 */
export const MenuTrigger = React.forwardRef<HTMLButtonElement, MenuTriggerProps>(({ trigger, className, ...props }, ref) => {
  const element = React.isValidElement<AnyProps>(trigger) ? trigger : null;
  const own = element && (element.type === IconButton || element.type === Button || element.type === "button") ? element : null;
  const ownRef = (own as { ref?: React.Ref<HTMLButtonElement> } | null)?.ref;
  const attach = React.useCallback(
    (node: HTMLButtonElement | null) => {
      setRef(ref, node);
      setRef(ownRef, node);
    },
    [ref, ownRef]
  );

  if (own) {
    return React.cloneElement(own, {
      ...mergeProps(own.props, props as AnyProps),
      type: "button",
      ref: attach,
      className: cn("app-no-drag", own.props.className as string | undefined, className)
    } as AnyProps);
  }
  return (
    <button
      ref={ref}
      type="button"
      className={cn(
        "inline-flex app-no-drag rounded-md focus:outline-none focus-visible:ring-1 focus-visible:ring-accent",
        // A finger gets at least a 40px target; the trigger itself keeps its look.
        "coarse:min-h-10 coarse:min-w-10 coarse:items-center",
        className
      )}
      {...props}
    >
      {trigger}
    </button>
  );
});
MenuTrigger.displayName = "MenuTrigger";
