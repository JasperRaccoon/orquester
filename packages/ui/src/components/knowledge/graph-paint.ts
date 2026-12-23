/**
 * What the graph canvas draws round Cytoscape's dots and lines: under them, a
 * soft region per group of the similarity map (so it reads as a map, with
 * named places); over them, the names, at one size on screen and clear of each
 * other (`graph-labels.ts`). Both follow every frame Cytoscape renders; the
 * places are worked out again when the zoom, the dots or what is chosen change,
 * and once the view has moved enough to bring others in.
 */

import type { Core, NodeSingular } from "cytoscape";

import { placeLabels, wrapLabel, type Bounds, type LabelBox } from "./graph-labels";

/** A named region: the nodes whose `group` is `id`. */
export interface PaintGroup {
  id: string;
  /** Null: the region is drawn without a name. */
  label: string | null;
  color: string;
}

export interface PaintTheme {
  label: string;
  labelStrong: string;
  /** The canvas behind everything: names are outlined in it, so a line under one never cuts it. */
  surface: string;
  font: string;
  regionAlpha: number;
}

const REST = 12;
const STRONG = 13;
const GROUP = 12;
const LINE = 1.25;
/** Room round a region's dots, in graph units. */
const REGION_REACH = 26;
/** How many of its own dots a region's name would rather cover than one of another region's. */
const OTHERS_GROUND = 6;
/** How far the view moves, in pixels, before the names are placed again. */
const REPLACE_AFTER = 24;
/** How much of the way a name fades per frame. */
const FADE = 0.22;
/** How many names at rest may lie over lesser dots, and over how many: the hubs of a crowded graph. */
const LANDMARKS = 18;
const OVER_DOTS = 14;

interface Shown {
  lines: string[];
  widths: number[];
  dx: number;
  dy: number;
  side: number;
  width: number;
  strong: boolean;
  /** It lies over dots: drawn on a plate of the surface's colour. */
  over: boolean;
  alpha: number;
  target: number;
}

interface GroupName {
  text: string;
  color: string;
  /** Centre of the text, in zoomed pixels before panning. */
  x: number;
  y: number;
  width: number;
  /** It lies over its region's dots: drawn on a plate. */
  over: boolean;
}

export class GraphPainter {
  theme: PaintTheme;
  groups: readonly PaintGroup[] = [];
  /** What a name at rest is: a short name (one line), or an entry's title (two, or three narrower ones in a small view). */
  rest: "name" | "title" = "name";
  /** What lies over the canvas's corner (the zoom buttons), top corner (the folded legend), right edge (the legend) and foot (a phone's sheet), in screen pixels: no name goes there. */
  reserved = { corner: { width: 0, height: 0 }, topCorner: { width: 0, height: 0 }, right: 0, bottom: 0 };
  private readonly under: CanvasRenderingContext2D | null;
  private readonly over: CanvasRenderingContext2D | null;
  private readonly shown = new Map<string, Shown>();
  private readonly widths = new Map<string, number>();
  private names: GroupName[] = [];
  private placedZoom: number | null = null;
  /** Where the view stood when the names were placed: moved far enough, they are placed again for what is in view now. */
  private placedPan = { x: 0, y: 0 };
  private stale = true;
  /** The regions' shapes, in graph units (null: worked out again on the next frame). */
  private regions: Map<string, Path2D> | null = null;
  private frame = 0;
  private settling: ReturnType<typeof setTimeout> | undefined;
  private readonly still: boolean;
  private readonly onRender = () => this.paint();
  private readonly onChange = () => {
    this.stale = true;
    this.regions = null;
  };

  constructor(
    private readonly cy: Core,
    private readonly underCanvas: HTMLCanvasElement,
    private readonly overCanvas: HTMLCanvasElement,
    theme: PaintTheme
  ) {
    this.theme = theme;
    this.under = underCanvas.getContext("2d");
    this.over = overCanvas.getContext("2d");
    this.still = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
    cy.on("render", this.onRender);
    cy.on("position add remove data class", "node", this.onChange);
    // The first frames may be measured with a fallback face.
    void document.fonts?.ready.then(() => {
      this.widths.clear();
      this.refresh();
    });
  }

  dispose(): void {
    cancelAnimationFrame(this.frame);
    clearTimeout(this.settling);
    this.frame = -1;
    if (!this.cy.destroyed()) this.cy.removeListener("render", this.onRender);
  }

  /** The theme, the groups or what is chosen changed: place the names again. */
  refresh(): void {
    this.onChange();
    this.schedule();
  }

