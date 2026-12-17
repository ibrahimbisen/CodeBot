$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.Runtime.InteropServices; using System.Text; using System.Diagnostics;
public static class Watch {
  delegate bool Each(IntPtr w, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(Each e, IntPtr l);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr w);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr w, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr w, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint p);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr w, uint m, IntPtr a, IntPtr b);
  [DllImport("kernel32.dll")] static extern IntPtr CreateToolhelp32Snapshot(uint f, uint p);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)] struct PE { public uint size, usage, pid; public IntPtr heap; public uint module, threads, parent; public int pri; public uint flags; [MarshalAs(UnmanagedType.ByValTStr, SizeConst=260)] public string exe; }
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode)] static extern bool Process32FirstW(IntPtr h, ref PE e);
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode)] static extern bool Process32NextW(IntPtr h, ref PE e);
  public static List<string> Consoles = new List<string>(); public static List<string> Children = new List<string>(); public static List<string> Windows = new List<string>();
  static HashSet<string> seen = new HashSet<string>(); static HashSet<uint> tree = new HashSet<uint>(); static HashSet<IntPtr> before = new HashSet<IntPtr>();
  static string Text(IntPtr w, bool cls) { var s = new StringBuilder(256); if (cls) GetClassName(w, s, 256); else GetWindowText(w, s, 256); return s.ToString(); }
  static bool IsConsole(string c) { return c == "ConsoleWindowClass" || c == "CASCADIA_HOSTING_WINDOW_CLASS" || c == "PseudoConsoleWindow"; }
  public static void Reset() { Consoles.Clear(); Children.Clear(); Windows.Clear(); seen.Clear(); tree.Clear(); before.Clear(); EnumWindows((w,l)=>{ if (IsWindowVisible(w)) before.Add(w); return true; }, IntPtr.Zero); }
  public static void Run(uint root, int ms) {
    tree.Add(root); var t = Stopwatch.StartNew();
    while (t.ElapsedMilliseconds < ms) {
      EnumWindows((w,l)=>{ if (!IsWindowVisible(w) || before.Contains(w)) return true; uint p; GetWindowThreadProcessId(w, out p); string c = Text(w,true), n = Text(w,false);
        string line = "+" + t.ElapsedMilliseconds + "ms pid=" + p + " class=" + c + " title=" + n;
        if (seen.Add(w + c)) { if (IsConsole(c)) Consoles.Add(line); else if (tree.Contains(p)) Windows.Add(line); } return true; }, IntPtr.Zero);
      var h = CreateToolhelp32Snapshot(2, 0); var e = new PE(); e.size = (uint)Marshal.SizeOf(typeof(PE));
      for (bool ok = Process32FirstW(h, ref e); ok; ok = Process32NextW(h, ref e)) if (tree.Contains(e.parent) && tree.Add(e.pid)) Children.Add("+" + t.ElapsedMilliseconds + "ms " + e.exe + " pid=" + e.pid + " parent=" + e.parent);
      CloseHandle(h); System.Threading.Thread.Sleep(5);
    } }
  public static int CloseMain(uint pid) { int n = 0; EnumWindows((w,l)=>{ uint p; GetWindowThreadProcessId(w, out p); if (p == pid && IsWindowVisible(w) && Text(w,true) != "ConsoleWindowClass") { PostMessage(w, 0x10, IntPtr.Zero, IntPtr.Zero); n++; } return true; }, IntPtr.Zero); return n; }
}
'@
New-Item -ItemType Directory -Force proof | Out-Null
$gui = (Resolve-Path target/release/codebot-tauri-shell.exe).Path
# The control: the same program as a console program (the state before the fix), by its PE subsystem field.
$old = Join-Path (Split-Path $gui) 'codebot-console-control.exe'
$bytes = [IO.File]::ReadAllBytes($gui); $pe = [BitConverter]::ToInt32($bytes, 60); $bytes[$pe + 92] = 3; [IO.File]::WriteAllBytes($old, $bytes)
$script = @'
window.__proof = (async () => { const call = (channel, ...args) => window.__TAURI__.core.invoke("ipc_invoke", { channel, args }).then((v) => channel + " ok " + JSON.stringify(v).slice(0, 80), (e) => channel + " failed " + e);
 const r = [await call("app:list-installed-fonts"), await call("app:get-remote-network-route")]; document.title = "proof"; await window.__TAURI__.core.invoke("ipc_invoke", { channel: "spike:ping", args: r }); })();
