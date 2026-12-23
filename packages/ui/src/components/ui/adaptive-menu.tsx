import React, { useState } from "react";
import { Dropdown } from "./dropdown";
import type { DropdownRole } from "./dropdown-logic";
import { BottomSheet } from "./sheet";
import { useIsDesktop } from "../../hooks/use-media-query";
import { MenuTrigger } from "./menu-trigger";

export interface AdaptiveMenuProps {
  /** What opens it, as in `Dropdown`: a button as it is, or content for one. */
  trigger: React.ReactNode;
  children: React.ReactNode;
  align?: "left" | "right";
  width?: string;
  /** Heading shown on the mobile bottom sheet. */
  title?: string;
  /**
   * Desktop only: the dropdown takes focus when it opens (its first item) and
   * gives it back to the trigger when it closes from the keyboard or from one
   * of its items — `Dropdown`'s `focusOnOpen`. Off by default, so every
   * existing menu keeps its focus behaviour.
   */
  focusOnOpen?: boolean;
  /**
   * Extra classes for the trigger's button on both viewports — `flex
   * w-full` for a full-width trigger (Agent config's "+ Add").
   */
  triggerClassName?: string;
  /**
   * The panel's accessible name (the dropdown's `ariaLabel`, the sheet's
   * label when it has no `title`).
   */
  ariaLabel?: string;
  /**
   * `dialog` for a panel holding controls rather than menu items (a filter
   * popover) — `Dropdown`'s `role`. The phone sheet is a dialog either way.
   */
  role?: DropdownRole;
}

/**
 * A menu that adapts to the viewport: an anchored dropdown on desktop, a
 * bottom sheet on mobile (better reach + touch targets). Children are the same
 * DropdownItem/Label/Separator in both.
 */
export const AdaptiveMenu: React.FC<AdaptiveMenuProps> = ({
  trigger,
  children,
  align,
  width,
  title,
  focusOnOpen,
  triggerClassName,
  ariaLabel,
  role
}) => {
  const isDesktop = useIsDesktop();
  const [open, setOpen] = useState(false);

  if (isDesktop) {
    return (
      <Dropdown
        trigger={trigger}
        align={align}
        width={width}
        focusOnOpen={focusOnOpen}
        triggerClassName={triggerClassName}
        ariaLabel={ariaLabel}
        role={role}
      >
        {children}
      </Dropdown>
    );
  }

  return (
    <>
      <MenuTrigger
        trigger={trigger}
        aria-haspopup="dialog"
        aria-expanded={open}
        className={triggerClassName}
        onClick={() => setOpen(true)}
      />
      <BottomSheet open={open} onClose={() => setOpen(false)} title={title} label={ariaLabel}>
        {children}
      </BottomSheet>
    </>
  );
};
