# Fetches the pinned 3dsrecomp checkout into .build/tools and builds it.
#
#   pwsh tools/3dsrecomp/pin.ps1                # fetch + apply patches + build
#   pwsh tools/3dsrecomp/pin.ps1 -Rebuild       # throw the checkout away and fetch again
#
# Nothing here touches the game files: this is the frontend that turns a ROM into the
# DLL the host loads.
[CmdletBinding()]
param(
    [string]$Pin = '4b6de5d884b0d8bc337e16c07b84a0824e55a0e1',
    [string]$Repo = 'https://github.com/fearkov/3dsrecomp.git',
    [switch]$Rebuild,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$checkout = Join-Path $root '.build\tools\3dsrecomp'
$exe = Join-Path $checkout 'target\release\3dsrecomp.exe'

function Invoke-Git {
    param([string[]]$Arguments, [string]$What)
    & git @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed (git $($Arguments -join ' ') exited $LASTEXITCODE)"
    }
}

if ($Rebuild -and (Test-Path $checkout)) {
    Write-Host "removing $checkout"
    Remove-Item -Recurse -Force $checkout
}

if (-not (Test-Path $checkout)) {
    [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $checkout))
    Write-Host "cloning $Repo"
    Invoke-Git -Arguments @('clone', '--quiet', $Repo, $checkout) -What 'clone'
}

$head = (& git -C $checkout rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0) {
    throw "could not read the revision of $checkout"
}
if ($head -ne $Pin) {
    Write-Host "checking out $Pin (was $head)"
    Invoke-Git -Arguments @('-C', $checkout, 'fetch', '--quiet', 'origin', $Pin) -What 'fetch'
    Invoke-Git -Arguments @('-C', $checkout, 'checkout', '--quiet', '--detach', $Pin) -What 'checkout'
}

Get-ChildItem (Join-Path $PSScriptRoot 'patches') -Filter *.patch | Sort-Object Name | ForEach-Object {
    & git -C $checkout apply --check $_.FullName
    if ($LASTEXITCODE -eq 0) {
        Invoke-Git -Arguments @('-C', $checkout, 'apply', $_.FullName) -What "apply $($_.Name)"
        Write-Host "applied $($_.Name)"
    }
    else {
        & git -C $checkout apply --reverse --check $_.FullName
        if ($LASTEXITCODE -eq 0) {
            Write-Host "skipped $($_.Name): already applied"
        }
        else {
            throw "$($_.Name) applies neither forward nor in reverse: the checkout diverged from the pin"
        }
    }
}

if ($SkipBuild) {
    Write-Host "checkout at $checkout (build skipped)"
    return
}

Write-Host "building the frontend"
& cargo build --manifest-path (Join-Path $checkout 'Cargo.toml') --release
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed in $checkout"
}
if (-not (Test-Path $exe)) {
    throw "the build reported success but $exe is missing"
}
Write-Host "3dsrecomp: $exe"
