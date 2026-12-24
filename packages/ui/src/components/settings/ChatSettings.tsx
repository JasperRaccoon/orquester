import React from "react";
import { SYSTEM_ACCOUNT_ID } from "@orquester/api";
import { continueThreadsForProject, IDLE_COMPACTION_MODES, type IdleCompactionMode } from "@orquester/config";
import { useAppStore } from "../../store/app";
import {
  SegmentedControl,
  SelectField,
  SettingRow,
  SettingsFold,
  SettingsPage,
  SettingsSection,
  ToggleRow,
  useSave
} from "./primitives";
import { AutoCompactSettings } from "./AutoCompactSettings";
import { useAgentPrefs } from "./use-agent-prefs";

type AccountIdleCompaction = "default" | IdleCompactionMode;

const FOLLOW_UP_OPTIONS = [
  { value: "steer", label: "Steer" },
  { value: "queue", label: "Queue" }
] as const;

type ProjectContinue = "default" | "on" | "off";

/** One of the compaction choices, saved on the server. */
const CompactionRow: React.FC<{
  label: React.ReactNode;
  ariaLabel: string;
  description?: React.ReactNode;
  details?: React.ReactNode;
  value: AccountIdleCompaction;
  /** What "Use default" stands for; without it the row is the default itself. */
  fallback?: IdleCompactionMode;
  onChange: (value: AccountIdleCompaction) => Promise<void>;
}> = ({ label, ariaLabel, description, details, value, fallback, onChange }) => {
  const save = useSave();
  const nameOf = (mode: IdleCompactionMode) => IDLE_COMPACTION_MODES.find((option) => option.value === mode)?.label ?? mode;
  return (
    <SettingRow label={label} description={description} details={details} save={save.state}>
      <SelectField
        aria-label={ariaLabel}
        wrapClassName="w-60 max-sm:w-full"
        value={value}
        onChange={(event) => {
          const next = event.target.value as AccountIdleCompaction;
          save.run(() => onChange(next));
        }}
      >
        {fallback && <option value="default">Default: {nameOf(fallback)}</option>}
        {IDLE_COMPACTION_MODES.map((option) => (
          <option key={option.value} value={option.value}>
            {option.label}
          </option>
        ))}
      </SelectField>
    </SettingRow>
  );
};

/**
 * Agent-chat behaviour (agent chat spec §7.4, §4.6.7, §3.3).
 *
 * Settings with two different homes, which each section says beside its title:
 * the composer habits are per-device and live in localStorage; continuing after
 * a restart is daemon state the HOST reads at boot, per project, and the
 * usage-limit recovery is daemon state the DAEMON reads at every limit, so both
 * ride `app.json` and are shared by every client of that daemon. So does idle
 * compaction, which the daemon schedules and the host reads when Claude asks
 * its resume question.
 */
