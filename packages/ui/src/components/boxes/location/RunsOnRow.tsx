import React, { useEffect, useReducer } from "react";
import { Apple, Cpu, House, Monitor, Plus, RefreshCw, Server } from "lucide-react";
import type { BoxKind, BoxLocationRequest, BoxProviderId } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { useAppStore } from "../../../store/app";
import { loadBoxKinds, loadBoxOffers, loadBoxProviders, useBoxKinds, useBoxProviders } from "../../../lib/boxes/store";
import { useBoxesEnabled } from "../../../lib/boxes/hooks";
import { formatLifetime } from "../../../lib/boxes/format";
import { boxesErrorText } from "../../../lib/boxes/errors";
import { ActivityPulse, Button, Select } from "../../ui";
import {
  RUNS_ON_INITIAL,
  imageOptions,
  kindCards,
  lifetimeOptions,
  offersRequest,
  placementSelects,
  regionOptions,
  runsInBox,
  runsOnLocation,
  runsOnReady,
  runsOnReducer,
  runsOnSummary,
  sizeOptionLabel,
  sizeOptions,
  selectedSize,
  sizeSpecs,
  unrentedKinds,
  type RunsOnAction,
  type RunsOnState
} from "./runs-on.logic";

const KIND_ICON: Record<BoxKind, React.ReactNode> = {
  linux: <Server size={14} />,
  "linux-gpu": <Cpu size={14} />,
  windows: <Monitor size={14} />,
  "windows-gpu": <Cpu size={14} />,
  macos: <Apple size={14} />
};

const errorText = (err: unknown): string => boxesErrorText(err, "Could not load the offers.");

export interface RunsOn {
  /** The plugin is on: the row shows. */
  enabled: boolean;
  state: RunsOnState;
  dispatch: React.Dispatch<RunsOnAction>;
  /** `CreateProjectRequest.location`; undefined for this host (the request then omits it). */
  location: BoxLocationRequest | undefined;
  /** A box was chosen. */
  inBox: boolean;
  /** The choice is complete (this host always is). */
  ready: boolean;
}

/**
 * The Runs on choice of one dialog: refreshes the kinds and providers each
 * time the dialog opens (while the plugin is on), follows changes to them,
 * reads offers when a provider is picked, and starts over on close.
 */
export function useRunsOn(open: boolean): RunsOn {
  const enabled = useBoxesEnabled();
  const api = useAppStore((s) => s.api);
  const kinds = useBoxKinds();
  const [state, dispatch] = useReducer(runsOnReducer, RUNS_ON_INITIAL);
  const active = open && enabled;

  useEffect(() => {
    if (!active) {
      dispatch({ type: "reset" });
      return;
    }
    if (!api) return;
    // Availability is daemon state (a provider connected elsewhere): read it fresh per open.
    void loadBoxKinds(api).catch(() => undefined);
    void loadBoxProviders(api).catch(() => undefined);
  }, [active, api]);

  useEffect(() => {
    if (kinds) dispatch({ type: "kinds", kinds });
  }, [kinds]);

  const request = offersRequest(state);
  const provider = request?.provider;
  const kind = request?.kind;
  useEffect(() => {
    if (!api || !provider || !kind) return;
    let current = true;
    loadBoxOffers(api, provider, kind)
      .then((offers) => current && dispatch({ type: "offers-loaded", offers }))
      .catch((err: unknown) => current && dispatch({ type: "offers-failed", provider, kind, message: errorText(err) }));
    return () => {
      current = false;
    };
  }, [api, provider, kind]);

  const location = active ? (runsOnLocation(state) ?? undefined) : undefined;
  return {
    enabled,
    state,
    dispatch,
    location,
    inBox: active && runsInBox(state),
    ready: !active || runsOnReady(state)
  };
}

