import { join, win32 } from "node:path";

export const WINDOWS_LOCKED_ACCESS_SERVICE = "OpenBotCodeRemoteDesktop";
export const WINDOWS_LOCKED_ACCESS_SERVICE_FILE = "codebot-remote-desktop-service.exe";
const MAC_LOGIN_WINDOW_AGENT_LABEL = "app.openbotcode.remote-desktop.loginwindow";
export const MAC_LOGIN_WINDOW_AGENT_PLIST = `/Library/LaunchAgents/${MAC_LOGIN_WINDOW_AGENT_LABEL}.plist`;
export const MAC_LOGIN_WINDOW_HELPER_DIRECTORY = "/Library/PrivilegedHelperTools/OpenBot Code Remote Desktop";
export const MAC_LOGIN_WINDOW_STATE_DIRECTORY = "/Library/Application Support/OpenBot Code/Remote Desktop";
export const MAC_LOGIN_WINDOW_SUNSHINE = join(
  MAC_LOGIN_WINDOW_HELPER_DIRECTORY,
  "Sunshine.app",
  "Contents",
  "MacOS",
  "Sunshine",
);

const WINDOWS_SERVICE_SDDL_BASE =
  "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)";
const SECURITY_IDENTIFIER = /^S-1-(?:5-21|12-1)(?:-\d{1,10}){3,5}$/u;

export interface WindowsLockedAccessLayout {
  installDirectory: string;
  runtimeDirectory: string;
  serviceExecutable: string;
  stateDirectory: string;
}

export function windowsLockedAccessLayout(
  environment: Readonly<Record<string, string | undefined>>,
): WindowsLockedAccessLayout {
  const installDirectory = win32.join(environment.ProgramFiles ?? "C:\\Program Files", "OpenBot Code Remote Desktop");
  return {
    installDirectory,
    runtimeDirectory: win32.join(installDirectory, "runtime"),
    serviceExecutable: win32.join(installDirectory, WINDOWS_LOCKED_ACCESS_SERVICE_FILE),
    stateDirectory: win32.join(environment.ProgramData ?? "C:\\ProgramData", "OpenBot Code", "Remote Desktop"),
  };
}

function windowsServiceSecurity(userSid: string): string {
  if (!SECURITY_IDENTIFIER.test(userSid)) throw new Error("The Windows account identifier is not valid.");
  return `${WINDOWS_SERVICE_SDDL_BASE}(A;;CCLCSWRPWPDTLOCRRC;;;${userSid})`;
}

function powerShellText(value: string): string {
  return `'${value.replaceAll("'", "''")}'`;
}

export function windowsInstallScript(input: {
  runtimeSource: string;
  serviceSource: string;
  userSid: string;
  layout: WindowsLockedAccessLayout;
}): string {
  const security = windowsServiceSecurity(input.userSid);
  return [
    "$ErrorActionPreference = 'Stop'",
    `$name = ${powerShellText(WINDOWS_LOCKED_ACCESS_SERVICE)}`,
    `$install = ${powerShellText(input.layout.installDirectory)}`,
    `$runtime = ${powerShellText(input.layout.runtimeDirectory)}`,
    `$executable = ${powerShellText(input.layout.serviceExecutable)}`,
    `$state = ${powerShellText(input.layout.stateDirectory)}`,
    `$runtimeSource = ${powerShellText(input.runtimeSource)}`,
    `$serviceSource = ${powerShellText(input.serviceSource)}`,
    `$sid = ${powerShellText(input.userSid)}`,
    "function Invoke-Checked([string]$file, [string[]]$arguments) {",
    "  & $file @arguments | Out-Null",
    '  if ($LASTEXITCODE -ne 0) { throw "$file $($arguments[0]) failed with $LASTEXITCODE" }',
    "}",
    ...windowsRemoveServiceLines(),
    "if (Test-Path -LiteralPath $install) { Remove-Item -LiteralPath $install -Recurse -Force }",
    "New-Item -ItemType Directory -Force -Path $runtime | Out-Null",
    "Copy-Item -Path (Join-Path $runtimeSource '*') -Destination $runtime -Recurse -Force",
    "Copy-Item -LiteralPath $serviceSource -Destination $executable -Force",
    "Invoke-Checked 'icacls.exe' @($install, '/reset', '/T', '/Q')",
    "if (Test-Path -LiteralPath $state) { Remove-Item -LiteralPath $state -Recurse -Force }",
    "New-Item -ItemType Directory -Force -Path $state | Out-Null",
    "Invoke-Checked 'icacls.exe' @($state, '/setowner', '*S-1-5-18', '/Q')",
    "Invoke-Checked 'icacls.exe' @($state, '/inheritance:r', '/grant:r', '*S-1-5-18:(OI)(CI)F', '*S-1-5-32-544:(OI)(CI)F', ('*' + $sid + ':(OI)(CI)RX'), '/Q')",
    "New-Service -Name $name -BinaryPathName ('\"' + $executable + '\"') -StartupType Manual -DisplayName 'OpenBot Code remote desktop (locked screen)' -Description 'Lets OpenBot Code show the lock screen, the sign-in screen and administrator prompts to its remote desktop. It runs only while a remote desktop session uses it.' | Out-Null",
    `Invoke-Checked 'sc.exe' @('sdset', $name, ${powerShellText(security)})`,
    "",
  ].join("\r\n");
}

