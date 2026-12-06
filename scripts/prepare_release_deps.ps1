<#
.SYNOPSIS
    Downloads, SHA256-verifies, and stages Lumina Audio's vendored Windows x64 runtime binaries
    and generates the merged THIRD_PARTY_LICENSES.txt.

.DESCRIPTION
    Supports both the slim default layout (python-embed + YouTube-trimmed yt-dlp zipapp + QuickJS,
    omitting optional ffmpeg.exe) and the legacy standalone layout (yt-dlp.exe + deno.exe + ffmpeg.exe).

    Every downloaded archive/binary is strictly verified against its official SHA256 checksum
    (python.org SPDX SBOM, yt-dlp SHA2-256SUMS, PyPI digests.sha256, quickjs-ng/deno/BtbN checksums)
    before any file is placed into the output directory.
#>
[CmdletBinding()]
param(
    [ValidateSet('slim', 'exe')][string]$YtDlpMode = 'slim',
    [ValidateSet('quickjs', 'deno')][string]$JsRuntime = 'quickjs',
    [switch]$IncludeFfmpeg,
    [string]$YtDlpVersion = "latest",
    [string]$PythonVersion = "3.13.11",
    [string]$QuickJsVersion = "latest",
    [string]$DenoVersion = "latest",
    [string]$FfmpegVersion = "latest",
    [string]$OutDir = "",
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
    # Ignore on newer .NET runtimes that manage TLS automatically
}

Add-Type -AssemblyName System.IO.Compression.FileSystem

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$VendorBinDir = if ([string]::IsNullOrWhiteSpace($OutDir)) {
    Join-Path $RepoRoot 'app\windows\vendor\bin'
} else {
    $OutDir
}
$TrimScript = Join-Path $PSScriptRoot 'trim_yt_dlp.py'
$CacheDir = Join-Path ([System.IO.Path]::GetTempPath()) 'lumina-audio-release-deps-cache'
$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("lumina-audio-deps-" + [System.Guid]::NewGuid().ToString('N'))

New-Item -ItemType Directory -Path $VendorBinDir -Force | Out-Null
New-Item -ItemType Directory -Path $CacheDir -Force | Out-Null
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

$UserAgent = 'lumina-audio-prepare-release-deps'
$CurlCmd = Get-Command 'curl.exe' -ErrorAction SilentlyContinue

function Get-HostPython {
    foreach ($cand in @('python', 'python3', 'py')) {
        $cmd = Get-Command $cand -ErrorAction SilentlyContinue
        if ($null -ne $cmd) { return $cmd.Source }
    }
    throw "Host Python 3.11+ is required to run scripts/trim_yt_dlp.py."
}

function Get-GitHubHeaders {
    $headers = @{ 'User-Agent' = $UserAgent; 'Accept' = 'application/vnd.github+json' }
    $token = if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_TOKEN)) { $env:GITHUB_TOKEN } else { $env:GH_TOKEN }
    if (-not [string]::IsNullOrWhiteSpace($token)) {
        $headers['Authorization'] = "Bearer $token"
    }
    return $headers
}

function Get-GitHubRelease {
    param([Parameter(Mandatory)][string]$Repo, [Parameter(Mandatory)][string]$Version)
    $uri = if ($Version -eq 'latest') {
        "https://api.github.com/repos/$Repo/releases/latest"
    } else {
        "https://api.github.com/repos/$Repo/releases/tags/$Version"
    }
    Write-Host "Querying GitHub Release: $Repo ($Version) ..." -ForegroundColor Cyan
    return Invoke-RestMethod -Uri $uri -Headers (Get-GitHubHeaders)
}

function Get-ReleaseAsset {
    param([Parameter(Mandatory)]$Release, [Parameter(Mandatory)][string]$ExactName, [switch]$Optional)
    $asset = @($Release.assets | Where-Object { $_.name -eq $ExactName }) | Select-Object -First 1
    if ($null -eq $asset -and -not $Optional) {
        throw "Required release asset '$ExactName' not found in release '$($Release.tag_name)' ($($Release.html_url))."
    }
    return $asset
}

function Get-RemoteUtf8Text {
    param([Parameter(Mandatory)][string]$Url)
    $prev = $ProgressPreference
    $ProgressPreference = 'SilentlyContinue'
    try {
        $resp = Invoke-WebRequest -Uri $Url -UseBasicParsing -Headers @{ 'User-Agent' = $UserAgent }
        $text = if ($resp.Content -is [byte[]]) { [System.Text.Encoding]::UTF8.GetString($resp.Content) } else { [string]$resp.Content }
        if ($text.Length -gt 0 -and $text[0] -eq [char]0xFEFF) { $text = $text.Substring(1) }
        return $text
    } finally {
        $ProgressPreference = $prev
    }
}