const LocationCard: React.FC<{
  title: string;
  description: React.ReactNode;
  icon: React.ReactNode;
  selected: boolean;
  disabled?: boolean;
  /** Why it cannot be chosen: read on the card, and its tooltip. */
  reason?: string;
  onSelect: () => void;
}> = ({ title, description, icon, selected, disabled, reason, onSelect }) => (
  <button
    type="button"
    role="radio"
    aria-checked={selected}
    // A disabled button shows no tooltip in most browsers: aria-disabled keeps it hoverable.
    aria-disabled={disabled || undefined}
    title={reason}
    onClick={() => {
      if (!disabled) onSelect();
    }}
    className={cn(
      "flex min-w-0 flex-col items-start gap-0.5 rounded-lg border px-3 py-2.5 text-left transition-[color,background-color,border-color] duration-150",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
      selected
        ? "border-accent bg-accent-solid/10"
        : disabled
          ? "cursor-not-allowed border-neutral-800"
          : "border-neutral-800 can-hover:hover:border-neutral-600 can-hover:hover:bg-neutral-800/30"
    )}
  >
    <span
      className={cn(
        "flex w-full min-w-0 items-center gap-1.5 text-ui font-medium",
        disabled ? "text-neutral-500" : "text-neutral-100"
      )}
    >
      <span aria-hidden className={cn("shrink-0", selected ? "text-accent" : disabled ? "text-neutral-600" : "text-neutral-400")}>
        {icon}
      </span>
      <span className="truncate" title={title}>
        {title}
      </span>
    </span>
    <span className={cn("w-full min-w-0 text-xs tabular-nums text-neutral-500", reason && "line-clamp-2")}>{reason ?? description}</span>
  </button>
);

/** One of the box's choices: its name over the platform's own picker. */
const Choice: React.FC<{ label: string; hint?: string; className?: string } & React.SelectHTMLAttributes<HTMLSelectElement>> = ({
  label,
  hint,
  className,
  children,
  ...select
}) => (
  <label className={cn("block min-w-0 space-y-1.5", className)}>
    <span className="block text-xs font-medium text-neutral-300">{label}</span>
    <Select aria-label={label} {...select}>
      {children}
    </Select>
    {hint ? <span className="block text-xs tabular-nums text-neutral-500">{hint}</span> : null}
  </label>
);

/** The summary's first sentence is the price; the rest says how long it is paid. */
function splitSummary(text: string): { price: string; rest: string } {
  const at = text.indexOf(". ");
  return at < 0 ? { price: text, rest: "" } : { price: text.slice(0, at + 1), rest: text.slice(at + 2) };
}

/**
 * The New project dialog's "Runs on" row: This host, one card per box kind,
 * "Set up more…"; a chosen kind reveals what it will cost, then its provider,
 * region (or OS image), size and lifetime. Renders nothing while the plugin is off.
 */
