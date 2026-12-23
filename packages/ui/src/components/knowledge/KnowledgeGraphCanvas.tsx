// The Knowledge view's graph canvas: Cytoscape (bundled, canvas renderer), laid
// out by a force simulation in a worker (`graph-layout.worker.ts`). Loaded with the first
// graph the Knowledge view shows, so neither library is in the app's main bundle.
// It draws one layer at a time (concepts, or entries by similarity); each layer
// keeps its own positions and viewport, so switching back finds it as it was.
// Cytoscape draws the dots and lines; the names and the map's regions are drawn
// round them on two canvases of their own (`graph-paint.ts`), at a size that
// does not follow the zoom and without covering each other.

import React, { useEffect, useRef, useState } from "react";
import cytoscape, { type Core, type ElementDefinition, type NodeSingular, type StylesheetJson } from "cytoscape";
import { Maximize, Minus, Plus } from "lucide-react";
import { KNOWLEDGE_COLORS, type KnowledgeColor } from "@orquester/api";

import { ActivityPulse, IconButton } from "../ui";
import { cn } from "../../lib/cn";
import { canvasEdgeClasses, type CanvasEdge, type CanvasGroup, type CanvasNode } from "./graph.logic";
import { GraphPainter, type PaintTheme } from "./graph-paint";
import { knowledgeColorProperty } from "./knowledge.logic";
import { DeferredFit, Layouts, seedPositions, warmStart, type LayoutWorkerLike, type Positions } from "./graph-layout";
import LayoutWorker from "./graph-layout.worker.ts?worker";

export interface KnowledgeGraphCanvasProps {
  nodes: readonly CanvasNode[];
  /** A concept graph's `KnowledgeEdge`s are canvas edges as they are. */
  edges: readonly CanvasEdge[];
  /** The selected node: it, its edges and its neighbours stand out, the rest fades. */
  selectedId: string | null;
  /** Nodes to mark (search hits, the selected entry's concepts, a legend line). */
  highlightIds: ReadonlySet<string>;
  onSelect: (id: string | null) => void;
  /** The view is shown (a hidden container has no size: resize when it comes back). */
  active: boolean;
  /** The layer the nodes belong to; each keeps its own positions and viewport. Default "concepts". */
  layer?: string;
  /** What the nodes are, for "Arranging 1,000 concepts…". Default "concepts". */
  itemNoun?: string;
  /** The map's regions (the similarity layer coloured by cluster); none otherwise. */
  groups?: readonly CanvasGroup[];
  /** How much of the view (its toolbar included), from the bottom, something covers (a phone's sheet): the chosen node is brought above it. */
  covered?: number;
  /** Pixels along the right edge something lies over (the legend): the graph is fitted beside it. */
  legendWidth?: number;
}

const PIE_SLICES = 6;
/** Above this many nodes, panning draws a cached texture and hides edges. */
const BIG_GRAPH = 600;
/** Up to this many, what fades and lights up does it smoothly, and hovering a node lights up its surroundings. */
const SMOOTH_GRAPH = 400;
/** Up to this many, arranging takes a few frames at most: done here, without waiting for a worker to load. */
const QUICK_GRAPH = 150;
/** A small graph is not blown up to fill the canvas. */
const FIT_MAX_ZOOM = 1.3;
/** The zoom a chosen node is seen at: at least, and at most when it comes from further in. */
const CHOSEN_ZOOM = [1, 1.8] as const;
/** The room the folded legend's button takes, with its margins. */
const FOLDED_LEGEND = { width: 124, height: 58 };
const NOTHING = { width: 0, height: 0 };
const EASE = "cubic-bezier(0.16, 1, 0.3, 1)";
const NO_GROUPS: readonly CanvasGroup[] = [];

const stillMotion = () => window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;

/** Moves the viewport: smoothly, or at once for who asked for less motion. */
function moveTo(cy: Core, zoom: number, pan: { x: number; y: number }, duration: number): void {
  cy.stop();
  if (duration === 0 || stillMotion()) cy.viewport({ zoom, pan });
  else cy.animate({ zoom, pan }, { duration, easing: EASE as cytoscape.Css.TransitionTimingFunction });
}

/** The part of the canvas nothing lies over. */
interface ClearArea {
  covered: number;
  legendWidth: number;
}

