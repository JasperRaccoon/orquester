//! Port of apps/daemon/src/devices/hosts/box/win32-remote.ts: what a Windows Android device host runs and decides on its machine
//! (constants and pure functions; the host is `win32_android_host.rs`, the executor `win32_executor.rs`). Tailnet machines spec
//! §4.4 item 3: the owner's own Windows machine (a mini PC with a Radeon iGPU) hosts Android emulators accelerated by the Windows
//! Hypervisor Platform (WHPX).
//!
//! - **Toolchain:** pinned Windows archives (official URLs, SHA-256 checked there before use) of Node, a Temurin JRE (no installer,
//!   no administrator), platform-tools, the emulator, cmdline-tools (avdmanager) and the x86_64 `google_apis` system image, unpacked
//!   under `<profile>\.orquester\devices` of the signed-in user. ffmpeg is not needed: the hub streams through scrcpy, which encodes
//!   on the device.
//! - **PowerShell:** every script is constant text run with `-EncodedCommand` (UTF-16LE base64) and `-ExecutionPolicy Bypass`; values
//!   reach it as `ORQ_*` environment variables, never spliced into the script, so no quoting or codepage can change what runs. Each
//!   prints one JSON line with every character above `~` escaped as `\uXXXX` (the console's codepage cannot garble it), through the
//!   pipeline (`Write-Output`), and runs off its end: on the mini PC, scripts whose output went to a pipe hung in `exit` after CIM
//!   queries, so outcomes are in the JSON, not in the exit code.
//! - **GPU:** the modes a golden snapshot tries, in order: `-gpu host` (the GPU's OpenGL driver) in the interactive desktop session
//!   through orq-agent's desktop-session helper, only while the box advertises `desktop-session`; `-gpu angle_indirect` (Direct3D 11
//!   through ANGLE) from the service session; then software (`swiftshader_indirect`). A hardware mode whose boot renders in software
//!   fails, and is remembered for that GPU, driver and emulator (later goldens skip it).
//! - **Capacity:** from free RAM (each emulator gets 1536 MB of guest RAM), CPUs and disk.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DeviceCapacityBasis, DeviceHostAccel, MachineProblem, MachineProblemCode};
use orq_devices_1::devices::android::capacity::{CapacityInput, local_capacity};
use orq_devices_1::devices::android::env::{AndroidEnvOptions, AndroidLayout, build_android_env};
use orq_devices_1::devices::toolchain::download::PinnedDownload;
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::BoxGolden;
use rt::abort::AbortSignal;
use rt::json::{Map, Value};
use rt::path::{basename, dirname, join};
use rt::url::Url;
use rt::{Env, Error, ErrorClass, Regex, num, str16};
use std::borrow::Cow;
use std::ops::Deref;

// Paths and command lines

/// Host-side paths of a Windows box use `/` (`rt::path` joins them on this machine); Windows programs get `\`. A value that is not
/// a drive path (a flag, a name, a URL) is unchanged; a value that starts with one (a path, or a `;`-separated PATH) has every `/`
/// turned into `\`.
pub fn to_windows_path(value: &str) -> String {
    // An absolute Windows path with a drive (`C:/Users/x` or `C:\Users\x`).
    if rt::re!(r"^[A-Za-z]:[\\/]").test(value) { value.replace('/', "\\") } else { value.to_owned() }
}

/// A path Windows reported (`C:\Users\x`), spelled the way this host's code joins it (`C:/Users/x`).
pub fn from_windows_path(value: &str) -> String {
    value.replace('\\', "/")
}

