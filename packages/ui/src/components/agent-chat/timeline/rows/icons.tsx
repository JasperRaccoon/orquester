import React from "react";
import {
  Bot,
  Brain,
  Check,
  CircleAlert,
  Eye,
  Globe,
  Hammer,
  MessageCircle,
  Search,
  Shuffle,
  SquarePen,
  Terminal,
  Wrench,
  Zap
} from "lucide-react";

import type { LucideIcon } from "lucide-react";

import type { RowGlyphName } from "../row-chrome";

/** Row glyphs by name. strokeWidth 1.8: lucide's default 2 reads heavy at this size against muted text. Sizes and indents are in `Trail.tsx`. */
const GLYPHS: Record<RowGlyphName, LucideIcon> = {
  brain: Brain,
  check: Check,
  "circle-alert": CircleAlert,
  eye: Eye,
  "square-pen": SquarePen,
  terminal: Terminal,
  globe: Globe,
  search: Search,
  wrench: Wrench,
  hammer: Hammer,
  bot: Bot,
  "message-circle": MessageCircle,
  zap: Zap,
  shuffle: Shuffle
};

export function WorkEntryIcon({
  name,
  size = 16,
  className
}: {
  name: RowGlyphName;
  size?: number;
  className?: string;
}): React.ReactElement {
  const Glyph = GLYPHS[name];
  return <Glyph size={size} strokeWidth={1.8} className={className} aria-hidden />;
}
