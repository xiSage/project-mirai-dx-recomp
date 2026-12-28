# Builds the host and, with -Dll, the recompiled library, then records a freshness stamp
# for each artefact in .build/stamps.json.
#
#   pwsh scripts/build.ps1                 # host only (about ten seconds)
#   pwsh scripts/build.ps1 -Dll            # host + the title library (about six minutes; ROM at rom/mirai.cci)
#   pwsh scripts/build.ps1 -Dll -Rom "path\to\dump.cci"    # use a ROM outside rom/
#   pwsh scripts/build.ps1 -Dll -SkipHost  # library only
#
# Before the first -Dll build, run: pwsh tools/3dsrecomp/pin.ps1
#
# The title library embeds the overrides, so a change under `overrides/` needs -Dll; a
# change under `crates/` needs only the host build. scripts/check-build.ps1 reports the
# artefacts that are behind their sources.
[CmdletBinding()]
param(
    [switch]$Dll,
    [switch]$SkipHost,
    [string]$Rom = ''
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$titleId = '000400000014A800'
$library = Join-Path $root ".build\recomp\$titleId\$titleId.dll"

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
    # Walk the directory; `Get-ChildItem 'dir\**\*.rs'` does not mean "recursive" to
    # PowerShell's wildcard engine, it means "one directory whose name is any name".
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

# The stamp is the content of the sources the artefact is built from, nothing else. A commit
# or an edit to an unrelated file does not make a fresh artefact stale; editing one of its
# sources does.
function Get-SourceStamp([string]$kind) {
    $files = Get-SourceFiles $kind
    if ($files.Count -eq 0) { throw "no source files matched for $kind; the stamp would be meaningless" }
    return Get-ContentHash $files
}

function Read-Stamps {
    $path = Join-Path $root '.build\stamps.json'
    if (-not (Test-Path $path)) { return @{} }
    $data = Get-Content $path -Raw | ConvertFrom-Json
    $result = @{}
    foreach ($property in $data.PSObject.Properties) { $result[$property.Name] = $property.Value }
    return $result
}

function Write-Stamps($stamps) {
    $path = Join-Path $root '.build\stamps.json'
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path) | Out-Null
    $stamps | ConvertTo-Json -Depth 5 | Set-Content -Path $path -Encoding utf8
}

$stamps = Read-Stamps

if (-not $SkipHost) {
    Write-Host 'building the host'
    & cargo build --release -p mirai-host
    if ($LASTEXITCODE -ne 0) { throw "cargo build exited $LASTEXITCODE" }
    & (Join-Path $PSScriptRoot 'restore-sdl3.ps1')
    $stamps['host'] = @{
        artifact = 'target\release\mirai-host.exe'
        stamp    = Get-SourceStamp 'host'
        builtAt  = (Get-Date).ToString('o')
    }
    Write-Stamps $stamps
}

if ($Dll) {
    $frontend = Join-Path $root '.build\tools\3dsrecomp\target\release\3dsrecomp.exe'
    if (-not (Test-Path -LiteralPath $frontend)) {
        throw "no 3dsrecomp frontend at $frontend; run 'pwsh tools/3dsrecomp/pin.ps1' first"
    }
    if (-not $Rom) { $Rom = Join-Path $root 'rom\mirai.cci' }
    if (-not (Test-Path -LiteralPath $Rom)) {
        throw "no ROM at $Rom; put your decrypted dump at rom\mirai.cci or pass -Rom <path>"
    }
    Write-Host 'building the title library (about six minutes)'
    # -Extra takes an array; a bare `--overrides,overrides` becomes one literal argument.
    & (Join-Path $root 'tools\3dsrecomp\generate.ps1') -Rom $Rom -Extra @('--overrides', 'overrides')
    if (-not (Test-Path -LiteralPath $library)) { throw "generate.ps1 finished but $library is missing" }
    $stamps['library'] = @{
        artifact = ".build\recomp\$titleId\$titleId.dll"
        stamp    = Get-SourceStamp 'library'
        builtAt  = (Get-Date).ToString('o')
    }
    Write-Stamps $stamps
    Write-Host ("library: {0} ({1:N0} bytes)" -f $library, (Get-Item $library).Length)
}

foreach ($name in @('host', 'library')) {
    if ($stamps.ContainsKey($name)) {
        $entry = $stamps[$name]
        Write-Host ("stamp {0}: {1} built {2}" -f $name, $entry.stamp.Substring(0, 12), $entry.builtAt)
    }
}