/// One argument quoted for a Windows command line, the way `CommandLineToArgvW` and the MSVC runtime split it back: bare when it
/// has no space, tab or quote; else in quotes, with backslashes doubled before a quote or the closing quote and each quote escaped.
pub fn windows_quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !rt::re!(r#"[\s"]"#).test(arg) {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut backslashes = 0;
    for char in arg.chars() {
        match char {
            '\\' => {
                backslashes += 1;
                continue;
            }
            '"' => out.push_str(&"\\".repeat(backslashes * 2 + 1)),
            _ => out.push_str(&"\\".repeat(backslashes)),
        }
        out.push(char);
        backslashes = 0;
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

/// The arguments of a program as one Windows command line tail (`Start-Process -ArgumentList`).
pub fn windows_command_line(args: &[impl AsRef<str>]) -> String {
    args.iter().map(|arg| windows_quote_arg(arg.as_ref())).collect::<Vec<_>>().join(" ")
}

// PowerShell

/// Before every script: stop on cmdlet errors, no progress records (they arrive as CLIXML on stderr), `Write-OrqJson` (one ASCII
/// JSON line), `Invoke-Native` (a program's exit code and output; its stderr is not turned into a terminating error).
pub const POWERSHELL_PRELUDE: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
function Write-OrqJson($value) {
  $json = ConvertTo-Json -InputObject $value -Compress -Depth 8
  if ($json -match '[^\x00-\x7e]') {
    $out = New-Object System.Text.StringBuilder
    foreach ($c in $json.ToCharArray()) {
      if ([int]$c -gt 126) { [void]$out.AppendFormat('\u{0:x4}', [int]$c) } else { [void]$out.Append($c) }
    }
    $json = $out.ToString()
  }
  Write-Output $json
}
function Invoke-Native([string]$exe, [string[]]$arguments) {
  $saved = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  try {
    $text = (& $exe @arguments 2>&1 | ForEach-Object { "$_" }) -join [char]10
    return @{ exitCode = $LASTEXITCODE; output = [string]$text }
  } finally {
    $ErrorActionPreference = $saved
  }
}
"#;

/// [`powershell_command`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerShellCommand {
    pub command: String,
    pub args: Vec<String>,
}

/// `powershell.exe` and its arguments for `script` (constant text; values travel as `ORQ_*` env).
pub fn powershell_command(script: &str) -> PowerShellCommand {
    let encoded = rt::base64::encode(rt::buffer::from_utf16le(&format!("{POWERSHELL_PRELUDE}{script}")));
    let args = ["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded];
    PowerShellCommand { command: "powershell.exe".to_owned(), args: args.map(str::to_owned).into() }
}

/// The last JSON object line a script printed (PowerShell may add other lines), or `None`.
pub fn parse_power_shell_json(stdout: &str) -> Option<Map<String, Value>> {
    let lines = rt::re!(r"\r?\n").split(stdout);
    lines.into_iter().rev().map(str16::trim).filter(|line| line.starts_with('{')).find_map(|line| match rt::json::parse(line) {
        Ok(Value::Object(value)) => Some(value),
        // Not the line we want.
        _ => None,
    })
}

/// The probe: who orq-agent runs as, the user profile the device root lives in (orq-agent's own, or, as the LocalSystem service, the
/// console user's, else the most recently used one), memory, CPUs, disk under the root, Windows Hypervisor Platform and whether the
/// hypervisor runs, the GPUs, the desktop sessions (an `explorer.exe` outside session 0), what of the toolchain is there, and
/// `emulator -accel-check` once the emulator is. No secrets.
pub const WIN_PROBE_SCRIPT: &str = r#"$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$sid = $identity.User.Value
$service = @('S-1-5-18', 'S-1-5-19', 'S-1-5-20') -contains $sid
$os = Get-CimInstance Win32_OperatingSystem
$cs = Get-CimInstance Win32_ComputerSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$feature = Get-CimInstance Win32_OptionalFeature -Filter "Name='HypervisorPlatform'"
$console = [string]$cs.UserName
$profilePath = $null
$profileSource = $null
if (-not $service) {
  $profilePath = $env:USERPROFILE
  $profileSource = 'self'
} else {
  if ($console) {
    try {
      $consoleSid = (New-Object Security.Principal.NTAccount($console)).Translate([Security.Principal.SecurityIdentifier]).Value
      $entry = Get-CimInstance Win32_UserProfile -Filter "SID='$consoleSid'"
      if ($entry -and $entry.LocalPath) { $profilePath = [string]$entry.LocalPath; $profileSource = 'console' }
    } catch { }
  }
  if (-not $profilePath) {
    $entry = Get-CimInstance Win32_UserProfile | Where-Object { -not $_.Special -and $_.LocalPath } | Sort-Object LastUseTime -Descending | Select-Object -First 1
    if ($entry) { $profilePath = [string]$entry.LocalPath; $profileSource = 'recent' }
  }
}
$root = $null
if ($profilePath) { $root = Join-Path $profilePath '.orquester\devices' }
$base = $root
if (-not $base) { $base = $env:SystemDrive + '\' }
$drive = Get-CimInstance Win32_LogicalDisk -Filter ("DeviceID='" + (Split-Path -Qualifier $base) + "'")
$sessions = @(Get-CimInstance Win32_Process -Filter "Name='explorer.exe'" | ForEach-Object { [int]$_.SessionId } | Where-Object { $_ -gt 0 } | Sort-Object -Unique)
$gpus = @(Get-CimInstance Win32_VideoController | ForEach-Object { @{ name = [string]$_.Name; driver = [string]$_.DriverVersion; status = [string]$_.Status } })
$node = $null
$java = $false
$accel = $null
if ($root) {
  $nodeExe = Join-Path $root 'node\node.exe'
  if (Test-Path -LiteralPath $nodeExe) { $node = @{ path = $nodeExe; version = (Invoke-Native $nodeExe @('--version')).output.Trim() } }
  $java = Test-Path -LiteralPath (Join-Path $root 'jre\bin\java.exe')
  $emulator = Join-Path $root 'android-sdk\emulator\emulator.exe'
  if (Test-Path -LiteralPath $emulator) { $accel = Invoke-Native $emulator @('-accel-check') }
}
$firmware = $null
if ($cpu -and $null -ne $cpu.VirtualizationFirmwareEnabled) { $firmware = [bool]$cpu.VirtualizationFirmwareEnabled }
$hvp = $null
if ($feature) { $hvp = [int]$feature.InstallState }
Write-OrqJson @{
  os = 'win32'
  caption = [string]$os.Caption
  build = [string]$os.BuildNumber
  user = [string]$identity.Name
  service = $service
  consoleUser = $console
  desktopSessions = $sessions
  profile = $profilePath
  profileSource = $profileSource
  root = $root
  cpus = [int]$cs.NumberOfLogicalProcessors
  totalMemBytes = [int64]$cs.TotalPhysicalMemory
  freeMemBytes = [int64]$os.FreePhysicalMemory * 1024
  diskFreeBytes = $(if ($drive) { [int64]$drive.FreeSpace } else { $null })
  hypervisorPlatform = $hvp
  hypervisorPresent = [bool]$cs.HypervisorPresent
  firmwareVirtualization = $firmware
  gpus = $gpus
  path = [string]$env:Path
  node = $node
  java = $java
  accel = $accel
}
"#;

/// A pinned archive into place: `ORQ_URL` downloaded (curl.exe, else Invoke-WebRequest) to `ORQ_ZIP` unless it is there with SHA-256
/// `ORQ_SHA256`, checked, unpacked (tar.exe, else Expand-Archive) into a staging dir, its `ORQ_INNER` dir (which must hold
/// `ORQ_CHECK`) moved to `ORQ_DEST`, the pin recorded in `ORQ_DEST\.orq-pin`, the archive removed. Already there with that pin:
/// nothing to do. Prints `{ok, cached}` or `{ok: false, error}` (the exit code says nothing).
pub const WIN_INSTALL_ARCHIVE_SCRIPT: &str = r#"try {
  $sha = $env:ORQ_SHA256.ToLowerInvariant()
  $zip = $env:ORQ_ZIP
  $dest = $env:ORQ_DEST
  $pin = Join-Path $dest '.orq-pin'
  if ((Test-Path -LiteralPath $pin) -and ((Get-Content -LiteralPath $pin -Raw).Trim() -eq $sha) -and (Test-Path -LiteralPath (Join-Path $dest $env:ORQ_CHECK))) {
    Write-OrqJson @{ ok = $true; cached = $true }
  } else {
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $zip) | Out-Null
  $pinned = { param($file) (Test-Path -LiteralPath $file) -and ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant() -eq $sha) }
  if (-not (& $pinned $zip)) {
    $part = $zip + '.part'
    Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
    $curl = Join-Path $env:SystemRoot 'System32\curl.exe'
    if (Test-Path -LiteralPath $curl) {
      $run = Invoke-Native $curl @('-fsSL', '--retry', '3', '-o', $part, $env:ORQ_URL)
      if ($run.exitCode -ne 0) { throw ('downloading ' + $env:ORQ_URL + ' failed (curl exit ' + $run.exitCode + '): ' + $run.output.Trim()) }
    } else {
      [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
      Invoke-WebRequest -UseBasicParsing -Uri $env:ORQ_URL -OutFile $part
    }
    if (-not (& $pinned $part)) {
      Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
      throw ('the download of ' + $env:ORQ_URL + ' did not match its pinned checksum')
    }
    Move-Item -LiteralPath $part -Destination $zip -Force
  }
  $staging = $dest + '.staging'
  if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
  New-Item -ItemType Directory -Force -Path $staging | Out-Null
  $tar = Join-Path $env:SystemRoot 'System32\tar.exe'
  if (Test-Path -LiteralPath $tar) {
    $run = Invoke-Native $tar @('-xf', $zip, '-C', $staging)
    if ($run.exitCode -ne 0) { throw ('unpacking ' + $zip + ' failed: ' + $run.output.Trim()) }
  } else {
    Expand-Archive -LiteralPath $zip -DestinationPath $staging -Force
  }
  $unpacked = Join-Path $staging $env:ORQ_INNER
  if (-not (Test-Path -LiteralPath (Join-Path $unpacked $env:ORQ_CHECK))) { throw ('the archive has no ' + $env:ORQ_INNER + '\' + $env:ORQ_CHECK) }
  if (Test-Path -LiteralPath $dest) { Remove-Item -LiteralPath $dest -Recurse -Force }
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest) | Out-Null
  Move-Item -LiteralPath $unpacked -Destination $dest
  Remove-Item -LiteralPath $staging -Recurse -Force
  Set-Content -LiteralPath $pin -Value $sha -Encoding Ascii
  Remove-Item -LiteralPath $zip -Force
  Write-OrqJson @{ ok = $true; cached = $false }
  }
} catch {
  Write-OrqJson @{ ok = $false; error = $_.Exception.Message }
}
"#;

/// A pinned file to `ORQ_DEST` unless it is there with SHA-256 `ORQ_SHA256` (scrcpy-server). Prints `{ok}` or `{ok: false, error}`.
pub const WIN_DOWNLOAD_SCRIPT: &str = r#"try {
  $sha = $env:ORQ_SHA256.ToLowerInvariant()
  $dest = $env:ORQ_DEST
  $pinned = { param($file) (Test-Path -LiteralPath $file) -and ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant() -eq $sha) }
  if (-not (& $pinned $dest)) {
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest) | Out-Null
    $part = $dest + '.part'
    Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
    $curl = Join-Path $env:SystemRoot 'System32\curl.exe'
    if (Test-Path -LiteralPath $curl) {
      $run = Invoke-Native $curl @('-fsSL', '--retry', '3', '-o', $part, $env:ORQ_URL)
      if ($run.exitCode -ne 0) { throw ('downloading ' + $env:ORQ_URL + ' failed (curl exit ' + $run.exitCode + ')') }
    } else {
      [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
      Invoke-WebRequest -UseBasicParsing -Uri $env:ORQ_URL -OutFile $part
    }
    if (-not (& $pinned $part)) {
      Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
      throw ('the download of ' + $env:ORQ_URL + ' did not match its pinned checksum')
    }
    Move-Item -LiteralPath $part -Destination $dest -Force
  }
  Write-OrqJson @{ ok = $true }
} catch {
  Write-OrqJson @{ ok = $false; error = $_.Exception.Message }
}
"#;