  private schedule(): void {
    if (this.frame !== 0) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = 0;
      this.paint();
    });
  }

  private measure(ctx: CanvasRenderingContext2D, font: string, text: string): number {
    const key = `${font}\u0000${text}`;
    let width = this.widths.get(key);
    if (width === undefined) {
      ctx.font = font;
      width = ctx.measureText(text).width;
      this.widths.set(key, width);
    }
    return width;
  }

  private fontOf(size: number, weight: number): string {
    return `${weight} ${size}px ${this.theme.font}`;
  }

  private place(ctx: CanvasRenderingContext2D, zoom: number): void {
    this.stale = false;
    this.placedZoom = zoom;
    const nodes = this.cy.nodes().toArray() as NodeSingular[];
    const byGroup = new Map<string, { top: number; bottom: number; left: number; right: number }>();
    const dots = nodes.map((node) => {
      const { x, y } = node.position();
      const r = ((node.data("size") as number) / 2) * zoom;
      const group = node.data("group") as string | undefined;
      if (group !== undefined) {
        const box = byGroup.get(group);
        if (!box) byGroup.set(group, { top: y * zoom - r, bottom: y * zoom + r, left: x * zoom, right: x * zoom });
        else {
          box.top = Math.min(box.top, y * zoom - r);
          box.bottom = Math.max(box.bottom, y * zoom + r);
          box.left = Math.min(box.left, x * zoom);
          box.right = Math.max(box.right, x * zoom);
        }
      }
      return { node, id: node.id(), group, x: x * zoom, y: y * zoom, r };
    });

    // The regions' names come first: they are what the map is read by from afar.
    const taken: Bounds[] = [];
    this.names = [];
    const pan = this.cy.pan();
    this.placedPan = { ...pan };
    const { corner, topCorner, right, bottom } = this.reserved;
    const view = { left: -pan.x, top: -pan.y, right: this.cy.width() - right - pan.x, bottom: this.cy.height() - bottom - pan.y };
    const edge = this.cy.width() - pan.x;
    const foot = this.cy.height() - pan.y;
    if (corner.width > 0) taken.push({ left: edge - corner.width, top: foot - corner.height, right: edge, bottom: foot });
    if (topCorner.width > 0) taken.push({ left: edge - topCorner.width, top: view.top, right: edge, bottom: view.top + topCorner.height });
    const groupFont = this.fontOf(GROUP, 600);
    for (const group of this.groups) {
      const box = byGroup.get(group.id);
      if (!box || !group.label) continue;
      const text = wrapLabel(group.label, Math.max(190, box.right - box.left + 60), 1, (t) => this.measure(ctx, groupFont, t))[0] ?? "";
      const width = this.measure(ctx, groupFont, text);
      const middle = (box.left + box.right) / 2;
      const reach = REGION_REACH * zoom;
      const above = box.top - reach - 10;
      const below = box.bottom + reach + 10;
      const rectAt = (x: number, y: number): Bounds => ({ left: x - width / 2 - 6, top: y - 9, right: x + width / 2 + 6, bottom: y + 9 });
      const seen = middle > view.left && middle < view.right && above < view.bottom && below > view.top;
      // Over its region or under it, a little to a side when need be; where the map is tight, across its own dots.
      let [x, y] = [middle, above];
      let over = false;
      let least = Infinity;
      for (const shift of [0, -width / 3, width / 3]) {
        for (const at of [above, below, above - 18, below + 18, above + 18, box.top, box.bottom, (box.top + box.bottom) / 2]) {
          const mine = rectAt(middle + shift, at);
          // Never over another name, nor cut by the edge of the view while its region is in it.
          if (seen && (mine.top < view.top || mine.bottom > view.bottom || mine.left < view.left || mine.right > view.right)) continue;
          if (taken.some((other) => mine.left < other.right && mine.right > other.left && mine.top < other.bottom && mine.bottom > other.top)) continue;
          let own = 0;
          let others = 0;
          for (const dot of dots) {
            // Another region's ground counts too: a name standing there would be read as that region's.
            const r = dot.group === group.id ? dot.r : dot.r + reach * 0.6;
            if (dot.x + r <= mine.left || dot.x - r >= mine.right || dot.y + r <= mine.top || dot.y - r >= mine.bottom) continue;
            if (dot.group === group.id) own += 1;
            else others += 1;
          }
          const cost = own + others * OTHERS_GROUND;
          if (cost >= least) continue;
          least = cost;
          [x, y, over] = [middle + shift, at, own > 0];
        }
      }
      taken.push(rectAt(x, y));
      this.names.push({ text, color: group.color, x, y, width, over });
    }

    const small = this.rest === "title" && this.cy.width() < 480;
    const choosing = this.cy.nodes(".faded, .dim").nonempty();
    // What has stepped back leaves its room to the names of what has not.
    const inPlay = choosing ? dots.filter(({ node }) => !node.hasClass("faded") && !node.hasClass("dim")) : dots;
    const labels: LabelBox[] = [];
    const texts = new Map<string, { lines: string[]; widths: number[]; strong: boolean }>();
    for (const { node, id, x, y, r } of dots) {
      const strong = node.hasClass("focus") || node.hasClass("hover");
      const near = node.hasClass("near");
      const hit = node.hasClass("hit");
      // While something is chosen, only what is chosen is named; at rest, from afar, the prominent ones.
      if (choosing ? !strong && !near && !hit : !strong && !node.hasClass("labelled") && zoom < 1) continue;
      const font = strong ? this.fontOf(STRONG, 600) : this.fontOf(REST, 450);
      const lines = wrapLabel(node.data("label") as string, strong ? 220 : small ? 104 : 148, strong ? 3 : this.rest === "name" ? 1 : small ? 3 : 2, (t) => this.measure(ctx, font, t));
      const widths = lines.map((line) => this.measure(ctx, font, line));
      texts.set(id, { lines, widths, strong });
      labels.push({
        id,
        x,
        y,
        r,
        width: Math.max(...widths, 0),
        height: lines.length * (strong ? STRONG : REST) * LINE,
        ...(!strong && this.shown.get(id)?.target === 1 ? { side: this.shown.get(id)!.side } : {}),
        priority: (hit ? 2000 : 0) + (near ? 1000 : 0) + (node.data("size") as number),
        ...(strong ? { force: true } : {})
      });
    }
    if (this.rest === "name" && !choosing) {
      for (const label of [...labels].sort((a, b) => b.priority - a.priority || (a.id < b.id ? -1 : 1)).slice(0, LANDMARKS)) label.over = OVER_DOTS;
    }
    const places = placeLabels(labels, inPlay, taken, view);
    for (const [id, label] of this.shown) if (!places.has(id)) label.target = 0;
    for (const [id, place] of places) {
      const text = texts.get(id)!;
      const before = this.shown.get(id);
      this.shown.set(id, { ...text, ...place, over: place.over ?? false, width: Math.max(...text.widths, 0), alpha: this.still ? 1 : (before?.alpha ?? 0), target: 1 });
    }
  }

  private sized(canvas: HTMLCanvasElement, ctx: CanvasRenderingContext2D): { width: number; height: number } {
    const width = this.cy.width();
    const height = this.cy.height();
    const ratio = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.round(width * ratio);
    const h = Math.round(height * ratio);
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    ctx.clearRect(0, 0, width, height);
    return { width, height };
  }

  private paint(): void {
    const { cy, under, over } = this;
    if (cy.destroyed() || !under || !over) return;
    const zoom = cy.zoom();
    const pan = cy.pan();
    const moved = Math.abs(pan.x - this.placedPan.x) + Math.abs(pan.y - this.placedPan.y) > REPLACE_AFTER;
    if (this.stale || moved || this.placedZoom !== zoom) this.place(over, zoom);
    // Come to rest a little further on: once more for where it is.
    clearTimeout(this.settling);
    if (pan.x !== this.placedPan.x || pan.y !== this.placedPan.y) {
      this.settling = setTimeout(() => {
        this.stale = true;
        this.schedule();
      }, 120);
    }
    this.sized(this.underCanvas, under);
    this.paintRegions(under, zoom, pan);
    const { width, height } = this.sized(this.overCanvas, over);

    over.textBaseline = "middle";
    over.lineJoin = "round";
    over.strokeStyle = this.theme.surface;
    const muted = cy.nodes(".faded").nonempty();
    over.textAlign = "center";
    over.font = this.fontOf(GROUP, 600);
    over.lineWidth = 4;
    for (const name of this.names) {
      const x = name.x + pan.x;
      const y = name.y + pan.y;
      if (name.over) {
        over.globalAlpha = muted ? 0.3 : 0.78;
        over.fillStyle = this.theme.surface;
        over.beginPath();
        over.roundRect(x - name.width / 2 - 5, y - 9, name.width + 10, 18, 4);
        over.fill();
      }
      over.globalAlpha = muted ? 0.35 : 1;
      over.strokeText(name.text, x, y);
      over.fillStyle = name.color;
      over.fillText(name.text, x, y);
    }

    let fading = false;
    for (const [id, label] of this.shown) {
      if (label.alpha !== label.target) {
        label.alpha = this.still || Math.abs(label.target - label.alpha) < 0.04 ? label.target : label.alpha + (label.target - label.alpha) * FADE;
        fading = fading || label.alpha !== label.target;
      }
      const node = cy.getElementById(id);
      if (label.alpha === 0 || node.empty()) {
        if (label.target === 0 || node.empty()) this.shown.delete(id);
        continue;
      }
      const at = node.position();
      const left = at.x * zoom + pan.x + label.dx;
      const top = at.y * zoom + pan.y + label.dy;
      const line = (label.strong ? STRONG : REST) * LINE;
      if (left > width || left + label.width < 0 || top > height || top + label.lines.length * line < 0) continue;
      if (label.over) {
        over.globalAlpha = label.alpha * 0.78;
        over.fillStyle = this.theme.surface;
        over.beginPath();
        over.roundRect(left - 4, top - 1, label.width + 8, label.lines.length * line + 2, 4);
        over.fill();
      }
      over.globalAlpha = label.alpha;
      over.font = label.strong ? this.fontOf(STRONG, 600) : this.fontOf(REST, 450);
      over.lineWidth = label.strong ? 5 : 3.5;
      over.fillStyle = label.strong ? this.theme.labelStrong : this.theme.label;
      // Beside its dot a name starts (or ends) at it; above and below it is centred.
      const beside = label.dx > 0 ? "left" : label.dx + label.width < 0 ? "right" : "center";
      over.textAlign = beside;
      const anchor = beside === "left" ? left : beside === "right" ? left + label.width : left + label.width / 2;
      label.lines.forEach((text, i) => {
        const y = top + (i + 0.5) * line;
        over.strokeText(text, anchor, y);
        over.fillText(text, anchor, y);
      });
    }
    over.globalAlpha = 1;
    if (fading) this.schedule();
  }

  /** Each group's dots and the lines between them, swollen into one soft shape (a single fill, so nothing doubles up). */
  private regionPaths(): Map<string, Path2D> {
    const paths = new Map(this.groups.map((group) => [group.id, new Path2D()]));
    const at = new Map<string, { x: number; y: number; group: string }>();
    this.cy.nodes().forEach((node) => {
      const group = node.data("group") as string | undefined;
      const path = group === undefined ? undefined : paths.get(group);
      if (!path || group === undefined) return;
      const { x, y } = node.position();
      const r = (node.data("size") as number) / 2 + REGION_REACH;
      path.moveTo(x + r, y);
      path.arc(x, y, r, 0, Math.PI * 2);
      path.closePath();
      at.set(node.id(), { x, y, group });
    });
    this.cy.edges().forEach((edge) => {
      const a = at.get(edge.data("source") as string);
      const b = at.get(edge.data("target") as string);
      if (!a || !b || a.group !== b.group) return;
      const length = Math.hypot(b.x - a.x, b.y - a.y);
      if (length === 0) return;
      const nx = (-(b.y - a.y) / length) * REGION_REACH * 0.8;
      const ny = ((b.x - a.x) / length) * REGION_REACH * 0.8;
      // The same turning direction as the circles': overlaps add up instead of cutting holes.
      const path = paths.get(a.group)!;
      path.moveTo(a.x - nx, a.y - ny);
      path.lineTo(b.x - nx, b.y - ny);
      path.lineTo(b.x + nx, b.y + ny);
      path.lineTo(a.x + nx, a.y + ny);
      path.closePath();
    });
    return paths;
  }

  private paintRegions(ctx: CanvasRenderingContext2D, zoom: number, pan: { x: number; y: number }): void {
    if (this.groups.length === 0) return;
    const paths = (this.regions ??= this.regionPaths());
    const muted = this.cy.nodes(".faded").nonempty();
    ctx.save();
    ctx.translate(pan.x, pan.y);
    ctx.scale(zoom, zoom);
    ctx.globalAlpha = this.theme.regionAlpha * (muted ? 0.45 : 1);
    for (const group of this.groups) {
      ctx.fillStyle = group.color;
      const path = paths.get(group.id);
      if (path) ctx.fill(path, "nonzero");
    }
    ctx.restore();
  }
}
