#Requires -RunAsAdministrator
<#
.SYNOPSIS
    Install Mechrevo Next (mmd service + mmui tray app + mmctl) to a fixed
    location, register the auto-start service and the logon tray entry.

.DESCRIPTION
    Run from an elevated PowerShell:
        powershell -ExecutionPolicy Bypass -File scripts\install.ps1

    Re-running is safe: it stops the old service/app, replaces the binaries and
    re-registers everything.
#>
param(
    [string]$Source = (Join-Path $PSScriptRoot '..\target\release'),
    [string]$Dest = 'C:\Program Files\MechrevoNext'
)

$ErrorActionPreference = 'Stop'
$serviceName = 'mmd'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValue = 'MechrevoNext'

function Write-Step([string]$msg) { Write-Host "[install] $msg" }

function Stop-InstalledProcess([string]$name, [string]$dir) {
    $fullDir = [IO.Path]::GetFullPath($dir)
    Get-CimInstance Win32_Process -Filter "Name='$name.exe'" | ForEach-Object {
        $procPath = $_.ExecutablePath
        if ($procPath -and ([IO.Path]::GetFullPath($procPath) -like "$fullDir\*")) {
            Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
        }
    }
    for ($i = 0; $i -lt 20; $i++) {
        $left = Get-CimInstance Win32_Process -Filter "Name='$name.exe'" | Where-Object {
            $_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath) -like "$fullDir\*")
        }
        if (-not $left) { break }
        Start-Sleep -Milliseconds 200
    }
}

function Start-TrayUnElevated([string]$exePath) {
    $running = Get-Process -Name mmui -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exePath }
    if ($running) { return }
    # Logon autostart (HKCU Run) launches mmui at Medium IL, which mmd accepts
    # for writes. Launching here from an elevated shell may run mmui elevated
    # for this first session only; subsequent logons run unelevated.
    Start-Process -FilePath $exePath -ArgumentList '--minimized'
}

if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'install.ps1 must be run elevated (Run as administrator).'
}

foreach ($f in 'mmd.exe', 'mmui.exe', 'mmctl.exe') {
    $src = Join-Path $Source $f
    if (-not (Test-Path -LiteralPath $src)) { throw "missing binary: $src (run 'cargo build --release' first)" }
}

Write-Step 'stopping installed mmui ...'
Stop-InstalledProcess 'mmui' $Dest
# Stop the running service cleanly via SCM (not Stop-Process on arbitrary mmd.exe).
$svc = Get-Service -Name $serviceName -ErrorAction SilentlyContinue
if ($svc -and $svc.Status -ne 'Stopped') {
    Stop-Service -Name $serviceName -Force -ErrorAction SilentlyContinue
}
Start-Sleep -Seconds 2
Get-Process mmd -ErrorAction SilentlyContinue | ForEach-Object {
    # Only kill a stray console mmd.exe started from this repo's target dir.
    $p = $_.Path
    if ($p -and ($p -like ([IO.Path]::GetFullPath($Source)) + '\*')) {
        Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
    }
}
Start-Sleep -Milliseconds 400

Write-Step "installing to $Dest ..."
New-Item -ItemType Directory -Force -Path $Dest | Out-Null
foreach ($f in 'mmd.exe', 'mmui.exe', 'mmctl.exe') {
    $src = Join-Path $Source $f
    $dst = Join-Path $Dest $f
    Copy-Item -LiteralPath $src -Destination $dst -Force
    Write-Step ("  {0}  {1:N0} bytes" -f $f, (Get-Item -LiteralPath $dst).Length)
}

Write-Step 'registering service (mmd install) ...'
& (Join-Path $Dest 'mmd.exe') install
if ($LASTEXITCODE -ne 0) { throw "mmd install failed (exit $LASTEXITCODE)" }

# Recovery actions (5s / 10s / 30s restart + non-crash failure flag) are now
# configured by `mmd install` itself, so `sc failure` here is redundant but
# kept as belt-and-braces.
& sc.exe failure $serviceName reset= 86400 actions= restart/5000/restart/10000/restart/30000 | Out-Null
& sc.exe failureflag $serviceName 1 | Out-Null

Write-Step 'registering logon autostart (HKCU Run) ...'
$trayExe = Join-Path $Dest 'mmui.exe'
New-Item -Path $runKey -Force | Out-Null
New-ItemProperty -Path $runKey -Name $runValue -Value ('"{0}" --minimized' -f $trayExe) -PropertyType String -Force | Out-Null

# Windows 11 hides new tray icons in the overflow flyout until promoted. The
# per-app entry is keyed by a hash and only exists after mmui has registered its
# icon once, so this is best effort (set it now if a previous install ran).
$nic = 'HKCU:\Control Panel\NotifyIconSettings'
if (Test-Path $nic) {
    Get-ChildItem $nic | ForEach-Object {
        $p = Get-ItemProperty $_.PSPath
        if ($p.ExecutablePath -like '*MechrevoNext\mmui.exe') {
            Set-ItemProperty -Path $_.PSPath -Name IsPromoted -Value 1 -Type DWord
            Write-Step "promoted tray icon entry $($_.PSChildName)"
        }
    }
}

Start-Sleep -Seconds 1
Write-Step 'verifying ...'
& sc.exe query $serviceName
$st = (Get-Service -Name $serviceName).Status
$runVal = (Get-ItemProperty -Path $runKey -Name $runValue).$runValue
Write-Step "service status: $st"
Write-Step "run entry    : $runVal"
if ($st -ne 'Running') { throw "service is $st, expected Running" }

Write-Step 'starting tray app for current session ...'
Start-TrayUnElevated $trayExe
Start-Sleep -Milliseconds 1500
# Promote again now that mmui has registered its icon in this session.
if (Test-Path $nic) {
    Get-ChildItem $nic | ForEach-Object {
        $p = Get-ItemProperty $_.PSPath
        if ($p.ExecutablePath -like '*MechrevoNext\mmui.exe') {
            Set-ItemProperty -Path $_.PSPath -Name IsPromoted -Value 1 -Type DWord -ErrorAction SilentlyContinue
        }
    }
}
Write-Step 'done'