/// Start `ORQ_EXE` with the command line tail `ORQ_ARGS` detached (`Start-Process`: no window, its own process outside this script;
/// orq-agent lets it outlive the exec), stdout to `ORQ_LOG` and stderr to `ORQ_LOG.err` (Start-Process cannot send both to one file),
/// in `ORQ_CWD` when set; the `ORQ_*` variables are dropped first so the program does not inherit them. Prints `{pid}`.
pub const WIN_DETACH_SCRIPT: &str = r#"$exe = $env:ORQ_EXE
$argumentLine = $env:ORQ_ARGS
$log = $env:ORQ_LOG
$cwd = $env:ORQ_CWD
foreach ($name in @('ORQ_EXE', 'ORQ_ARGS', 'ORQ_LOG', 'ORQ_CWD')) { Remove-Item -LiteralPath ('Env:' + $name) -ErrorAction SilentlyContinue }
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $log) | Out-Null
$start = @{ FilePath = $exe; PassThru = $true; WindowStyle = 'Hidden'; RedirectStandardOutput = $log; RedirectStandardError = ($log + '.err') }
if ($argumentLine) { $start['ArgumentList'] = $argumentLine }
if ($cwd) { $start['WorkingDirectory'] = $cwd }
$process = Start-Process @start
Write-OrqJson @{ pid = [int]$process.Id }
"#;

/// Processes: one (`ORQ_PID`, with its command line) or all. Each row is
/// `[pid, parentPid, name, startedMs, cpu100ns, executablePath, commandLine]` (`cpu100ns`: kernel + user time in 100 ns units;
/// `startedMs`: the creation time in Unix milliseconds).
pub const WIN_PROCESSES_SCRIPT: &str = r#"$one = [bool]$env:ORQ_PID
if ($one) { $list = @(Get-CimInstance Win32_Process -Filter ('ProcessId=' + [int]$env:ORQ_PID)) } else { $list = @(Get-CimInstance Win32_Process) }
$rows = @($list | ForEach-Object {
  $started = 0
  if ($_.CreationDate) { $started = ([DateTimeOffset]$_.CreationDate).ToUnixTimeMilliseconds() }
  $line = $null
  if ($one) { $line = [string]$_.CommandLine }
  ,@([int]$_.ProcessId, [int]$_.ParentProcessId, [string]$_.Name, [int64]$started, ([int64]$_.KernelModeTime + [int64]$_.UserModeTime), [string]$_.ExecutablePath, $line)
})
Write-OrqJson @{ processes = $rows }
"#;

/// Listening and established TCP sockets: rows `[localAddress, localPort, remoteAddress, remotePort, state]`.
pub const WIN_TCP_SCRIPT: &str = r#"$rows = @(Get-NetTCPConnection -ErrorAction SilentlyContinue | Where-Object { $_.State -eq 'Listen' -or $_.State -eq 'Established' } | ForEach-Object { ,@([string]$_.LocalAddress, [int]$_.LocalPort, [string]$_.RemoteAddress, [int]$_.RemotePort, [string]$_.State) })
Write-OrqJson @{ sockets = $rows }
"#;

/// Available physical memory (what Task Manager calls Available), in bytes.
pub const WIN_MEMORY_SCRIPT: &str = r#"Write-OrqJson @{ freeMemBytes = [int64](Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory * 1024 }
"#;

// The probe

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowsGpuAdapter {
    pub name: String,
    pub driver: String,
    pub status: String,
}

rt::string_enum! {
    /// [`AccelCheck::hypervisor`].
    pub enum AccelHypervisor {
        Whpx = "whpx",
        Aehd = "aehd",
        Haxm = "haxm",
        Kvm = "kvm",
    }
}

/// `emulator -accel-check`: `accel:` / status (0 = usable) / message lines / `accel`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccelCheck {
    pub status: Option<i64>,
    pub message: String,
    /// The hypervisor it names.
    pub hypervisor: Option<AccelHypervisor>,
}

