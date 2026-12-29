/**
 * The pairing run's probe lines (`orq-probe: key=value`, printed by the unattended pairing script,
 * `boxes/bootstrap/bootstrap.ts` `posixMachineFixes` and the Windows script) as the machine's
 * {@link MachineProbeResult}: passwordless sudo, and a {@link MachineProblem} with the exact fix for
 * every gap the run could not close. Only known keys and plain values are read; nothing else from
 * the output is kept.
 *
 * Windows: `sudo=yes` is an administrator whose SSH session is elevated without a prompt (the
 * script refuses to pair otherwise; orq-agent itself runs as LocalSystem). `whpx`, `autologon`,
 * `desktop` and `desktop-helper` become `whpx-off` and `no-desktop-session` problems. The fixes
 * never involve reading or printing a password.
 */

import type { MachineProblem, MachineSudoInfo } from "@orquester/api";
import { headChars } from "@orquester/api/agent-chat";

import { PAIRING_PROBE_PREFIX } from "../../boxes/bootstrap/bootstrap.ts";
import type { MachineProbeResult } from "../ports.ts";

const PROBE_LINE = /^([a-z][a-z.-]{0,40})=([A-Za-z0-9_.:,-]{1,80})$/;

/** The probe facts in an output (later lines win). */
export function parseProbeLines(output: string): Map<string, string> {
  const facts = new Map<string, string>();
  for (const raw of output.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line.startsWith(PAIRING_PROBE_PREFIX)) continue;
    const match = PROBE_LINE.exec(line.slice(PAIRING_PROBE_PREFIX.length).trim());
    if (match) facts.set(match[1]!, match[2]!);
  }
  return facts;
}

export interface ProbeContext {
  machineId: string;
  machineName: string;
  /** The login user the run used. */
  user: string;
}

