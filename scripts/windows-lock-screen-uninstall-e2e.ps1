param([Parameter(Mandatory)][string]$Installer)

$ErrorActionPreference = 'Stop'
$failures = [System.Collections.Generic.List[string]]::new()
$installed = Join-Path $env:ProgramFiles 'CodeBot Lock Screen'

function Check([string]$Name, [bool]$Passed) {
  Write-Host "$(if ($Passed) { 'PASS' } else { 'FAIL' }) $Name"
  if (-not $Passed) { $failures.Add($Name) }
}

Start-Process $Installer -ArgumentList '/S' -Wait
$entry = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' | Where-Object { $_.DisplayName -eq 'CodeBot' } | Select-Object -First 1
$folder = $entry.InstallLocation.Trim('"')
Write-Host "Installed version $($entry.DisplayVersion) in $folder"
$service = Join-Path $folder 'codebot-lock-screen-service.exe'
Check 'the app is installed' (Test-Path (Join-Path $folder 'codebot-tauri-shell.exe'))
Check 'the service program is next to the app' (Test-Path $service)
Check 'the installation of the app installs no service' ($null -eq (Get-Service CodeBotLockScreen -ErrorAction SilentlyContinue))
$signed = Start-Process $service -ArgumentList 'verify', "`"$folder`"" -Wait -PassThru
Check 'the signed list is for the installed files' ($signed.ExitCode -eq 0)

$on = Start-Process $service -ArgumentList 'install' -Wait -PassThru
Check 'the part is turned on' ($on.ExitCode -eq 0 -and $null -ne (Get-Service CodeBotLockScreen -ErrorAction SilentlyContinue))
$record = Get-Content (Join-Path $installed 'allowed.json') -Raw | ConvertFrom-Json
Check 'the record has the version of the list' ($record.release -eq (Get-Content (Join-Path $folder 'app-release.json') -Raw | ConvertFrom-Json).version)

$uninstaller = Join-Path $folder 'uninstall.exe'
Start-Process $uninstaller -ArgumentList '/S', '/UPDATE' -Wait
Start-Sleep -Seconds 8
Check 'an update keeps the part' (Test-Path (Join-Path $installed 'allowed.json'))

Start-Process $Installer -ArgumentList '/S' -Wait
Start-Process $uninstaller -ArgumentList '/S' -Wait
$until = (Get-Date).AddSeconds(40)
while ((Test-Path $installed) -and (Get-Date) -lt $until) { Start-Sleep -Seconds 1 }
Check 'the uninstaller removes the service' ($null -eq (Get-Service CodeBotLockScreen -ErrorAction SilentlyContinue))
Check 'the uninstaller removes the folder of the service' (-not (Test-Path $installed))
Check 'the uninstaller removes the app' (-not (Test-Path (Join-Path $folder 'codebot-tauri-shell.exe')))

if ($failures.Count -gt 0) {
  Write-Host "::error::Failed: $($failures -join '; ')"
  exit 1
}
