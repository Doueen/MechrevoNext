<#
.SYNOPSIS
    Build the single-file Mechrevo Next installer (dist\MechrevoNext-Setup.exe).

.DESCRIPTION
    Builds the workspace binaries in release mode, then embeds mmd.exe,
    mmui.exe and mmctl.exe into the standalone installer crate.
#>
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

Push-Location $root
try {
    # A dev tray instance launched from target\release locks mmui.exe and
    # breaks the link step. Stop it for the build and restart it afterwards.
    $devRelease = [IO.Path]::GetFullPath((Join-Path $root 'target\release'))
    $restartTray = $false
    Get-CimInstance Win32_Process -Filter "Name='mmui.exe'" | ForEach-Object {
        if ($_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath) -like "$devRelease\*")) {
            $restartTray = $true
            Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
        }
    }
    if ($restartTray) { Start-Sleep -Milliseconds 600 }

    Write-Host '[installer] building workspace binaries (release) ...'
    & cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }

    Write-Host '[installer] building single-file installer ...'
    & cargo build --release --manifest-path installer\Cargo.toml --target-dir target
    if ($LASTEXITCODE -ne 0) { throw 'installer build failed' }

    $dist = Join-Path $root 'dist'
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    $out = Join-Path $dist 'MechrevoNext-Setup.exe'
    Copy-Item -LiteralPath (Join-Path $root 'target\release\mminstaller.exe') -Destination $out -Force
    $size = (Get-Item -LiteralPath $out).Length
    Write-Host ("[installer] {0}  {1:N0} bytes" -f $out, $size)

    if ($restartTray) {
        Start-Process -FilePath (Join-Path $devRelease 'mmui.exe') -ArgumentList '--minimized'
        Write-Host '[installer] restarted dev tray instance'
    }
} finally {
    Pop-Location
}
