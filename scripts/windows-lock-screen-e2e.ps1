param([Parameter(Mandatory)][string]$Binaries, [Parameter(Mandatory)][string]$Output, [Parameter(Mandatory)][string]$Keys)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$failures = [System.Collections.Generic.List[string]]::new()
$policyKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
$installed = Join-Path $env:ProgramFiles 'CodeBot Lock Screen'
$serviceName = 'CodeBotLockScreen'

function Check([string]$Name, [bool]$Passed) {
  Write-Host "$(if ($Passed) { 'PASS' } else { 'FAIL' }) $Name"
  if (-not $Passed) { $failures.Add($Name) }
}

function Probe([string]$Name, [string]$Program, [string[]]$Words) {
  & $Program @Words | Out-Host
  Check $Name ($LASTEXITCODE -eq 0)
}

function Policy { (Get-ItemProperty $policyKey -Name SoftwareSASGeneration -ErrorAction SilentlyContinue).SoftwareSASGeneration }

New-Item -ItemType Directory -Force $Output | Out-Null
$folder = Join-Path $env:LOCALAPPDATA 'CodeBotLockTest'
New-Item -ItemType Directory -Force $folder | Out-Null
$app = Join-Path $folder 'codebot-tauri-shell.exe'
$service = Join-Path $folder 'codebot-lock-screen-service.exe'
Copy-Item (Join-Path $Binaries 'examples\lock_screen_probe.exe') $app
Copy-Item (Join-Path $Binaries 'codebot-lock-screen-service.exe') $service

$system = Get-ItemProperty $policyKey
Write-Host "User $env:USERNAME, session $((Get-Process -Id $PID).SessionId), EnableLUA $($system.EnableLUA), admin prompt $($system.ConsentPromptBehaviorAdmin), secure desktop $($system.PromptOnSecureDesktop)"
query session | Out-Host

$policyBefore = Policy
Probe 'the part is off at the start' $app @('state', 'Off')
Probe 'the app turns the part on' $app @('turn', 'on')
Probe 'the part is on' $app @('state', 'On')

$record = Get-Content (Join-Path $installed 'allowed.json') -Raw
Write-Host $record
Write-Host "Access list of the service: $((sc.exe sdshow $serviceName) -join '')"
$mine = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$entry = if ($mine.EndsWith('-500')) { 'LA' } else { $mine }
Check 'the user may only start and read the service' (((sc.exe sdshow $serviceName) -join '').Contains("(A;;CCLCRPRC;;;$entry)"))
Check 'the record names the user' ($record.Contains($mine))
$writers = (Get-Acl $installed).Access | Where-Object { $_.AccessControlType -eq 'Allow' -and $_.FileSystemRights -match 'Write|Modify|FullControl' } | ForEach-Object { $_.IdentityReference.Value } | Sort-Object -Unique
Write-Host "May write in the folder: $($writers -join ', ')"
Check 'normal users cannot write in the folder of the service' (-not ($writers | Where-Object { $_ -match 'BUILTIN\\Users|Everyone|Authenticated|INTERACTIVE' }))
Check 'the policy for Ctrl+Alt+Del is set' ((Policy) -in 1, 3)

Probe 'the app may connect' $app @('open', 'Ok')
$running = Get-CimInstance Win32_Service -Filter "Name='$serviceName'"
Write-Host "Service: $($running.State), account $($running.StartName), start $($running.StartMode), process $($running.ProcessId)"
Check 'the service runs as SYSTEM and starts on demand' ($running.StartName -eq 'LocalSystem' -and $running.StartMode -eq 'Manual')
$ports = @(Get-NetTCPConnection -OwningProcess $running.ProcessId -ErrorAction SilentlyContinue) + @(Get-NetUDPEndpoint -OwningProcess $running.ProcessId -ErrorAction SilentlyContinue)
Check 'the service has no network port' ($running.ProcessId -ne 0 -and $ports.Count -eq 0)

$elsewhere = Join-Path $env:TEMP 'other'
New-Item -ItemType Directory -Force $elsewhere | Out-Null
$copy = Join-Path $elsewhere 'codebot-tauri-shell.exe'
Copy-Item $app $copy
Probe 'a copy of the app in another folder is refused' $copy @('open', 'OtherProgram')