function windowsRemoveServiceLines(): string[] {
  return [
    "$existing = Get-Service -Name $name -ErrorAction SilentlyContinue",
    "if ($existing) {",
    "  if ($existing.Status -ne 'Stopped') { Stop-Service -Name $name -Force -ErrorAction SilentlyContinue }",
    "  & sc.exe delete $name | Out-Null",
    "  for ($wait = 0; $wait -lt 100 -and (Get-Service -Name $name -ErrorAction SilentlyContinue); $wait++) { Start-Sleep -Milliseconds 100 }",
    "  if (Get-Service -Name $name -ErrorAction SilentlyContinue) { throw 'The old service is still registered.' }",
    "}",
  ];
}

export function windowsUninstallScript(layout: WindowsLockedAccessLayout): string {
  return [
    "$ErrorActionPreference = 'Stop'",
    `$name = ${powerShellText(WINDOWS_LOCKED_ACCESS_SERVICE)}`,
    `$install = ${powerShellText(layout.installDirectory)}`,
    `$state = ${powerShellText(layout.stateDirectory)}`,
    ...windowsRemoveServiceLines(),
    "if (Test-Path -LiteralPath $install) { Remove-Item -LiteralPath $install -Recurse -Force }",
    "if (Test-Path -LiteralPath $state) { Remove-Item -LiteralPath $state -Recurse -Force }",
    "",
  ].join("\r\n");
}

export function windowsElevatedCommand(script: string): string[] {
  const encoded = Buffer.from(script, "utf16le").toString("base64");
  return [
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    [
      "$ErrorActionPreference = 'Stop'",
      `$process = Start-Process -FilePath 'powershell.exe' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', '${encoded}')`,
      "exit $process.ExitCode",
    ].join("; "),
  ];
}

export const WINDOWS_CURRENT_USER_SID_COMMAND = [
  "-NoProfile",
  "-NonInteractive",
  "-Command",
  "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value",
];

function shellText(value: string): string {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

function xmlText(value: string): string {
  return value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
}

export interface MacLoginWindowCredentials {
  username: string;
  salt: string;
  hash: string;
  port: number;
}

function macLoginWindowAgentPlist(): string {
  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">',
    '<plist version="1.0">',
    "<dict>",
    "  <key>Label</key>",
    `  <string>${MAC_LOGIN_WINDOW_AGENT_LABEL}</string>`,
    "  <key>LimitLoadToSessionType</key>",
    "  <array>",
    "    <string>LoginWindow</string>",
    "  </array>",
    "  <key>ProgramArguments</key>",
    "  <array>",
    `    <string>${xmlText(MAC_LOGIN_WINDOW_SUNSHINE)}</string>`,
    `    <string>${xmlText(join(MAC_LOGIN_WINDOW_STATE_DIRECTORY, "sunshine.conf"))}</string>`,
    "  </array>",
    "  <key>EnvironmentVariables</key>",
    "  <dict>",
    "    <key>CODEBOT_REMOTE_SETUP</key>",
    "    <string>1</string>",
    "  </dict>",
    "  <key>RunAtLoad</key>",
    "  <true/>",
    "  <key>KeepAlive</key>",
    "  <true/>",
    "  <key>ThrottleInterval</key>",
    "  <integer>10</integer>",
    "  <key>StandardOutPath</key>",
    `  <string>${xmlText(join(MAC_LOGIN_WINDOW_STATE_DIRECTORY, "sunshine-output.log"))}</string>`,
    "  <key>StandardErrorPath</key>",
    `  <string>${xmlText(join(MAC_LOGIN_WINDOW_STATE_DIRECTORY, "sunshine-output.log"))}</string>`,
    "</dict>",
    "</plist>",
    "",
  ].join("\n");
}

function macLoginWindowSunshineConfig(port: number): string {
  const state = (name: string) => join(MAC_LOGIN_WINDOW_STATE_DIRECTORY, name);
  return [
    "sunshine_name = CodeBot Remote Desktop",
    `port = ${port}`,
    "upnp = disabled",
    "stream_audio = disabled",
    "origin_web_ui_allowed = pc",
    "address_family = ipv4",
    "bind_address = 127.0.0.1",
    "system_tray = disabled",
    `credentials_file = ${state("sunshine-credentials.json")}`,
    `file_state = ${state("sunshine-state.json")}`,
    `file_apps = ${state("sunshine-apps.json")}`,
    `pkey = ${state("sunshine-key.pem")}`,
    `cert = ${state("sunshine-cert.pem")}`,
    `log_path = ${state("sunshine.log")}`,
    "",
  ].join("\n");
}

