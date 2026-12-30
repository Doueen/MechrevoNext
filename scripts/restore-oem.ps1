#Requires -RunAsAdministrator
# Restore OEM Mechrevo Control Center startup (reverses disable-oem step).
$svc = Get-Service -Name GCUBridge -ErrorAction SilentlyContinue
if ($svc) {
    Set-Service -Name GCUBridge -StartupType Automatic
    Start-Service -Name GCUBridge
}
$tk = 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData\ControlCenter3_4ptzsrs9z9qm8\ControlCenterTray'
if (Test-Path $tk) { Set-ItemProperty -Path $tk -Name State -Value 2 -Type DWord }
$exe = 'C:\Program Files\WindowsApps\ControlCenter3_5.56.1.13_x64__4ptzsrs9z9qm8\Win32\SystrayComponent.exe'
if (Test-Path $exe) { Start-Process $exe }
Write-Host "OEM Control Center startup restored (GCUBridge auto+started, tray task enabled)."