$kept = Join-Path $folder 'kept.exe'
Move-Item $app $kept
Copy-Item $kept $app
Add-Content -Path $app -Value 'x' -NoNewline
Probe 'a changed app is refused' $app @('open', 'Changed')
Probe 'a changed app needs an update of the part' $app @('state', 'Update')
Remove-Item $app
Move-Item $kept $app
Probe 'broken messages close the connection' $app @('broken')

$tauri = Join-Path $PSScriptRoot '..\tools\tauri-cli\node_modules\@tauri-apps\cli\tauri.js'
$list = Join-Path $folder 'app-release.json'
$signature = "$list.sig"
$record = Join-Path $installed 'allowed.json'
$program = Join-Path $installed 'codebot-lock-screen-service.exe'
$originals = Join-Path $env:TEMP 'lock-originals'
New-Item -ItemType Directory -Force $originals | Out-Null
Copy-Item $app (Join-Path $originals 'app.exe')
Copy-Item $service (Join-Path $originals 'service.exe')

function Listed([string]$File) { (& (Join-Path $originals 'app.exe') listed $File | Out-String).Trim() }

function Variant([string]$Source, [string]$Target, [string]$Mark) {
  Copy-Item (Join-Path $originals $Source) $Target -Force
  Add-Content -Path $Target -Value $Mark -NoNewline
}

function Publish([string]$Version, [string]$Key = 'release') {
  $files = [ordered]@{ 'codebot-tauri-shell.exe' = (Listed $app); 'codebot-lock-screen-service.exe' = (Listed $service) }
  @{ product = 'codebot-windows-app'; version = $Version; files = $files } | ConvertTo-Json -Compress | Set-Content -Path $list -NoNewline -Encoding ascii
  Remove-Item $signature -ErrorAction SilentlyContinue
  & node $tauri signer sign -f (Join-Path $Keys $Key) -p test $list | Out-Null
  if (-not (Test-Path $signature)) { throw 'The test list was not signed.' }
}

function Floor { (Get-Content $record -Raw | ConvertFrom-Json).release }
function Installed-Is([string]$File) { (Get-FileHash $program).Hash -eq (Get-FileHash $File).Hash }

Check 'a fresh installation accepts signed lists from any version' ((Floor) -eq '0.0.0')

Variant 'app.exe' $app 'v2'
Probe 'an updated app without a list is refused' $app @('open', 'Changed')
Publish '2.0.0' 'other'
Probe 'a list with a wrong signature is refused' $app @('open', 'Changed')
Publish '2.0.0'
Add-Content -Path $list -Value ' ' -NoNewline
Probe 'a changed list is refused' $app @('open', 'Changed')
Publish '2.0.0'
Add-Content -Path $app -Value 'x' -NoNewline
Probe 'a program that changed after the signature is refused' $app @('open', 'Changed')

Variant 'app.exe' $app 'v2'
Publish '2.0.0'
Probe 'an update with a signed list shows as on' $app @('state', 'On')
Probe 'an update with a signed list is accepted' $app @('open', 'Ok')
Check 'the record has the new version' ((Floor) -eq '2.0.0')
Check 'the same service program stays' (Installed-Is (Join-Path $originals 'service.exe'))

Variant 'app.exe' $app 'v3'
Variant 'service.exe' $service 'v3'
Publish '3.0.0'
$before = Get-Content $record -Raw
Variant 'service.exe' $service 'not the listed one'
Probe 'a service program that is not the listed one is not installed' $app @('open', 'Failed')
Check 'nothing changed' ((Installed-Is (Join-Path $originals 'service.exe')) -and (Get-Content $record -Raw) -eq $before)
Variant 'service.exe' $service 'v3'
Probe 'the app updates the part at its start' $app @('wake')
Check 'the service program is the new one' (Installed-Is $service)
Check 'the record has the version of the new service' ((Floor) -eq '3.0.0')
Probe 'the updated part accepts the app' $app @('open', 'Ok')
Check 'the old service program is gone' (-not (Get-ChildItem $installed -Filter 'previous-*'))
Probe 'the updated part shows as on' $app @('state', 'On')
Check 'the access list of the service stays' (((sc.exe sdshow $serviceName) -join '').Contains("(A;;CCLCRPRC;;;$entry)"))

