# Assemble a local Windows smoke-test directory. This does not publish a release.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
& (Join-Path $PSScriptRoot 'check-build.ps1') -HostOnly
if ($LASTEXITCODE -ne 0) { throw 'Rebuild the host before staging.' }
$files = [ordered]@{
    'mirai-host.exe' = 'target/release/mirai-host.exe'
    'SDL3.dll' = 'target/release/SDL3.dll'
    'tools/3dsrecomp.exe' = '.build/tools/3dsrecomp/target/release/3dsrecomp.exe'
    'overrides/hooks.c' = 'overrides/hooks.c'
    'LICENSE' = 'LICENSE'
    'THIRD_PARTY_NOTICES.md' = 'THIRD_PARTY_NOTICES.md'
    'THIRD_PARTY_NOTICES.zh-CN.md' = 'THIRD_PARTY_NOTICES.zh-CN.md'
    'docs/user.md' = 'docs/user.md'
    'docs/user.zh-CN.md' = 'docs/user.zh-CN.md'
    'README.md' = 'README.md'
    'README.zh-CN.md' = 'README.zh-CN.md'
    'CONTRIBUTING.md' = 'CONTRIBUTING.md'
    'CONTRIBUTING.zh-CN.md' = 'CONTRIBUTING.zh-CN.md'
    'vendor/zakuro/LICENSE.zakuro' = 'vendor/zakuro/LICENSE.zakuro'
}
foreach ($relative in $files.Values) {
    if (-not (Test-Path -LiteralPath (Join-Path $root $relative) -PathType Leaf)) {
        throw "Missing $relative. Build the host and run tools/3dsrecomp/pin.ps1 first."
    }
}
$stage = Join-Path $root ('dist/preview-' + [guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Path $stage)
foreach ($entry in $files.GetEnumerator()) {
    $src = Join-Path $root $entry.Value
    $dest = Join-Path $stage $entry.Key
    [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest))
    Copy-Item -LiteralPath $src -Destination $dest
    if (-not (Test-Path -LiteralPath $dest -PathType Leaf) -or (Get-FileHash -LiteralPath $src).Hash -ne (Get-FileHash -LiteralPath $dest).Hash) {
        throw "Failed to verify $dest"
    }
}
Write-Host "Local test only: $stage"
Write-Host 'Requires a compatible C compiler. Review all binary dependency licenses before redistribution.'
