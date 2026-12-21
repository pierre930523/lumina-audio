<#
.SYNOPSIS
    Builds a complete, verified Lumina Audio Windows x64 Release bundle.

.DESCRIPTION
    1. Runs scripts/prepare_release_deps.ps1 (unless -SkipPrepareDeps is passed).
    2. Verifies staged vendor runtime artifacts (slim python+pyz or yt-dlp.exe, qjs.exe or deno.exe,
       optional ffmpeg.exe, and THIRD_PARTY_LICENSES.txt).
    3. Ensures target/release/core_ffi.dll exists (runs `cargo build --release -p core-ffi` if missing).
    4. Runs `flutter build windows --release` inside app/.
    5. Verifies app/build/windows/x64/runner/Release/ contains all required deliverables.
#>
[CmdletBinding()]
param(
    [switch]$SkipPrepareDeps,
    [ValidateSet('slim', 'exe')][string]$YtDlpMode = 'slim',
    [ValidateSet('quickjs', 'deno')][string]$JsRuntime = 'quickjs',
    [switch]$IncludeFfmpeg,
    [string]$YtDlpVersion = "latest",
    [string]$PythonVersion = "3.13.11",
    [string]$QuickJsVersion = "latest",
    [string]$DenoVersion = "latest",
    [string]$FfmpegVersion = "latest",
    [switch]$ForcePrepareDeps
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$AppDir = Join-Path $RepoRoot 'app'
$VendorBinDir = Join-Path $RepoRoot 'app\windows\vendor\bin'
$CoreFfiDll = Join-Path $RepoRoot 'target\release\core_ffi.dll'
$LuminaCliExe = Join-Path $RepoRoot 'target\release\lumina.exe'
$ReleaseDir = Join-Path $RepoRoot 'app\build\windows\x64\runner\Release'
$PrepareDepsScript = Join-Path $PSScriptRoot 'prepare_release_deps.ps1'

function Assert-NonEmptyFile {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][string]$Label)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required deliverable missing: $Label ($Path)"
    }
    $len = (Get-Item -LiteralPath $Path).Length
    if ($len -le 0) {
        throw "Required deliverable is empty (0 bytes): $Label ($Path)"
    }
    return $len
}

Write-Host "=== Lumina Audio Windows Release Build ===" -ForegroundColor Yellow
Write-Host "Repo root   : $RepoRoot"
Write-Host "Release dir : $ReleaseDir"
Write-Host ""

if (-not $SkipPrepareDeps) {
    Write-Host "[Step 1/5] Preparing vendored runtime dependencies..." -ForegroundColor Cyan
    $prepParams = @{
        YtDlpMode      = $YtDlpMode
        JsRuntime      = $JsRuntime
        YtDlpVersion   = $YtDlpVersion
        PythonVersion  = $PythonVersion
        QuickJsVersion = $QuickJsVersion
        DenoVersion    = $DenoVersion
        FfmpegVersion  = $FfmpegVersion
    }
    if ($IncludeFfmpeg) { $prepParams['IncludeFfmpeg'] = $true }
    if ($ForcePrepareDeps) { $prepParams['Force'] = $true }
    & $PrepareDepsScript @prepParams
    if ($LASTEXITCODE -ne 0) { throw "prepare_release_deps.ps1 failed with exit code $LASTEXITCODE." }
} else {
    Write-Host "[Step 1/5] Skipping prepare_release_deps.ps1 (-SkipPrepareDeps)." -ForegroundColor DarkYellow
}

Write-Host ""
Write-Host "[Step 2/5] Verifying staged files in $VendorBinDir ..." -ForegroundColor Cyan
$hasSlimYtDlp = (Test-Path -LiteralPath (Join-Path $VendorBinDir 'python\python.exe') -PathType Leaf) -and
                (Test-Path -LiteralPath (Join-Path $VendorBinDir 'yt-dlp-youtube.pyz') -PathType Leaf)
$hasExeYtDlp = Test-Path -LiteralPath (Join-Path $VendorBinDir 'yt-dlp.exe') -PathType Leaf
if (-not $hasSlimYtDlp -and -not $hasExeYtDlp) {
    throw "Missing staged yt-dlp runtime in $VendorBinDir (expected python\python.exe + yt-dlp-youtube.pyz, or yt-dlp.exe)."
}
if ($hasSlimYtDlp) {
    $null = Assert-NonEmptyFile -Path (Join-Path $VendorBinDir 'python\python.exe') -Label 'vendor/bin/python/python.exe'
    $null = Assert-NonEmptyFile -Path (Join-Path $VendorBinDir 'yt-dlp-youtube.pyz') -Label 'vendor/bin/yt-dlp-youtube.pyz'
    Write-Host "  [OK] slim yt-dlp runtime (python\python.exe + yt-dlp-youtube.pyz)" -ForegroundColor Green
} else {
    $null = Assert-NonEmptyFile -Path (Join-Path $VendorBinDir 'yt-dlp.exe') -Label 'vendor/bin/yt-dlp.exe'
    Write-Host "  [OK] standalone yt-dlp.exe" -ForegroundColor Green
}