/** What the facts mean for the owner; `facts` empty means the run never got as far as the probes. */
export function probeResult(facts: ReadonlyMap<string, string>, context: ProbeContext): MachineProbeResult {
  const { machineId, machineName, user } = context;
  /** The user in a command to paste: a shell would drop the backslash of a domain account (`CORP\bob`). */
  const shellUser = /^[\w.@-]+$/.test(user) ? user : `'${user.replaceAll("'", "'\\''")}'`;
  const problems: MachineProblem[] = [];
  const add = (code: MachineProblem["code"], message: string, fix: string) => problems.push({ code, machineId, message, fix });
  const sudoFact = facts.get("sudo");
  const sudo: MachineSudoInfo = sudoFact === "yes" ? { passwordless: true } : sudoFact === "no" ? { passwordless: false } : {};
  const noSudo = sudo.passwordless === false;

  if (facts.get("linger") === "off") {
    add("linger-off", `Linger is off for ${user} on ${machineName}, so orq-agent stops when ${user} logs out and doesn't start at boot.`, `On ${machineName}: sudo loginctl enable-linger ${shellUser}`);
  }
  const kvm = facts.get("kvm");
  if (kvm === "added" || kvm === "pending") {
    add(
      "kvm-permission",
      `${user} is now in the kvm group on ${machineName}, but orq-agent gets /dev/kvm only after ${machineName} restarts (until then only while ${user} is logged in at its desktop).`,
      `Restart ${machineName}.`
    );
  } else if (kvm?.startsWith("missing")) {
    const group = /^missing:([a-z_][a-z0-9_-]{0,31})$/.exec(kvm)?.[1] ?? "kvm";
    add(
      "kvm-permission",
      `orq-agent on ${machineName} can't open /dev/kvm: ${user} isn't in the ${group} group, so Android emulators get no acceleration once ${user} logs out.`,
      group === "root" ? `On ${machineName}: give the ${user} account read-write access to /dev/kvm (a udev rule), then restart it.` : `On ${machineName}: sudo usermod -aG ${group} ${shellUser}, then restart ${machineName}.`
    );
  }

  const unprotected: string[] = [];
  const fixes: string[] = [];
  if (facts.get("oom.tailscaled") === "missing") {
    unprotected.push("tailscaled");
    fixes.push("sudo systemctl edit tailscaled (add [Service] OOMScoreAdjust=-900)");
  }
  if (facts.get("oom.sshd") === "missing") {
    unprotected.push("sshd");
    fixes.push("sudo systemctl edit ssh (add [Service] OOMScoreAdjust=-900; its login sessions inherit it)");
  }
  const agent = facts.get("oom.orq-agent");
  if (agent === "missing") {
    unprotected.push("orq-agent");
    fixes.push(noSudo ? `allow passwordless sudo for ${user} and pair again (orq-agent's protection is set up by pairing)` : "pair again (orq-agent's protection is set up by pairing)");
  } else if (agent === "unsupported") {
    unprotected.push("orq-agent");
    fixes.push("upgrade to systemd 250 or later (a user service can't be protected before that), then pair again");
  }
  if (unprotected.length > 0) {
    add(
      "oom-protection-missing",
      `${unprotected.join(", ")} on ${machineName} ${unprotected.length === 1 ? "isn't" : "aren't"} protected from the kernel's OOM killer, so running out of memory can take ${machineName} off the network.`,
      `On ${machineName}: ${fixes.join("; ")}.`
    );
  }

  const devtools = facts.get("devtools");
  if (devtools === "off") {
    add("devtools-security-off", `Developer mode is off on ${machineName}, so simulators and debugging ask for an administrator password.`, `On ${machineName}: sudo DevToolsSecurity -enable`);
  }
  const xcode = facts.get("xcode");
  if (xcode === "cli") {
    add("xcode-path", `xcode-select on ${machineName} points at the Command Line Tools, not Xcode, so iOS simulators aren't available.`, `On ${machineName}: sudo xcode-select -s /Applications/Xcode.app`);
  } else if (xcode === "none") {
    add("xcode-path", `Xcode isn't installed on ${machineName}, so it can't run iOS simulators.`, `Install Xcode from the App Store on ${machineName}, open it once, then run sudo xcode-select -s /Applications/Xcode.app`);
  }

  const whpx = facts.get("whpx");
  if (whpx === "off") {
    add(
      "whpx-off",
      `The Windows Hypervisor Platform is off on ${machineName}, so Android emulators there get no hardware acceleration.`,
      `On ${machineName}, in an administrator PowerShell: Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform, then restart ${machineName}.`
    );
  } else if (whpx === "pending") {
    add("whpx-off", `The Windows Hypervisor Platform is turned on on ${machineName} but isn't running yet, so Android emulators get no acceleration.`, `Restart ${machineName}.`);
  }
  const autologon = facts.get("autologon");
  const desktop = facts.get("desktop");
  const helper = facts.get("desktop-helper");
  const desktopUser = autologon === "on" ? "the automatic sign-in user" : user;
  if (helper === "failed") {
    add(
      "no-desktop-session",
      `Orquester couldn't register its desktop-session helper on ${machineName}, so programs that need the desktop or the GPU (Android emulators) can't run there.`,
      `Pair ${machineName} again; if it fails again, pair it with the copy-paste command in an administrator PowerShell on ${machineName} to see why.`
    );
  } else if (autologon === "off") {
    add(
      "no-desktop-session",
      `Automatic sign-in is off on ${machineName}, so after a restart nothing runs in its desktop session (Android emulators need it) until ${user} signs in there.`,
      `Turn on automatic sign-in for ${user} on ${machineName}: run Sysinternals Autologon (autologon.exe, which keeps the password encrypted), or, for an account without a password, set AutoAdminLogon=1 and DefaultUserName=${user} under HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon. Then restart ${machineName}.`
    );
  } else if (desktop === "none") {
    add("no-desktop-session", `Nobody is signed in at ${machineName}'s screen right now, so programs that need its desktop can't start there.`, `Restart ${machineName} (automatic sign-in then signs ${desktopUser} in), or sign in at it.`);
  } else if (desktop === "other") {
    add(
      "no-desktop-session",
      `Someone other than ${desktopUser} is signed in at ${machineName}'s screen, so the desktop-session helper (which runs as ${desktopUser}) isn't running.`,
      `Sign the other user out on ${machineName} and sign in as ${desktopUser}.`
    );
  }

  if (noSudo && problems.length > 0) {
    problems.unshift({
      code: "sudo-unavailable",
      machineId,
      message: `sudo on ${machineName} asks ${user} for a password, so Orquester couldn't fix these itself (it never prompts).`,
      fix: `Run the fixes below on ${machineName}, or allow passwordless sudo for ${user} and pair again.`
    });
  }
  return { sudo, problems };
}

/** Secrets that must never leave in a message, even from our own script's output. */
const SECRET_LIKE = /tskey-[A-Za-z0-9-]+|obt_[A-Za-z0-9._~+/=-]+|Bearer\s+\S+/g;

/**
 * The bootstrap's own last error (`orq-bootstrap: error: …`, fixed text written by the script)
 * for a `pair-bootstrap-failed` message; null when it printed none. Anything token-like is masked.
 */
export function bootstrapErrorLine(output: string): string | null {
  const lines = output.split(/\r?\n/).filter((line) => line.startsWith("orq-bootstrap: error: "));
  const last = lines.at(-1);
  if (!last) return null;
  const message = last
    .slice("orq-bootstrap: error: ".length)
    .replace(SECRET_LIKE, "[hidden]")
    .replace(/[\u0000-\u001f\u007f]/g, "");
  return headChars(message, 200);
}
