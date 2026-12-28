import React, { useState } from "react";
import { ExternalLink, KeyRound, Loader2, MonitorCog, Trash2 } from "lucide-react";
import type { BoxProviderId, BoxProviderInfo } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { useAppStore } from "../../../store/app";
import { boxesErrorText } from "../../../lib/boxes/errors";
import {
  prepareBoxWindowsImage,
  removeBoxProviderCredentials,
  saveBoxProviderCredentials,
  useBoxProviders
} from "../../../lib/boxes/store";
import { Button, ConfirmDialog, Input, Textarea } from "../../ui";
import { EmptyState, FormField, Notice, RowsSkeleton, SettingsSection } from "../../settings/primitives";
import { BlacksmithRow } from "./BlacksmithSetup";
import { ProviderTile } from "./ProviderTile";
import { PROVIDER_ROW, RowChevron } from "./provider-row";
import { StateBadge } from "./bits";
import {
  BLACKSMITH_PROVIDER_ID,
  credentialFieldMultiline,
  credentialProblems,
  credentialsPayload,
  keyProviders,
  providerConfigured,
  providerStatusView,
  providerSubline,
  windowsImageView,
  type CredentialValues
} from "./providers.logic";

/**
 * The Providers card: one row per provider (clicking opens
 * its credentials form), and the Blacksmith macOS checklist.
 */
export const ProvidersCard: React.FC = () => {
  const providers = useBoxProviders();
  const [openId, setOpenId] = useState<BoxProviderId | null>(null);
  const rows = keyProviders(providers);
  const blacksmith = providers?.find((provider) => provider.id === BLACKSMITH_PROVIDER_ID) ?? null;

  return (
    <SettingsSection
      title="Providers"
      description="Where boxes are rented. Connect one with its API key."
    >
      {providers === null ? (
        <RowsSkeleton rows={4} icon label="Loading providers" />
      ) : rows.length === 0 && !blacksmith ? (
        <EmptyState icon={<KeyRound size={18} />} title="No providers" description="This server offers no box providers." />
      ) : (
        <>
          {rows.map((provider) => (
            <ProviderRow
              key={provider.id}
              provider={provider}
              open={openId === provider.id}
              onToggle={() => setOpenId((current) => (current === provider.id ? null : provider.id))}
              onClose={() => setOpenId(null)}
            />
          ))}
          {blacksmith && <BlacksmithRow provider={blacksmith} />}
        </>
      )}
    </SettingsSection>
  );
};

const ProviderRow: React.FC<{
  provider: BoxProviderInfo;
  open: boolean;
  onToggle: () => void;
  onClose: () => void;
}> = ({ provider, open, onToggle, onClose }) => {
  const api = useAppStore((s) => s.api);
  const status = providerStatusView(provider);
  const subline = providerSubline(provider);
  const windows = windowsImageView(provider);
  const [preparing, setPreparing] = useState(false);
  const [prepareError, setPrepareError] = useState<string | null>(null);

  const prepare = async () => {
    if (!api) return;
    setPreparing(true);
    setPrepareError(null);
    try {
      await prepareBoxWindowsImage(api, provider.id);
    } catch (err) {
      setPrepareError(boxesErrorText(err, "Could not start preparing the image."));
    } finally {
      setPreparing(false);
    }
  };

  return (
    <div>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3">
        <button
          type="button"
          aria-expanded={open}
          aria-label={`${provider.label} credentials`}
          onClick={onToggle}
          className={PROVIDER_ROW}
        >
          <ProviderTile provider={provider} />
          <span className="min-w-0 flex-1">
            <span className="block text-ui font-medium text-neutral-100 max-sm:text-sm">{provider.label}</span>
            {subline && <span className="block text-pretty text-xs text-neutral-500 [overflow-wrap:anywhere]">{subline}</span>}
            {provider.status === "error" && provider.error && (
              <span className="block text-xs text-danger [overflow-wrap:anywhere]">{provider.error}</span>
            )}
          </span>
          {status.kind === "pill" && (
            <>
              <StateBadge tone={status.tone} title={status.title}>
                {status.label}
              </StateBadge>
              <RowChevron open={open} />
            </>
          )}
        </button>
        {status.kind !== "pill" && (
          <Button size="sm" variant="secondary" aria-expanded={open} onClick={onToggle}>
            <KeyRound size={12} /> Add API key
          </Button>
        )}
      </div>

      {windows && (
        <div className="flex flex-wrap items-center gap-2 px-4 pb-3 text-xs text-neutral-400 sm:pl-16">
          <MonitorCog size={12} aria-hidden className="text-neutral-500" />
          Windows image
          <StateBadge tone={windows.tone} title={windows.message}>
            {windows.label}
          </StateBadge>
          {windows.message && (
            <span className="min-w-0 text-pretty text-neutral-500 [overflow-wrap:anywhere]">
              {windows.message}
            </span>
          )}
          {windows.canPrepare && (
            <Button size="sm" variant="secondary" className="ml-auto" disabled={preparing} onClick={() => void prepare()}>
              {preparing && <Loader2 size={12} className="animate-spin motion-reduce:animate-none" />} Prepare Windows image
            </Button>
          )}
          {prepareError && <p className="basis-full text-danger">{prepareError}</p>}
        </div>
      )}

      {open && <ProviderForm provider={provider} onDone={onClose} />}
    </div>
  );
};

