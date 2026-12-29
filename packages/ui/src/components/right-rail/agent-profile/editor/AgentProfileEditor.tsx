/**
 * One opened agent-profile editor: provides the editor env (`useEditorDialog`:
 * phone or desktop, the unsaved-changes guard) and picks the editor the request
 * names — a create by kind, an edit by the loaded item's kind, or
 * the instruction file. A save that lands puts the fresh snapshot
 * in the store, tells the panel (`publishSaved`) and closes.
 */

import React, { useCallback, useMemo, useState } from "react";

import type { ProfileItemDetail, ProfileItemKind } from "@orquester/api";

import type { AgentProfileEditorRequest } from "../editor-bridge";
import { EditorEnvContext, useEditorEnv, type EditorEnv } from "./env";
import { EditorFrame } from "./EditorFrame";
import { EditorShell } from "./EditorShell";
import { DetailList, Hint } from "./fields";
import { HookEditor } from "./HookEditor";
import { InstructionsEditor } from "./InstructionsEditor";
import { ItemLoader } from "./ItemLoader";
import { agentLabel, kindTitle } from "./layout.logic";
import { MarkdownCreateEditor, MarkdownEditEditor } from "./MarkdownEditor";
import { MarketplaceEditor } from "./MarketplaceEditor";
import { McpEditor } from "./McpEditor";
import { PluginEditor } from "./PluginEditor";
import { publishSaved } from "./saved";
import { useEditorDialog } from "./use-editor-dialog";

export const AgentProfileEditor: React.FC<{ request: AgentProfileEditorRequest; onClose: () => void }> = ({
  request,
  onClose
}) => {
  const { env: base, frame, close } = useEditorDialog(onClose);
  const [kind, setKind] = useState<ProfileItemKind | null>(request.mode === "create" ? request.kind : null);
  const env = useMemo<EditorEnv>(
    () => ({
      ...base,
      agent: request.agent,
      finish: (response) => {
        publishSaved(request.agent, response);
        close();
      },
      switchKind: (next) => {
        base.setDirty(false);
        setKind(next);
      }
    }),
    [base, request.agent, close]
  );

  return (
    <EditorFrame {...frame} label={editorLabel(request, kind)}>
      <EditorEnvContext.Provider value={env}>
        <EditorBody request={request} kind={kind} />
      </EditorEnvContext.Provider>
    </EditorFrame>
  );
};

function editorLabel(request: AgentProfileEditorRequest, kind: ProfileItemKind | null): string {
  if (request.mode === "instructions") return "Instructions";
  if (request.mode === "edit") return "Edit item";
  return kindTitle("create", kind ?? request.kind);
}

/** What the request opens. */
const EditorBody: React.FC<{ request: AgentProfileEditorRequest; kind: ProfileItemKind | null }> = ({ request, kind }) => {
  if (request.mode === "instructions") return <InstructionsEditor />;
  if (request.mode === "edit") return <EditLoader itemId={request.itemId} />;
  return <CreateEditor kind={kind ?? request.kind} />;
};

const CreateEditor: React.FC<{ kind: ProfileItemKind }> = ({ kind }) => {
  switch (kind) {
    case "mcp":
      return <McpEditor />;
    case "skill":
    case "command":
      return <MarkdownCreateEditor key={kind} kind={kind} />;
    case "hook":
      return <HookEditor />;
    case "plugin":
      return <PluginEditor />;
    case "marketplace":
      return <MarketplaceEditor />;
  }
};

const EditLoader: React.FC<{ itemId: string }> = ({ itemId }) => {
  const { agent, api } = useEditorEnv();
  const read = useCallback((signal: AbortSignal) => api.getAgentProfileItem(agent, itemId, signal), [api, agent, itemId]);
  return (
    <ItemLoader read={read} source={`${api.connection.id} ${agent} ${itemId}`}>
      {(detail, reload) => <DetailEditor detail={detail} onReload={reload} />}
    </ItemLoader>
  );
};

const DetailEditor: React.FC<{ detail: ProfileItemDetail; onReload: () => void }> = ({ detail, onReload }) => {
  if (!detail.item.editable) return <ReadOnlyDetail detail={detail} />;
  switch (detail.kind) {
    case "mcp":
      return <McpEditor detail={detail} onReload={onReload} />;
    case "skill":
    case "command":
      return <MarkdownEditEditor detail={detail} onReload={onReload} />;
    case "hook":
      return <HookEditor detail={detail} onReload={onReload} />;
    default:
      return <ReadOnlyDetail detail={detail} />;
  }
};

/** Plugins and marketplaces are installed and removed, never edited; locked and inherited items belong elsewhere. */
const ReadOnlyDetail: React.FC<{ detail: ProfileItemDetail }> = ({ detail }) => {
  const rows: [string, string][] = [["Source", detail.item.source.label]];
  if (detail.kind === "plugin") {
    const { plugin } = detail;
    if (plugin.marketplace) rows.push(["Marketplace", plugin.marketplace]);
    if (plugin.version) rows.push(["Version", plugin.version]);
    if (plugin.description) rows.push(["Description", plugin.description]);
    const provides = Object.entries(plugin.provides ?? {})
      .filter(([, count]) => (count ?? 0) > 0)
      .map(([what, count]) => `${count} ${what}`);
    if (provides.length > 0) rows.push(["Provides", provides.join(", ")]);
  } else if (detail.kind === "marketplace") {
    const { source } = detail.marketplace;
    rows.push([
      "From",
      source.type === "github"
        ? `github.com/${source.repo}${source.ref ? ` @ ${source.ref}` : ""}`
        : source.type === "git"
          ? `${source.url}${source.ref ? ` @ ${source.ref}` : ""}`
          : source.path
    ]);
    if (detail.marketplace.pluginCount !== undefined) rows.push(["Plugins", String(detail.marketplace.pluginCount)]);
  }
  if (detail.item.path) rows.push(["Path", detail.item.path]);
  const why = detail.item.locked
    ? "Orquester or the CLI owns this item; it cannot be changed here."
    : detail.kind === "plugin" || detail.kind === "marketplace"
      ? "Installed as a whole: remove it and install again to change it."
      : detail.item.source.ownerAgent
        ? `Edit it from ${agentLabel(detail.item.source.ownerAgent)}'s config.`
        : "This item is not editable here.";
  return (
    <EditorShell title={detail.item.name} primary={null} cancelLabel="Close">
      <DetailList rows={rows} />
      <Hint>{why}</Hint>
    </EditorShell>
  );
};