Copy-Item $list (Join-Path $originals 'v3.json')
Copy-Item $signature (Join-Path $originals 'v3.sig')
Variant 'app.exe' $app 'v2'
Variant 'service.exe' $service 'v2'
Publish '2.0.0'
Probe 'an older signed version is refused' $app @('open', 'Older')
Check 'the newer service program stays' ((Get-FileHash $program).Hash -ne (Get-FileHash $service).Hash -and (Floor) -eq '3.0.0')

Variant 'app.exe' $app 'v3'
Variant 'service.exe' $service 'v3'
Remove-Item $list, $signature
Probe 'the installed version connects without its list' $app @('open', 'Ok')
Copy-Item (Join-Path $originals 'v3.json') $list
Copy-Item (Join-Path $originals 'v3.sig') $signature

$planted = Join-Path $folder 'planted.dll'
Set-Content $planted 'not from a release'
Probe 'a library that the list does not name is refused' $app @('open', 'Changed')
Remove-Item $planted
New-Item -ItemType Directory "$app.local" | Out-Null
Probe 'a redirection folder of the app is refused' $app @('open', 'Changed')
Remove-Item "$app.local"
Probe 'the app connects again' $app @('open', 'Ok')

$moved = "$folder-real"
Move-Item $folder $moved
New-Item -ItemType Junction -Path $folder -Target $moved | Out-Null
Probe 'a link in the path of the app is refused' $app @('open', 'OtherProgram')
(Get-Item $folder).Delete()
Move-Item $moved $folder

Variant 'app.exe' $app 'v4'
Publish '4.0.0'
$elsewhereList = Join-Path $originals 'linked.json'
Move-Item $list $elsewhereList -Force
New-Item -ItemType SymbolicLink -Path $list -Target $elsewhereList | Out-Null
Probe 'a list that is a link is refused' $app @('open', 'Changed')
(Get-Item $list).Delete()
Move-Item $elsewhereList $list
Probe 'the same list as a file is accepted' $app @('open', 'Ok')

$running = Join-Path $folder 'moved-away.exe'
Variant 'app.exe' $app 'another program'
$swapped = Start-Process $app -ArgumentList 'later', '6', 'OtherProgram' -PassThru
$null = $swapped.Handle
Start-Sleep -Seconds 2
Move-Item $app $running
Variant 'app.exe' $app 'v4'
$swapped.WaitForExit(60000) | Out-Null
Check 'a program that puts the app in its place after its start is refused' ($swapped.ExitCode -eq 0)
Remove-Item $running

Copy-Item (Join-Path $originals 'app.exe') $app -Force
Copy-Item (Join-Path $originals 'service.exe') $service -Force
Remove-Item $list, $signature
$reset = Start-Process $service -ArgumentList 'install' -Wait -PassThru
Check 'an installation with approval sets the part back' ($reset.ExitCode -eq 0 -and (Floor) -eq '0.0.0' -and (Installed-Is $service))

$password = 'Aa1!' + [guid]::NewGuid().ToString('N').Substring(0, 16)
Write-Host "::add-mask::$password"
$secret = ConvertTo-SecureString $password -AsPlainText -Force
New-LocalUser -Name 'lockother' -Password $secret | Out-Null
Add-LocalGroupMember -Group 'Users' -Member 'lockother' -ErrorAction SilentlyContinue
$other = [pscredential]::new('lockother', $secret)
$public = Join-Path $env:PUBLIC 'lock-test'
New-Item -ItemType Directory -Force $public | Out-Null
Copy-Item $app (Join-Path $public 'codebot-tauri-shell.exe')
$started = Start-Process (Join-Path $public 'codebot-tauri-shell.exe') -ArgumentList 'open', 'NotInstalled' -Credential $other -WorkingDirectory $public -Wait -PassThru
Check 'another Windows user cannot start or use the service' ($started.ExitCode -eq 0)

Set-LocalUser -Name $env:USERNAME -Password $secret
$env:PROBE_PASSWORD = $password
Probe 'lock screen, unlock, Ctrl+Alt+Del and the sign' $app @('session', $Output)
$env:PROBE_PASSWORD = ''

