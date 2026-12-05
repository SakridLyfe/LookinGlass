# Build the Windows release artifacts into target\dist:
#   LookinGlass-<version>-setup.exe      installer (standard or portable)
#   LookinGlass-<version>-portable.zip   portable folder
#
#   powershell -ExecutionPolicy Bypass -File packaging\windows\build.ps1
#
# Builds the normal (stable) app in target\stable, apart from the testing
# build in target\release. Needs Inno Setup 6 for the installer
# (winget install JRSoftware.InnoSetup); without it only the zip is made.
param([switch]$SkipBuild)
$ErrorActionPreference = 'Stop'

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$version = (Select-String -Path (Join-Path $repo 'Cargo.toml') -Pattern '^version = "(.+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
$exe = Join-Path $repo 'target\stable\release\lookinglass.exe'

if (-not $SkipBuild) {
    $env:LOOKINGLASS_CHANNEL = 'stable'
    Push-Location $repo
    try {
        cargo build --release --bin lookinglass --target-dir (Join-Path $repo 'target\stable')
        if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
    } finally {
        Pop-Location
        Remove-Item Env:LOOKINGLASS_CHANNEL
    }
}
$built = (& $exe --version | Out-String).Trim()
if ($built -match 'testing') { throw "$exe is a testing build ($built)" }
"Built: $built"

$dist = Join-Path $repo 'target\dist'
New-Item -ItemType Directory -Force $dist | Out-Null

# Portable zip: a LookinGlass folder with the program and LookinGlass-data
# (which holds a README, since zips drop empty folders).
$stage = Join-Path $dist 'zip\LookinGlass'
Remove-Item -Recurse -Force (Join-Path $dist 'zip') -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $stage 'LookinGlass-data') | Out-Null
Copy-Item $exe, (Join-Path $repo 'LICENSE-MIT'), (Join-Path $repo 'LICENSE-APACHE') $stage
Copy-Item (Join-Path $PSScriptRoot 'portable-data-readme.txt') (Join-Path $stage 'LookinGlass-data\README.txt')
$zip = Join-Path $dist "LookinGlass-$version-portable.zip"
Compress-Archive -Path $stage -DestinationPath $zip -Force
Remove-Item -Recurse -Force (Join-Path $dist 'zip')
"Portable: $zip"

$iscc = @(
    (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source,
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $iscc) {
    Write-Warning 'Inno Setup 6 not found (winget install JRSoftware.InnoSetup): installer skipped'
    return
}
& $iscc /Q "/DAppVersion=$version" (Join-Path $PSScriptRoot 'lookinglass.iss')
if ($LASTEXITCODE -ne 0) { throw 'ISCC failed' }
"Installer: $(Join-Path $dist "LookinGlass-$version-setup.exe")"
