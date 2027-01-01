[CmdletBinding()]
param(
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

Write-Host "=== WackOps Windows x64 Release Build ===" -ForegroundColor Cyan

foreach ($cmd in @('rustc', 'cargo', 'node', 'pnpm')) {
    if (-not (Get-Command $cmd -ErrorAction SilentlyContinue)) {
        throw "Required tool '$cmd' was not found on PATH."
    }
}

$pkgJson = Get-Content (Join-Path $RepoRoot 'package.json') -Raw | ConvertFrom-Json
$tauriConf = Get-Content (Join-Path $RepoRoot 'src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json
$version = $pkgJson.version

if ($tauriConf.version -ne $version) {
    throw "Version mismatch: package.json ($version) != tauri.conf.json ($($tauriConf.version))"
}

Write-Host "Version: $version"

if (-not $SkipTests) {
    Write-Host "Running frontend checks and tests..."
    pnpm typecheck
    if ($LASTEXITCODE -ne 0) { throw "pnpm typecheck failed" }
    pnpm lint
    if ($LASTEXITCODE -ne 0) { throw "pnpm lint failed" }
    pnpm test
    if ($LASTEXITCODE -ne 0) { throw "pnpm test failed" }

    Write-Host "Running Rust workspace tests and clippy..."
    cargo test --manifest-path src-tauri/Cargo.toml --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed" }
    cargo clippy --manifest-path src-tauri/Cargo.toml --workspace --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw "cargo clippy failed" }
}

Write-Host "Building frontend production bundle..."
pnpm build
if ($LASTEXITCODE -ne 0) { throw "pnpm build failed" }

Write-Host "Building Tauri 2 Windows NSIS installer..."
pnpm tauri build --bundles nsis
if ($LASTEXITCODE -ne 0) { throw "pnpm tauri build failed" }

$nsisDir = Join-Path $RepoRoot 'src-tauri\target\release\bundle\nsis'
$builtInstaller = Get-ChildItem -Path $nsisDir -Filter '*-setup.exe' | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $builtInstaller) {
    throw "Could not locate built NSIS installer under $nsisDir"
}

$releaseDir = Join-Path $RepoRoot 'dist\release'
New-Item -ItemType Directory -Force -Path $releaseDir | Out-Null
$finalName = "WackOps-Setup-$version-x64.exe"
$finalPath = Join-Path $releaseDir $finalName
Copy-Item -Force $builtInstaller.FullName $finalPath

# Optional Authenticode signing when CI secret hook is provided (never fabricate certs, never Invoke-Expression)
$signed = $false
# ISAKOSO_SIGN_TOOL is the name from before the rename
$signTool = if ($env:WACKOPS_SIGN_TOOL) { $env:WACKOPS_SIGN_TOOL } else { $env:ISAKOSO_SIGN_TOOL }
if ($signTool) {
    Write-Host "Running configured Authenticode signing tool..."
    & $signTool $finalPath
    if ($LASTEXITCODE -ne 0) { throw "Authenticode signing failed" }
    $sig = Get-AuthenticodeSignature $finalPath
    if ($sig.Status -ne 'Valid') {
        throw "Authenticode signature verification failed: $($sig.Status)"
    }
    $signed = $true
} else {
    Write-Warning "No Authenticode signing tool configured (WACKOPS_SIGN_TOOL unset). Labeling artifact UNSIGNED."
}

$sizeBytes = (Get-Item $finalPath).Length
$maxBytes = 26214400
$sizeMb = [math]::Round($sizeBytes / 1MB, 2)
Write-Host "Installer: $finalPath ($sizeMb MB / $sizeBytes bytes)"
if ($sizeBytes -gt $maxBytes) {
    throw "Installer exceeds 25 MB base budget: $sizeBytes bytes > $maxBytes bytes"
}

$hash = (Get-FileHash -Path $finalPath -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -Path (Join-Path $releaseDir 'SHA256SUMS.txt') -Value "$hash  $finalName" -Encoding Ascii

$prevEap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
$gitSha = (git rev-parse --short HEAD 2>$null)
$ErrorActionPreference = $prevEap
if (-not $gitSha -or $LASTEXITCODE -ne 0) { $gitSha = 'uncommitted' }

$meta = [ordered]@{
    product        = 'WackOps - Kubernetes & AI Operations'
    publisher      = 'InfoTitans'
    website        = 'https://wackops.com'
    version        = $version
    gitSha         = $gitSha
    builtAtUtc     = (Get-Date).ToUniversalTime().ToString('o')
    artifact       = $finalName
    sizeBytes      = $sizeBytes
    sizeMb         = $sizeMb
    sha256         = $hash
    signed         = $signed
    signingStatus  = if ($signed) { 'SIGNED' } else { 'UNSIGNED (no Authenticode certificate configured)' }
    smartScreen    = if ($signed) { 'Signed build' } else { 'Unsigned build: Windows SmartScreen may warn. Verify SHA256SUMS.txt before running.' }
    rustcVersion   = (rustc --version)
    nodeVersion    = (node --version)
    pnpmVersion    = (pnpm --version)
}
$meta | ConvertTo-Json -Depth 4 | Set-Content -Path (Join-Path $releaseDir 'release-metadata.json') -Encoding UTF8

Write-Host "=== Build Complete ===" -ForegroundColor Green
Write-Host "SHA-256: $hash"
Write-Host "Signing: $($meta.signingStatus)"
