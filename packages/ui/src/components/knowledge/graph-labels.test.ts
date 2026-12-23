import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { placeLabels, wrapLabel, type LabelBox } from "./graph-labels.ts";

const label = (id: string, x: number, y: number, extra: Partial<LabelBox> = {}): LabelBox => ({ id, x, y, r: 10, width: 80, height: 14, priority: 1, ...extra });
const boxOf = (l: LabelBox, places: ReturnType<typeof placeLabels>) => {
  const at = places.get(l.id)!;
  return { left: l.x + at.dx, top: l.y + at.dy, right: l.x + at.dx + l.width, bottom: l.y + at.dy + l.height };
};

describe("the graph's names", () => {
  it("never cover each other or another dot, however crowded; the most important are kept", () => {
    const labels = Array.from({ length: 120 }, (_, i) => label(`n${i}`, (i % 12) * 34, Math.floor(i / 12) * 52, { priority: i === 65 ? 10 : 1 }));
    const places = placeLabels(labels, labels);
    assert.ok(places.has("n65"), "the most important one has its name");
    assert.ok(places.size > 1 && places.size < labels.length, "some fit, not all");
    const shown = labels.filter((l) => places.has(l.id));
    for (const a of shown) {
      const box = boxOf(a, places);
      const overlaps = (other: { left: number; top: number; right: number; bottom: number }) =>
        box.left < other.right && box.right > other.left && box.top < other.bottom && box.bottom > other.top;
      for (const b of shown) assert.ok(a === b || !overlaps(boxOf(b, places)), `${a.id} over ${b.id}`);
      for (const dot of labels) assert.ok(dot === a || !overlaps({ left: dot.x - dot.r, top: dot.y - dot.r, right: dot.x + dot.r, bottom: dot.y + dot.r }), `${a.id} over the dot ${dot.id}`);
    }
  });

  it("a landmark with no room round it lies over a few smaller dots, never over its equals or another name", () => {
    const ring = (r: number) => Array.from({ length: 24 }, (_, i) => ({ ...label(`s${i}`, Math.cos((i * Math.PI) / 12) * 26, Math.sin((i * Math.PI) / 12) * 26), r }));
    const hub = label("hub", 0, 0, { r: 12, priority: 9 });
    const small = [hub, ...ring(4)];
    assert.ok(!placeLabels([hub], small).has("hub"), "no free place");
    assert.equal(placeLabels([{ ...hub, over: 24 }], small).get("hub")?.over, true);
    assert.ok(!placeLabels([{ ...hub, over: 1 }], small).has("hub"), "more dots under it than it may cover");
    assert.ok(!placeLabels([{ ...hub, over: 24 }], [hub, ...ring(12)]).has("hub"), "dots as large as its own");
    assert.ok(!placeLabels([{ ...hub, over: 24 }], small, [{ left: -200, top: -200, right: 200, bottom: 200 }]).has("hub"), "a name is there already");
  });

  it("the selected one always has its name, and the others make way for it", () => {
    const crowd = [label("a", 0, 0, { priority: 5 }), label("b", 24, 0, { priority: 5 }), label("chosen", 12, 20, { priority: 0, force: true })];
    assert.ok(placeLabels(crowd, crowd).has("chosen"));
    assert.ok(!placeLabels([{ ...crowd[2]!, force: false }], [crowd[0]!, crowd[1]!], [{ left: -200, top: -200, right: 200, bottom: 200 }]).has("chosen"), "without room it is left out");
  });

  it("take a place the edge of the view does not cut, when there is one", () => {
    const edge = label("edge", 12, 100);
    const view = { left: 0, top: 0, right: 300, bottom: 200 };
    const box = boxOf(edge, placeLabels([edge], [edge], [], view));
    assert.ok(box.left >= view.left && box.right <= view.right, JSON.stringify(box));
  });

  it("wrap between words and cut what is left with an ellipsis", () => {
    const measure = (text: string) => text.length;
    assert.deepEqual(wrapLabel("Pricing page teardown", 14, 2, measure), ["Pricing page", "teardown"]);
    assert.deepEqual(wrapLabel("Pricing page teardown and a lot more", 14, 2, measure), ["Pricing page", "teardown and…"]);
    assert.deepEqual(wrapLabel("Supercalifragilistic words", 10, 2, measure), ["Supercali…"]);
    assert.deepEqual(wrapLabel("Short", 10, 1, measure), ["Short"]);
  });
});
