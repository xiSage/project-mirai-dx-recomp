# Fetches and verifies the pinned LLVM-MinGW (UCRT, Windows x64) archive and extracts it
# so that bin\clang.exe is available. Nothing is installed system-wide or added to PATH.
#
#   pwsh scripts/prepare-toolchain.ps1
#   pwsh scripts/prepare-toolchain.ps1 -Destination dist/stage/tools/toolchain
#   pwsh scripts/prepare-toolchain.ps1 -VerifyOnly
#
# The archive is cached under .build/downloads and checked against the pinned SHA-256 on
# every use. An existing destination is never modified: it either matches the archive
# exactly or the script fails. -VerifyOnly checks an existing destination and exits.
[CmdletBinding()]
param(
    [string]$Destination = '',
    [string]$ArchivePath = '',
    [switch]$VerifyOnly
)

$ErrorActionPreference = 'Stop'

$Version = '20261215'
$ArchiveName = "llvm-mingw-$Version-ucrt-x86_64.zip"
$ArchiveUrl = "https://github.com/mstorsjo/llvm-mingw/releases/download/$Version/$ArchiveName"
$ArchiveSha256 = '3a8a99a53ba23f48e8f9c41214e3170a97aeb1b0b7d9dd2eb4e2c514669a2797'
$ArchiveSize = 190743735
$ZipPrefix = "llvm-mingw-$Version-ucrt-x86_64/"

$root = Split-Path -Parent $PSScriptRoot
$cachePath = Join-Path $root ".build\downloads\$ArchiveName"
if (-not $Destination) { $Destination = Join-Path $root '.build\toolchain' }
$Destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
if ($ArchivePath) {
    $ArchivePath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ArchivePath)
}
Add-Type -AssemblyName System.IO.Compression.FileSystem

function Get-Sha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Assert-Archive([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "archive not found: $Path" }
    $size = (Get-Item -LiteralPath $Path).Length
    if ($size -ne $ArchiveSize) { throw "unexpected size for $Path`: $size bytes, pinned $ArchiveSize" }
    $hash = Get-Sha256 $Path
    if ($hash -ne $ArchiveSha256) { throw "SHA-256 mismatch for $Path`: expected $ArchiveSha256, got $hash" }
}

function Get-VerifiedArchive {
    if ($ArchivePath) {
        Assert-Archive $ArchivePath
        return $ArchivePath
    }
    if (Test-Path -LiteralPath $cachePath -PathType Leaf) {
        try {
            Assert-Archive $cachePath
            return $cachePath
        }
        catch {
            if ($VerifyOnly) { throw "cached archive failed verification: $($_.Exception.Message)" }
            Write-Host "cached archive failed verification ($($_.Exception.Message)); downloading again"
        }
    }
    if ($VerifyOnly) { throw "no verified archive at $cachePath; run without -VerifyOnly first" }
    [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $cachePath))
    $partial = "$cachePath.partial"
    Write-Host "downloading $ArchiveUrl"
    try {
        & curl.exe -sS -L --fail --retry 3 -o $partial $ArchiveUrl
        if ($LASTEXITCODE -ne 0) { throw "download failed (curl exited $LASTEXITCODE)" }
        Assert-Archive $partial
        Move-Item -LiteralPath $partial -Destination $cachePath -Force
    }
    finally {
        if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial -Force }
    }
    Assert-Archive $cachePath
    return $cachePath
}

