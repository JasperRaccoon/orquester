import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { formatUsdTick } from "../../lib/usage-history-format";
import { buildChart, labelledPeriods, periodAt } from "./usage-chart.logic";

const scaleOf = (peak: number) => buildChart([{ id: "a", values: [peak] }], 1).scale;

describe("buildChart", () => {
  it("covers the peak with a 1/2/5 step", () => {
    assert.deepEqual(scaleOf(87), { max: 100, ticks: [0, 50, 100], step: 50 });
    assert.deepEqual(scaleOf(1234), { max: 1500, ticks: [0, 500, 1000, 1500], step: 500 });
    assert.deepEqual(scaleOf(0.03), { max: 0.03, ticks: [0, 0.01, 0.02, 0.03], step: 0.01 });
    assert.deepEqual(scaleOf(0), { max: 0, ticks: [0], step: 0 }, "nothing to show");
  });

  it("labels a tiny cost axis with the decimals its step needs, not <$0.01 on every tick", () => {
    const scale = scaleOf(0.003);
    assert.deepEqual(scale.ticks.slice(1).map((t) => formatUsdTick(t, scale.step)), ["$0.001", "$0.002", "$0.003"]);
    const large = scaleOf(1234);
    assert.equal(formatUsdTick(large.ticks[3]!, large.step), "$1,500");
  });

  it("stacks each period to its total, the largest series on the baseline of every column", () => {
    const chart = buildChart(
      [
        { id: "small", values: [10, 20, 0] },
        { id: "big", values: [40, 80, 0] }
      ],
      3
    );
    assert.equal(chart.scale.max, 100, "the scale covers the tallest stack, not the tallest series");
    assert.deepEqual(chart.columns[1], {
      total: 100,
      segments: [
        { id: "big", from: 0, height: 0.8 },
        { id: "small", from: 0.8, height: 0.2 }
      ]
    });
    assert.deepEqual(chart.columns[2], { total: 0, segments: [] }, "an idle period draws nothing");
  });
});

describe("the x axis", () => {
  it("gives each period an equal band, edges included", () => {
    assert.deepEqual([0, 0.24, 0.25, 0.99, 1].map((f) => periodAt(f, 4)), [0, 0, 1, 3, 3]);
  });

  it("labels at most as many periods as fit, and always the latest", () => {
    assert.deepEqual(labelledPeriods(7, 8), [0, 1, 2, 3, 4, 5, 6]);
    assert.deepEqual(labelledPeriods(30, 5), [5, 11, 17, 23, 29]);
    assert.deepEqual(labelledPeriods(0, 5), []);
  });
});
