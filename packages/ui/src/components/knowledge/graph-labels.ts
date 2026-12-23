/**
 * Which names the graph canvas shows and where. Names are drawn at one size on
 * screen whatever the zoom, so the ones that fit change with it: zooming in
 * makes room for more. Each takes the first free place round its dot, the most
 * important first, and one with no free place is left out — names never cover
 * each other, and only a landmark's lies over dots, a few lesser ones. Pure;
 * `graph-paint.ts` draws the answer.
 */

export interface LabelBox {
  id: string;
  /** The dot's centre and radius, in screen pixels (before panning). */
  x: number;
  y: number;
  r: number;
  /** The text's size. */
  width: number;
  height: number;
  /** Higher places first. */
  priority: number;
  /** Shown whatever it covers (the selected and the hovered one). */
  force?: boolean;
  /**
   * With no free place, it may lie over this many smaller dots: in a crowd it is
   * the hubs that have no room round them, and theirs are the names to read it by.
   */
  over?: number;
  /** The side it stood on last (`LabelPlace.side`): kept while it is free, so names do not hop about. */
  side?: number;
}

/** Where a name's box sits, as its top-left corner relative to the dot's centre. */
export interface LabelPlace {
  dx: number;
  dy: number;
  /** Which of its four places it is. */
  side: number;
  /** It lies over dots. */
  over?: true;
}

interface Rect {
  left: number;
  top: number;
  right: number;
  bottom: number;
  /** The dot it belongs to: a name may touch its own. */
  owner: string;
  /** A dot's radius; none: a name, or a box drawn already. */
  r?: number;
}

export interface Bounds {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/** Clear space round a name, and between a name and its dot. */
const PAD = 4;
const CELL = 96;
/** A dot this much of a landmark's radius, or less, is one its name may lie over. */
const LESSER = 0.8;

const covers = (rect: Rect, other: Rect): boolean =>
  other.owner !== rect.owner && rect.left < other.right && rect.right > other.left && rect.top < other.bottom && rect.bottom > other.top;

/** Rectangles by the grid cells they touch: a name is checked against its surroundings, not the whole graph. */
class Occupied {
  private readonly cells = new Map<string, Rect[]>();

  add(rect: Rect): void {
    this.each(rect, (key) => {
      const cell = this.cells.get(key);
      if (cell) cell.push(rect);
      else this.cells.set(key, [rect]);
      return false;
    });
  }

  hits(rect: Rect): boolean {
    return this.each(rect, (key) => (this.cells.get(key) ?? []).some((other) => covers(rect, other)));
  }

  /** What it would cover. */
  under(rect: Rect): Set<Rect> {
    const covered = new Set<Rect>();
    this.each(rect, (key) => {
      for (const other of this.cells.get(key) ?? []) if (covers(rect, other)) covered.add(other);
      return false;
    });
    return covered;
  }

