<#
Builds RustyEngine Windows release packages into publish/dist:
  RustyEngine-<version>-win-x64-setup.exe     Inno Setup 6 installer (with optional PawnIO setup)
  RustyEngine-<version>-win-x64-portable.zip  Portable archive (RustyEngine.exe + probe CLI + PawnIO setup)
  SHA256SUMS.txt                              SHA-256 checksums for all artifacts
#>
param(
    [string]$Version,
    [switch]$SkipInstaller
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$root = Split-Path $PSScriptRoot
$publish = Join-Path $root 'publish'
$stage = Join-Path $publish 'stage'
$dist = Join-Path $publish 'dist'

if (-not $Version) {
    $sha = git -C $root rev-parse --short=7 HEAD
    $Version = "dev-$sha"
}
$cleanVer = $Version.TrimStart('v')

# On release tag builds (vX.Y.Z), enforce exact parity with Cargo.toml so the updater never loops!
if ($Version -match '^v\d+\.\d+\.\d+') {
    $cargoToml = Get-Content (Join-Path $root 'Cargo.toml') -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $cargoVer = $Matches[1]
        if ($cargoVer -ne $cleanVer) {
            throw "Release tag version ($cleanVer) does not match Cargo.toml workspace version ($cargoVer)."
        }
    } else {
        throw "Could not find workspace version in Cargo.toml."
    }
}

$pawnIoVersion = '2.2.0'
$pawnIoSha256 = '1F519A22E47187F70A1379A48CA604981C4FCF694F4E65B734AAA74A9FBA3032'
$pawnIoModulesVersion = '0.2.12'
$pawnIoModulesSha256 = '09698897CE19B92F1043A2E322CFCF0B1FE823E0B576971B178A65244FB0AF9D'

Write-Host "Building RustyEngine ($Version) in Release mode..."
cargo build --release --manifest-path (Join-Path $root 'Cargo.toml') --bin RustyEngine --bin rusty-engine-probe
if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }

if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
New-Item -ItemType Directory -Force $stage | Out-Null
New-Item -ItemType Directory -Force $dist | Out-Null

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$targetRelease = Join-Path $targetDir 'release'
Copy-Item (Join-Path $targetRelease 'RustyEngine.exe') $stage
Copy-Item (Join-Path $targetRelease 'rusty-engine-probe.exe') $stage
Copy-Item (Join-Path $root 'LICENSE.txt') $stage
Copy-Item (Join-Path $root 'THIRD_PARTY_NOTICES.md') $stage

# Official signed PawnIO setup (unmodified redistribution permitted by author)
$cache = Join-Path $publish "cache/pawnio-$pawnIoVersion"
$setup = Join-Path $cache 'PawnIO_setup.exe'
if (-not (Test-Path $setup)) {
    New-Item -ItemType Directory -Force $cache | Out-Null
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest "https://github.com/namazso/PawnIO.Setup/releases/download/$pawnIoVersion/PawnIO_setup.exe" -OutFile $setup -UseBasicParsing
}
if ((Get-FileHash $setup -Algorithm SHA256).Hash -ne $pawnIoSha256) {
    throw "Unexpected SHA-256 of $setup"
}
Copy-Item $setup $stage

# Official signed PawnIO.Modules (AMDFamily17.bin for Ryzen Family 17h-1Ah including Zen 5 9600X, IntelMSR.bin for Intel Core)
$modCache = Join-Path $publish "cache/pawnio-modules-$pawnIoModulesVersion"
$modZip = Join-Path $modCache "release_0_2_12.zip"
if (-not (Test-Path $modZip)) {
    New-Item -ItemType Directory -Force $modCache | Out-Null
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest "https://github.com/namazso/PawnIO.Modules/releases/download/$pawnIoModulesVersion/release_0_2_12.zip" -OutFile $modZip -UseBasicParsing
}
if ((Get-FileHash $modZip -Algorithm SHA256).Hash -ne $pawnIoModulesSha256) {
    throw "Unexpected SHA-256 of $modZip"
}
$modExtract = Join-Path $modCache 'extracted'
if (Test-Path $modExtract) { Remove-Item $modExtract -Recurse -Force }
Expand-Archive -Path $modZip -DestinationPath $modExtract -Force
$pawnioStage = Join-Path $stage 'pawnio'
New-Item -ItemType Directory -Force $pawnioStage | Out-Null
foreach ($module in 'AMDFamily17.bin', 'IntelMSR.bin') {
    Copy-Item (Join-Path $modExtract $module) (Join-Path $pawnioStage $module)
}
Copy-Item (Join-Path $modExtract 'COPYING') (Join-Path $pawnioStage 'COPYING.txt')

@"
PawnIO_setup.exe is the official, unmodified setup of the PawnIO driver $pawnIoVersion,
Copyright (C) namazso, https://pawnio.eu/
It is a separate program with its own terms. Driver source code (GPL-2.0-or-later):
https://github.com/namazso/PawnIO
pawnio\AMDFamily17.bin and pawnio\IntelMSR.bin are the official signed modules from PawnIO.Modules $pawnIoModulesVersion
(LGPL-2.1-or-later, https://github.com/namazso/PawnIO.Modules).
The driver is optional: it is needed only for AMD Ryzen and Intel Core CPU temperature and package power sensors.
"@ | Out-File (Join-Path $stage 'PawnIO-NOTICE.txt') -Encoding ascii

# 1. Portable ZIP (consistent clean version naming matching the .exe installer)
$portableZip = Join-Path $dist "RustyEngine-$cleanVer-win-x64-portable.zip"
if (Test-Path $portableZip) { Remove-Item $portableZip -Force }
Compress-Archive "$stage/*" $portableZip

# 2. Inno Setup Installer (.exe)
if (-not $SkipInstaller) {
    $iscc = Get-Command 'iscc' -ErrorAction SilentlyContinue
    if (-not $iscc) {
        $defaultIscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
        if (Test-Path $defaultIscc) { $iscc = $defaultIscc }
    }
    if ($iscc) {
        $iss = Join-Path $root 'installer/rusty-engine.iss'
        $isccExe = if ($iscc -is [System.Management.Automation.CommandInfo]) { $iscc.Source } else { $iscc }
        & $isccExe "/DAppVersion=$cleanVer" "/DStageDir=$stage" "/DOutDir=$dist" $iss
        if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
    } else {
        Write-Warning "Inno Setup (iscc) not found; skipping .exe installer creation."
    }
}

# 3. SHA256SUMS.txt (UTF-8 without BOM; Ed25519 signing runs separately in the isolated release job)
$sumsPath = Join-Path $dist 'SHA256SUMS.txt'
$sumLines = @(Get-ChildItem $dist -File | Where-Object { $_.Name -ne 'SHA256SUMS.txt' -and $_.Name -ne 'SHA256SUMS.txt.sig' } | Sort-Object Name | ForEach-Object {
    "$((Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant())  $($_.Name)"
})
[System.IO.File]::WriteAllLines($sumsPath, $sumLines, [System.Text.UTF8Encoding]::new($false))

Get-ChildItem $dist | Select-Object Name, Length