export const RunsOnRow: React.FC<{
  runsOn: RunsOn;
  disabled?: boolean;
  onSetUpMore: () => void;
}> = ({ runsOn, disabled, onSetUpMore }) => {
  const kinds = useBoxKinds();
  const providers = useBoxProviders();
  if (!runsOn.enabled) return null;
  const { state, dispatch } = runsOn;
  const cards = kindCards(kinds, providers);
  const unrented = unrentedKinds(kinds);
  const availability = kinds?.find((entry) => entry.kind === state.choice);
  const providerLabel = (id: string) => providers?.find((provider) => provider.id === id)?.label ?? id;
  const sizes = sizeOptions(state);
  const chosenSize = selectedSize(state);
  const regions = regionOptions(state);
  const images = imageOptions(state);
  const placement = placementSelects(state);
  const summary = runsOnSummary(state);
  const lifetimes = lifetimeOptions(state.maxLifetimeMinutes);
  const offersLoading = state.offers.status === "loading";

  const cost = summary ? splitSummary(summary.text) : null;
  // An odd one out leaves the size, the longest label, a row of its own.
  const fields = 2 + Number(placement.region) + Number(placement.image) + Number(lifetimes.length > 0);
  const nothing = <option value="">{offersLoading ? "Loading…" : "None"}</option>;

  return (
    <div className="space-y-3" aria-disabled={disabled || undefined}>
      <div className="space-y-1.5">
        <div className="flex items-center justify-between gap-2">
          <span id="runs-on-label" className="text-xs font-medium text-neutral-300">
            Runs on
          </span>
          <Button
            size="sm"
            variant="ghost"
            className="-my-1 -mr-2.5 text-neutral-400"
            disabled={disabled}
            title="Connect a provider or add a machine in the plugin's settings"
            onClick={onSetUpMore}
          >
            <Plus size={12} aria-hidden />
            Set up more…
          </Button>
        </div>
        {/* Two across on a phone, where a third of the width cannot hold a kind's name and price. */}
        <div role="radiogroup" aria-labelledby="runs-on-label" className="grid grid-cols-2 gap-2 sm:grid-cols-3">
          <LocationCard
            title="This host"
            description="The Orquester server"
            icon={<House size={14} />}
            selected={state.choice === "host"}
            disabled={disabled}
            onSelect={() => dispatch({ type: "host" })}
          />
          {cards.map((card) => (
            <LocationCard
              key={card.kind}
              title={card.label}
              description={
                <>
                  {card.price && <span className="block truncate text-neutral-300">{card.price}</span>}
                  {card.providers && (
                    <span className="block truncate" title={card.providers}>
                      {card.providers}
                    </span>
                  )}
                </>
              }
              icon={KIND_ICON[card.kind]}
              selected={state.choice === card.kind}
              disabled={disabled || card.disabled}
              reason={card.reason ?? undefined}
              onSelect={() => {
                const entry = kinds?.find((k) => k.kind === card.kind);
                if (entry) dispatch({ type: "kind", availability: entry });
              }}
            />
          ))}
        </div>
        {unrented && <p className="text-pretty text-xs text-neutral-500">{unrented}</p>}
      </div>

      {state.choice !== "host" && (
        <div className="space-y-3 animate-rise motion-reduce:animate-none">
          {offersLoading && (
            <p role="status" className="flex items-center gap-2 text-xs text-neutral-400">
              <ActivityPulse size={10} /> Loading sizes and prices…
            </p>
          )}
          {state.offers.status === "error" && (
            <div role="alert" className="flex items-center gap-2 text-xs text-danger">
              <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{state.offers.message}</span>
              <Button size="sm" variant="secondary" onClick={() => dispatch({ type: "retry-offers" })}>
                <RefreshCw size={12} aria-hidden /> Retry
              </Button>
            </div>
          )}
          {state.offers.status === "ready" && sizes.length === 0 && (
            <p className="text-xs text-warn">This provider offers no sizes for this kind right now.</p>
          )}

          {/* Above the choices, so what it costs is read (and seen moving) before Create, on a phone too. */}
          {summary && cost && (
            <div role="note" className="rounded-lg bg-neutral-800/50 px-3 py-2.5 text-xs">
              <span className="block text-sm font-medium tabular-nums text-neutral-50">{cost.price}</span>{" "}
              <span className="block text-pretty text-neutral-400">
                {cost.rest}
              </span>
            </div>
          )}

          <div className="grid grid-cols-2 gap-x-2 gap-y-3">
            <Choice
              label="Provider"
              disabled={disabled}
              value={state.provider ?? ""}
              onChange={(e) => dispatch({ type: "provider", provider: e.target.value as BoxProviderId })}
            >
              {(availability?.providers ?? (state.provider ? [state.provider] : [])).map((id) => (
                <option key={id} value={id}>
                  {providerLabel(id)}
                </option>
              ))}
            </Choice>
            {placement.region && (
              <Choice
                label="Region"
                disabled={disabled || regions.length === 0}
                value={state.region ?? ""}
                onChange={(e) => dispatch({ type: "region", id: e.target.value })}
              >
                {regions.length === 0 && nothing}
                {regions.map((region) => (
                  <option key={region.id} value={region.id}>
                    {region.label}
                  </option>
                ))}
              </Choice>
            )}
            {placement.image && (
              <Choice
                label="OS version"
                disabled={disabled}
                value={state.image ?? ""}
                onChange={(e) => dispatch({ type: "image", id: e.target.value })}
              >
                {images.map((image) => (
                  <option key={image.id} value={image.id}>
                    {image.label}
                  </option>
                ))}
              </Choice>
            )}
            <Choice
              label="Size"
              className={fields % 2 === 1 ? "col-span-2" : undefined}
              disabled={disabled || sizes.length === 0}
              value={state.size ?? ""}
              hint={chosenSize ? sizeSpecs(chosenSize) : undefined}
              onChange={(e) => dispatch({ type: "size", id: e.target.value })}
            >
              {sizes.length === 0 && nothing}
              {sizes.map((size) => (
                <option key={size.id} value={size.id} title={sizeSpecs(size)}>
                  {sizeOptionLabel(size)}
                </option>
              ))}
            </Choice>
            {lifetimes.length > 0 && (
              <Choice
                label="Lifetime"
                disabled={disabled}
                value={state.lifetimeMinutes ?? ""}
                onChange={(e) => dispatch({ type: "lifetime", minutes: Number(e.target.value) })}
              >
                {lifetimes.map((minutes) => (
                  <option key={minutes} value={minutes}>
                    {formatLifetime(minutes)}
                  </option>
                ))}
              </Choice>
            )}
          </div>
        </div>
      )}
    </div>
  );
};
