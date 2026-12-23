// Geometry of the Usage view's trend chart: a "nice" y scale and one stacked column per
// period (every agent's share of that day or hour, summing to its total), as shares of the
// plot's height, so the chart resizes without being measured again.

/** Target number of intervals on the y axis. */
const TICK_COUNT = 4;

export interface ChartPoint {
  x: number;
  y: number;
}

export interface ChartScale {
  max: number;
  ticks: number[];
  /** The distance between ticks (0 with nothing to show): axis labels take their decimals from it. */
  step: number;
}

/** Ticks 0, step, 2·step … covering `peak`, with a 1/2/5 × 10ⁿ step for ~`count` intervals. */
function niceScale(peak: number, count = TICK_COUNT): ChartScale {
  if (!(peak > 0) || !Number.isFinite(peak)) return { max: 0, ticks: [0], step: 0 };
  const rawStep = peak / count;
  const magnitude = 10 ** Math.floor(Math.log10(rawStep));
  const normalized = rawStep / magnitude;
  const step = (normalized > 5 ? 10 : normalized > 2 ? 5 : normalized > 1 ? 2 : 1) * magnitude;
  const max = Math.ceil(peak / step - 1e-9) * step;
  const ticks: number[] = [];
  for (let i = 0; i * step <= max + step * 1e-6; i += 1) ticks.push(i * step);
  return { max, ticks, step };
}

/** `value` as a share (0–1) of the plot's height on a scale topping out at `max`. */
export function valueToShare(value: number, max: number): number {
  return max <= 0 ? 0 : Math.min(1, Math.max(0, value / max));
}

export interface ChartSeriesInput {
  id: string;
  values: readonly number[];
}

export interface ChartSegment {
  id: string;
  /** Where it starts and how tall it is, as shares (0–1) of the plot's height from the baseline. */
  from: number;
  height: number;
}

export interface ChartColumn {
  total: number;
  /** Bottom to top; a series with nothing in the period has none. */
  segments: ChartSegment[];
}

export interface ChartGeometry {
  scale: ChartScale;
  /** One per period. */
  columns: ChartColumn[];
}

/**
 * Stacked columns on one scale over the largest period total. The series with the largest
 * window total sits on the baseline in every column, where its heights compare exactly.
 */
export function buildChart(series: readonly ChartSeriesInput[], periods: number): ChartGeometry {
  const total = (values: readonly number[]) => values.reduce((sum, v) => sum + v, 0);
  const stack = [...series].sort((a, b) => total(b.values) - total(a.values));
  const totals = Array.from({ length: periods }, (_, i) => stack.reduce((sum, s) => sum + Math.max(0, s.values[i] ?? 0), 0));
  const scale = niceScale(Math.max(0, ...totals));
  const columns = totals.map((sum, i) => {
    let from = 0;
    const segments: ChartSegment[] = [];
    for (const s of stack) {
      const height = valueToShare(s.values[i] ?? 0, scale.max);
      if (height <= 0) continue;
      segments.push({ id: s.id, from, height });
      from += height;
    }
    return { total: sum, segments };
  });
  return { scale, columns };
}

/** The period under a pointer at `fraction` (0–1) of the plot's width: each owns an equal band. */
export function periodAt(fraction: number, periods: number): number {
  if (periods <= 1) return 0;
  return Math.min(periods - 1, Math.max(0, Math.floor(fraction * periods)));
}

/** Which periods carry an x label: at most `max`, evenly spaced, always the latest one. */
export function labelledPeriods(periods: number, max: number): number[] {
  if (periods <= 0) return [];
  const step = Math.max(1, Math.ceil(periods / Math.max(1, max)));
  const out: number[] = [];
  for (let i = periods - 1; i >= 0; i -= step) out.unshift(i);
  return out;
}

/**
 * Where the tooltip goes: right of / below the pointer by `gap`, flipped left / above when
 * it would overflow the plot, then clamped inside it.
 */
export function tooltipPosition(
  pointer: ChartPoint,
  tooltip: { width: number; height: number },
  plot: { width: number; height: number },
  gap = 12
): ChartPoint {
  const left = pointer.x + gap + tooltip.width <= plot.width ? pointer.x + gap : pointer.x - gap - tooltip.width;
  const top = pointer.y + gap + tooltip.height <= plot.height ? pointer.y + gap : pointer.y - gap - tooltip.height;
  return {
    x: Math.min(Math.max(0, left), Math.max(0, plot.width - tooltip.width)),
    y: Math.min(Math.max(0, top), Math.max(0, plot.height - tooltip.height))
  };
}