rt::string_enum! {
    /// Whose profile holds the device root ([`WindowsAndroidProbe::profile_source`]).
    pub enum WindowsProfileSource {
        Own = "self",
        Console = "console",
        Recent = "recent",
    }
}

/// [`WindowsAndroidProbe::node`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsNodeProbe {
    /// `/` separators.
    pub path: String,
    pub version: String,
    pub major: Option<i64>,
}

/// What [`WIN_PROBE_SCRIPT`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsAndroidProbe {
    pub caption: String,
    pub build: String,
    /// `MACHINE\user` orq-agent runs as.
    pub user: String,
    /// orq-agent runs as a service account (LocalSystem): the device root is a user's profile.
    pub service: bool,
    /// `MACHINE\user` signed in at the console; `None` when nobody is.
    pub console_user: Option<String>,
    /// Sessions with a desktop (`explorer.exe`), session 0 excluded.
    pub desktop_sessions: Vec<i64>,
    pub profile: Option<String>,
    pub profile_source: Option<WindowsProfileSource>,
    /// The device root (`<profile>\.orquester\devices`, `/` separators here); `None` without a profile.
    pub root: Option<String>,
    pub cpus: i64,
    pub total_mem_bytes: Option<i64>,
    pub free_mem_bytes: Option<i64>,
    pub disk_free_bytes: Option<i64>,
    /// Win32_OptionalFeature InstallState of HypervisorPlatform: 1 enabled, 2 disabled, 3 absent; `None` unknown.
    pub hypervisor_platform: Option<i64>,
    pub hypervisor_present: bool,
    pub firmware_virtualization: Option<bool>,
    pub gpus: Vec<WindowsGpuAdapter>,
    /// The PATH processes get there (`;`-separated, Windows spelling).
    pub path: String,
    pub node: Option<WindowsNodeProbe>,
    pub java: bool,
    /// `None` until the emulator is installed.
    pub accel: Option<AccelCheck>,
}

/// A non-empty string.
fn str_of(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// `emulator -accel-check` output.
pub fn parse_accel_check(output: &str) -> AccelCheck {
    let lines: Vec<&str> = rt::re!(r"\r?\n").split(output).into_iter().map(str16::trim).collect();
    let start = lines.iter().position(|line| *line == "accel:");
    let body = match start {
        Some(start) => {
            let rest = &lines[start + 1..];
            &rest[..rest.iter().position(|line| *line == "accel").unwrap_or(rest.len())]
        }
        None => &lines[..],
    };
    let status = body.first().filter(|line| start.is_some() && rt::re!(r"^\d+$").test(line)).map(|line| num::number(line) as i64);
    let message = body[usize::from(status.is_some())..].iter().copied().filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ");
    let hypervisor = if rt::re!(r"\bWHPX\b", "i").test(&message) {
        Some(AccelHypervisor::Whpx)
    } else if rt::re!(r"\b(AEHD|GVM)\b", "i").test(&message) {
        Some(AccelHypervisor::Aehd)
    } else if rt::re!(r"\bHAXM\b", "i").test(&message) {
        Some(AccelHypervisor::Haxm)
    } else if rt::re!(r"\bKVM\b").test(&message) {
        Some(AccelHypervisor::Kvm)
    } else {
        None
    };
    AccelCheck { status, message, hypervisor }
}

/// The probe's JSON line; fails when it is not one.
pub fn parse_windows_probe(stdout: &str) -> rt::Result<WindowsAndroidProbe> {
    let value = parse_power_shell_json(stdout).filter(|value| value.get("os").and_then(Value::as_str) == Some("win32"));
    let value = value.ok_or_else(|| Error::new("the Windows probe printed no result"))?;
    let text = |key: &str| str_of(value.get(key));
    let int = |key: &str| value.get(key).and_then(Value::as_f64).map(|n| n as i64);
    let truth = |key: &str| value.get(key) == Some(&Value::Bool(true));
    let object = |key: &str| value.get(key).and_then(Value::as_object);
    let positive = |entry: &Value| entry.as_i64().filter(|session| *session > 0);
    let desktop_sessions = match value.get("desktopSessions") {
        Some(Value::Array(sessions)) => sessions.iter().filter_map(positive).collect(),
        // PowerShell writes a list of one as the item itself.
        Some(session) => positive(session).into_iter().collect(),
        None => Vec::new(),
    };
    let adapter = |entry: &Value| {
        let gpu = entry.as_object()?;
        let part = |key: &str| str_of(gpu.get(key));
        Some(WindowsGpuAdapter { name: part("name")?, driver: part("driver").unwrap_or_default(), status: part("status").unwrap_or_default() })
    };
    let gpus = match value.get("gpus") {
        Some(Value::Array(gpus)) => gpus.iter().filter_map(adapter).collect(),
        Some(gpu) => adapter(gpu).into_iter().collect(),
        None => Vec::new(),
    };
    let node = object("node").and_then(|node| Some((str_of(node.get("path"))?, str_of(node.get("version"))?))).map(|(path, version)| {
        let major = rt::re!(r"^v?(\d+)\.").exec(&version).map(|found| num::number(found.str(1)) as i64);
        WindowsNodeProbe { path: from_windows_path(&path), version, major }
    });
    Ok(WindowsAndroidProbe {
        caption: text("caption").unwrap_or_else(|| "Windows".to_owned()),
        build: text("build").unwrap_or_default(),
        user: text("user").unwrap_or_default(),
        service: truth("service"),
        console_user: text("consoleUser"),
        desktop_sessions,
        profile: text("profile"),
        profile_source: text("profileSource").and_then(|source| WindowsProfileSource::from_name(&source)),
        root: text("root").map(|root| from_windows_path(&root)),
        cpus: int("cpus").unwrap_or(1).max(1),
        total_mem_bytes: int("totalMemBytes"),
        free_mem_bytes: int("freeMemBytes"),
        disk_free_bytes: int("diskFreeBytes"),
        hypervisor_platform: int("hypervisorPlatform"),
        hypervisor_present: truth("hypervisorPresent"),
        firmware_virtualization: value.get("firmwareVirtualization").and_then(Value::as_bool),
        gpus,
        path: text("path").unwrap_or_else(|| r"C:\Windows\System32;C:\Windows".to_owned()),
        node,
        java: truth("java"),
        accel: object("accel").map(|accel| parse_accel_check(accel.get("output").and_then(Value::as_str).unwrap_or_default())),
    })
}

/// Whether emulators get WHPX now: the feature on and the hypervisor running (and the emulator agreeing, once it is installed).
pub fn whpx_ready(probe: &WindowsAndroidProbe) -> bool {
    probe.hypervisor_platform == Some(1) && probe.hypervisor_present && probe.accel.as_ref().is_none_or(|accel| accel.status == Some(0))
}

/// Whose profile the device root is in (the account orq-agent runs as, or the profile's folder name).
fn profile_owner(probe: &WindowsAndroidProbe) -> String {
    if !probe.service {
        return windows_user_name(Some(&probe.user));
    }
    probe.profile.as_ref().map_or_else(|| "the machine's user".to_owned(), |profile| basename(&from_windows_path(profile)))
}

/// The account name without its machine or domain (`DESKTOP-1\user` → `user`).
pub fn windows_user_name(account: Option<&str>) -> String {
    account.and_then(|account| account.rsplit('\\').next()).filter(|name| !name.is_empty()).unwrap_or("user").to_owned()
}

// Pinned toolchain

rt::string_enum! {
    /// [`WindowsArtifact::id`].
    pub enum WindowsArtifactId {
        Node = "node",
        Jre = "jre",
        PlatformTools = "platform-tools",
        Emulator = "emulator",
        CmdlineTools = "cmdline-tools",
        SystemImage = "system-image",
    }
}

/// One pinned Windows archive and where it goes under the device root. Derefs to its [`PinnedDownload`] (`url`, `sha256`, `size`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsArtifact {
    pub id: WindowsArtifactId,
    pub label: &'static str,
    /// The version it pins (shown in readiness).
    pub version: &'static str,
    pub download: PinnedDownload,
    /// Where its inner dir goes, relative to the device root (`/`-separated).
    pub dest: &'static str,
    /// The top-level dir inside the archive.
    pub inner: &'static str,
    /// A file inside `dest` that marks it installed.
    pub check: &'static str,
}
impl Deref for WindowsArtifact {
    type Target = PinnedDownload;
    fn deref(&self) -> &PinnedDownload {
        &self.download
    }
}