'@
$eval = Join-Path $env:RUNNER_TEMP 'eval.js'; Set-Content $eval $script
function Try-App($name, $exe, $seconds) {
  $data = Join-Path $env:RUNNER_TEMP "data-$name"
  $env:CODEBOT_USER_DATA = $data; $env:SPIKE_EVAL_FILE = $eval; $env:CODEBOT_TAURI_MIGRATE = '0'
  [Watch]::Reset()
  # ShellExecute, as a double click in the Explorer does: no console or stream of this script goes to the app.
  $p = Start-Process -FilePath $exe -PassThru
  [Watch]::Run([uint32]$p.Id, $seconds * 1000)
  $running = -not $p.HasExited
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $b = [System.Windows.Forms.SystemInformation]::VirtualScreen; $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  try { [System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size); $bmp.Save((Join-Path (Resolve-Path proof) "$name.png")) } catch { "screenshot: $_" | Out-Host }
  $closed = [Watch]::CloseMain([uint32]$p.Id); [Watch]::Run([uint32]$p.Id, 15000)
  $ended = $p.HasExited
  if (-not $ended) { & taskkill /pid $p.Id /T /F | Out-Null }
  $log = Join-Path $data 'logs/main/main.log'
  "== $name ==", "running after ${seconds}s: $running", "terminal windows: $([Watch]::Consoles.Count)", ([Watch]::Consoles -join "`n"), "app windows:", ([Watch]::Windows -join "`n"), "children:", ([Watch]::Children -join "`n"), "close messages: $closed; ended within 15 s: $ended; exit code: $(if ($ended) { $p.ExitCode })", "main.log: $(Test-Path $log) $((Get-Item $log -ErrorAction SilentlyContinue).Length) bytes", "log lines:", ((Get-Content $log -TotalCount 60 -ErrorAction SilentlyContinue) -join "`n") | Tee-Object -FilePath "proof/$name.txt" | Out-Host
  Copy-Item $log "proof/$name.log" -ErrorAction SilentlyContinue
  return @{ running = $running; consoles = [Watch]::Consoles.Count; ended = $ended; log = (Test-Path $log) }
}
# The watch sees a short terminal window (a child without the flag).
[Watch]::Reset(); $c = Start-Process cmd -ArgumentList '/c','ver' -PassThru; [Watch]::Run([uint32]$c.Id, 3000)
$flash = [Watch]::Consoles.Count; "control, short console program: $flash terminal windows" | Out-Host
# Claude's sign-in, started as the app starts it (no console window), with a .cmd file as the browser.
$cmdFile = Join-Path $env:RUNNER_TEMP 'browser.cmd'; Set-Content $cmdFile "@echo off`r`n>>`"%~dp0page.txt`" echo opened"
try {
  $i = New-Object Diagnostics.ProcessStartInfo 'cmd.exe', '/d /s /c "claude auth login"'
  $i.UseShellExecute = $false; $i.CreateNoWindow = $true; $i.RedirectStandardInput = $true; $i.Environment['BROWSER'] = $cmdFile
  [Watch]::Reset(); $c = [Diagnostics.Process]::Start($i); [Watch]::Run([uint32]$c.Id, 20000)
  "claude auth login: browser file ran: $(Test-Path (Join-Path $env:RUNNER_TEMP 'page.txt')); terminal windows: $([Watch]::Consoles.Count)", [Watch]::Consoles, [Watch]::Children | Out-Host
  & taskkill /pid $c.Id /T /F | Out-Null
} catch { "claude auth login: $_" | Out-Host }
$before = Try-App 'control' $old 30
$after = Try-App 'fixed' $gui 90
$bad = @()
if ($flash -lt 1) { $bad += 'the watch did not see a short terminal window' }
if ($before.consoles -lt 1) { $bad += 'the control opened no terminal window' }
if ($after.consoles -ne 0) { $bad += 'the fixed app opened a terminal window' }
if (-not $after.running) { $bad += 'the fixed app did not stay open' }
if (-not $after.log) { $bad += 'the fixed app wrote no log file' }
if ($after.ended -ne $before.ended) { $bad += 'closing the window does something else than before' }
if (Select-String -Path 'proof/fixed.log' -Pattern 'provider did not start' -Quiet) { $bad += 'npm Claude or another provider did not start' }
if ($bad) { $bad | ForEach-Object { "::error::$_" }; exit 1 }
'PROOF OK'
