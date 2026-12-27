# Assemble a local Windows smoke-test directory. This does not publish a release.
[CmdletBinding()]
param([switch]$PassThru)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
pwsh -NoProfile -File (Join-Path $PSScriptRoot 'check-build.ps1') -HostOnly | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'Rebuild the host before staging.' }
& (Join-Path $PSScriptRoot 'restore-sdl3.ps1')
$files = Import-PowerShellDataFile (Join-Path $PSScriptRoot 'package-files.psd1')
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
pwsh -NoProfile -File "$PSScriptRoot/prepare-toolchain.ps1" | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'Toolchain preparation failed.' }
# Only ship the x64 C compiler, linker, headers, libraries and their notices.
# Exclude unrelated utilities, interpreters, debuggers and cross targets.
$parts = @('LICENSE.TXT', 'include', 'lib/clang', 'x86_64-w64-mingw32/lib', 'x86_64-w64-mingw32/share',
    'bin/x86_64-w64-windows-gnu.cfg', 'bin/mingw32-common.cfg',
    'bin/clang.exe', 'bin/clang-23.exe', 'bin/ld.lld.exe', 'bin/libLLVM-23.dll',
    'bin/libclang-cpp.dll', 'bin/libc++.dll', 'bin/libunwind.dll')
foreach ($part in $parts) {
    $dest = Join-Path $stage "tools/toolchain/$part"
    [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest))
    Copy-Item -LiteralPath "$root/.build/toolchain/$part" -Destination $dest -Recurse
    if (!(Test-Path -LiteralPath $dest)) { throw "Missing $part" }
}
if ($PassThru) { return $stage }
Write-Host "Local test only: $stage"
Write-Host 'Use package.ps1 for dependency notices and archive validation.'