const fn pinned(url: &'static str, sha256: &'static str, size: i64) -> PinnedDownload {
    PinnedDownload { url: Cow::Borrowed(url), sha256: Cow::Borrowed(sha256), size: Some(size) }
}

/// The pins (SHA-256 measured from the official archives; Google's SHA-1 in its repository manifest matched too). The emulator and
/// system image are those the Linux hosts' sdkmanager installs as stable today (emulator 37.3.10;
/// `system-images;android-35;google_apis;x86_64` revision 9).
pub const WINDOWS_ANDROID_ARTIFACTS: &[WindowsArtifact] = &[
    WindowsArtifact {
        id: WindowsArtifactId::Node,
        label: "Node.js",
        version: "24.22.3",
        download: pinned(
            "https://nodejs.org/dist/v24.22.3/node-v24.22.3-win-x64.zip",
            "e612af99f626ab415ea225af6bce5c971feb448cb5cae250bb1c3fa50c5f7d9f",
            37_762_649,
        ),
        dest: "node",
        inner: "node-v24.22.3-win-x64",
        check: "node.exe",
    },
    WindowsArtifact {
        id: WindowsArtifactId::Jre,
        label: "Java runtime (Temurin 17)",
        version: "17.0.21.1+2",
        download: pinned(
            "https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17.0.21.1%2B2/OpenJDK17U-jre_x64_windows_hotspot_17.0.21.1_2.zip",
            "739d8f2fd286dc2736d55cc8c9260980baefd275ad48cda242335bb0f08e0795",
            43_874_958,
        ),
        dest: "jre",
        inner: "jdk-17.0.21.1+2-jre",
        check: "bin/java.exe",
    },
    WindowsArtifact {
        id: WindowsArtifactId::PlatformTools,
        label: "Android platform-tools",
        version: "37.0.3",
        download: pinned(
            "https://dl.google.com/android/repository/platform-tools_r37.0.3-win.zip",
            "89d108360a3bf2924d3bea837239edaccc22fd6ff5befd3787c4348a9fe4f09d",
            8_188_601,
        ),
        dest: "android-sdk/platform-tools",
        inner: "platform-tools",
        check: "adb.exe",
    },
    WindowsArtifact {
        id: WindowsArtifactId::Emulator,
        label: "Android emulator",
        version: "37.3.10",
        download: pinned(
            "https://dl.google.com/android/repository/emulator-windows_x64-16970787.zip",
            "d069eab462ea1da4a18e21b0887c4f95ea240ffba26a1760db056a6f1b0c0338",
            456_613_348,
        ),
        dest: "android-sdk/emulator",
        inner: "emulator",
        check: "emulator.exe",
    },
    WindowsArtifact {
        id: WindowsArtifactId::CmdlineTools,
        label: "Android command-line tools",
        version: "23.0",
        download: pinned(
            "https://dl.google.com/android/repository/commandlinetools-win-16111833_latest.zip",
            "e5885e2e59038c0778a85fc19f01de7ce7c567c105553f7617b936b1e0e87b2b",
            154_957_218,
        ),
        dest: "android-sdk/cmdline-tools/latest",
        inner: "cmdline-tools",
        check: "bin/avdmanager.bat",
    },
    WindowsArtifact {
        id: WindowsArtifactId::SystemImage,
        label: "Android 15 system image (Google APIs, x86_64)",
        version: "35 r9",
        download: pinned(
            "https://dl.google.com/android/repository/sys-img/google_apis/x86_64-35_r09.zip",
            "c67b9ba0ff5bc0eb6d046871bfa228af14d4d47b02f0cdae94f048e511b7566e",
            1_738_815_903,
        ),
        dest: "android-sdk/system-images/android-35/google_apis/x86_64",
        inner: "x86_64",
        check: "system.img",
    },
];

/// avdmanager finds the system image by its `source.properties`, but the emulator only by a `package.xml` (sdkmanager writes one;
/// the archive has none): this one, written beside it.
pub const WINDOWS_EMULATOR_PACKAGE_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<ns2:repository xmlns:ns2="http://schemas.android.com/repository/android/common/02" xmlns:ns5="http://schemas.android.com/repository/android/generic/02" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><localPackage path="emulator" obsolete="false"><type-details xsi:type="ns5:genericDetailsType"/><revision><major>37</major><minor>3</minor><micro>10</micro></revision><display-name>Android Emulator</display-name></localPackage></ns2:repository>
"#;

/// The archive's download path, under the device root's download cache (`layout.downloads`).
pub fn windows_artifact_zip(layout: &AndroidLayout, artifact: &WindowsArtifact) -> String {
    // The pins' URLs are valid.
    let pathname = Url::parse(&artifact.url).map(|url| url.pathname().to_owned()).unwrap_or_default();
    join(&[&layout.downloads, &basename(&pathname)])
}

/// Free disk an install of every archive needs (downloads and unpacked, with room to spare).
pub const WINDOWS_TOOLCHAIN_DISK_BYTES: i64 = 12 * 1024 * 1024 * 1024;