export const ChatSettings: React.FC = () => {
  const chatPrefs = useAppStore((s) => s.chatPrefs);
  const setChatPrefs = useAppStore((s) => s.setChatPrefs);
  const [agentPrefs, saveAgentPrefs] = useAgentPrefs();
  const project = useAppStore((s) => s.currentProject);
  const agentAccounts = useAppStore((s) => s.agentAccounts);
  const projectSave = useSave();
  // T3 Code's per-instance override: the system login and each managed Claude account.
  const claudeAccounts = [
    { id: SYSTEM_ACCOUNT_ID, label: "System login" },
    ...(agentAccounts?.accounts ?? []).filter((account) => account.agent === "claude").map((account) => ({ id: account.id, label: account.label }))
  ];
  const overrides = agentPrefs.claudeIdleCompactionByAccount;
  const overrideOf = (accountId: string) => (Object.hasOwn(overrides, accountId) ? overrides[accountId] : undefined);
  const setAccountIdleCompaction = (accountId: string, value: AccountIdleCompaction) => {
    const next: Record<string, IdleCompactionMode> = { ...overrides };
    if (value === "default") delete next[accountId];
    else next[accountId] = value;
    return saveAgentPrefs({ claudeIdleCompactionByAccount: next });
  };
  const overridden = claudeAccounts.filter((account) => overrideOf(account.id) !== undefined).length;

  const projectOverride = project ? agentPrefs.continueThreadsByProject[project.path] : undefined;
  const setProjectContinue = (value: ProjectContinue) => {
    if (!project) return;
    const next = { ...agentPrefs.continueThreadsByProject };
    if (value === "default") delete next[project.path];
    else next[project.path] = value === "on";
    projectSave.run(() => saveAgentPrefs({ continueThreadsByProject: next }));
  };
  const continuesHere = project && continueThreadsForProject(agentPrefs, project.path);

  return (
    <SettingsPage title="Agent chat">
      <SettingsSection title="Composer" scope="device">
        <SettingRow
          label="Enter while the agent is working"
          description="Steer tells it now; Queue waits for the next pause. ⌘/Ctrl+Enter does the other, once."
          details={<p>A queued message goes in when the next tool call finishes or the turn ends.</p>}
        >
          <SegmentedControl
            ariaLabel="Enter while the agent is working"
            value={chatPrefs.followUpBehavior}
            options={FOLLOW_UP_OPTIONS}
            onChange={(value) => setChatPrefs({ followUpBehavior: value })}
          />
        </SettingRow>
        <ToggleRow
          label="List skills in the / menu"
          description="Off keeps / to commands. Skills are always under $."
          checked={chatPrefs.showSkillsInSlashMenu}
          onChange={(checked) => setChatPrefs({ showSkillsInSlashMenu: checked })}
        />
      </SettingsSection>

      <AutoCompactSettings />

      <SettingsSection title="After a restart" scope="server">
        <ToggleRow
          label="Continue interrupted turns"
          description="Chats that were working pick up where they left off after an update, crash or restart."
          details={
            <>
              <p>
                The agent is told which subagents and background commands were stopped, so it relaunches the ones it still
                needs, and is asked to check before repeating anything that changes state.
              </p>
              <p>Chats without a saved resume point wait for a new message.</p>
            </>
          }
          checked={agentPrefs.continueThreadsAfterRestart}
          onChange={(checked) => saveAgentPrefs({ continueThreadsAfterRestart: checked })}
        />
        {project && (
          <SettingRow
            label={`In ${project.name}`}
            description={projectOverride === undefined ? `Follows the default: ${continuesHere ? "on" : "off"}.` : "Set for this project, whatever the default."}
            save={projectSave.state}
          >
            <SegmentedControl<ProjectContinue>
              ariaLabel={`Continue interrupted turns in ${project.name}`}
              value={projectOverride === undefined ? "default" : projectOverride ? "on" : "off"}
              options={[
                { value: "default", label: "Default" },
                { value: "on", label: "On" },
                { value: "off", label: "Off" }
              ]}
              onChange={setProjectContinue}
            />
          </SettingRow>
        )}
      </SettingsSection>

      <SettingsSection title="Usage limits" scope="server">
        <ToggleRow
          label="Resume when the limit resets"
          name="Auto-resume chats when the usage limit resets"
          description="A chat stopped by its account's limit continues shortly after the reset."
          details={
            <p>
              It relaunches the subagents and background commands the limit stopped, if it still needs them. A chat you have
              written to since, or that waits for you, is left alone, and its banner can cancel this.
            </p>
          }
          checked={agentPrefs.autoResumeLimitedChats}
          onChange={(checked) => saveAgentPrefs({ autoResumeLimitedChats: checked })}
        />
        <ToggleRow
          label="Switch account at the limit"
          name="Switch to another account when a chat hits its usage limit"
          description="Continue on another account of the same agent. This spends its quota without asking."
          details={<p>When every account is limited, the chat waits for the earliest reset. OpenCode has no accounts, so it never switches.</p>}
          checked={agentPrefs.switchAccountOnUsageLimit}
          onChange={(checked) => saveAgentPrefs({ switchAccountOnUsageLimit: checked })}
        />
      </SettingsSection>

      <SettingsSection title="Idle Claude chats" scope="server">
        <CompactionRow
          label="Compact idle chats"
          ariaLabel="Compact idle chats"
          description="Shortens a chat over 200,000 tokens so coming back costs less."
          details={
            <>
              <p>
                <b className="font-medium text-neutral-200">When you return:</b> once the prompt cache has expired, sending
                compacts first. A Compact chip beside Send says so; click it to keep the full history.
              </p>
              <p>
                <b className="font-medium text-neutral-200">Before the cache expires:</b> compacts two minutes before it runs
                out (an hour on a subscription, 5 minutes with an API key).
              </p>
              <p>
                <b className="font-medium text-neutral-200">Never:</b> keeps the full history, also when Claude asks on resume.
                You can always compact by hand.
              </p>
            </>
          }
          value={agentPrefs.claudeIdleCompaction}
          onChange={(value) => saveAgentPrefs({ claudeIdleCompaction: value as IdleCompactionMode })}
        />
        <SettingsFold
          label="Per account"
          description={overridden > 0 ? `${overridden} of ${claudeAccounts.length} differ from the default.` : "Every account follows the default."}
          defaultOpen={overridden > 0}
        >
          {claudeAccounts.map((account) => (
            <CompactionRow
              key={account.id}
              label={account.label}
              ariaLabel={`Compact idle chats on ${account.label}`}
              value={overrideOf(account.id) ?? "default"}
              fallback={agentPrefs.claudeIdleCompaction}
              onChange={(value) => setAccountIdleCompaction(account.id, value)}
            />
          ))}
        </SettingsFold>
      </SettingsSection>

      <SettingsSection title="Boxes and machines" scope="server">
        <ToggleRow
          label="Short ssh names"
          name="Add Orquester's ssh aliases to ~/.ssh/config"
          description={
            <>
              Agents can type <code className="font-mono text-neutral-300">ssh orq-name</code>. Adds one Include line to the server
              user's <code className="font-mono text-neutral-300">~/.ssh/config</code>.
            </>
          }
          details={<p>Off, that file is left alone and agents are given the longer ssh -F command.</p>}
          checked={agentPrefs.sshConfigInclude}
          onChange={(checked) => saveAgentPrefs({ sshConfigInclude: checked })}
        />
      </SettingsSection>
    </SettingsPage>
  );
};
