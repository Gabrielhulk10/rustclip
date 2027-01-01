# Installs, updates and removes the app for real. Only for a throwaway PC, such as GitHub's: it writes over the settings.
#Requires -Version 7
$ErrorActionPreference = 'Stop'

if (-not $env:CI) { throw 'This would replace the settings of the app on this PC.' }

$setup = Get-Item "$PSScriptRoot\..\target\installer\*-Setup-*.exe"
$name = $setup.Name -replace '-Setup-.*'
$app = "$env:LOCALAPPDATA\Programs\$name"
$data = "$env:LOCALAPPDATA\$name"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$shortcuts = "$([Environment]::GetFolderPath('Programs'))\$name.lnk", "$([Environment]::GetFolderPath('Desktop'))\$name.lnk"
$silent = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'

function Check($what, $ok) {
    if (-not $ok) {
        Get-Content "$data\engine.log", "$env:TEMP\setup.log" -ErrorAction Ignore | Select-Object -Last 80 | Out-Host
        throw "FAILED: $what"
    }
    Write-Host "ok: $what"
}
function Wait-For($what, [scriptblock]$condition) {
    for ($i = 0; $i -lt 60 -and -not (& $condition); $i++) { Start-Sleep -Milliseconds 500 }
    Check $what (& $condition)
}
function Running($program) { [bool](Get-Process $program -ErrorAction Ignore) }
function Autostart { (Get-ItemProperty $run -ErrorAction Ignore).$name }
function Install($expected = 0) {
    $p = Start-Process $setup ($silent + "/LOG=`"$env:TEMP\setup.log`"") -PassThru
    Check 'setup ends in time' $p.WaitForExit(180000)
    Check "setup answers $expected" ($p.ExitCode -eq $expected)
}

# Another program that answers like an engine, and ends or not when it is asked to close.
function Fake-Engine($then) {
    $code = "`$p = [IO.Pipes.NamedPipeServerStream]::new('$name'); `$p.WaitForConnection(); [void]`$p.ReadByte(); $then"
    $p = Start-Process pwsh ('-NoProfile', '-Command', $code) -PassThru
    for ($i = 0; $i -lt 60 -and -not ([IO.Directory]::GetFiles('\\.\pipe\') -match "\\$name$"); $i++) { Start-Sleep -Milliseconds 500 }
    $p
}

# A player with a game that the app was allowed to change, and with a clip.
New-Item -ItemType Directory -Force $data | Out-Null
"start_with_windows = true`n[auto_clips]`nset_up_games = ['rocket_league']" | Set-Content "$data\settings.toml"
$rocket = "$([Environment]::GetFolderPath('MyDocuments'))\My Games\Rocket League\TAGame\Config\TAStatsAPI.ini"
New-Item -ItemType Directory -Force (Split-Path $rocket) | Out-Null
$rocketBefore = "[TAGame.MatchStatsExporter_TA]`r`nPort=49123`r`nPacketSendRate=0`r`n"
[IO.File]::WriteAllText($rocket, $rocketBefore)
$clip = "$([Environment]::GetFolderPath('MyVideos'))\$name\Game\Game.mp4"
New-Item -ItemType Directory -Force (Split-Path $clip) | Out-Null
'clip' | Set-Content $clip

$fake = Fake-Engine 'Start-Sleep 300'
Install 7
Check 'an engine that hangs stops the installation' (-not (Test-Path "$app\clip-engine.exe"))
Stop-Process $fake
$fake = Fake-Engine 'exit 5'

Install
Check 'an engine that ends badly does not' $fake.HasExited
Check 'nothing was running' (-not (Running 'clip-engine'))
$p = Start-Process "$app\clip-engine.exe" '--quit' -PassThru -Wait
Check 'the engine works with nothing to close' ($p.ExitCode -eq 0)
foreach ($file in 'clip-engine.exe', 'clip-ui.exe', 'clip-export.exe', 'clip-upload.exe', 'clip-update.exe', 'LICENSE.txt', 'NOTICE.txt', 'THIRD-PARTY.txt', 'SOURCE.txt') {
    Check "$file is there" (Test-Path "$app\$file")
}
foreach ($program in Get-Item "$app\clip-*.exe") {
    $checked = "$PSScriptRoot\..\target\x86_64-pc-windows-gnu\release\$($program.Name)"
    Check "$($program.Name) is the one that build.py checked" ((Get-FileHash $program).Hash -eq (Get-FileHash $checked).Hash)
}
foreach ($shortcut in $shortcuts) { Check "$shortcut is there" (Test-Path $shortcut) }
$listed = @(Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' | Where-Object DisplayName -like "$name*")
Check 'Windows lists it once, with its version' ($listed.Count -eq 1 -and $setup.BaseName -eq "$name-Setup-$($listed.DisplayVersion)")
Check 'a silent installation starts nothing' (-not (Running 'clip-engine'))

Start-Process $shortcuts[0]
Wait-For 'the shortcut starts the engine' { Running 'clip-engine' }
Wait-For 'the shortcut opens the window' { Running 'clip-ui' }
Wait-For 'the app starts with Windows' { (Autostart) -eq "`"$app\clip-engine.exe`"" }
Wait-For 'the game was changed' { [IO.File]::ReadAllText($rocket) -ne $rocketBefore }
Start-Sleep 3
Check 'both are still running' ((Running 'clip-engine') -and (Running 'clip-ui'))

$old = (Get-Process clip-engine).Id
Start-Process $shortcuts[0]
Start-Sleep 3
Check 'a second start keeps one engine' ((Get-Process clip-engine).Id -eq $old)

# Closed by the player a moment before, as before opening a new installer.
$p = Start-Process "$app\clip-engine.exe" '--quit' -PassThru -Wait
Check 'the engine closes' ($p.ExitCode -eq 0 -and -not (Running 'clip-engine'))
Install
Start-Process $shortcuts[0]
Wait-For 'it starts again' { (Running 'clip-engine') -and (Running 'clip-ui') }
Start-Sleep 3

# An older version, to see that it is replaced.
Remove-Item "$app\clip-export.exe"
'old' | Set-Content "$app\clip-export.exe"
Install
Check 'the update closed the engine' (-not (Running 'clip-engine'))
Check 'the update closed the window' (-not (Running 'clip-ui'))
Check 'the update replaced the programs' ((Get-Item "$app\clip-export.exe").Length -gt 100KB)
Check 'the update kept the settings' ((Get-Content "$data\settings.toml" -Raw) -match 'rocket_league')

Start-Process $shortcuts[0]
Wait-For 'the new version starts' { (Running 'clip-engine') -and (Running 'clip-ui') }
Start-Sleep 3

# The app updates itself. A clip-update.exe that takes itself for an old version, and that reads from this PC, finds the
# installer published there. The rest is what everybody has.
$site = "$env:TEMP\site"
$version = $setup.BaseName -replace '.*-'
$target = "$PSScriptRoot\..\target"
New-Item -ItemType Directory -Force "$site\latest\download", "$site\download\v$version" | Out-Null
Copy-Item $setup "$site\download\v$version"
$web = Start-Process python ('-m', 'http.server', '8765', '--bind', '127.0.0.1', '--directory', "`"$site`"") -PassThru
$real = (Get-FileHash "$app\clip-update.exe").Hash
function Old-Version {
    Start-Process "$app\clip-engine.exe" '--quit' -Wait
    Wait-For 'the window closed too' { -not (Running 'clip-ui') }
    Copy-Item "$target\old\clip-update.exe" "$app\clip-update.exe"
}
function Is-New { (Test-Path "$app\clip-update.exe") -and (Get-FileHash "$app\clip-update.exe").Hash -eq $real }
function Command-Line { (Get-CimInstance Win32_Process -Filter "Name='clip-engine.exe'").CommandLine }

Old-Version
Copy-Item "$target\old\forged.txt" "$site\latest\download\update.txt"
$p = Start-Process "$app\clip-update.exe" 'check' -PassThru -Wait
Check 'a version signed by others is refused' ($p.ExitCode -eq 1 -and -not (Test-Path "$data\update\setup.exe"))

Copy-Item "$target\old\update.txt" "$site\latest\download\update.txt"
Start-Process "$app\clip-engine.exe"
for ($i = 0; $i -lt 200 -and -not (Is-New); $i++) { Start-Sleep 1 }
Check 'the app found the new version and installed it by itself' (Is-New)
Wait-For 'the new version runs' { (Command-Line) -match '--updated' }
Check 'no window was opened' (-not (Running 'clip-ui'))

# Ready since the last time, as when the app was closed before it could be installed.
Wait-For 'the installer ended' { -not (Running 'setup') -and -not (Running 'setup.tmp') }
Old-Version
$p = Start-Process "$app\clip-update.exe" 'check' -PassThru -Wait
Check 'it is ready' ($p.ExitCode -eq 10)
Start-Process $shortcuts[0]
Wait-For 'opening the app installs it' { Is-New }
Wait-For 'and then opens the new version with its window' { ((Command-Line) -match '--updated --open') -and (Running 'clip-ui') }

# An installer that cannot finish: a program stays open, and the app must come back as it was.
Wait-For 'the installer ended' { -not (Running 'setup') -and -not (Running 'setup.tmp') }
Old-Version
$p = Start-Process "$app\clip-update.exe" 'check' -PassThru -Wait
$held = [IO.File]::Open("$app\clip-ui.exe", 'Open', 'Read', 'Read')
Start-Process "$app\clip-engine.exe"
Wait-For 'after an update that fails the old version runs' { (Command-Line) -match '--not-updated' }
Check 'nothing was replaced' (-not (Is-New))
$held.Close()
Stop-Process $web
Start-Sleep 3
Start-Process "$app\unins000.exe" $silent
Wait-For 'the programs are gone' { -not (Test-Path $app) }
Check 'nothing is left running' (-not (Running 'clip-engine') -and -not (Running 'clip-ui'))
Check 'it no longer starts with Windows' (-not (Autostart))
Check 'the game is as before' ([IO.File]::ReadAllText($rocket) -eq $rocketBefore)
foreach ($shortcut in $shortcuts) { Check "$shortcut is gone" (-not (Test-Path $shortcut)) }
Check 'the clip is still there' (Test-Path $clip)
Check 'the settings are still there' (Test-Path "$data\settings.toml")
Check 'the downloaded version is gone' (-not (Test-Path "$data\update"))
Check 'the replay is gone' (-not (Test-Path "$data\replay"))