/// The device root's Node.
pub fn windows_node_path(root: &str) -> String {
    join(&[root, "node", "node.exe"])
}

/// The device root's JRE.
pub fn windows_java_home(root: &str) -> String {
    join(&[root, "jre"])
}

/// npm's CLI in the pinned Node (run with node.exe: no `.cmd` shim in between).
pub fn windows_npm_cli(root: &str) -> String {
    join(&[root, "node", "node_modules", "npm", "bin", "npm-cli.js"])
}

/// The options of [`build_windows_android_env`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsAndroidEnvOptions {
    /// The device root.
    pub root: String,
    pub adb_port: i64,
}

/// The environment of the Android tools there: the shared one (`build_android_env`: the SDK, AVD, adb port, hub and agent-device
/// dirs) with a Windows PATH (`;`, Node, the SDK tools and the JRE first, then the machine's), `JAVA_HOME`, `TEMP`/`TMP`, and no XDG
/// variables. orq-agent merges it over its own environment (`SystemRoot`, `PATHEXT`, … stay). Reads the probe's `path` and `user`.
pub fn build_windows_android_env(layout: &AndroidLayout, probe: &WindowsAndroidProbe, options: &WindowsAndroidEnvOptions) -> Env {
    let node_path = windows_node_path(&options.root);
    let java_home = windows_java_home(&options.root);
    let shared = AndroidEnvOptions { user: windows_user_name(Some(&probe.user)), node_path: node_path.clone(), adb_port: options.adb_port };
    let mut env = build_android_env(layout, &Env::new(), &shared);
    env.retain(|key, _| !key.starts_with("XDG_"));
    let own = [
        dirname(&node_path),
        join(&[&layout.sdk, "platform-tools"]),
        join(&[&layout.sdk, "emulator"]),
        join(&[&layout.sdk, "cmdline-tools", "latest", "bin"]),
        join(&[&java_home, "bin"]),
    ];
    let mut path = own.map(|dir| to_windows_path(&dir)).join(";");
    path.push(';');
    path.push_str(&probe.path);
    for (key, value) in [("PATH", path), ("JAVA_HOME", java_home), ("TEMP", layout.tmp.clone()), ("TMP", layout.tmp.clone())] {
        env.insert(key.to_owned(), value);
    }
    env
}

// AVDs

/// Guest RAM of a Windows host's emulators (the mini PC fits one beside Windows).
pub const WINDOWS_AVD_RAM_MB: i64 = 1536;

/// The AVD's `config.ini` with [`WINDOWS_AVD_RAM_MB`] of guest RAM (the snapshot is saved with it, so every boot gets it).
pub fn patch_windows_avd_config(config: &str) -> String {
    let line = format!("hw.ramSize={WINDOWS_AVD_RAM_MB}");
    let known = rt::re!(r"^hw\.ramSize\s*=.*$", "m");
    if known.test(config) {
        return known.replace(config, &line);
    }
    format!("{}{line}\n", rt::re!(r"\n?$").replace(config, "\n"))
}

/// Whether the AVD's config already has the Windows guest RAM.
pub fn has_windows_avd_ram(config: &str) -> bool {
    Regex::new(&format!(r"^hw\.ramSize\s*=\s*{WINDOWS_AVD_RAM_MB}M?\s*$"), "m").is_ok_and(|set| set.test(config))
}

// GPU

rt::string_enum! {
    /// The Windows GPU modes, best first.
    pub enum WindowsGpuMode {
        Host = "host",
        AngleIndirect = "angle_indirect",
        SwiftshaderIndirect = "swiftshader_indirect",
    }
}
pub const WINDOWS_HOST_GPU_MODE: WindowsGpuMode = WindowsGpuMode::Host;
pub const WINDOWS_ANGLE_GPU_MODE: WindowsGpuMode = WindowsGpuMode::AngleIndirect;
pub const WINDOWS_SOFTWARE_GPU_MODE: WindowsGpuMode = WindowsGpuMode::SwiftshaderIndirect;

rt::string_enum! {
    /// Where an emulator runs: orq-agent's service session, or the signed-in user's desktop through its helper.
    pub enum WindowsSession {
        Service = "service",
        Desktop = "desktop",
    }
}

/// One way to try: a GPU mode, the session it needs, and whether its boot must render on hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowsGpuAttempt {
    pub gpu: WindowsGpuMode,
    pub session: WindowsSession,
    pub hardware: bool,
}

/// Adapters that are no GPU to render on: Microsoft's software ones, remote and virtual displays.
fn is_not_a_gpu(name: &str) -> bool {
    rt::re!(r"microsoft basic|basic render|remote display|remotefx|virtual|hyper-v|parsec|citrix|vmware|virtualbox|mirage|displaylink|spacedesk", "i").test(name)
}
fn names_gpu_vendor(name: &str) -> bool {
    rt::re!(r"\b(amd|radeon|ati|nvidia|geforce|quadro|rtx|intel|arc|iris|uhd|hd graphics|adreno|qualcomm)\b", "i").test(name)
}

/// The machine's real GPU (working, from a known vendor; virtual and software adapters skipped), or `None`.
pub fn windows_host_gpu(adapters: &[WindowsGpuAdapter]) -> Option<&WindowsGpuAdapter> {
    let works = |status: &str| status.is_empty() || rt::re!(r"^ok$", "i").test(status);
    adapters.iter().find(|adapter| names_gpu_vendor(&adapter.name) && !is_not_a_gpu(&adapter.name) && works(&adapter.status))
}

/// What a failed hardware mode is remembered by: a new driver or emulator tries it again.
pub fn windows_gpu_signature(gpu: &WindowsGpuAdapter, emulator_revision: Option<&str>) -> String {
    format!("{} {} · emulator {}", gpu.name, gpu.driver, emulator_revision.unwrap_or("unknown"))
}

/// The hardware modes that failed (`host`, `angle_indirect`) with their signature, as remembered in the host's state file (its key
/// order is the file's).
pub type WindowsGpuFailures = IndexMap<WindowsGpuMode, String>;

/// The remembered failures from the state file's `windowsGpuFailed` (tolerant of anything else; `None`: the key is absent).
pub fn read_gpu_failures(value: Option<&Value>) -> WindowsGpuFailures {
    let Some(record) = value.and_then(Value::as_object) else { return WindowsGpuFailures::new() };
    let modes = [WINDOWS_HOST_GPU_MODE, WINDOWS_ANGLE_GPU_MODE].into_iter();
    modes.filter_map(|mode| Some((mode, record.get(mode.as_str())?.as_str()?.to_owned()))).collect()
}

