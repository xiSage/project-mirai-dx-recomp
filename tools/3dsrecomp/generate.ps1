# Generates the recompiled library for one title into .build/recomp/<title id>/.
#
#   pwsh tools/3dsrecomp/generate.ps1                       # the JP release, default paths
#   pwsh tools/3dsrecomp/generate.ps1 -Rom <path.cci>
#   pwsh tools/3dsrecomp/generate.ps1 -Extra --verify       # anything else the tool takes
#
# Run pin.ps1 explicitly before first use. Keep generated artifacts local.
[CmdletBinding()]
param(
    [string]$Rom = '',
    [string]$Out = '',
    [string[]]$Extra = @()
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$titleId = '000400000014A800'

if (-not $Rom) {
    $Rom = Join-Path $root 'rom\mirai.cci'
}
if (-not $Out) {
    $Out = Join-Path $root ".build\recomp\$titleId"
}

if (-not (Test-Path -LiteralPath $Rom -PathType Leaf)) {
    throw "no ROM at $Rom; pass -Rom <path.cci>"
}

$tool = Join-Path $root '.build\tools\3dsrecomp\target\release\3dsrecomp.exe'
if (-not (Test-Path $tool)) {
    throw 'Missing frontend. Run pwsh tools/3dsrecomp/pin.ps1 first.'
}

[void](New-Item -ItemType Directory -Force -Path $Out)

Write-Host "generating $titleId into $Out"
& $tool build $Rom $Out @Extra
if ($LASTEXITCODE -ne 0) {
    throw "3dsrecomp build exited $LASTEXITCODE"
}

$library = Join-Path $Out "$titleId.dll"
if (-not (Test-Path $library)) {
    throw "the build reported success but $library is missing"
}
$size = (Get-Item $library).Length
Write-Host ("library: {0} ({1:N0} bytes)" -f $library, $size)
Write-Host "Run the host with --rom and --lib pointing to your local files."
