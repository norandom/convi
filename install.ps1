<#
.SYNOPSIS
  Installs the convi WebM converter on Windows from GitHub Releases.

.DESCRIPTION
  You are not supposed to build convi; use the published builds:

    irm https://raw.githubusercontent.com/norandom/convi/master/install.ps1 | iex
    irm https://raw.githubusercontent.com/norandom/convi/master/install.ps1 -OutFile install.ps1; .\install.ps1 -Version v0.1.0

  Installs the latest release into %LOCALAPPDATA%\convi\bin, adds that folder
  to the user PATH, and verifies the download against the release's
  SHA256SUMS file.

  Options: -Version <tag>, -Dir <path>, -NoPath
  Environment: CONVI_VERSION, CONVI_INSTALL_DIR, GITHUB_TOKEN (private repos)

  The argument parsing is manual so the script also works when piped into
  Invoke-Expression, where a param() block would not bind.
#>

$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Repo = 'norandom/convi'
$Api = "https://api.github.com/repos/$Repo"
$Base = if ($env:CONVI_BASE_URL) { $env:CONVI_BASE_URL } else { "https://github.com/$Repo" }
$Token = if ($env:GITHUB_TOKEN) { $env:GITHUB_TOKEN } elseif ($env:GH_TOKEN) { $env:GH_TOKEN } else { $null }

$Version = $env:CONVI_VERSION
$InstallDir = $env:CONVI_INSTALL_DIR
$NoPath = $false

$Help = @'
Install the convi WebM converter from GitHub Releases.

Usage: install.ps1 [options]

Options:
  -Version <tag>   release to install, e.g. -Version v0.1.0 (default: latest)
  -Dir <path>      install directory (default: %LOCALAPPDATA%\convi\bin)
  -NoPath          do not add the install directory to the user PATH
  -Help            show this help

Environment:
  CONVI_VERSION, CONVI_INSTALL_DIR, GITHUB_TOKEN
'@

for ($i = 0; $i -lt $args.Count; $i++) {
    $a = [string]$args[$i]
    if ($a -match '^(--version|-version|-v)$') {
        $i++
        if ($i -ge $args.Count) { throw 'convi: -Version needs a value' }
        $Version = [string]$args[$i]
    }
    elseif ($a -match '^--version=(.+)$') { $Version = $Matches[1] }
    elseif ($a -match '^(--dir|-dir)$') {
        $i++
        if ($i -ge $args.Count) { throw 'convi: -Dir needs a value' }
        $InstallDir = [string]$args[$i]
    }
    elseif ($a -match '^--dir=(.+)$') { $InstallDir = $Matches[1] }
    elseif ($a -match '^(--no-path|-nopath|--nopath)$') { $NoPath = $true }
    elseif ($a -match '^(--help|-h|-help|/\?)$') { Write-Host $Help; exit 0 }
    else { throw "convi: unknown argument: $a (try -Help)" }
}

if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'convi: 32-bit Windows is not supported (only x86_64 is published)'
}
$arch = $env:PROCESSOR_ARCHITECTURE
if ($arch -ne 'AMD64') {
    throw "convi: unsupported architecture: $arch (only the x86_64 build is published; on ARM64 use the x64 binary)"
}

$target = 'x86_64-pc-windows-gnu'
$asset = "convi-$target.exe"

if ($Version) {
    $releaseUrl = "$Base/releases/download/$Version"
    $ref = $Version
}
else {
    $releaseUrl = "$Base/releases/latest/download"
    $ref = 'latest'
}

function Save-Url {
    param([string]$Url, [string]$Dest, [hashtable]$Headers = @{})
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $Dest -Headers $Headers
}

$tmpDir = Join-Path $env:TEMP ('convi-install-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
$tmpExe = Join-Path $tmpDir $asset

try {
    Write-Host "convi: downloading $asset ($ref)"
    try {
        Save-Url -Url "$releaseUrl/$asset" -Dest $tmpExe
    }
    catch {
        if (-not $Token) {
            throw "convi: cannot download $releaseUrl/$asset`n       No release with that asset exists yet, or the repository is private - set GITHUB_TOKEN for a private repo."
        }
        # Private repository: the release web URLs need a browser session, so
        # go through the API, which accepts a token.
        $headers = @{
            'Accept'               = 'application/vnd.github+json'
            'X-GitHub-Api-Version' = '2022-11-28'
            'Authorization'        = "Bearer $Token"
        }
        $jsonUrl = if ($ref -eq 'latest') { "$Api/releases/latest" } else { "$Api/releases/tags/$ref" }
        $release = Invoke-RestMethod -Uri $jsonUrl -Headers $headers
        $assetInfo = $release.assets | Where-Object { $_.name -eq $asset } | Select-Object -First 1
        if (-not $assetInfo) { throw "convi: release $($release.tag_name) has no asset named $asset" }
        Save-Url -Url $assetInfo.url -Dest $tmpExe -Headers @{
            'Accept'        = 'application/octet-stream'
            'Authorization' = "Bearer $Token"
        }
    }

    $expected = $null
    try {
        $sumsFile = Join-Path $tmpDir 'SHA256SUMS'
        Save-Url -Url "$releaseUrl/SHA256SUMS" -Dest $sumsFile
        foreach ($line in Get-Content -Path $sumsFile) {
            $parts = $line -split '\s+', 2
            if ($parts.Count -eq 2) {
                $name = $parts[1].Trim().TrimStart('*')
                if ($name -eq $asset) {
                    $expected = $parts[0].Trim().ToLower()
                    break
                }
            }
        }
        if (-not $expected) { Write-Warning "SHA256SUMS has no entry for $asset; skipping verification" }
    }
    catch {
        Write-Warning 'this release publishes no SHA256SUMS; skipping checksum verification'
    }

    if ($expected) {
        $actual = (Get-FileHash -Path $tmpExe -Algorithm SHA256).Hash.ToLower()
        if ($actual -ne $expected) {
            throw "convi: checksum mismatch for $asset`n       expected $expected`n       got      $actual"
        }
        Write-Host 'convi: checksum verified'
    }

    if (-not $InstallDir) { $InstallDir = Join-Path $env:LOCALAPPDATA 'convi\bin' }
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    $dest = Join-Path $InstallDir 'convi.exe'
    Move-Item -Force -Path $tmpExe -Destination $dest

    $installed = & $dest --version
    if ($LASTEXITCODE -ne 0) {
        throw "convi: installed $dest but it does not run (corrupted download?)"
    }
    Write-Host "convi: installed $installed to $dest"

    if (-not $NoPath) {
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $entries = @()
        if ($userPath) { $entries = @($userPath -split ';' | Where-Object { $_ }) }
        if ($entries -notcontains $InstallDir) {
            [Environment]::SetEnvironmentVariable('Path', (@($entries) + $InstallDir) -join ';', 'User')
            $env:Path = "$env:Path;$InstallDir"
            Write-Host "convi: added $InstallDir to your user PATH (open a new terminal to use it)"
        }
    }

    Write-Host ''
    Write-Host 'Convert with:  convi input.webm output.mp3   (or output.mp4)'
}
finally {
    Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
}