/// The argument of [`windows_gpu_plan`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowsGpuPlanInput {
    pub desktop_session: bool,
    pub gpu: Option<WindowsGpuAdapter>,
    pub failed: WindowsGpuFailures,
    pub emulator_revision: Option<String>,
}

/// The modes a golden snapshot tries, best first: `host` in the desktop session (only while the box has the desktop-session helper),
/// `angle_indirect` from the service session (Direct3D 11 may reach the GPU there too), both only with a real GPU and unless they
/// failed on this GPU, driver and emulator; then software, always.
pub fn windows_gpu_plan(input: &WindowsGpuPlanInput) -> Vec<WindowsGpuAttempt> {
    let mut plan = Vec::new();
    if let Some(gpu) = &input.gpu {
        let signature = windows_gpu_signature(gpu, input.emulator_revision.as_deref());
        let failed = |mode: WindowsGpuMode| input.failed.get(&mode) == Some(&signature);
        if input.desktop_session && !failed(WINDOWS_HOST_GPU_MODE) {
            plan.push(WindowsGpuAttempt { gpu: WINDOWS_HOST_GPU_MODE, session: WindowsSession::Desktop, hardware: true });
        }
        if !failed(WINDOWS_ANGLE_GPU_MODE) {
            plan.push(WindowsGpuAttempt { gpu: WINDOWS_ANGLE_GPU_MODE, session: WindowsSession::Service, hardware: true });
        }
    }
    plan.push(WindowsGpuAttempt { gpu: WINDOWS_SOFTWARE_GPU_MODE, session: WindowsSession::Service, hardware: false });
    plan
}

/// The session an emulator command line needs: `-gpu host` renders with the desktop's OpenGL driver.
pub fn windows_launch_session(args: &[impl AsRef<str>]) -> WindowsSession {
    let mode = args.iter().position(|arg| arg.as_ref() == "-gpu").and_then(|at| args.get(at + 1));
    if mode.is_some_and(|mode| mode.as_ref() == WINDOWS_HOST_GPU_MODE.as_str()) { WindowsSession::Desktop } else { WindowsSession::Service }
}

/// A golden snapshot as [`windows_lease_launch`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowsGoldenRef<'a> {
    pub gpu: &'a str,
    pub snapshot: &'a str,
}
impl<'a> From<&'a BoxGolden> for WindowsGoldenRef<'a> {
    fn from(golden: &'a BoxGolden) -> Self {
        Self { gpu: &golden.gpu, snapshot: &golden.snapshot }
    }
}

/// How a lease boots ([`windows_lease_launch`]): the `gpu`, `snapshot` and `cold_boot` of an `EmulatorLaunch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsLeaseLaunch {
    pub gpu: String,
    pub snapshot: Option<String>,
    pub cold_boot: bool,
}

/// How a lease boots: from the golden snapshot with its GPU mode, unless that mode needs the desktop session and the box has none
/// now; then cold with the best mode the service session can run (a snapshot loads only with the mode it was saved with).
pub fn windows_lease_launch(golden: Option<WindowsGoldenRef<'_>>, plan: &[WindowsGpuAttempt], desktop_session: bool) -> WindowsLeaseLaunch {
    if let Some(golden) = golden.filter(|golden| golden.gpu != WINDOWS_HOST_GPU_MODE.as_str() || desktop_session) {
        return WindowsLeaseLaunch { gpu: golden.gpu.to_owned(), snapshot: Some(golden.snapshot.to_owned()), cold_boot: false };
    }
    let usable = plan.iter().find(|attempt| attempt.session == WindowsSession::Service || desktop_session);
    let gpu = usable.map_or(WINDOWS_SOFTWARE_GPU_MODE, |attempt| attempt.gpu);
    WindowsLeaseLaunch { gpu: gpu.as_str().to_owned(), snapshot: None, cold_boot: true }
}

/// A desktop-session launch the box cannot run now (no helper connected): not a GPU failure, nothing is remembered. Its code is
/// `NO_DESKTOP_SESSION`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoDesktopSessionError {
    pub message: String,
}
impl NoDesktopSessionError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
/// "the desktop-session helper is not connected".
impl Default for NoDesktopSessionError {
    fn default() -> Self {
        Self::new("the desktop-session helper is not connected")
    }
}
impl ErrorClass for NoDesktopSessionError {
    fn name(&self) -> Cow<'static, str> {
        "NoDesktopSessionError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some("NO_DESKTOP_SESSION".into())
    }
}

/// Try `plan` in order until one attempt works: a failed hardware mode is reported to `remember` (`(entry, failed)`; later goldens
/// skip it), a missing desktop session only moves on. Resolves the attempt that worked; fails with every failure when none did, or at
/// once when `signal` aborted.
pub async fn try_gpu_modes(
    plan: &[WindowsGpuAttempt],
    attempt: impl AsyncFn(WindowsGpuAttempt) -> rt::Result<()>,
    remember: impl AsyncFn(WindowsGpuAttempt, bool) -> rt::Result<()>,
    signal: &AbortSignal,
) -> rt::Result<WindowsGpuAttempt> {
    let mut failures = Vec::new();
    for entry in plan.iter().copied() {
        let tried = async {
            attempt(entry).await?;
            if entry.hardware {
                remember(entry, false).await?;
            }
            rt::Result::<()>::Ok(())
        };
        let Err(error) = tried.await else { return Ok(entry) };
        if signal.aborted() {
            return Err(error);
        }
        failures.push(format!("{}: {}", entry.gpu, error.message()));
        if entry.hardware && !error.is::<NoDesktopSessionError>() {
            remember(entry, true).await?;
        }
    }
    Err(Error::new(failures.join("; ")))
}

/// Software rasterizers a renderer string names: SwiftShader, Mesa's, and Microsoft's (WARP / Basic Render Driver, GDI Generic).
fn is_software_renderer(text: &str) -> bool {
    rt::re!(r"swiftshader|llvmpipe|softpipe|lavapipe|basic render|microsoft basic|\bwarp\b|gdi generic", "i").test(text)
}

/// Whether the guest renders in software: `SurfaceFlinger`'s `GLES:` line, or, when the dump has none, the emulator's own
/// `Graphics Adapter` / `Renderer` log lines (`""`: no log). `None` when neither says.
pub fn windows_renders_in_software(surface_flinger_dump: &str, emulator_log: &str) -> Option<bool> {
    let split = |text| rt::re!(r"\r?\n").split(text).into_iter();
    if let Some(gles) = split(surface_flinger_dump).find(|line| rt::re!(r"^\s*GLES:").test(line)) {
        return Some(is_software_renderer(gles));
    }
    split(emulator_log).filter(|line| rt::re!(r"graphics adapter|renderer", "i").test(line)).map(is_software_renderer).reduce(|a, b| a || b)
}