/** How many pixels at the foot of the canvas the sheet lies over (`covered` is a share of the whole view). */
function coveredPixels(cy: Core, covered: number): number {
  const view = covered > 0 ? cy.container()?.closest("[data-graph-view]") : null;
  return Math.min(cy.height() * 0.85, covered * (view?.clientHeight ?? cy.height()));
}

/** The whole graph in view, with room for the names at its edges. */
function fitGraph(cy: Core, { covered, legendWidth }: ClearArea, duration = 0): void {
  if (cy.nodes().empty() || cy.width() === 0 || cy.height() === 0) return;
  const box = cy.nodes().boundingBox({ includeLabels: false, includeOverlays: false });
  const width = cy.width() - legendWidth;
  const height = cy.height() - coveredPixels(cy, covered);
  const side = Math.min(80, width * 0.1);
  const top = Math.min(72, height * 0.12);
  const zoom = Math.min(FIT_MAX_ZOOM, Math.max(cy.minZoom(), Math.min((width - side * 2) / Math.max(1, box.w), (height - top * 2) / Math.max(1, box.h))));
  moveTo(cy, zoom, { x: width / 2 - (box.x1 + box.w / 2) * zoom, y: height / 2 - (box.y1 + box.h / 2) * zoom }, duration);
}

/** One node in the middle of the part of the canvas nothing covers. */
function centreOn(cy: Core, node: NodeSingular, { covered, legendWidth }: ClearArea, duration: number): void {
  const zoom = Math.min(CHOSEN_ZOOM[1], Math.max(CHOSEN_ZOOM[0], cy.zoom()));
  const at = node.position();
  moveTo(cy, zoom, { x: (cy.width() - legendWidth) / 2 - at.x * zoom, y: (cy.height() - coveredPixels(cy, covered)) / 2 - at.y * zoom }, duration);
}

/** What a layer left on the canvas when another took its place. */
interface LayerMemory {
  /** The topology last laid out (`topologyKey`). */
  topology: string | null;
  /** Where the last finished layout (and any drag since) put each node: the next one starts there. */
  placed: Map<string, { x: number; y: number }>;
  viewport: { zoom: number; pan: { x: number; y: number } } | null;
}

function memoryOf(memories: Map<string, LayerMemory>, layer: string): LayerMemory {
  let memory = memories.get(layer);
  if (!memory) {
    memory = { topology: null, placed: new Map(), viewport: null };
    memories.set(layer, memory);
  }
  return memory;
}

interface Palette {
  lanes: Record<KnowledgeColor, string>;
  neutralNode: string;
  /** The canvas behind everything: a hairline of it keeps touching dots and crossing lines apart. */
  surface: string;
  edge: string;
  edgeStrong: string;
  /** The chosen node. */
  ring: string;
  /** Marked nodes (search hits, a legend line). */
  hit: string;
  paint: PaintTheme;
  /** Edges between entries that disagree. */
  destructive: string;
}

/** `"96 165 250"` (a theme triple) → `"rgb(96,165,250)"`; fallback when the property is unset. */
function triple(style: CSSStyleDeclaration, name: string, fallback: string): string {
  const raw = style.getPropertyValue(name).trim();
  const parts = raw.split(/[\s,]+/).filter(Boolean);
  return parts.length === 3 ? `rgb(${parts.join(",")})` : fallback;
}

function readPalette(): Palette {
  const style = getComputedStyle(document.documentElement);
  const lanes = {} as Record<KnowledgeColor, string>;
  for (const color of KNOWLEDGE_COLORS) lanes[color] = triple(style, knowledgeColorProperty(color), "rgb(120,120,120)");
  const surface = triple(style, "--n-950", "rgb(10,10,10)");
  const light = document.documentElement.dataset.mode === "light";
  return {
    lanes,
    neutralNode: triple(style, "--n-500", "rgb(115,115,115)"),
    surface,
    edge: triple(style, "--n-600", "rgb(82,82,82)"),
    edgeStrong: triple(style, "--n-300", "rgb(212,212,212)"),
    ring: triple(style, "--accent", "rgb(210,146,232)"),
    hit: triple(style, "--n-100", "rgb(245,245,245)"),
    destructive: triple(style, "--sem-danger-400", "rgb(248,113,113)"),
    paint: {
      label: triple(style, "--n-300", "rgb(220,220,220)"),
      labelStrong: triple(style, "--n-50", "rgb(250,250,250)"),
      surface,
      font: style.getPropertyValue("--font-sans").trim() || "sans-serif",
      regionAlpha: light ? 0.09 : 0.13
    }
  };
}

