# LookinGlass Testing on Windows: build this checkout and give it a
# Start-menu entry, so the testing build starts with a click.
#
#   .\testing.cmd                 build, then create/refresh the Start-menu entry
#   .\testing.cmd -Desktop        ... and a desktop shortcut
#   .\testing.cmd -Run            build and start it
#   .\testing.cmd -NoBuild -Run   start the last build
#   .\testing.cmd -Remove         remove the shortcuts (settings are kept)
#
# The shortcuts point at target\release\lookinglass.exe, so every
# `cargo build --release` updates what they start. The testing build keeps
# its own settings (%APPDATA%\LookinGlass Testing); see src/paths.rs.
param([switch]$Run, [switch]$Desktop, [switch]$NoBuild, [switch]$Remove)
$ErrorActionPreference = 'Stop'

$repo = $PSScriptRoot
$exe = Join-Path $repo 'target\release\lookinglass.exe'
$name = 'LookinGlass Testing.lnk'
$startMenu = Join-Path ([Environment]::GetFolderPath('Programs')) $name
$desk = Join-Path ([Environment]::GetFolderPath('Desktop')) $name

if ($Remove) {
    Remove-Item $startMenu, $desk -ErrorAction SilentlyContinue
    'Removed the LookinGlass Testing shortcuts (settings kept).'
    return
}

if (-not $NoBuild) {
    # A stable channel in this shell would turn the testing build into the
    # normal app.
    Remove-Item Env:LOOKINGLASS_CHANNEL -ErrorAction SilentlyContinue
    Push-Location $repo
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
    } finally {
        Pop-Location
    }
}
if (-not (Test-Path $exe)) { throw "no build at $exe (run without -NoBuild)" }

function New-Shortcut([string]$path) {
    $l = (New-Object -ComObject WScript.Shell).CreateShortcut($path)
    $l.TargetPath = $exe
    $l.WorkingDirectory = $repo
    $l.IconLocation = "$exe,0"
    $l.Description = 'LookinGlass testing build (from ' + $repo + ')'
    $l.Save()
}
New-Shortcut $startMenu
"Start menu: LookinGlass Testing -> $exe"
if ($Desktop) {
    New-Shortcut $desk
    "Desktop: LookinGlass Testing"
}

if ($Run) { Start-Process -FilePath $exe -WorkingDirectory $repo }