export function macInstallScript(input: { sunshineApp: string; credentials: MacLoginWindowCredentials }): string {
  const { credentials } = input;
  if (!/^[A-Za-z0-9_-]{1,64}$/u.test(credentials.username) || !/^[A-Fa-f0-9]{16,128}$/u.test(credentials.salt))
    throw new Error("The login window credentials are not valid.");
  if (!/^[A-Fa-f0-9]{64}$/u.test(credentials.hash)) throw new Error("The login window credentials are not valid.");
  if (!Number.isInteger(credentials.port) || credentials.port < 1024 || credentials.port > 65000)
    throw new Error("The login window port is not valid.");
  const credentialsJson = JSON.stringify({
    username: credentials.username,
    salt: credentials.salt,
    password: credentials.hash,
  });
  const apps = JSON.stringify({ env: {}, apps: [{ name: "Desktop", image_path: "desktop.png" }] });
  return [
    "set -eu",
    "umask 022",
    `helper=${shellText(MAC_LOGIN_WINDOW_HELPER_DIRECTORY)}`,
    `state=${shellText(MAC_LOGIN_WINDOW_STATE_DIRECTORY)}`,
    `plist=${shellText(MAC_LOGIN_WINDOW_AGENT_PLIST)}`,
    `source=${shellText(input.sunshineApp)}`,
    `/bin/launchctl bootout loginwindow/${MAC_LOGIN_WINDOW_AGENT_LABEL} >/dev/null 2>&1 || true`,
    '/bin/rm -rf "$helper" "$state"',
    '/bin/mkdir -p "$helper" "$state"',
    '/usr/bin/ditto "$source" "$helper/Sunshine.app"',
    '/usr/sbin/chown -R root:wheel "$helper" "$state"',
    '/bin/chmod -R go-w "$helper"',
    '/bin/chmod 755 "$state"',
    `/usr/bin/printf '%s' ${shellText(macLoginWindowSunshineConfig(credentials.port))} > "$state/sunshine.conf"`,
    `/usr/bin/printf '%s' ${shellText(credentialsJson)} > "$state/sunshine-credentials.json"`,
    `/usr/bin/printf '%s\\n' ${shellText(apps)} > "$state/sunshine-apps.json"`,
    '/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -subj /CN=Sunshine -keyout "$state/sunshine-key.pem" -out "$state/sunshine-cert.pem" >/dev/null 2>&1',
    '/usr/bin/touch "$state/sunshine.log" "$state/sunshine-output.log"',
    '/bin/chmod 600 "$state/sunshine.conf" "$state/sunshine-credentials.json" "$state/sunshine-apps.json" "$state/sunshine-key.pem"',
    '/bin/chmod 644 "$state/sunshine-cert.pem" "$state/sunshine.log" "$state/sunshine-output.log"',
    '/usr/sbin/chown root:wheel "$state"/*',
    `/usr/bin/printf '%s' ${shellText(macLoginWindowAgentPlist())} > "$plist"`,
    '/usr/sbin/chown root:wheel "$plist"',
    '/bin/chmod 644 "$plist"',
    '/usr/bin/plutil -lint "$plist" >/dev/null',
    "",
  ].join("\n");
}

export function macUninstallScript(): string {
  return [
    "set -eu",
    `/bin/launchctl bootout loginwindow/${MAC_LOGIN_WINDOW_AGENT_LABEL} >/dev/null 2>&1 || true`,
    `/bin/rm -f ${shellText(MAC_LOGIN_WINDOW_AGENT_PLIST)}`,
    `/bin/rm -rf ${shellText(MAC_LOGIN_WINDOW_HELPER_DIRECTORY)} ${shellText(MAC_LOGIN_WINDOW_STATE_DIRECTORY)}`,
    "",
  ].join("\n");
}

export function macElevatedCommand(script: string): string[] {
  const appleScriptText = `"${`/bin/sh -c ${shellText(script)}`.replaceAll("\\", "\\\\").replaceAll('"', '\\"')}"`;
  return [
    "-e",
    `do shell script ${appleScriptText} with prompt "CodeBot wants to let its remote desktop show the login screen." with administrator privileges`,
  ];
}

export const MAC_LOGIN_WINDOW_BRIDGE_SCRIPT = [
  'cp "$1" "$2" || exit 1',
  'tail -n 0 -F "$3" &',
  "follower=$!",
  "trap 'kill \"$follower\" 2>/dev/null; exit 0' TERM INT",
  'while [ "$(/usr/bin/stat -f %u /dev/console)" = "0" ]; do sleep 1; done',
  'kill "$follower" 2>/dev/null',
  "exit 1",
].join("\n");