// Capacity

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
/// One emulator: its guest RAM plus the emulator's own (QEMU, the GPU pipe, buffers).
pub const WINDOWS_EMULATOR_BYTES: f64 = WINDOWS_AVD_RAM_MB as f64 * 1024.0 * 1024.0 + 0.75 * GB;
/// Free RAM left to Windows and the hub.
pub const WINDOWS_RESERVED_BYTES: f64 = 1.5 * GB;
const WINDOWS_HARD_CAP: i64 = 16;
const VCPUS_PER_EMULATOR: i64 = 2;
const EMULATOR_DISK_BYTES: f64 = 2.0 * GB;
const DISK_RESERVED_BYTES: f64 = 4.0 * GB;

/// The argument of [`windows_android_capacity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowsAndroidCapacityInput {
    pub cpus: i64,
    pub free_mem_bytes: Option<i64>,
    /// Emulators running now.
    pub running: i64,
    pub free_disk_bytes: Option<i64>,
}

/// How many emulators a Windows host may run: the least of the CPU formula (one per two logical CPUs), the memory formula (the running
/// ones plus what fits in the available RAM above a 1.5 GB reserve, [`WINDOWS_EMULATOR_BYTES`] each), the disk formula and the hard cap
/// of 16. The mini PC (16 threads, 6.9 GB usable, ~4.6 GB available at idle) gets one.
pub fn windows_android_capacity(input: &WindowsAndroidCapacityInput) -> i64 {
    let by_cpu = input.cpus.div_euclid(VCPUS_PER_EMULATOR).max(1);
    let disk_room = |free: i64| num::max(0.0, ((free as f64 - DISK_RESERVED_BYTES) / EMULATOR_DISK_BYTES).floor()) as i64;
    let by_disk = input.free_disk_bytes.map_or(WINDOWS_HARD_CAP, |free| input.running + disk_room(free));
    local_capacity(&CapacityInput {
        max_local_devices: WINDOWS_HARD_CAP.min(by_cpu).min(by_disk),
        mem_available_bytes: input.free_mem_bytes,
        running: input.running,
        threads: input.cpus,
        reserved_bytes: Some(WINDOWS_RESERVED_BYTES),
        emulator_bytes: Some(WINDOWS_EMULATOR_BYTES),
    })
    .total
}

/// What the capacity was measured from (`DeviceCapacity.basis`).
pub fn windows_capacity_basis(probe: &WindowsAndroidProbe, free_mem_bytes: Option<i64>, probed_at: &str) -> DeviceCapacityBasis {
    DeviceCapacityBasis {
        cpus: probe.cpus,
        free_mem_bytes: free_mem_bytes.or(probe.free_mem_bytes).unwrap_or(0),
        free_disk_bytes: probe.disk_free_bytes,
        accel: whpx_ready(probe).then_some(DeviceHostAccel::Whpx),
        probed_at: probed_at.to_owned(),
    }
}

// Environment problems

/// The command that turns WHPX on (an administrator PowerShell; a restart finishes it).
pub const ENABLE_WHPX_COMMAND: &str = "Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All";

/// Why WHPX is not usable, with the fix; `None` when it is.
pub fn whpx_problem(probe: &WindowsAndroidProbe, machine: &str) -> Option<MachineProblem> {
    if whpx_ready(probe) {
        return None;
    }
    let turn_on = format!("In an administrator PowerShell on {machine}: {ENABLE_WHPX_COMMAND}, then restart {machine}.");
    let (message, fix) = if probe.hypervisor_platform != Some(1) {
        (format!("Windows Hypervisor Platform is off on {machine}, so its Android emulators can't use hardware acceleration."), turn_on)
    } else if !probe.hypervisor_present {
        let fix = if probe.firmware_virtualization == Some(false) {
            format!("Turn on CPU virtualization (AMD SVM or Intel VT-x) in {machine}'s firmware settings, then start Windows again.")
        } else {
            format!("Restart {machine} to finish turning on Windows Hypervisor Platform.")
        };
        (format!("The Windows hypervisor is not running on {machine}, so its Android emulators can't use hardware acceleration."), fix)
    } else {
        let why = probe.accel.as_ref().map(|accel| accel.message.as_str()).filter(|message| !message.is_empty()).unwrap_or("its accel check failed");
        (format!("The Android emulator on {machine} can't use Windows Hypervisor Platform: {why}."), turn_on)
    };
    Some(MachineProblem { code: MachineProblemCode::WhpxOff, machine_id: None, message, fix: Some(fix) })
}

/// The argument of [`windows_probe_problems`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsProblemsInput {
    /// The machine's name.
    pub machine: String,
    pub desktop_session: bool,
    /// The GPU mode of the golden snapshot; `None`: none yet.
    pub golden_gpu: Option<String>,
}

/// The owner's Windows machine's problems for devices: WHPX ([`whpx_problem`]), and no desktop session (the box lacks the
/// desktop-session helper, so `-gpu host` can't run) unless the golden snapshot already renders on the GPU from the service session
/// (`angle_indirect`).
pub fn windows_probe_problems(probe: &WindowsAndroidProbe, input: &WindowsProblemsInput) -> Vec<MachineProblem> {
    let machine = &input.machine;
    let mut problems = Vec::from_iter(whpx_problem(probe, machine));
    let on_gpu = [WINDOWS_ANGLE_GPU_MODE, WINDOWS_HOST_GPU_MODE].iter().any(|mode| input.golden_gpu.as_deref() == Some(mode.as_str()));
    if input.desktop_session || on_gpu {
        return problems;
    }
    let (message, fix) = if probe.console_user.is_some() {
        (
            format!("{machine}'s desktop-session helper is not connected, so its emulators can't render on its GPU through the desktop (they use Direct3D through ANGLE, or software)."),
            format!("Sign out of {machine} and back in (the helper starts at sign-in), or pair {machine} again to reinstall the helper."),
        )
    } else {
        (
            format!("Nobody is signed in at {machine}'s screen, so its emulators can't render on its GPU through the desktop session (they use Direct3D through ANGLE, or software)."),
            format!(
                r"Turn on automatic sign-in for {} on {machine}: run Sysinternals Autologon (autologon.exe), or set AutoAdminLogon=1, DefaultUserName and DefaultPassword under HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon; then restart {machine}.",
                profile_owner(probe)
            ),
        )
    };
    problems.push(MachineProblem { code: MachineProblemCode::NoDesktopSession, machine_id: None, message, fix: Some(fix) });
    problems
}

#[cfg(test)]
#[path = "win32_remote_test.rs"]
mod win32_remote_test;