$hasQjs = Test-Path -LiteralPath (Join-Path $VendorBinDir 'qjs.exe') -PathType Leaf
$hasDeno = Test-Path -LiteralPath (Join-Path $VendorBinDir 'deno.exe') -PathType Leaf
if (-not $hasQjs -and -not $hasDeno) {
    throw "Missing staged JS runtime in $VendorBinDir (expected qjs.exe or deno.exe)."
}
if ($hasQjs) {
    $null = Assert-NonEmptyFile -Path (Join-Path $VendorBinDir 'qjs.exe') -Label 'vendor/bin/qjs.exe'
    Write-Host "  [OK] qjs.exe" -ForegroundColor Green
} else {
    $null = Assert-NonEmptyFile -Path (Join-Path $VendorBinDir 'deno.exe') -Label 'vendor/bin/deno.exe'
    Write-Host "  [OK] deno.exe" -ForegroundColor Green
}

if ($IncludeFfmpeg) {
    $null = Assert-NonEmptyFile -Path (Join-Path $VendorBinDir 'ffmpeg.exe') -Label 'vendor/bin/ffmpeg.exe'
    Write-Host "  [OK] ffmpeg.exe" -ForegroundColor Green
}
$null = Assert-NonEmptyFile -Path (Join-Path $VendorBinDir 'THIRD_PARTY_LICENSES.txt') -Label 'vendor/bin/THIRD_PARTY_LICENSES.txt'
Write-Host "  [OK] THIRD_PARTY_LICENSES.txt" -ForegroundColor Green

Write-Host ""
Write-Host "[Step 3/5] Checking Rust core_ffi.dll & lumina.exe ..." -ForegroundColor Cyan
if (-not (Test-Path -LiteralPath $CoreFfiDll -PathType Leaf) -or (Get-Item -LiteralPath $CoreFfiDll).Length -le 0 -or
    -not (Test-Path -LiteralPath $LuminaCliExe -PathType Leaf) -or (Get-Item -LiteralPath $LuminaCliExe).Length -le 0) {
    Write-Host "  Building target/release/core_ffi.dll & lumina.exe ..." -ForegroundColor Yellow
    Push-Location $RepoRoot
    try {
        & cargo build --release -p core-ffi
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release -p core-ffi failed with exit code $LASTEXITCODE." }
    } finally { Pop-Location }
}
$coreBytes = Assert-NonEmptyFile -Path $CoreFfiDll -Label 'target/release/core_ffi.dll'
$cliBytes = Assert-NonEmptyFile -Path $LuminaCliExe -Label 'target/release/lumina.exe'
Write-Host ("  [OK] target/release/core_ffi.dll ({0:N0} bytes)" -f $coreBytes) -ForegroundColor Green
Write-Host ("  [OK] target/release/lumina.exe ({0:N0} bytes)" -f $cliBytes) -ForegroundColor Green

Write-Host ""
Write-Host "[Step 4/5] Running flutter build windows --release in $AppDir ..." -ForegroundColor Cyan
Push-Location $AppDir
try {
    & flutter build windows --release
    if ($LASTEXITCODE -ne 0) { throw "flutter build windows --release failed with exit code $LASTEXITCODE." }
} finally { Pop-Location }

Write-Host ""
Write-Host "[Step 5/5] Verifying Release deliverables in $ReleaseDir ..." -ForegroundColor Cyan
$requiredReleaseFiles = @('lumina_app.exe', 'lumina.exe', 'core_ffi.dll', 'flutter_windows.dll', 'WebView2Loader.dll', 'THIRD_PARTY_LICENSES.txt')
if ($hasSlimYtDlp) { $requiredReleaseFiles += @('bin\python\python.exe', 'bin\yt-dlp-youtube.pyz') } else { $requiredReleaseFiles += 'bin\yt-dlp.exe' }
if ($hasQjs) { $requiredReleaseFiles += 'bin\qjs.exe' } else { $requiredReleaseFiles += 'bin\deno.exe' }
if ($IncludeFfmpeg) { $requiredReleaseFiles += 'bin\ffmpeg.exe' }

$missingDeliverables = @()
foreach ($rel in $requiredReleaseFiles) {
    $full = Join-Path $ReleaseDir $rel
    if (-not (Test-Path -LiteralPath $full -PathType Leaf) -or (Get-Item -LiteralPath $full).Length -le 0) {
        $missingDeliverables += $rel
        Write-Host ("  [MISSING] {0}" -f $rel) -ForegroundColor Red
    } else {
        $sizeMb = [math]::Round((Get-Item -LiteralPath $full).Length / 1MB, 2)
        Write-Host ("  [OK]      {0,-28} ({1,6} MB)" -f $rel, $sizeMb) -ForegroundColor Green
    }
}

if ($missingDeliverables.Count -gt 0) {
    throw ("Release bundle verification FAILED. Missing required deliverable(s): " + ($missingDeliverables -join ', '))
}

Write-Host ""
Write-Host "=== Lumina Audio Windows Release Build SUCCEEDED ===" -ForegroundColor Green
exit 0
