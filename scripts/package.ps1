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

$pawnIoVersion = '2.2.0'
$pawnIoSha256 = '1F519A22E47187F70A1379A48CA604981C4FCF694F4E65B734AAA74A9FBA3032'

Write-Host "Building RustyEngine ($Version) in Release mode..."
cargo build --release --manifest-path (Join-Path $root 'Cargo.toml') --bin RustyEngine --bin rusty-engine-probe
if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }

if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force $stage | Out-Null
New-Item -ItemType Directory -Force $dist | Out-Null

$targetRelease = Join-Path $root 'target/release'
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
@"
PawnIO_setup.exe is the official, unmodified setup of the PawnIO driver $pawnIoVersion,
Copyright (C) namazso, https://pawnio.eu/
It is a separate program with its own terms. Driver source code (GPL-2.0-or-later):
https://github.com/namazso/PawnIO
The driver is optional: it is needed only for CPU temperature, CPU power and motherboard sensors.
"@ | Out-File (Join-Path $stage 'PawnIO-NOTICE.txt') -Encoding ascii

# 1. Portable ZIP
$portableZip = Join-Path $dist "RustyEngine-$Version-win-x64-portable.zip"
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

# 3. SHA256SUMS.txt
Get-ChildItem $dist -File | Where-Object { $_.Name -ne 'SHA256SUMS.txt' } | ForEach-Object {
    "$((Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant())  $($_.Name)"
} | Out-File (Join-Path $dist 'SHA256SUMS.txt') -Encoding ascii

Get-ChildItem $dist | Select-Object Name, Length
