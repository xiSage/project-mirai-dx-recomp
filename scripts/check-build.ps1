# Reports build artefacts that are behind their sources. Exit code 1 means "rebuild
# before running"; 0 means both stamps match the current tree.
#
#   pwsh scripts/check-build.ps1            # check both
#   pwsh scripts/check-build.ps1 -HostOnly  # only the host (the library needs the ROM)
#
# The stamps are written by scripts/build.ps1 and cover the content of the sources each
# artefact is built from. A library built from the same sources but with a different
# overrides/ tree is stale, and vice versa.
#
# A tree whose artefact predates the stamps has no stamp to compare against. It falls back
# to the artefact's mtime and reports "uncalibrated" instead of "never built", so the
# message names the thing to do (one build records a stamp) rather than a permanent alarm.
[CmdletBinding()]
param(
    [switch]$HostOnly
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$titleId = '000400000014A800'

function Get-ContentHash([string[]]$files) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        foreach ($file in $files) {
            $bytes = [System.IO.File]::ReadAllBytes($file)
            [void]$sha.TransformBlock($bytes, 0, $bytes.Length, $null, 0)
        }
        [void]$sha.TransformFinalBlock([byte[]]::new(0), 0, 0)
        return ([BitConverter]::ToString($sha.Hash) -replace '-', '').ToLowerInvariant()
    }
    finally {
        $sha.Dispose()
    }
}

function Get-FilesUnder([string]$relativeDirectory, [string[]]$matchNamesAndExtensions) {
    $directory = Join-Path $root $relativeDirectory
    if (-not (Test-Path $directory)) { return @() }
    # `Get-ChildItem 'dir\**\*.rs'` is not recursive in PowerShell's wildcard engine; it
    # is one directory segment, so walk the tree and filter instead.
    return @(Get-ChildItem -Path $directory -Recurse -File |
        Where-Object {
            $self = $_
            $matchNamesAndExtensions -contains '*' -or
            $matchNamesAndExtensions -contains $self.Name -or
            $matchNamesAndExtensions -contains $self.Extension
        } |
        ForEach-Object { $_.FullName })
}

function Get-SourceFiles([string]$kind) {
    $files = if ($kind -eq 'host') {
        # the host links the vendored runtime and the ABI crate, so their sources count too
        @(Get-FilesUnder 'crates' @('.rs', '.toml')) +
        @((Join-Path $root 'assets\brand\icon.ico')) +
        @(Get-FilesUnder 'vendor\zakuro' @('.rs', 'Cargo.toml', 'Cargo.lock')) +
        @(Get-FilesUnder 'vendor\recomp-abi' @('.rs', 'Cargo.toml')) +
        @((Join-Path $root 'Cargo.toml'), (Join-Path $root 'Cargo.lock'))
    }
    else {
        @(Get-FilesUnder 'overrides' @('*')) +
        @(Get-FilesUnder 'tools\3dsrecomp' @('.ps1', '.patch', '.rs', 'Cargo.toml'))
    }
    return @($files | Sort-Object -Unique)
}

function Get-SourceStamp([string]$kind) {
    $files = Get-SourceFiles $kind
    if ($files.Count -eq 0) { throw "no source files matched for $kind; the stamp would be meaningless" }
    return Get-ContentHash $files
}

function Get-DefaultArtifact([string]$kind) {
    if ($kind -eq 'library') { return Join-Path $root ".build\recomp\$titleId\$titleId.dll" }
    return Join-Path $root 'target\release\mirai-host.exe'
}

$stampPath = Join-Path $root '.build\stamps.json'
if (-not (Test-Path $stampPath)) {
    Write-Host 'no .build/stamps.json; nothing recorded, treating every artefact as stale'
    Write-Host 'build with: pwsh scripts/build.ps1' -ForegroundColor Yellow
    exit 1
}

$stamps = @{}
$data = Get-Content $stampPath -Raw | ConvertFrom-Json
foreach ($property in $data.PSObject.Properties) { $stamps[$property.Name] = $property.Value }

$stale = 0
$staleKinds = @()
function Test-Artefact([string]$name, [string]$kind) {
    $script:stale++
    $script:staleKinds += $kind
    $entry = $stamps[$name]
    if ($null -eq $entry) {
        $artifactPath = Get-DefaultArtifact $kind
        if (-not (Test-Path -LiteralPath $artifactPath)) {
            Write-Host ("{0,-8} never built" -f $name) -ForegroundColor Yellow
            return
        }
        $sources = Get-SourceFiles $kind
        $newest = ($sources | ForEach-Object { (Get-Item -LiteralPath $_).LastWriteTimeUtc } |
            Measure-Object -Maximum).Maximum
        $built = (Get-Item -LiteralPath $artifactPath).LastWriteTimeUtc
        if ($newest -gt $built) {
            Write-Host ("{0,-8} uncalibrated: no stamp, and its sources are newer than {1}" -f $name, $artifactPath) -ForegroundColor Yellow
            return
        }
        $script:stale--
        $script:staleKinds = @($script:staleKinds | Where-Object { $_ -ne $kind })
        Write-Host ("{0,-8} uncalibrated: no stamp, sources older than the artefact; pwsh scripts/build.ps1{1} records one" -f $name,
            $(if ($kind -eq 'library') { ' -Dll' } else { '' })) -ForegroundColor Yellow
        return
    }
    $artifactPath = Join-Path $root $entry.artifact
    if (-not (Test-Path $artifactPath)) {
        Write-Host ("{0,-8} missing: {1}" -f $name, $entry.artifact) -ForegroundColor Yellow
        return
    }
    $current = Get-SourceStamp $kind
    if ($entry.stamp -ne $current) {
        Write-Host ("{0,-8} stale: built from different sources than the tree" -f $name) -ForegroundColor Yellow
        return
    }
    $script:stale--
    $script:staleKinds = @($script:staleKinds | Where-Object { $_ -ne $kind })
    Write-Host ("{0,-8} fresh ({1})" -f $name, $entry.stamp.Substring(0, 12))
}

Test-Artefact 'host' 'host'
if (-not $HostOnly) { Test-Artefact 'library' 'library' }

if ($stale -gt 0) {
    Write-Host ''
    Write-Host ('{0} artefact(s) need rebuilding; run: pwsh scripts/build.ps1{1}' -f $stale,
        $(if ($staleKinds -contains 'library') { ' -Dll' } else { '' })) -ForegroundColor Yellow
    exit 1
}