function stylesheet(p: Palette): StylesheetJson {
  const pie: Record<string, string> = {};
  for (let i = 1; i <= PIE_SLICES; i += 1) {
    pie[`pie-${i}-background-color`] = `data(c${i})`;
    pie[`pie-${i}-background-size`] = `data(p${i})`;
  }
  return [
    {
      selector: "node",
      style: {
        width: "data(size)",
        height: "data(size)",
        "background-color": "data(bg)",
        "border-width": 1.5,
        "border-color": p.surface,
        "outline-width": 0,
        "overlay-opacity": 0,
        label: ""
      }
    },
    { selector: "node.mixed", style: { "pie-size": "100%", ...pie } },
    { selector: ".smooth", style: { "transition-property": "opacity, line-color, width, outline-width", "transition-duration": 160, "transition-timing-function": "ease-out" } },
    { selector: "node.dim", style: { opacity: 0.28 } },
    { selector: "node.hit", style: { "outline-width": 1.5, "outline-color": p.hit, "outline-offset": 2, "z-index": 5 } },
    { selector: "node.hover", style: { "outline-width": 1.5, "outline-color": p.edgeStrong, "outline-offset": 2, "z-index": 9 } },
    { selector: "node.focus", style: { "outline-width": 2.5, "outline-color": p.ring, "outline-offset": 3, "z-index": 10 } },
    { selector: "node.faded", style: { opacity: 0.16 } },
    {
      selector: "edge",
      style: { width: 1, "line-color": p.edge, opacity: 0.85, "curve-style": "haystack", "haystack-radius": 0, "overlay-opacity": 0 }
    },
    // Similarity layer: the spanning forest carries the structure; nearest-neighbour edges are hints.
    { selector: "edge.tree", style: { width: 1.2, opacity: 0.9 } },
    { selector: "edge.knn", style: { width: 0.8, opacity: 0.5, "line-style": "dashed", "line-dash-pattern": [3, 4] } },
    { selector: "edge.dim", style: { opacity: 0.22 } },
    { selector: "edge.near", style: { width: 1.6, "line-color": p.edgeStrong, opacity: 0.9, "z-index": 9 } },
    // Entries that disagree: the destructive colour, solid, whether selected or not (fading still applies).
    { selector: "edge.contradicts", style: { width: 1.8, "line-color": p.destructive, "line-style": "solid", opacity: 0.9, "z-index": 8 } },
    { selector: "edge.faded", style: { opacity: 0.05 } }
  ];
}

function nodeData(node: CanvasNode, p: Palette): ElementDefinition["data"] {
  const colors = node.colors.map((c) => p.lanes[c]);
  const bg = colors[0] ?? p.neutralNode;
  const data: Record<string, string | number> = { id: node.id, label: node.label, size: node.size, bg };
  if (node.group !== undefined) data.group = node.group;
  const share = colors.length > 1 ? 100 / colors.length : 0;
  for (let i = 1; i <= PIE_SLICES; i += 1) {
    data[`c${i}`] = colors[i - 1] ?? bg;
    data[`p${i}`] = i <= colors.length ? share : 0;
  }
  return data as ElementDefinition["data"];
}

const nodeClasses = (node: CanvasNode, smooth: boolean) =>
  [node.labelled ? "labelled" : "", node.colors.length > 1 ? "mixed" : "", smooth ? "smooth" : ""].filter(Boolean).join(" ");
const edgeClasses = (edge: CanvasEdge, smooth: boolean) => [canvasEdgeClasses(edge), smooth ? "smooth" : ""].filter(Boolean).join(" ");

function elementsOf(nodes: readonly CanvasNode[], edges: readonly CanvasEdge[], p: Palette): ElementDefinition[] {
  const smooth = nodes.length <= SMOOTH_GRAPH;
  const out: ElementDefinition[] = nodes.map((node) => ({ group: "nodes", data: nodeData(node, p), classes: nodeClasses(node, smooth) }));
  for (const edge of edges) out.push({ group: "edges", data: { id: `e:${edge.id}`, source: edge.from, target: edge.to }, classes: edgeClasses(edge, smooth) });
  return out;
}