/**
 * A provider's credentials form. Fields start empty and secrets are masked:
 * the daemon never sends a stored value back, so changing a key means
 * entering every required field again. Save validates on the daemon (a cheap
 * read call at the provider) before anything is stored.
 */
const ProviderForm: React.FC<{ provider: BoxProviderInfo; onDone: () => void }> = ({ provider, onDone }) => {
  const api = useAppStore((s) => s.api);
  const [values, setValues] = useState<CredentialValues>({});
  const [attempted, setAttempted] = useState(false);
  const [busy, setBusy] = useState<"save" | "remove" | null>(null);
  const [error, setError] = useState<{ title: string; message: string } | null>(null);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const problems = credentialProblems(provider.credentialFields, values);
  const configured = providerConfigured(provider);

  const save = async () => {
    setAttempted(true);
    const credentials = credentialsPayload(provider.credentialFields, values);
    if (!api || !credentials) return;
    setBusy("save");
    setError(null);
    try {
      await saveBoxProviderCredentials(api, provider.id, credentials);
      // Write-only: nothing typed stays in memory once the daemon has it.
      setValues({});
      onDone();
    } catch (err) {
      setError({ title: "Not saved", message: boxesErrorText(err, "The provider refused these credentials.") });
    } finally {
      setBusy(null);
    }
  };

  const remove = async () => {
    if (!api) return;
    setBusy("remove");
    setError(null);
    try {
      await removeBoxProviderCredentials(api, provider.id);
      setValues({});
      onDone();
    } catch (err) {
      setError({ title: "Not removed", message: boxesErrorText(err, "Could not remove the credentials.") });
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <form
        aria-label={`${provider.label} credentials`}
        className="space-y-3 px-4 pb-4 pt-1 animate-rise motion-reduce:animate-none sm:pl-16"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        {provider.credentialFields.length === 0 && (
          <p className="text-xs text-neutral-500">This provider needs no credentials here.</p>
        )}
        {provider.credentialFields.map((field) => {
          const id = `box-provider-${provider.id}-${field.id}`;
          const problem = attempted ? problems[field.id] : undefined;
          const common = {
            id,
            name: field.id,
            value: values[field.id] ?? "",
            placeholder: field.placeholder ?? (configured && field.secret ? "Enter a new value" : undefined),
            disabled: busy !== null,
            autoComplete: "off",
            spellCheck: false,
            "aria-invalid": problem ? true : undefined,
            onChange: (e: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) =>
              setValues((current) => ({ ...current, [field.id]: e.target.value }))
          } as const;
          return (
            <FormField
              key={field.id}
              htmlFor={id}
              label={
                <>
                  {field.label}
                  {field.optional && <span className="font-normal text-neutral-500"> (optional)</span>}
                </>
              }
              hint={problem ? <span className="text-danger">{problem}</span> : field.help}
            >
              {credentialFieldMultiline(field) ? (
                <Textarea {...common} rows={4} className={cn("font-mono", field.secret && "[-webkit-text-security:disc]")} />
              ) : (
                <Input
                  {...common}
                  type={field.secret ? "password" : "text"}
                  // Chrome ignores "off" on a password field and would fill a saved
                  // login's username into the plugin search above.
                  autoComplete={field.secret ? "new-password" : "off"}
                  // Keeps password managers from offering to save a provider key as a login.
                  data-1p-ignore
                  data-lpignore="true"
                />
              )}
            </FormField>
          );
        })}

        {error && (
          <Notice tone="danger" title={error.title}>
            {error.message}
          </Notice>
        )}

        <div className="flex flex-wrap items-center gap-2">
          {provider.credentialFields.length > 0 && (
            <Button size="sm" type="submit" disabled={busy !== null}>
              {busy === "save" && <Loader2 size={12} className="animate-spin motion-reduce:animate-none" />}
              {busy === "save" ? "Checking…" : "Save"}
            </Button>
          )}
          {configured && (
            <Button size="sm" variant="ghost" type="button" disabled={busy !== null} onClick={() => setConfirmRemove(true)}>
              {busy === "remove" ? <Loader2 size={12} className="animate-spin motion-reduce:animate-none" /> : <Trash2 size={12} />} Remove
            </Button>
          )}
          {provider.credentialsUrl && (
            <a
              href={provider.credentialsUrl}
              target="_blank"
              rel="noreferrer"
              className="ml-auto inline-flex items-center gap-1 rounded text-xs text-neutral-400 underline underline-offset-2 hover:text-neutral-200 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:py-2.5"
            >
              Get a key <ExternalLink size={11} />
            </a>
          )}
        </div>
      </form>

      <ConfirmDialog
        open={confirmRemove}
        title={`Remove the ${provider.label} credentials?`}
        message={`Orquester forgets them. New ${provider.label} boxes can't be created until you add them again.`}
        confirmLabel="Remove"
        onCancel={() => setConfirmRemove(false)}
        onConfirm={() => {
          setConfirmRemove(false);
          void remove();
        }}
      />
    </>
  );
};