function Get-ZipEntries([System.IO.Compression.ZipArchive]$Zip) {
    $files = @{}
    $dirs = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $Zip.Entries) {
        if (-not $entry.FullName.StartsWith($ZipPrefix, [System.StringComparison]::Ordinal)) {
            throw "archive entry is outside $ZipPrefix`: $($entry.FullName)"
        }
        $relative = $entry.FullName.Substring($ZipPrefix.Length).TrimEnd('/')
        if (-not $relative) { continue }
        foreach ($segment in $relative.Split('/')) {
            if (-not $segment -or $segment -eq '.' -or $segment -eq '..' -or $segment.Contains(':')) {
                throw "unsafe archive entry: $($entry.FullName)"
            }
        }
        $relative = $relative.Replace('/', '\')
        if ($entry.FullName.EndsWith('/')) { [void]$dirs.Add($relative) } else { $files[$relative] = $entry }
        $cut = $relative.LastIndexOf('\')
        while ($cut -gt 0) {
            [void]$dirs.Add($relative.Substring(0, $cut))
            $cut = $relative.LastIndexOf('\', $cut - 1)
        }
    }
    return [pscustomobject]@{ Files = $files; Dirs = $dirs }
}

function Assert-MatchesArchive([string]$Archive, [string]$Directory) {
    if (-not (Test-Path -LiteralPath $Directory -PathType Container)) { throw "not a directory: $Directory" }
    $rootFull = (Get-Item -LiteralPath $Directory).FullName.TrimEnd('\')
    $zip = [System.IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        $expected = Get-ZipEntries $zip
        foreach ($item in Get-ChildItem -LiteralPath $rootFull -Recurse -Force) {
            $relative = [System.IO.Path]::GetRelativePath($rootFull, $item.FullName)
            if ($item.PSIsContainer) {
                if (-not $expected.Dirs.Contains($relative)) { throw "extra directory in $rootFull`: $relative" }
            }
            elseif (-not $expected.Files.ContainsKey($relative)) { throw "extra file in $rootFull`: $relative" }
        }
        foreach ($relative in $expected.Files.Keys) {
            $local = Join-Path $rootFull $relative
            if (-not (Test-Path -LiteralPath $local -PathType Leaf)) { throw "missing file in $rootFull`: $relative" }
            $stream = $expected.Files[$relative].Open()
            try { $expectedHash = [Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData($stream)) }
            finally { $stream.Dispose() }
            $localStream = [System.IO.File]::OpenRead($local)
            try { $actualHash = [Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData($localStream)) }
            finally { $localStream.Dispose() }
            if ($actualHash -ine $expectedHash) { throw "content mismatch for $relative" }
        }
    }
    finally { $zip.Dispose() }
}

function Expand-PinnedZip([string]$Archive, [string]$Staging) {
    [void](New-Item -ItemType Directory -Path $Staging)
    $rootFull = [System.IO.Path]::GetFullPath($Staging).TrimEnd('\')
    $zip = [System.IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        $entries = Get-ZipEntries $zip
        foreach ($relative in $entries.Files.Keys) {
            $target = [System.IO.Path]::GetFullPath((Join-Path $rootFull $relative))
            if (-not $target.StartsWith($rootFull + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
                throw "archive entry escapes the staging directory: $relative"
            }
            $cut = $relative.LastIndexOf('\')
            if ($cut -gt 0) { [void](New-Item -ItemType Directory -Force -Path (Join-Path $rootFull $relative.Substring(0, $cut))) }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entries.Files[$relative], $target, $false)
        }
        foreach ($relative in $entries.Dirs) {
            [void](New-Item -ItemType Directory -Force -Path (Join-Path $rootFull $relative))
        }
    }
    finally { $zip.Dispose() }
}

$archive = Get-VerifiedArchive

if ($VerifyOnly -or (Test-Path -LiteralPath $Destination)) {
    Assert-MatchesArchive $archive $Destination
    Write-Host "toolchain matches the pinned archive: $Destination"
    return
}

$parent = Split-Path -Parent $Destination
if (-not $parent) { throw "destination has no parent directory: $Destination" }
[void](New-Item -ItemType Directory -Force -Path $parent)
$staging = Join-Path $parent ('.' + (Split-Path -Leaf $Destination) + '.staging-' + [guid]::NewGuid().ToString('N'))
try {
    Expand-PinnedZip $archive $staging
    if (-not (Test-Path -LiteralPath (Join-Path $staging 'bin\clang.exe') -PathType Leaf)) {
        throw "clang.exe is missing after extracting $archive"
    }
    Assert-MatchesArchive $archive $staging
    Move-Item -LiteralPath $staging -Destination $Destination
    if (-not (Test-Path -LiteralPath (Join-Path $Destination 'bin\clang.exe') -PathType Leaf)) {
        throw "clang.exe is missing after moving into $Destination"
    }
    Write-Host "extracted $ArchiveName to $Destination"
}
finally {
    if (Test-Path -LiteralPath $staging) {
        $resolved = (Resolve-Path -LiteralPath $staging).Path
        if (-not $resolved.StartsWith($parent + '\.', [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "refusing to remove unexpected path $resolved"
        }
        Write-Host "removing incomplete staging directory $resolved"
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
Write-Host "clang: $(Join-Path $Destination 'bin\clang.exe')"