function Invoke-FileDownload {
    param([Parameter(Mandatory)][string]$Url, [Parameter(Mandatory)][string]$OutFile)
    if (Test-Path -LiteralPath $OutFile) { Remove-Item -LiteralPath $OutFile -Force }
    Write-Host "  Downloading: $Url"
    if ($null -ne $CurlCmd) {
        & $CurlCmd.Source -fsSL --retry 3 --retry-delay 2 --connect-timeout 30 -A $UserAgent -o $OutFile $Url
        if ($LASTEXITCODE -ne 0) {
            if (Test-Path -LiteralPath $OutFile) { Remove-Item -LiteralPath $OutFile -Force }
            throw "curl.exe failed with exit code $LASTEXITCODE while downloading $Url"
        }
    } else {
        $prev = $ProgressPreference
        $ProgressPreference = 'SilentlyContinue'
        try {
            Invoke-WebRequest -Uri $Url -OutFile $OutFile -UseBasicParsing -Headers @{ 'User-Agent' = $UserAgent }
        } finally {
            $ProgressPreference = $prev
        }
    }
    if (-not (Test-Path -LiteralPath $OutFile) -or (Get-Item -LiteralPath $OutFile).Length -le 0) {
        throw "Downloaded file is missing or empty: $OutFile"
    }
}