  private each(rect: Rect, visit: (key: string) => boolean): boolean {
    for (let cx = Math.floor(rect.left / CELL); cx <= Math.floor(rect.right / CELL); cx += 1) {
      for (let cy = Math.floor(rect.top / CELL); cy <= Math.floor(rect.bottom / CELL); cy += 1) if (visit(`${cx},${cy}`)) return true;
    }
    return false;
  }
}

/**
 * Places the names of `labels` clear of each other and of every dot in `dots`
 * (and of `taken`, boxes drawn already). Below its dot first, then right,
 * left and above, but the side it stood on already before those. With `view`,
 * the name of a dot in view is wholly in view too, or left out.
 * The ids missing from the answer had no room.
 */
export function placeLabels(
  labels: readonly LabelBox[],
  dots: readonly Pick<LabelBox, "id" | "x" | "y" | "r">[],
  taken: readonly Bounds[] = [],
  view: Bounds | null = null
): Map<string, LabelPlace> {
  const occupied = new Occupied();
  for (const dot of dots) occupied.add({ left: dot.x - dot.r, top: dot.y - dot.r, right: dot.x + dot.r, bottom: dot.y + dot.r, owner: dot.id, r: dot.r });
  for (const box of taken) occupied.add({ ...box, owner: "" });
  const out = new Map<string, LabelPlace>();
  const ranked = [...labels].sort((a, b) => Number(b.force ?? false) - Number(a.force ?? false) || b.priority - a.priority || (a.id < b.id ? -1 : 1));
  for (const label of ranked) {
    const { x, y, r, width, height } = label;
    const places: LabelPlace[] = [
      { side: 0, dx: -width / 2, dy: r + PAD },
      { side: 1, dx: r + PAD + 1, dy: -height / 2 },
      { side: 2, dx: -r - PAD - 1 - width, dy: -height / 2 },
      { side: 3, dx: -width / 2, dy: -r - PAD - height }
    ];
    const last = label.side;
    if (last !== undefined) places.sort((a, b) => Number(b.side === last) - Number(a.side === last));
    const boxAt = ({ dx, dy }: LabelPlace): Rect => ({ left: x + dx - PAD, top: y + dy - 1, right: x + dx + width + PAD, bottom: y + dy + height + 1, owner: label.id });
    const seen = view !== null && x >= view.left && x <= view.right && y >= view.top && y <= view.bottom;
    const inView = (candidate: LabelPlace): boolean => {
      const box = boxAt(candidate);
      return !seen || (box.left >= view.left && box.right <= view.right && box.top >= view.top && box.bottom <= view.bottom);
    };
    const leastCovering = (): LabelPlace => {
      const some = places.some(inView) ? places.filter(inView) : places;
      const counts = some.map((candidate) => occupied.under(boxAt(candidate)).size);
      return some[counts.indexOf(Math.min(...counts))]!;
    };
    /** Over a few dots smaller than its own, and over no name: the place that covers the fewest. */
    const overDots = (most: number): LabelPlace | null => {
      let best: LabelPlace | null = null;
      let fewest = most + 1;
      for (const candidate of places) {
        if (!inView(candidate)) continue;
        const under = [...occupied.under(boxAt(candidate))];
        if (under.length >= fewest || under.some((rect) => rect.r === undefined || rect.r > r * LESSER)) continue;
        best = { ...candidate, over: true };
        fewest = under.length;
      }
      return best;
    };
    const place =
      places.find((candidate) => inView(candidate) && !occupied.hits(boxAt(candidate))) ??
      (label.force ? leastCovering() : label.over ? overDots(label.over) : null);
    if (!place) continue;
    out.set(label.id, place);
    // Owned by nobody from here on: another name may not touch it.
    occupied.add({ ...boxAt(place), owner: `label:${label.id}` });
  }
  return out;
}

/**
 * `text` in at most `maxLines` lines of `maxWidth`, broken between words (or
 * inside one too long for a line), the last one cut with an ellipsis.
 */
export function wrapLabel(text: string, maxWidth: number, maxLines: number, measure: (text: string) => number): string[] {
  const clean = text.replace(/\s+/g, " ").trim();
  const cut = (line: string): string => {
    if (measure(line) <= maxWidth) return line;
    let low = 0;
    let high = line.length;
    while (low < high) {
      const mid = Math.ceil((low + high) / 2);
      if (measure(`${line.slice(0, mid)}…`) <= maxWidth) low = mid;
      else high = mid - 1;
    }
    return `${line.slice(0, low).trimEnd()}…`;
  };
  const lines: string[] = [];
  let rest = clean;
  while (rest !== "") {
    if (lines.length === maxLines - 1 || measure(rest) <= maxWidth) {
      lines.push(cut(rest));
      break;
    }
    let end = -1;
    for (let at = rest.indexOf(" "); at >= 0 && measure(rest.slice(0, at)) <= maxWidth; at = rest.indexOf(" ", at + 1)) end = at;
    if (end < 0) {
      lines.push(cut(rest));
      break;
    }
    lines.push(rest.slice(0, end));
    rest = rest.slice(end + 1);
  }
  return lines;
}
