import React, { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";

import { useElementWidth } from "../../hooks/use-element-width";
import { cn } from "../../lib/cn";
import {
  agentColor,
  formatPeriod,
  formatPeriodLong,
  PARTLY_UNPRICED_NOTE,
  sumCostFigures,
  type CostFigure
} from "../../lib/usage-history-format";
import { labelForAgent } from "../topbar/usage-format";
import { buildChart, labelledPeriods, periodAt, tooltipPosition, valueToShare } from "./usage-chart.logic";
import type { UsageSeries } from "./usage-view.logic";

export interface UsageChartProps {
  periods: readonly string[];
  resolution: "hour" | "day";
  timeZone: string;
  /** One per agent, in the order the tooltip lists them. */
  series: readonly UsageSeries[];
  format: (value: number) => string;
  /** A y-axis label given the tick step (its decimals follow the step); `format` when absent. */
  formatTick?: (value: number, step: number) => string;
  ariaLabel: string;
  /** The plot's height class (the y gutter follows it). */
  heightClass?: string;
  /** The one agent to bring forward: the others fade (its name is pointed at in the legend). */
  highlight?: string | null;
}

/** Room for one x label; how many fit follows the plot's width. */
const LABEL_PX = 64;
const labelRoom = (width: number) => Math.max(2, Math.floor(width / LABEL_PX));

/**
 * One stacked column per day or hour, each agent in its own colour, on a quiet nice scale.
 * Pointing at, tapping or arrowing to a period reads out every agent's figure in it; a tapped
 * readout stays until the next tap elsewhere, so a finger never covers what it asked for.
 */
export const UsageChart: React.FC<UsageChartProps> = ({
  periods,
  resolution,
  timeZone,
  series,
  format,
  formatTick,
  ariaLabel,
  heightClass = "h-56",
  highlight = null
}) => {
  const { scale, columns } = useMemo(
    () => buildChart(series.map((s) => ({ id: s.agent, values: s.values })), periods.length),
    [series, periods.length]
  );
  const [plotWidthRef, room] = useElementWidth<HTMLDivElement, number>(labelRoom);
  const labels = labelledPeriods(periods.length, room ?? 4);
  const [active, setActive] = useState<number | null>(null);
  const shown = active !== null && active < periods.length ? active : null;

  return (
    <div className="flex min-w-0 gap-2">
      <div aria-hidden className={cn("relative w-11 shrink-0 sm:w-12", heightClass)}>
        {scale.ticks.map((tick) => (
          <span
            key={tick}
            className="absolute right-0 translate-y-1/2 whitespace-nowrap text-micro tabular-nums text-neutral-500"
            style={{ bottom: `${valueToShare(tick, scale.max) * 100}%` }}
          >
            {tick === 0 ? "0" : formatTick ? formatTick(tick, scale.step) : format(tick)}
          </span>
        ))}
      </div>
      <div ref={plotWidthRef} className="min-w-0 flex-1">
        <Plot
          periods={periods}
          resolution={resolution}
          timeZone={timeZone}
          series={series}
          format={format}
          ariaLabel={ariaLabel}
          heightClass={heightClass}
          active={shown}
          onActive={setActive}
        >
          {scale.ticks.map((tick) => (
            <span
              key={tick}
              aria-hidden
              className={cn("absolute inset-x-0 h-px", tick === 0 ? "bg-neutral-700" : "bg-neutral-800/80")}
              style={{ bottom: `${valueToShare(tick, scale.max) * 100}%` }}
            />
          ))}
          <div role="img" aria-label={ariaLabel} className="absolute inset-0 flex">
            {columns.map((column, i) => (
              <div key={i} className="flex h-full min-w-0 flex-1 justify-center">
                <div
                  className={cn(
                    "relative h-full w-[72%] max-w-6 transition-opacity duration-150 motion-reduce:transition-none",
                    shown !== null && shown !== i && "opacity-35"
                  )}
                >
                  {column.segments.map((segment, at) => (
                    <span
                      key={segment.id}
                      className={cn(
                        "absolute inset-x-0 transition-[height,bottom,opacity] duration-300 ease-out-expo motion-reduce:transition-none",
                        at === column.segments.length - 1 && "rounded-t-[3px]",
                        highlight !== null && highlight !== segment.id && "opacity-20"
                      )}
                      style={{
                        bottom: `${segment.from * 100}%`,
                        // The 2px of ground between two agents; the top one keeps its full height.
                        height: at === column.segments.length - 1 ? `max(1px, ${segment.height * 100}%)` : `max(1px, calc(${segment.height * 100}% - 2px))`,
                        backgroundColor: agentColor(segment.id)
                      }}
                    />
                  ))}
                  {/* Usage with no known price is not zero cost: a grey mark on the baseline. */}
                  {column.segments.length === 0 && series.some((s) => (s.unpriced?.[i] ?? "none") !== "none") ? (
                    <span className="absolute inset-x-0 bottom-0 h-1 rounded-t-[2px] bg-neutral-600" />
                  ) : null}
                </div>
              </div>
            ))}
          </div>
        </Plot>
        <div aria-hidden className="relative mt-1.5 h-4 text-micro tabular-nums text-neutral-500">
          {labels.map((i) => {
            const centre = ((i + 0.5) / periods.length) * 100;
            // The outer labels stay inside the plot instead of hanging off its edges.
            const edge = periods.length > 2 && (centre < 4 ? "left" : centre > 96 ? "right" : null);
            return (
              <span
                key={i}
                className={cn("absolute whitespace-nowrap", !edge && "-translate-x-1/2", shown === i && "text-neutral-200")}
                style={edge === "left" ? { left: 0 } : edge === "right" ? { right: 0 } : { left: `${centre}%` }}
              >
                {formatPeriod(periods[i]!, resolution, timeZone)}
              </span>
            );
          })}
        </div>
      </div>
    </div>
  );
};

const Plot: React.FC<{
  periods: readonly string[];
  resolution: "hour" | "day";
  timeZone: string;
  series: readonly UsageSeries[];
  format: (value: number) => string;
  ariaLabel: string;
  heightClass: string;
  active: number | null;
  onActive: (period: number | null) => void;
  children: React.ReactNode;
}> = ({ periods, resolution, timeZone, series, format, ariaLabel, heightClass, active, onActive, children }) => {
  // The tooltip's position follows the pointer through CSS variables, without a render.
  const plotRef = useRef<HTMLDivElement | null>(null);
  const tooltipRef = useRef<HTMLDivElement | null>(null);
  const pointerRef = useRef<{ x: number; y: number } | null>(null);
  const hintId = useId();

  const place = useCallback(() => {
    const plot = plotRef.current;
    const tooltip = tooltipRef.current;
    if (!plot || !tooltip || active === null) return;
    // The pointer's height, over the middle of the period it reads.
    const x = ((active + 0.5) / Math.max(1, periods.length)) * plot.clientWidth;
    const at = tooltipPosition(
      { x, y: pointerRef.current?.y ?? 0 },
      { width: tooltip.offsetWidth, height: tooltip.offsetHeight },
      { width: plot.clientWidth, height: plot.clientHeight }
    );
    plot.style.setProperty("--usage-tip-x", `${at.x}px`);
    plot.style.setProperty("--usage-tip-y", `${at.y}px`);
  }, [active, periods.length]);

  useLayoutEffect(() => {
    if (active === null) return undefined;
    place();
    const plot = plotRef.current;
    const tooltip = tooltipRef.current;
    if (!plot || !tooltip || typeof ResizeObserver === "undefined") return undefined;
    const observer = new ResizeObserver(place);
    observer.observe(plot);
    observer.observe(tooltip);
    return () => observer.disconnect();
  }, [active, place]);

  // A touch readout has no hover to end it: the next press outside the chart does.
  useEffect(() => {
    if (active === null) return undefined;
    const onDown = (event: PointerEvent) => {
      if (!plotRef.current?.contains(event.target as Node | null)) onActive(null);
    };
    document.addEventListener("pointerdown", onDown, true);
    return () => document.removeEventListener("pointerdown", onDown, true);
  }, [active, onActive]);

  const onPointer = (event: React.PointerEvent<HTMLDivElement>) => {
    const plot = plotRef.current;
    if (!plot || periods.length === 0) return;
    const bounds = plot.getBoundingClientRect();
    if (bounds.width === 0) return;
    pointerRef.current = { x: event.clientX - bounds.left, y: Math.min(bounds.height, Math.max(0, event.clientY - bounds.top)) };
    onActive(periodAt((event.clientX - bounds.left) / bounds.width, periods.length));
    place();
  };
  const onPointerLeave = (event: React.PointerEvent<HTMLDivElement>) => {
    if (event.pointerType !== "touch") onActive(null);
  };
  const onKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (periods.length === 0) return;
    const last = periods.length - 1;
    const next =
      event.key === "ArrowLeft"
        ? Math.max(0, (active ?? periods.length) - 1)
        : event.key === "ArrowRight"
          ? Math.min(last, (active ?? -1) + 1)
          : event.key === "Home"
            ? 0
            : event.key === "End"
              ? last
              : event.key === "Escape" && active !== null
                ? null
                : undefined;
    if (next === undefined) return;
    event.preventDefault();
    event.stopPropagation();
    pointerRef.current = null;
    onActive(next);
  };

  const period = active === null ? undefined : periods[active];
  // On cost, a period whose usage has no known price reads "Unpriced", and a partly priced one "+".
  const figureAt = (s: UsageSeries, i: number): CostFigure => {
    const unpriced = s.unpriced?.[i] ?? "none";
    return { usd: unpriced === "all" ? null : (s.values[i] ?? 0), unpriced };
  };
  const readout = (figure: CostFigure) => {
    if (figure.unpriced === "all") return <span className="tabular-nums text-neutral-400">Unpriced</span>;
    const partly = figure.unpriced === "some";
    return (
      <span className="font-medium tabular-nums text-neutral-50" title={partly ? PARTLY_UNPRICED_NOTE : undefined}>
        {format(figure.usd ?? 0)}
        {partly ? "+" : ""}
      </span>
    );
  };
  const total = active === null ? null : sumCostFigures(series.map((s) => figureAt(s, active)));

  return (
    <div
      ref={plotRef}
      data-usage-chart
      role="group"
      tabIndex={0}
      aria-label={ariaLabel}
      aria-describedby={hintId}
      className={cn(
        "relative touch-pan-y rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-accent focus-visible:ring-offset-4 focus-visible:ring-offset-neutral-950",
        heightClass
      )}
      onPointerMove={onPointer}
      onPointerDown={onPointer}
      onPointerLeave={onPointerLeave}
      onKeyDown={onKeyDown}
      onBlur={() => onActive(null)}
    >
      <span id={hintId} className="sr-only">
        Left and right arrow keys read one {resolution} at a time.
      </span>
      {children}
      {active === null || period === undefined ? null : (
        <div
          ref={tooltipRef}
          role="status"
          data-usage-readout
          className="pointer-events-none absolute left-0 top-0 z-10 min-w-[10rem] max-w-full rounded-lg bg-neutral-900 px-3 py-2 text-xs shadow-lg ring-1 ring-neutral-700/70"
          style={{ transform: "translate(var(--usage-tip-x, 0px), var(--usage-tip-y, 0px))" }}
        >
          <div className="mb-1.5 flex items-baseline justify-between gap-4 text-neutral-400">
            <span>{formatPeriodLong(period, resolution, timeZone)}</span>
          </div>
          {series.map((s) => (
            <div key={s.agent} className="flex items-center justify-between gap-6 leading-5">
              <span className="inline-flex min-w-0 items-center gap-2 text-neutral-400">
                <span aria-hidden className="h-0.5 w-2.5 shrink-0 rounded-full" style={{ backgroundColor: agentColor(s.agent) }} />
                <span className="truncate">{labelForAgent(s.agent)}</span>
              </span>
              {readout(figureAt(s, active))}
            </div>
          ))}
          {series.length > 1 && total ? (
            <div className="mt-1 flex items-center justify-between gap-6 border-t border-neutral-800 pt-1 leading-5">
              <span className="text-neutral-400">Total</span>
              {readout(total)}
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
};
