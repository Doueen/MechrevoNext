#Requires -RunAsAdministrator
<#
.SYNOPSIS
    Remove Mechrevo Next: stop + delete the mmd service, drop the logon entry
    and delete the install directory.

.DESCRIPTION
    Run from an elevated PowerShell:
        powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1
#>
param(
    [string]$Dest = 'C:\Program Files\MechrevoNext'
)

$ErrorActionPreference = 'Continue'
$serviceName = 'mmd'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValue = 'MechrevoNext'

function Write-Step([string]$msg) { Write-Host "[uninstall] $msg" }

if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'uninstall.ps1 must be run elevated (Run as administrator).'
}

Write-Step 'stopping mmui ...'
Get-Process mmui -ErrorAction SilentlyContinue | Stop-Process -Force

Write-Step 'removing service ...'
$mmd = Join-Path $Dest 'mmd.exe'
if (Test-Path -LiteralPath $mmd) {
    & $mmd uninstall
} else {
    & sc.exe stop $serviceName | Out-Null
    Start-Sleep -Milliseconds 800
    & sc.exe delete $serviceName | Out-Null
}

Write-Step 'removing logon autostart entry ...'
Remove-ItemProperty -Path $runKey -Name $runValue -ErrorAction SilentlyContinue

Write-Step 'removing install directory ...'
Get-Process mmd -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500
if (Test-Path -LiteralPath $Dest) {
    Remove-Item -LiteralPath $Dest -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Step 'done'
& sc.exe query $serviceName
