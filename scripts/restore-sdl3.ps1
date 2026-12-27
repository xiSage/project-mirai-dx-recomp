# sdl3-sys copies SDL3.dll into the Cargo profile directory (target\release) when its build
# script runs. Tools that prune the Cargo target directory (for example Swatinem/rust-cache in
# CI) delete files at the profile root but keep sdl3-sys's OUT_DIR, so Cargo considers the
# build fresh and never copies the DLL again. The host executable and its test binary then
# fail to start with STATUS_DLL_NOT_FOUND. Copy the DLL back from the cached build output
# when it is missing.
#
#   pwsh scripts/restore-sdl3.ps1
[CmdletBinding()]
param(
    [string]$TargetDir = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target/release')
)

$ErrorActionPreference = 'Stop'

$destination = Join-Path $TargetDir 'SDL3.dll'
if (Test-Path -LiteralPath $destination -PathType Leaf) { return }

$buildDir = Join-Path $TargetDir 'build/sdl3-sys'
if (-not (Test-Path -LiteralPath $buildDir -PathType Container)) { return }

$source = Get-ChildItem -LiteralPath $buildDir -Recurse -Filter 'SDL3.dll' -File |
    Where-Object { $_.FullName -match '[\\/]out[\\/]bin[\\/]SDL3\.dll\z' } |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1
if (-not $source) { return }

Copy-Item -LiteralPath $source.FullName -Destination $destination
if (-not (Test-Path -LiteralPath $destination -PathType Leaf)) {
    throw "Failed to restore $destination from $($source.FullName)"
}
if ((Get-FileHash -LiteralPath $source.FullName).Hash -ne (Get-FileHash -LiteralPath $destination).Hash) {
    throw "Restored $destination does not match $($source.FullName)"
}