const topologyKey = (nodes: readonly CanvasNode[], edges: readonly CanvasEdge[]) =>
  `${nodes.map((n) => n.id).join("\u0000")}\u0001${edges.map((e) => `${e.id}${e.variant ? `\u0002${e.variant}` : ""}`).join("\u0000")}`;

/** The layout worker, where the runtime has workers (every app target does). */
const createLayoutWorker = typeof Worker === "undefined" ? null : (): LayoutWorkerLike => new LayoutWorker() as unknown as LayoutWorkerLike;

const KnowledgeGraphCanvas: React.FC<KnowledgeGraphCanvasProps> = ({
  nodes,
  edges,
  selectedId,
  highlightIds,
  onSelect,
  active,
  layer = "concepts",
  itemNoun = "concepts",
  groups = NO_GROUPS,
  covered = 0,
  legendWidth = 0
}) => {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const underRef = useRef<HTMLCanvasElement | null>(null);
  const overRef = useRef<HTMLCanvasElement | null>(null);
  const painterRef = useRef<GraphPainter | null>(null);
  const zoomRef = useRef<HTMLDivElement | null>(null);
  const groupsRef = useRef(groups);
  groupsRef.current = groups;
  const clearRef = useRef<ClearArea>({ covered, legendWidth });
  clearRef.current = { covered, legendWidth };
  const chosenRef = useRef(selectedId);
  chosenRef.current = selectedId;
  /** The user has not moved the viewport since the graph was fitted: letting go of a node, or a resize, shows it whole again. */
  const wholeRef = useRef(true);
  const cyRef = useRef<Core | null>(null);
  const paletteRef = useRef<Palette | null>(null);
  /** The topology on the canvas now (null: nothing laid out on this instance yet). */
  const topologyRef = useRef<string | null>(null);
  const onSelectRef = useRef(onSelect);
  onSelectRef.current = onSelect;
  const layoutsRef = useRef<{ here: Layouts; worker: Layouts } | null>(null);
  /** Per layer, what it last showed; `shownRef` names the layer on the canvas now. */
  const memoryRef = useRef(new Map<string, LayerMemory>());
  const shownRef = useRef<string | null>(null);
  const fitRef = useRef(new DeferredFit());
  const [arranging, setArranging] = useState(false);
  const [layoutError, setLayoutError] = useState<string | null>(null);

  // One Cytoscape instance per mount.
  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    const palette = readPalette();
    paletteRef.current = palette;
    const paintGroups = (p: Palette) => groupsRef.current.map((group) => ({ id: group.id, label: group.label, color: p.lanes[group.color] }));
    const cy = cytoscape({
      container,
      style: stylesheet(palette),
      minZoom: 0.05,
      maxZoom: 4,
      boxSelectionEnabled: false,
      autounselectify: true,
      textureOnViewport: false,
      hideEdgesOnViewport: false,
      motionBlur: false
    });
    cyRef.current = cy;
    if (underRef.current && overRef.current) {
      painterRef.current = new GraphPainter(cy, underRef.current, overRef.current, palette.paint);
      painterRef.current.groups = paintGroups(palette);
    }
    const layouts = { here: new Layouts(null), worker: new Layouts(createLayoutWorker) };
    layoutsRef.current = layouts;
    cy.on("tap", "node", (event) => onSelectRef.current(event.target.id() as string));
    cy.on("tap", (event) => {
      if (event.target === cy) onSelectRef.current(null);
    });
    // Hovering lights up a node and what it links to, while nothing is chosen.
    cy.on("mouseover", "node", (event) => {
      const node = event.target as NodeSingular;
      container.style.cursor = "pointer";
      cy.batch(() => {
        node.addClass("hover");
        if (chosenRef.current !== null || cy.nodes().length > SMOOTH_GRAPH) return;
        const hood = node.closedNeighborhood();
        cy.elements().not(hood).addClass("faded");
        hood.addClass("near");
      });
    });
    cy.on("mouseout", "node", (event) => {
      container.style.cursor = "";
      cy.batch(() => {
        event.target.removeClass("hover");
        if (chosenRef.current === null) cy.elements().removeClass("near faded");
      });
    });
    cy.on("dragpan scrollzoom pinchzoom", () => {
      wholeRef.current = false;
    });
    cy.on("dragfree", "node", (event) => {
      if (shownRef.current === null) return;
      const placed = memoryOf(memoryRef.current, shownRef.current).placed;
      if (placed.has(event.target.id())) placed.set(event.target.id(), { ...event.target.position() });
    });

    // Theme changes (light/dark, scheme) restyle in place.
    const observer = new MutationObserver(() => {
      const next = readPalette();
      paletteRef.current = next;
      cy.style(stylesheet(next));
      if (painterRef.current) {
        painterRef.current.theme = next.paint;
        painterRef.current.groups = paintGroups(next);
      }
      cy.batch(() => {
        cy.nodes().forEach((n) => {
          const colors = (n.scratch("_kgColors") as KnowledgeColor[] | undefined) ?? [];
          const data = nodeData({ id: n.id(), label: n.data("label"), size: n.data("size"), labelled: false, colors }, next);
          n.data(data);
        });
      });
      painterRef.current?.refresh();
    });
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-mode", "data-scheme", "style", "class"] });

    const resize =
      typeof ResizeObserver === "undefined"
        ? null
        : new ResizeObserver(() => {
            const before = { width: cy.width(), height: cy.height() };
            cy.resize();
            fitRef.current.whenSized({ width: () => cy.width(), height: () => cy.height(), fit: () => fitGraph(cy, clearRef.current) });
            if (cy.width() === 0 || before.width === 0 || (before.width === cy.width() && before.height === cy.height())) return;
            // Room taken or given back (the panel opening, a phone turned): what is looked at stays in the middle.
            const chosen = chosenRef.current === null ? null : cy.getElementById(chosenRef.current);
            if (chosen?.nonempty()) centreOn(cy, chosen, clearRef.current, 320);
            else if (wholeRef.current) fitGraph(cy, clearRef.current, 320);
            else cy.panBy({ x: (cy.width() - before.width) / 2, y: (cy.height() - before.height) / 2 });
          });
    resize?.observe(container);
    return () => {
      observer.disconnect();
      resize?.disconnect();
      layouts.here.dispose();
      layouts.worker.dispose();
      layoutsRef.current = null;
      painterRef.current?.dispose();
      painterRef.current = null;
      cy.destroy();
      cyRef.current = null;
      topologyRef.current = null;
      shownRef.current = null;
    };
  }, []);

  // Elements: a new topology is laid out again; the same one (a recolour) is updated in place.
  useEffect(() => {
    const cy = cyRef.current;
    const palette = paletteRef.current;
    if (!cy || !palette) return;
    const big = nodes.length > BIG_GRAPH;
    const smooth = nodes.length <= SMOOTH_GRAPH;
    const fit = () => {
      wholeRef.current = true;
      fitRef.current.fit({ width: () => cy.width(), height: () => cy.height(), fit: () => fitGraph(cy, clearRef.current) });
    };
    if (painterRef.current) {
      painterRef.current.groups = groups.map((group) => ({ id: group.id, label: group.label, color: palette.lanes[group.color] }));
      // An entry's title takes two lines; a concept's name is short.
      painterRef.current.rest = layer === "similarity" ? "title" : "name";
      painterRef.current.refresh();
    }
    // Renderer options are read at render time; Cytoscape has no public setter for them.
    const renderer = (cy as unknown as { renderer?: () => { textureOnViewport?: boolean; hideEdgesOnViewport?: boolean } }).renderer?.();
    if (renderer) {
      renderer.textureOnViewport = big;
      renderer.hideEdgesOnViewport = big;
    }
    const key = topologyKey(nodes, edges);
    // Another layer's elements are on the canvas: keep where that layer's viewport was.
    const switching = shownRef.current !== layer;
    if (switching && shownRef.current !== null && topologyRef.current !== null) {
      memoryOf(memoryRef.current, shownRef.current).viewport = { zoom: cy.zoom(), pan: { ...cy.pan() } };
    }
    shownRef.current = layer;
    const memory = memoryOf(memoryRef.current, layer);
    if (!switching && key === topologyRef.current) {
      cy.batch(() => {
        for (const node of nodes) {
          const element = cy.getElementById(node.id);
          element.scratch("_kgColors", node.colors);
          element.data(nodeData(node, palette));
          element.classes(nodeClasses(node, smooth));
        }
        // A pair found to disagree (or no longer) is redrawn in place, not laid out again.
        for (const edge of edges) cy.getElementById(`e:${edge.id}`).classes(edgeClasses(edge, smooth));
      });
      return;
    }
    const sameAsLeft = key === memory.topology;
    topologyRef.current = key;
    memory.topology = key;
    const aspect = cy.width() > 0 && cy.height() > 0 ? (cy.width() - clearRef.current.legendWidth) / cy.height() : 1;
    const request = { aspect, nodes: nodes.map((n) => ({ id: n.id, size: n.size, ...(n.group !== undefined ? { group: n.group } : {}) })), edges: edges.map((e) => ({ source: e.from, target: e.to })) };
    const layouts = nodes.length <= QUICK_GRAPH ? layoutsRef.current?.here : layoutsRef.current?.worker;
    layoutsRef.current?.here.cancel();
    layoutsRef.current?.worker.cancel();
    setLayoutError(null);
    // Back to a layer whose graph did not change meanwhile: put it back as it was, no layout.
    if (switching && sameAsLeft && nodes.length > 0 && nodes.every((n) => memory.placed.has(n.id))) {
      cy.batch(() => {
        cy.elements().remove();
        cy.add(elementsOf(nodes, edges, palette));
        for (const node of nodes) {
          const element = cy.getElementById(node.id);
          element.scratch("_kgColors", node.colors);
          element.position(memory.placed.get(node.id)!);
        }
      });
      if (memory.viewport && cy.width() > 0 && cy.height() > 0) cy.viewport(memory.viewport);
      else fit();
      setArranging(false);
      return;
    }
    // The same graph grown (entries being linked): start from where it is, keep the viewport, and
    // show it meanwhile, new nodes beside their neighbours. Another graph is laid out afresh.
    const initial: Positions | null = warmStart(request.nodes.map((n) => n.id), memory.placed);
    if (!initial) memory.placed = new Map();
    const seeds = initial ? seedPositions(request.nodes, request.edges, initial) : null;
    cy.batch(() => {
      cy.elements().remove();
      cy.add(elementsOf(nodes, edges, palette));
      for (const node of nodes) {
        const element = cy.getElementById(node.id);
        element.scratch("_kgColors", node.colors);
        const at = seeds?.[node.id];
        if (at) element.position(at);
      }
    });
    // A layer shown again over a grown graph starts from its own viewport.
    if (switching && initial && memory.viewport && cy.width() > 0 && cy.height() > 0) cy.viewport(memory.viewport);
    if (nodes.length === 0 || !layouts) {
      setArranging(false);
      return;
    }
    if (!initial) setArranging(true);
    layouts.run(
      initial ? { ...request, initial } : request,
      (positions) => {
        if (cyRef.current !== cy) return;
        memory.placed = new Map(Object.entries(positions));
        if (initial && !big) cy.layout({ name: "preset", positions, fit: false, animate: true, animationDuration: 300 }).run();
        else {
          cy.batch(() => {
            cy.nodes().forEach((n) => {
              const at = positions[n.id()];
              if (at) n.position(at);
            });
          });
        }
        if (!initial) fit();
        setArranging(false);
      },
      (message) => {
        if (cyRef.current !== cy) return;
        // Something is better than nothing: a grid (a warm start keeps its seeds).
        if (!initial) {
          cy.layout({ name: "grid", fit: false }).run();
          fit();
        }
        setLayoutError(message);
        setArranging(false);
      }
    );
  }, [nodes, edges, layer, groups]);

  // Selection and highlights.
  useEffect(() => {
    const cy = cyRef.current;
    if (!cy) return;
    cy.batch(() => {
      cy.elements().removeClass("focus near faded hit dim");
      for (const id of highlightIds) cy.getElementById(id).addClass("hit");
      if (!selectedId || cy.getElementById(selectedId).empty()) {
        // What was found or marked stands out from the rest.
        const hits = cy.nodes(".hit");
        if (hits.nonempty()) cy.elements().not(hits).addClass("dim");
        return;
      }
      const node = cy.getElementById(selectedId);
      const hood = node.closedNeighborhood();
      cy.elements().not(hood).addClass("faded");
      hood.addClass("near");
      node.addClass("focus");
    });
  }, [selectedId, highlightIds, nodes, edges]);

  // A new selection (or the layout it waited for) brings the node into view; a refetch does not.
  // Letting go of it goes back to the whole graph, unless the user had moved elsewhere.
  const visited = useRef(false);
  useEffect(() => {
    const cy = cyRef.current;
    if (!cy || arranging) return;
    const node = selectedId ? cy.getElementById(selectedId) : null;
    if (node?.nonempty()) {
      visited.current = true;
      centreOn(cy, node, clearRef.current, 420);
    } else if (!selectedId && visited.current) {
      visited.current = false;
      if (wholeRef.current) fitGraph(cy, clearRef.current, 420);
    }
  }, [selectedId, arranging, covered]);
  // The legend opened or folded: the whole graph, if that is what is looked at, takes the room it leaves.
  useEffect(() => {
    const cy = cyRef.current;
    if (painterRef.current) {
      const zoom = zoomRef.current;
      painterRef.current.reserved = { right: legendWidth, bottom: cy ? coveredPixels(cy, covered) : 0, topCorner: layer === "similarity" && legendWidth === 0 ? FOLDED_LEGEND : NOTHING, corner: { width: (zoom?.offsetWidth ?? 0) + 16, height: (zoom?.offsetHeight ?? 0) + 16 } };
      painterRef.current.refresh();
    }
    if (cy && wholeRef.current && chosenRef.current === null && topologyRef.current !== null) fitGraph(cy, clearRef.current, 320);
  }, [legendWidth, covered, layer]);

  // The view shown again: the container has its size back.
  useEffect(() => {
    const cy = cyRef.current;
    if (!active || !cy) return;
    cy.resize();
    fitRef.current.whenSized({ width: () => cy.width(), height: () => cy.height(), fit: () => fitGraph(cy, clearRef.current) });
  }, [active]);

  const zoomBy = (factor: number) => {
    const cy = cyRef.current;
    if (!cy) return;
    wholeRef.current = false;
    const zoom = Math.min(cy.maxZoom(), Math.max(cy.minZoom(), cy.zoom() * factor));
    const ratio = zoom / cy.zoom();
    const [x, y] = [cy.width() / 2, cy.height() / 2];
    moveTo(cy, zoom, { x: x - (x - cy.pan().x) * ratio, y: y - (y - cy.pan().y) * ratio }, 220);
  };
  const showAll = () => {
    const cy = cyRef.current;
    if (!cy) return;
    wholeRef.current = true;
    fitGraph(cy, clearRef.current, 420);
  };

  return (
    <div className="relative h-full w-full select-none">
      <div className={cn("absolute inset-0 transition-opacity duration-300 ease-out motion-reduce:transition-none", arranging ? "opacity-0" : "opacity-100")}>
        <canvas ref={underRef} aria-hidden className="pointer-events-none absolute inset-0 h-full w-full" />
        <div ref={containerRef} className="absolute inset-0" />
        <canvas ref={overRef} aria-hidden className="pointer-events-none absolute inset-0 h-full w-full" />
      </div>
      {layoutError && (
        <p role="status" className="pointer-events-none absolute bottom-4 left-4 max-w-[min(20rem,calc(100%-10rem))] text-micro text-neutral-500">
          The graph could not be arranged ({layoutError}): it is shown as a grid.
        </p>
      )}
      {arranging && (
        <div role="status" className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-3 text-ui text-neutral-400">
          <ActivityPulse size={18} /> Arranging {nodes.length.toLocaleString("en-US")} {itemNoun}…
        </div>
      )}
      <div
        ref={zoomRef}
        role="group"
        aria-label="Zoom"
        className="absolute bottom-3 right-3 flex items-center gap-0.5 rounded-lg bg-neutral-900 p-0.5 shadow-md short:bottom-2 short:right-2"
      >
        <IconButton label="Zoom out" onClick={() => zoomBy(1 / 1.4)}>
          <Minus size={14} />
        </IconButton>
        <IconButton label="Zoom in" onClick={() => zoomBy(1.4)}>
          <Plus size={14} />
        </IconButton>
        <IconButton label="Fit the graph" onClick={showAll}>
          <Maximize size={13} />
        </IconButton>
      </div>
    </div>
  );
};

export default KnowledgeGraphCanvas;