if ($system.EnableLUA -eq 1) {
  New-LocalUser -Name 'lockadmin' -Password $secret | Out-Null
  Add-LocalGroupMember -Group 'Administrators' -Member 'lockadmin'
  $asker = [pscredential]::new('lockadmin', $secret)
  $promptBefore = $system.ConsentPromptBehaviorAdmin
  Set-ItemProperty $policyKey -Name ConsentPromptBehaviorAdmin -Value 2
  $proof = Join-Path $public 'approved.txt'
  foreach ($answer in 'no', 'yes') {
    Remove-Item $proof -ErrorAction SilentlyContinue
    $asking = Start-Process powershell.exe -ArgumentList '-NoProfile', '-Command', "Start-Process cmd.exe -ArgumentList '/c', 'echo done > $proof' -Verb RunAs -WindowStyle Hidden" -Credential $asker -WorkingDirectory $public -PassThru
    Probe "an admin prompt, answer $answer" $app @('prompt', $answer, $Output)
    Start-Sleep -Seconds 4
    Check "the program of the admin prompt $(if ($answer -eq 'yes') { 'ran' } else { 'did not run' })" ((Test-Path $proof) -eq ($answer -eq 'yes'))
    if (-not $asking.HasExited) { $asking.Kill() }
  }
  Set-ItemProperty $policyKey -Name ConsentPromptBehaviorAdmin -Value $promptBefore
  Remove-LocalUser 'lockadmin'
} else {
  Write-Host 'SKIP an admin prompt: this computer has no UAC'
}

Copy-Item $app $kept
Copy-Item (Join-Path $Binaries 'examples\lock_screen_host.exe') $app -Force
$again = Start-Process $service -ArgumentList 'install' -Wait -PassThru
Check 'a new version of the app is turned on again' ($again.ExitCode -eq 0)
$env:PROBE_PASSWORD = $password
Probe 'the viewer connection keeps on through lock, unlock, Ctrl+Alt+Del and stop' $app @($Output)
$env:PROBE_PASSWORD = ''
Copy-Item $kept $app -Force

$certificate = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Lock Screen Test' -CertStoreLocation Cert:\LocalMachine\My
$file = Join-Path $env:TEMP 'lock-test.cer'
Export-Certificate -Cert $certificate -FilePath $file | Out-Null
$trusted = Import-Certificate -FilePath $file -CertStoreLocation Cert:\LocalMachine\Root
Set-AuthenticodeSignature $app -Certificate $certificate | Out-Null
Probe 'a signed app is turned on' $app @('turn', 'on')
Check 'the record names the publisher' ((Get-Content (Join-Path $installed 'allowed.json') -Raw).Contains('CN=Lock Screen Test'))
Probe 'the signed app may connect' $app @('open', 'Ok')
Copy-Item $kept $app -Force
Add-Content -Path $app -Value 'x' -NoNewline
Probe 'the same app without the signature is refused' $app @('open', 'Changed')
Set-AuthenticodeSignature $app -Certificate $certificate | Out-Null
Probe 'a new version with the same publisher may connect' $app @('open', 'Ok')
Remove-Item $trusted.PSPath

$events = Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'CodeBot Lock Screen' } -ErrorAction SilentlyContinue
$events | ForEach-Object { Write-Host "EVENT $($_.LevelDisplayName) $($_.Message)" }
Check 'the event log has the sessions and the refusals' (($events.Message -match 'started').Count -gt 0 -and ($events.Message -match 'refused').Count -gt 0)
Check 'the event log has no password' (-not ($events.Message -match [regex]::Escape($password)))

Probe 'the app turns the part off' $app @('turn', 'off')
Probe 'the part is off at the end' $app @('state', 'Off')
Start-Sleep -Seconds 5
Check 'the service is gone' ($null -eq (Get-Service $serviceName -ErrorAction SilentlyContinue))
Check 'the folder is gone' (-not (Test-Path $installed))
Check 'the policy for Ctrl+Alt+Del is as before' ((Policy) -eq $policyBefore)
Check 'no process is left' ($null -eq (Get-Process 'codebot-lock-screen-service' -ErrorAction SilentlyContinue))
Remove-LocalUser 'lockother'

if ($failures.Count -gt 0) {
  Write-Host "::error::Failed: $($failures -join '; ')"
  exit 1
}
Write-Host 'All checks passed'
