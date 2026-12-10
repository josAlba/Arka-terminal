<#
.SYNOPSIS
    Builds a portable zip package for Arka Terminal on Windows.

.DESCRIPTION
    Stages arka.exe plus README.md and LICENSE into an `arka-terminal` folder,
    compresses it with Compress-Archive and writes a SHA-256 checksum file.

    The result is an unsigned portable zip: no Authenticode signature, no
    installer (.msi/.exe) and no auto-update. Use Inno Setup or similar
    separately if an installer is ever needed; WiX is not required.

    Relative paths for -Binary and -OutDir are resolved from the repository
    root, not from the current directory.

    This file is intentionally ASCII-only so Windows PowerShell 5.1 (which
    reads BOM-less .ps1 files as ANSI) renders it correctly.

.PARAMETER Binary
    Path to the compiled binary. Defaults to target/release/arka.exe.

.PARAMETER OutDir
    Output directory for the zip and checksum. Defaults to dist.

.PARAMETER Version
    Version label used in the zip name. Defaults to ARKA_VERSION, then the
    latest git tag, then 0.0.0. A leading "v" is stripped. The value must look
    like 0.2.0 or 0.2.0-rc.1; anything else aborts the script.

.EXAMPLE
    pwsh -File .\packaging\windows-package.ps1

.EXAMPLE
    pwsh -File .\packaging\windows-package.ps1 -Binary .\target\release\arka.exe -Version v0.2.0
#>
[CmdletBinding()]
param(
    [string]$Binary = 'target/release/arka.exe',
    [string]$OutDir = 'dist',
    [string]$Version = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = Split-Path -Parent $PSScriptRoot
$stageName = 'arka-terminal'
$zipLabel = 'windows-x86_64'

function Write-Step {
    param([string]$Message)
    Write-Host "==> $Message"
}

function Resolve-RepoPath {
    param([string]$Path)
    if ([System.IO.Path]::IsPathRooted($Path)) {
        return $Path
    }
    return (Join-Path $repoRoot $Path)
}

$Binary = Resolve-RepoPath $Binary
$OutDir = Resolve-RepoPath $OutDir

if (-not (Test-Path -LiteralPath $Binary -PathType Leaf)) {
    throw "Binary not found: $Binary`nBuild it first: cargo build --release -p arka-ui"
}

# Version: -Version, ARKA_VERSION, latest git tag, then 0.0.0.
if (-not $Version) {
    $Version = [string]$env:ARKA_VERSION
}
if (-not $Version) {
    $git = Get-Command git -ErrorAction SilentlyContinue
    if ($git) {
        $tag = & git -C $repoRoot describe --tags --abbrev=0 2>$null
        if ($LASTEXITCODE -eq 0 -and $tag) {
            $Version = [string]($tag | Select-Object -First 1)
        }
    }
}
if (-not $Version) {
    $Version = '0.0.0'
}
$Version = $Version.Trim().TrimStart([char[]]@('v', 'V'))
if (-not $Version) {
    $Version = '0.0.0'
}
# Validate before staging anything: an invalid label must fail loudly instead
# of silently producing a differently named zip.
if ($Version -notmatch '^[0-9]+(\.[0-9]+){0,3}([-.][0-9A-Za-z][0-9A-Za-z.-]*)?$') {
    throw "Invalid -Version '$Version': use something like 0.2.0 or 0.2.0-rc.1"
}

$zipName = "arka-terminal-$Version-$zipLabel.zip"
$zipPath = Join-Path $OutDir $zipName
$sumPath = Join-Path $OutDir "SHA256SUMS-$zipLabel.txt"

Write-Step "Packaging $Binary"
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

# Stage under a throwaway parent so the zip contains a single top-level
# `arka-terminal/` folder instead of the whole dist directory.
$stageParent = Join-Path $OutDir '.stage'
$stageDir = Join-Path $stageParent $stageName
if (Test-Path -LiteralPath $stageParent) {
    Remove-Item -LiteralPath $stageParent -Recurse -Force
}
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

try {
    Copy-Item -LiteralPath $Binary -Destination (Join-Path $stageDir 'arka.exe') -Force

    foreach ($doc in @('README.md', 'LICENSE')) {
        $docPath = Join-Path $repoRoot $doc
        if (-not (Test-Path -LiteralPath $docPath -PathType Leaf)) {
            throw "Missing $doc in $repoRoot; the package would be incomplete"
        }
        Copy-Item -LiteralPath $docPath -Destination (Join-Path $stageDir $doc) -Force
    }

    if (Test-Path -LiteralPath $zipPath) {
        Remove-Item -LiteralPath $zipPath -Force
    }
    Write-Step "Compressing to $zipPath"
    Compress-Archive -Path $stageDir -DestinationPath $zipPath -CompressionLevel Optimal

    $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    # Two spaces match sha256sum output so the file can be verified elsewhere.
    Set-Content -LiteralPath $sumPath -Value "$hash  $zipName" -Encoding ASCII
}
finally {
    if (Test-Path -LiteralPath $stageParent) {
        Remove-Item -LiteralPath $stageParent -Recurse -Force
    }
}

$sizeKb = [math]::Round((Get-Item -LiteralPath $zipPath).Length / 1KB, 1)

Write-Host ''
Write-Host "Package:  $zipPath ($sizeKb KiB)"
Write-Host "Checksum: $sumPath"
Write-Host "SHA-256:  $hash"
Write-Host ''
Write-Host 'Contents: arka-terminal\arka.exe, arka-terminal\README.md, arka-terminal\LICENSE'
Write-Host ''
Write-Host 'Notes:'
Write-Host '  - Unsigned: there is no Authenticode signature. SmartScreen may show'
Write-Host '    "Windows protected your PC"; verify the SHA-256 above before running.'
Write-Host '  - Portable zip only: no .msi/.exe installer, Start Menu entry or'
Write-Host '    auto-update. Inno Setup/WiX are not required.'
Write-Host '  - eframe uses wgpu: Windows needs Direct3D 12 or Vulkan drivers.'
Write-Host '  - Data: %APPDATA%\arka\Arka\data (override with ARKA_DATA_DIR).'
Write-Host '  - Extract with Expand-Archive or Explorer, then run arka.exe.'