function Get-Sha256Hex {
    param([Parameter(Mandatory)][string]$FilePath)
    return (Get-FileHash -LiteralPath $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Assert-ValidSha256String {
    param([Parameter(Mandatory)][string]$Hash, [Parameter(Mandatory)][string]$Context)
    if ($Hash -notmatch '^[0-9a-fA-F]{64}$') {
        throw "Invalid or missing SHA256 checksum ($Context): '$Hash'"
    }
    return $Hash.ToLowerInvariant()
}

function Assert-FileSha256 {
    param([Parameter(Mandatory)][string]$FilePath, [Parameter(Mandatory)][string]$ExpectedSha256, [Parameter(Mandatory)][string]$Label)
    $expected = Assert-ValidSha256String -Hash $ExpectedSha256 -Context $Label
    $actual = Get-Sha256Hex -FilePath $FilePath
    if ($actual -ne $expected) {
        if (Test-Path -LiteralPath $FilePath) { Remove-Item -LiteralPath $FilePath -Force -ErrorAction SilentlyContinue }
        throw "SHA256 verification FAILED for $Label!`n  Expected: $expected`n  Actual:   $actual"
    }
    Write-Host "  [SHA256 OK] $Label ($actual)" -ForegroundColor Green
    return $actual
}

function Get-AssetDigestSha256 {
    param([Parameter(Mandatory)]$Asset)
    $digestProp = $Asset.PSObject.Properties['digest']
    if ($null -ne $digestProp -and -not [string]::IsNullOrWhiteSpace([string]$digestProp.Value)) {
        if ([string]$digestProp.Value -match '^sha256:([0-9a-fA-F]{64})$') {
            return $Matches[1].ToLowerInvariant()
        }
    }
    return $null
}

function Assert-AssetDigestMatches {
    param([Parameter(Mandatory)]$Asset, [Parameter(Mandatory)][string]$ExpectedSha256, [Parameter(Mandatory)][string]$Label)
    $apiHash = Get-AssetDigestSha256 -Asset $Asset
    if ($null -ne $apiHash -and $apiHash -ne $ExpectedSha256.ToLowerInvariant()) {
        throw "Checksum file and GitHub API digest disagree for $Label! ChecksumFile=$ExpectedSha256 GitHubDigest=$apiHash"
    }
}

function Parse-ChecksumListEntry {
    param([Parameter(Mandatory)][string]$ChecksumContent, [Parameter(Mandatory)][string]$FileName)
    $escaped = [regex]::Escape($FileName)
    foreach ($line in ($ChecksumContent -split "`r?`n")) {
        if ($line -match "^\s*([0-9a-fA-F]{64})\s+\*?(?:\./)?$escaped\s*$") {
            return $Matches[1].ToLowerInvariant()
        }
    }
    throw "Official SHA256 checksum entry for '$FileName' was not found in checksum file."
}

function Parse-SingleChecksumFile {
    param([Parameter(Mandatory)][string]$ChecksumContent, [Parameter(Mandatory)][string]$Context)
    if ($ChecksumContent -match '(?mi)^\s*Hash\s*:\s*([0-9a-fA-F]{64})\s*$') { return $Matches[1].ToLowerInvariant() }
    if ($ChecksumContent -match '(?m)^\s*([0-9a-fA-F]{64})(?:\s|$)') { return $Matches[1].ToLowerInvariant() }
    throw "Unable to parse official SHA256 checksum from $Context."
}

function Extract-ZipEntryToFile {
    param([Parameter(Mandatory)][System.IO.Compression.ZipArchiveEntry]$Entry, [Parameter(Mandatory)][string]$DestinationPath)
    $inStream = $Entry.Open()
    try {
        $outStream = [System.IO.File]::Create($DestinationPath)
        try { $inStream.CopyTo($outStream) } finally { $outStream.Dispose() }
    } finally { $inStream.Dispose() }
}

function Read-ZipEntryUtf8Text {
    param([Parameter(Mandatory)][System.IO.Compression.ZipArchiveEntry]$Entry)
    $stream = $Entry.Open()
    try {
        $reader = New-Object System.IO.StreamReader($stream, [System.Text.Encoding]::UTF8, $true)
        try {
            $text = $reader.ReadToEnd()
            if ($text.Length -gt 0 -and $text[0] -eq [char]0xFEFF) { $text = $text.Substring(1) }
            return $text
        } finally { $reader.Dispose() }
    } finally { $stream.Dispose() }
}

function Remove-IfPresent {
    param([Parameter(Mandatory)][string]$Path)
    if (Test-Path -LiteralPath $Path) {
        Remove-Item -LiteralPath $Path -Recurse -Force
    }
}

try {
    Write-Host "=== Lumina Audio: Prepare Windows Release Runtime Dependencies ===" -ForegroundColor Yellow
    Write-Host "Vendor dir : $VendorBinDir"
    Write-Host "YtDlpMode  : $YtDlpMode | JsRuntime: $JsRuntime | IncludeFfmpeg: $IncludeFfmpeg"
    Write-Host ""

    $summaryComponents = @()
    $licenseSections = @()
    $sepMajor = '=' * 80
    $sepMinor = '-' * 80

    # -------------------------------------------------------------------------
    # 1. yt-dlp (slim: python-embed + yt-dlp-youtube.pyz, or exe: yt-dlp.exe)
    # -------------------------------------------------------------------------
    $ytRelease = Get-GitHubRelease -Repo 'yt-dlp/yt-dlp' -Version $YtDlpVersion
    $ytTag = [string]$ytRelease.tag_name
    $ytSumsAsset = Get-ReleaseAsset -Release $ytRelease -ExactName 'SHA2-256SUMS'
    $ytSumsText = Get-RemoteUtf8Text -Url $ytSumsAsset.browser_download_url
    $ytUnlicenseText = Get-RemoteUtf8Text -Url "https://raw.githubusercontent.com/yt-dlp/yt-dlp/$ytTag/LICENSE"

    if ($YtDlpMode -eq 'slim') {
        $hostPython = Get-HostPython
        $pyZipName = "python-$PythonVersion-embed-amd64.zip"
        $pyBaseUrl = "https://www.python.org/ftp/python/$PythonVersion"
        $pySpdxText = Get-RemoteUtf8Text -Url "$pyBaseUrl/$pyZipName.spdx.json"
        $pySpdx = $pySpdxText | ConvertFrom-Json
        $pyPkg = @($pySpdx.packages | Where-Object { $_.name -eq 'CPython' -or $_.downloadLocation -like "*$pyZipName" }) | Select-Object -First 1
        if ($null -eq $pyPkg) { throw "CPython package entry not found in $pyZipName.spdx.json." }
        $pyShaEntry = @($pyPkg.checksums | Where-Object { $_.algorithm -eq 'SHA256' }) | Select-Object -First 1
        if ($null -eq $pyShaEntry) { throw "SHA256 checksum not found in $pyZipName.spdx.json." }
        $pyExpectedSha = Assert-ValidSha256String -Hash ([string]$pyShaEntry.checksumValue) -Context $pyZipName

        $pyZipTmp = Join-Path $TempDir $pyZipName
        Invoke-FileDownload -Url "$pyBaseUrl/$pyZipName" -OutFile $pyZipTmp
        Assert-FileSha256 -FilePath $pyZipTmp -ExpectedSha256 $pyExpectedSha -Label $pyZipName | Out-Null

        $pyDestDir = Join-Path $VendorBinDir 'python'
        Remove-IfPresent -Path $pyDestDir
        [System.IO.Compression.ZipFile]::ExtractToDirectory($pyZipTmp, $pyDestDir)
        & $hostPython $TrimScript trim-python-embed --python-dir $pyDestDir
        if ($LASTEXITCODE -ne 0) { throw "trim-python-embed failed with exit code $LASTEXITCODE" }
        $pyLicenseText = Get-RemoteUtf8Text -Url "https://raw.githubusercontent.com/python/cpython/v$PythonVersion/LICENSE"

        $ytTarAsset = Get-ReleaseAsset -Release $ytRelease -ExactName 'yt-dlp.tar.gz'
        $ytTarSha = Parse-ChecksumListEntry -ChecksumContent $ytSumsText -FileName 'yt-dlp.tar.gz'
        Assert-AssetDigestMatches -Asset $ytTarAsset -ExpectedSha256 $ytTarSha -Label 'yt-dlp.tar.gz'
        $ytTarTmp = Join-Path $TempDir 'yt-dlp.tar.gz'
        Invoke-FileDownload -Url $ytTarAsset.browser_download_url -OutFile $ytTarTmp
        Assert-FileSha256 -FilePath $ytTarTmp -ExpectedSha256 $ytTarSha -Label "yt-dlp.tar.gz ($ytTag)" | Out-Null

        $ejsMeta = Invoke-RestMethod -Uri 'https://pypi.org/pypi/yt-dlp-ejs/json' -Headers @{ 'User-Agent' = $UserAgent }
        $ejsTag = [string]$ejsMeta.info.version
        $ejsWheelInfo = @($ejsMeta.urls | Where-Object { $_.packagetype -eq 'bdist_wheel' }) | Select-Object -First 1
        if ($null -eq $ejsWheelInfo) { throw "No bdist_wheel found for yt-dlp-ejs on PyPI." }
        $ejsSha = Assert-ValidSha256String -Hash ([string]$ejsWheelInfo.digests.sha256) -Context $ejsWheelInfo.filename
        $ejsWhlTmp = Join-Path $TempDir ([string]$ejsWheelInfo.filename)
        Invoke-FileDownload -Url ([string]$ejsWheelInfo.url) -OutFile $ejsWhlTmp
        Assert-FileSha256 -FilePath $ejsWhlTmp -ExpectedSha256 $ejsSha -Label "yt-dlp-ejs ($ejsTag)" | Out-Null

        $ejsLicText = "yt-dlp-ejs ($ejsTag) - The Unlicense (https://pypi.org/project/yt-dlp-ejs/)"
        $ejsZip = [System.IO.Compression.ZipFile]::OpenRead($ejsWhlTmp)
        try {
            $ejsLicEntry = @($ejsZip.Entries | Where-Object { $_.FullName -imatch '(license|unlicense)' }) | Select-Object -First 1
            if ($null -ne $ejsLicEntry) { $ejsLicText = Read-ZipEntryUtf8Text -Entry $ejsLicEntry }
        } finally { $ejsZip.Dispose() }

        $pyzDestPath = Join-Path $VendorBinDir 'yt-dlp-youtube.pyz'
        $pyExePath = Join-Path $pyDestDir 'python.exe'
        & $hostPython $TrimScript build-zipapp --yt-dlp-archive $ytTarTmp --ejs-wheel $ejsWhlTmp --output $pyzDestPath --verify-python $pyExePath
        if ($LASTEXITCODE -ne 0) { throw "build-zipapp failed with exit code $LASTEXITCODE" }
        $pyzSha = Get-Sha256Hex -FilePath $pyzDestPath
        Remove-IfPresent -Path (Join-Path $VendorBinDir 'yt-dlp.exe')

        $summaryComponents += @(
            "  1. Python Embed : $PythonVersion (trimmed stdlib)",
            "     Asset        : $pyZipName -> bin/python/python.exe",
            "     ZipSHA       : $pyExpectedSha",
            "     License      : PSF License Agreement",
            "",
            "  2. yt-dlp (slim): $ytTag (YouTube + Generic extractors + yt-dlp-ejs $ejsTag)",
            "     Source       : yt-dlp.tar.gz (SHA256=$ytTarSha)",
            "     EJS Wheel    : $($ejsWheelInfo.filename) (SHA256=$ejsSha)",
            "     Output       : yt-dlp-youtube.pyz (SHA256=$pyzSha)",
            "     License      : The Unlicense",
            "     Release      : $($ytRelease.html_url)",
            ""
        )
        $licenseSections += @(
            $sepMajor, "1. CPython Windows Embeddable ($PythonVersion) - PSF License", $sepMajor, $pyLicenseText.TrimEnd(), "",
            $sepMajor, "2. yt-dlp ($ytTag) & yt-dlp-ejs ($ejsTag) - The Unlicense", "Official Release: $($ytRelease.html_url)", $sepMajor,
            $ytUnlicenseText.TrimEnd(), "", $sepMinor, "yt-dlp-ejs ($ejsTag) License", $sepMinor, $ejsLicText.TrimEnd(), ""
        )
    } else {
        $ytExeAsset = Get-ReleaseAsset -Release $ytRelease -ExactName 'yt-dlp.exe'
        $ytThirdPartyAsset = Get-ReleaseAsset -Release $ytRelease -ExactName 'THIRD_PARTY_LICENSES.txt' -Optional
        $ytExpectedSha = Parse-ChecksumListEntry -ChecksumContent $ytSumsText -FileName 'yt-dlp.exe'
        Assert-AssetDigestMatches -Asset $ytExeAsset -ExpectedSha256 $ytExpectedSha -Label 'yt-dlp.exe'

        $ytDestPath = Join-Path $VendorBinDir 'yt-dlp.exe'
        $ytNeedDownload = $Force -or -not (Test-Path -LiteralPath $ytDestPath) -or ((Get-Sha256Hex -FilePath $ytDestPath) -ne $ytExpectedSha)
        if ($ytNeedDownload) {
            $ytTmpPath = Join-Path $TempDir 'yt-dlp.exe.tmp'
            Invoke-FileDownload -Url $ytExeAsset.browser_download_url -OutFile $ytTmpPath
            Assert-FileSha256 -FilePath $ytTmpPath -ExpectedSha256 $ytExpectedSha -Label "yt-dlp.exe ($ytTag)" | Out-Null
            Move-Item -LiteralPath $ytTmpPath -Destination $ytDestPath -Force
        } else {
            Write-Host "  [UP TO DATE] yt-dlp.exe ($ytTag) already matches SHA256 ($ytExpectedSha)" -ForegroundColor Green
        }
        $ytThirdPartyText = if ($null -ne $ytThirdPartyAsset) {
            Get-RemoteUtf8Text -Url $ytThirdPartyAsset.browser_download_url
        } else {
            Get-RemoteUtf8Text -Url "https://raw.githubusercontent.com/yt-dlp/yt-dlp/$ytTag/THIRD_PARTY_LICENSES.txt"
        }
        Remove-IfPresent -Path (Join-Path $VendorBinDir 'yt-dlp-youtube.pyz')
        Remove-IfPresent -Path (Join-Path $VendorBinDir 'python')

        $summaryComponents += @(
            "  1. yt-dlp  : $ytTag (standalone)",
            "     Asset   : yt-dlp.exe (SHA256=$ytExpectedSha)",
            "     License : The Unlicense (+ PyInstaller bundled third-party licenses)",
            "     Release : $($ytRelease.html_url)",
            ""
        )
        $licenseSections += @(
            $sepMajor, "1. yt-dlp ($ytTag) - The Unlicense", "Official Release: $($ytRelease.html_url)", $sepMajor,
            $ytUnlicenseText.TrimEnd(), "", $sepMinor, "yt-dlp ($ytTag) - PyInstaller Bundled THIRD_PARTY_LICENSES.txt", $sepMinor, $ytThirdPartyText.TrimEnd(), ""
        )
    }

    # -------------------------------------------------------------------------
    # 2. JS Runtime (quickjs: qjs.exe, or deno: deno.exe)
    # -------------------------------------------------------------------------
    if ($JsRuntime -eq 'quickjs') {
        $qjsRelease = Get-GitHubRelease -Repo 'quickjs-ng/quickjs' -Version $QuickJsVersion
        $qjsTag = [string]$qjsRelease.tag_name
        $qjsAsset = Get-ReleaseAsset -Release $qjsRelease -ExactName 'qjs-windows-x86_64.exe'
        $qjsExpectedSha = Get-AssetDigestSha256 -Asset $qjsAsset
        if ([string]::IsNullOrWhiteSpace($qjsExpectedSha)) {
            $qjsSums = Get-ReleaseAsset -Release $qjsRelease -ExactName 'SHA256SUMS' -Optional
            if ($null -ne $qjsSums) {
                $qjsExpectedSha = Parse-ChecksumListEntry -ChecksumContent (Get-RemoteUtf8Text -Url $qjsSums.browser_download_url) -FileName 'qjs-windows-x86_64.exe'
            }
        }
        $qjsExpectedSha = Assert-ValidSha256String -Hash $qjsExpectedSha -Context "qjs-windows-x86_64.exe ($qjsTag)"
        $qjsDestPath = Join-Path $VendorBinDir 'qjs.exe'
        if ($Force -or -not (Test-Path -LiteralPath $qjsDestPath) -or ((Get-Sha256Hex -FilePath $qjsDestPath) -ne $qjsExpectedSha)) {
            $qjsTmp = Join-Path $TempDir 'qjs.exe.tmp'
            Invoke-FileDownload -Url $qjsAsset.browser_download_url -OutFile $qjsTmp
            Assert-FileSha256 -FilePath $qjsTmp -ExpectedSha256 $qjsExpectedSha -Label "qjs.exe ($qjsTag)" | Out-Null
            Move-Item -LiteralPath $qjsTmp -Destination $qjsDestPath -Force
        } else {
            Write-Host "  [UP TO DATE] qjs.exe ($qjsTag) already matches SHA256 ($qjsExpectedSha)" -ForegroundColor Green
        }
        $qjsLicenseText = Get-RemoteUtf8Text -Url "https://raw.githubusercontent.com/quickjs-ng/quickjs/$qjsTag/LICENSE"
        Remove-IfPresent -Path (Join-Path $VendorBinDir 'deno.exe')

        $summaryComponents += @(
            "  JS Runtime : QuickJS-NG $qjsTag",
            "     Asset   : qjs-windows-x86_64.exe -> qjs.exe (SHA256=$qjsExpectedSha)",
            "     License : MIT License",
            "     Release : $($qjsRelease.html_url)",
            ""
        )
        $licenseSections += @($sepMajor, "QuickJS-NG ($qjsTag) - MIT License", "Official Release: $($qjsRelease.html_url)", $sepMajor, $qjsLicenseText.TrimEnd(), "")
    } else {
        $denoRelease = Get-GitHubRelease -Repo 'denoland/deno' -Version $DenoVersion
        $denoTag = [string]$denoRelease.tag_name
        $denoZipName = 'deno-x86_64-pc-windows-msvc.zip'
        $denoZipAsset = Get-ReleaseAsset -Release $denoRelease -ExactName $denoZipName
        $denoZipSumAsset = Get-ReleaseAsset -Release $denoRelease -ExactName "$denoZipName.sha256sum"
        $denoBinSumAsset = Get-ReleaseAsset -Release $denoRelease -ExactName 'deno-x86_64-pc-windows-msvc.sha256sum' -Optional

        $denoExpectedZipSha = Parse-SingleChecksumFile -ChecksumContent (Get-RemoteUtf8Text -Url $denoZipSumAsset.browser_download_url) -Context "$denoZipName.sha256sum"
        Assert-AssetDigestMatches -Asset $denoZipAsset -ExpectedSha256 $denoExpectedZipSha -Label $denoZipName
        $denoExpectedExeSha = if ($null -ne $denoBinSumAsset) {
            Parse-SingleChecksumFile -ChecksumContent (Get-RemoteUtf8Text -Url $denoBinSumAsset.browser_download_url) -Context 'deno-x86_64-pc-windows-msvc.sha256sum'
        } else { $null }

        $denoDestPath = Join-Path $VendorBinDir 'deno.exe'
        $denoLicenseText = $null
        $denoNeedDownload = $Force -or -not (Test-Path -LiteralPath $denoDestPath) -or [string]::IsNullOrWhiteSpace($denoExpectedExeSha) -or ((Get-Sha256Hex -FilePath $denoDestPath) -ne $denoExpectedExeSha)
        if ($denoNeedDownload) {
            $denoZipTmp = Join-Path $TempDir $denoZipName
            Invoke-FileDownload -Url $denoZipAsset.browser_download_url -OutFile $denoZipTmp
            Assert-FileSha256 -FilePath $denoZipTmp -ExpectedSha256 $denoExpectedZipSha -Label "$denoZipName ($denoTag)" | Out-Null
            $denoExeTmp = Join-Path $TempDir 'deno.exe.tmp'
            $zip = [System.IO.Compression.ZipFile]::OpenRead($denoZipTmp)
            try {
                $denoEntry = @($zip.Entries | Where-Object { $_.Name -ieq 'deno.exe' }) | Select-Object -First 1
                if ($null -eq $denoEntry) { throw "deno.exe not found inside $denoZipName" }
                Extract-ZipEntryToFile -Entry $denoEntry -DestinationPath $denoExeTmp
                $licEntry = @($zip.Entries | Where-Object { $_.Name -imatch '^LICENSE(\.md|\.txt)?$' }) | Select-Object -First 1
                if ($null -ne $licEntry) { $denoLicenseText = Read-ZipEntryUtf8Text -Entry $licEntry }
            } finally { $zip.Dispose() }
            if (-not [string]::IsNullOrWhiteSpace($denoExpectedExeSha)) {
                Assert-FileSha256 -FilePath $denoExeTmp -ExpectedSha256 $denoExpectedExeSha -Label "deno.exe ($denoTag)" | Out-Null
            }
            Move-Item -LiteralPath $denoExeTmp -Destination $denoDestPath -Force
        } else {
            Write-Host "  [UP TO DATE] deno.exe ($denoTag) already matches SHA256 ($denoExpectedExeSha)" -ForegroundColor Green
        }
        if ([string]::IsNullOrWhiteSpace($denoLicenseText)) {
            $denoLicenseText = Get-RemoteUtf8Text -Url "https://raw.githubusercontent.com/denoland/deno/$denoTag/LICENSE.md"
        }
        $denoFinalSha = Get-Sha256Hex -FilePath $denoDestPath
        Remove-IfPresent -Path (Join-Path $VendorBinDir 'qjs.exe')

        $summaryComponents += @(
            "  JS Runtime : Deno $denoTag",
            "     Asset   : $denoZipName -> deno.exe (ExeSHA=$denoFinalSha)",
            "     License : MIT License",
            "     Release : $($denoRelease.html_url)",
            ""
        )
        $licenseSections += @($sepMajor, "Deno ($denoTag) - MIT License", "Official Release: $($denoRelease.html_url)", $sepMajor, $denoLicenseText.TrimEnd(), "")
    }

    # -------------------------------------------------------------------------
    # 3. Optional FFmpeg LGPL Static Build (only when -IncludeFfmpeg is passed)
    # -------------------------------------------------------------------------
    if ($IncludeFfmpeg) {
        $ffmpegRepo = 'BtbN/FFmpeg-Builds'
        $ffmpegRelease = Get-GitHubRelease -Repo $ffmpegRepo -Version $FfmpegVersion
        $ffmpegTag = [string]$ffmpegRelease.tag_name
        $ffmpegReleaseName = [string]$ffmpegRelease.name
        $ffmpegZipAsset = Get-ReleaseAsset -Release $ffmpegRelease -ExactName 'ffmpeg-master-latest-win64-lgpl.zip' -Optional
        if ($null -eq $ffmpegZipAsset) {
            $ffmpegZipAsset = @($ffmpegRelease.assets | Where-Object { $_.name -match '^ffmpeg-(?!.*-shared).*-win64-lgpl(?:-[0-9.]+)?\.zip$' }) | Select-Object -First 1
        }
        if ($null -eq $ffmpegZipAsset) { throw "No official Windows x64 LGPL static zip asset found in $ffmpegRepo release '$ffmpegTag'." }
        $ffmpegZipName = [string]$ffmpegZipAsset.name
        if ($ffmpegZipName -notmatch 'win64-lgpl' -or $ffmpegZipName -match '-shared' -or $ffmpegZipName -match '-gpl') {
            throw "Refusing non-LGPL-static FFmpeg asset: $ffmpegZipName"
        }
        $ffmpegSumsAsset = Get-ReleaseAsset -Release $ffmpegRelease -ExactName 'checksums.sha256'
        $ffmpegExpectedZipSha = Parse-ChecksumListEntry -ChecksumContent (Get-RemoteUtf8Text -Url $ffmpegSumsAsset.browser_download_url) -FileName $ffmpegZipName
        Assert-AssetDigestMatches -Asset $ffmpegZipAsset -ExpectedSha256 $ffmpegExpectedZipSha -Label $ffmpegZipName

        $ffmpegDestPath = Join-Path $VendorBinDir 'ffmpeg.exe'
        $ffmpegStatePath = Join-Path $CacheDir 'ffmpeg-state.json'
        $ffmpegCachedLicensePath = Join-Path $CacheDir 'ffmpeg-LICENSE.txt'
        $ffmpegLicenseText = $null
        $ffmpegNeedDownload = $true
        if (-not $Force -and (Test-Path -LiteralPath $ffmpegDestPath) -and (Test-Path -LiteralPath $ffmpegStatePath) -and (Test-Path -LiteralPath $ffmpegCachedLicensePath)) {
            try {
                $state = Get-Content -LiteralPath $ffmpegStatePath -Raw -Encoding UTF8 | ConvertFrom-Json
                if ($state.zipSha256 -eq $ffmpegExpectedZipSha -and $state.ffmpegExeSha256 -eq (Get-Sha256Hex -FilePath $ffmpegDestPath)) {
                    $ffmpegLicenseText = Get-Content -LiteralPath $ffmpegCachedLicensePath -Raw -Encoding UTF8
                    if (-not [string]::IsNullOrWhiteSpace($ffmpegLicenseText)) { $ffmpegNeedDownload = $false }
                }
            } catch {}
        }
        if ($ffmpegNeedDownload) {
            $ffmpegZipTmp = Join-Path $TempDir $ffmpegZipName
            Invoke-FileDownload -Url $ffmpegZipAsset.browser_download_url -OutFile $ffmpegZipTmp
            Assert-FileSha256 -FilePath $ffmpegZipTmp -ExpectedSha256 $ffmpegExpectedZipSha -Label "$ffmpegZipName ($ffmpegTag)" | Out-Null
            $ffmpegExeTmp = Join-Path $TempDir 'ffmpeg.exe.tmp'
            $zip = [System.IO.Compression.ZipFile]::OpenRead($ffmpegZipTmp)
            try {
                $ffmpegEntry = @($zip.Entries | Where-Object { $_.FullName -imatch '(^|/)bin/ffmpeg\.exe$' -or $_.Name -ieq 'ffmpeg.exe' }) | Select-Object -First 1
                if ($null -eq $ffmpegEntry) { throw "ffmpeg.exe not found inside $ffmpegZipName" }
                Extract-ZipEntryToFile -Entry $ffmpegEntry -DestinationPath $ffmpegExeTmp
                $licEntry = @($zip.Entries | Where-Object { $_.Name -imatch '^(LICENSE(\.txt)?|COPYING\.LGPL.*)$' }) | Select-Object -First 1
                if ($null -ne $licEntry) { $ffmpegLicenseText = Read-ZipEntryUtf8Text -Entry $licEntry }
            } finally { $zip.Dispose() }
            if ([string]::IsNullOrWhiteSpace($ffmpegLicenseText)) { throw "LGPL license text was not found inside $ffmpegZipName." }
            Move-Item -LiteralPath $ffmpegExeTmp -Destination $ffmpegDestPath -Force
            $ffmpegExtractedSha = Get-Sha256Hex -FilePath $ffmpegDestPath
            [System.IO.File]::WriteAllText($ffmpegCachedLicensePath, $ffmpegLicenseText, (New-Object System.Text.UTF8Encoding($false)))
            [System.IO.File]::WriteAllText($ffmpegStatePath, (@{ repo = $ffmpegRepo; tag = $ffmpegTag; zipAssetName = $ffmpegZipName; zipSha256 = $ffmpegExpectedZipSha; ffmpegExeSha256 = $ffmpegExtractedSha } | ConvertTo-Json), (New-Object System.Text.UTF8Encoding($false)))
        }
        $ffmpegFinalSha = Get-Sha256Hex -FilePath $ffmpegDestPath
        $summaryComponents += @("  FFmpeg (opt) : $ffmpegTag ($ffmpegReleaseName)", "     Asset     : $ffmpegZipName -> ffmpeg.exe only (ExeSHA=$ffmpegFinalSha)", "     License   : GNU Lesser General Public License (LGPL)", "")
        $licenseSections += @($sepMajor, "FFmpeg ($ffmpegZipName) - GNU Lesser General Public License (LGPL)", "Official Release: $($ffmpegRelease.html_url)", $sepMajor, "LGPL Compliance Notice: unmodified out-of-process LGPL ffmpeg.exe binary.", $sepMinor, $ffmpegLicenseText.TrimEnd(), "")
    } else {
        Remove-IfPresent -Path (Join-Path $VendorBinDir 'ffmpeg.exe')
        Write-Host "  [OPTIONAL] ffmpeg.exe omitted (pure -j stream URL extraction + Rust Symphonia/Opus2 decoding)." -ForegroundColor DarkCyan
    }
    foreach ($unwanted in @('ffplay.exe', 'ffprobe.exe')) { Remove-IfPresent -Path (Join-Path $VendorBinDir $unwanted) }

    # -------------------------------------------------------------------------
    # 4. Generate merged THIRD_PARTY_LICENSES.txt
    # -------------------------------------------------------------------------
    $generatedUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.AppendLine($sepMajor)
    [void]$sb.AppendLine('LUMINA AUDIO - THIRD-PARTY RUNTIME BINARIES & LICENSES')
    [void]$sb.AppendLine($sepMajor)
    [void]$sb.AppendLine("Generated (UTC): $generatedUtc")
    [void]$sb.AppendLine("Layout: YtDlpMode=$YtDlpMode | JsRuntime=$JsRuntime | IncludeFfmpeg=$IncludeFfmpeg")
    [void]$sb.AppendLine('')
    foreach ($line in $summaryComponents) { [void]$sb.AppendLine($line) }
    foreach ($line in $licenseSections) { [void]$sb.AppendLine($line) }

    $licensesTmpPath = Join-Path $TempDir 'THIRD_PARTY_LICENSES.txt.tmp'
    $licensesDestPath = Join-Path $VendorBinDir 'THIRD_PARTY_LICENSES.txt'
    [System.IO.File]::WriteAllText($licensesTmpPath, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
    Move-Item -LiteralPath $licensesTmpPath -Destination $licensesDestPath -Force

    Write-Host ""
    Write-Host "=== Staged Windows Runtime Dependencies Ready ===" -ForegroundColor Green
    $totalBytes = 0L
    Get-ChildItem -LiteralPath $VendorBinDir -Recurse -File | Where-Object { $_.Name -notin @('.gitkeep', 'README.md') } | ForEach-Object {
        $totalBytes += $_.Length
    }
    $topItems = Get-ChildItem -LiteralPath $VendorBinDir | Where-Object { $_.Name -notin @('.gitkeep', 'README.md') }
    foreach ($item in $topItems) {
        $bytes = if ($item.PSIsContainer) {
            (Get-ChildItem -LiteralPath $item.FullName -Recurse -File | Measure-Object -Property Length -Sum).Sum
        } else { $item.Length }
        $sizeMb = [math]::Round($bytes / 1MB, 2)
        Write-Host ("  {0,-28} {1,7} MB" -f $item.Name, $sizeMb)
    }
    Write-Host ("  TOTALstaged size:            {0,7} MB" -f ([math]::Round($totalBytes / 1MB, 2))) -ForegroundColor Cyan
    exit 0
} finally {
    if (Test-Path -LiteralPath $TempDir) {
        Remove-Item -LiteralPath $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
