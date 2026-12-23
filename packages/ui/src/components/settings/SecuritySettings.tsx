import React, { useEffect, useState } from "react";
import { Modal, ModalCloseButton, PasswordVerify, Switch } from "../ui";
import { useApi } from "../../context/orquester-context";
import { useAppStore } from "../../store/app";
import { AuthSessionsSettings } from "./AuthSessionsSettings";
import { RowsSkeleton, SettingRow, SettingsPage, SettingsSection, useSave } from "./primitives";
import { SecondFactorSettings } from "./SecondFactorSettings";

/** What the page needs of the daemon's HTTP config. */
interface RemoteAccess {
  on: boolean;
  passwordSet: boolean;
}

/**
 * Settings → Security: how a device signs in to this server, the devices and
 * tokens that did, and the password curtain over archived data. All of it can
 * be changed from any client, unlike the daemon's own settings.
 */
export const SecuritySettings: React.FC = () => {
  const api = useApi();
  const isLocal = api.connection.kind === "local";
  const [remote, setRemote] = useState<RemoteAccess | "unread" | "unreadable">("unread");
  // Bumped when turning on two-step sign-in signs the other devices out, so their list reloads.
  const [sessionsVersion, setSessionsVersion] = useState(0);

  useEffect(() => {
    let active = true;
    setRemote("unread");
    api
      .getDaemonConfig()
      .then((config) => {
        const http = config.transports.http;
        // The daemon masks the hash as a sentinel when one is set, so its presence is all there is to know.
        if (active) setRemote({ on: http.enabled, passwordSet: Boolean(http.passwordHash) });
      })
      .catch(() => {
        if (active) setRemote("unreadable");
      });
    return () => {
      active = false;
    };
  }, [api]);

  const known = typeof remote === "object" ? remote : null;
  // Reached remotely, remote access is on whatever that read says.
  const signIns = !isLocal || known?.on || known?.passwordSet;
  return (
    <SettingsPage title="Security" description="Who can sign in to this server, and what stays behind the password.">
      {isLocal && remote === "unread" && <RowsSkeleton rows={3} icon label="Loading security settings" />}
      {signIns && <SecondFactorSettings onSessionsChanged={() => setSessionsVersion((v) => v + 1)} />}
      <ArchivedDataSection />
      {signIns && <AuthSessionsSettings reloadSignal={sessionsVersion} remoteAccessOn={known?.on ?? !isLocal} />}
    </SettingsPage>
  );
};

const ArchivedDataSection: React.FC = () => {
  const protectArchived = useAppStore((s) => s.protectArchived);
  const setProtectArchived = useAppStore((s) => s.setProtectArchived);
  const [confirmDisable, setConfirmDisable] = useState(false);
  const save = useSave("Couldn't change this. Try again.");
  const change = (next: boolean) => {
    // Retype-to-disable (spec decision #6): the curtain must not be
    // one-click removable on an unattended open session.
    if (next) save.run(() => setProtectArchived(true));
    else setConfirmDisable(true);
  };

  return (
    <SettingsSection title="Archive" scope="server">
      <SettingRow
        label="Protect archived data"
        description="Ask for the password before showing archived workspaces and projects."
        save={save.state}
        onLabelClick={() => change(!protectArchived)}
      >
        <Switch label="Protect archived data" checked={protectArchived} onChange={change} />
      </SettingRow>

      <Modal
        open={confirmDisable}
        onClose={() => setConfirmDisable(false)}
        className="max-w-sm"
        ariaLabel="Turn off archived-data protection"
      >
        <div className="w-full space-y-3 overflow-y-auto overscroll-contain p-5 max-sm:p-4">
          <div className="flex items-start gap-3">
            <div className="min-w-0 flex-1">
              <p className="text-sm font-medium text-neutral-50">Turn off protection?</p>
              <p className="mt-1 text-pretty text-xs leading-relaxed text-neutral-400">
                Archived workspaces and projects will show without asking for the password.
              </p>
            </div>
            <ModalCloseButton onClose={() => setConfirmDisable(false)} />
          </div>
          <div className="-mx-2">
            <PasswordVerify
              autoFocus
              message="Retype your password to turn this off."
              onCancel={() => setConfirmDisable(false)}
              onVerified={() => {
                setConfirmDisable(false);
                save.run(() => setProtectArchived(false));
              }}
            />
          </div>
        </div>
      </Modal>
    </SettingsSection>
  );
};
