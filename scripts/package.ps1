# Build a candidate from approved inputs only. Never archive a development tree.
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidatePattern('\Av[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)*)?\z')]
    [string]$Version
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$output = Join-Path $root 'dist/release'
if ((Test-Path -LiteralPath $output) -and (Get-ChildItem -LiteralPath $output -Force)) {
    throw "Move the previous artifacts out of $output before packaging."
}
$name = "project-mirai-dx-recomp-$Version-windows-x64.zip"
$stage = & "$PSScriptRoot/stage-preview.ps1" -PassThru
if ($stage -isnot [string] -or !(Test-Path -LiteralPath "$stage/tools/toolchain/bin/clang.exe")) {
    throw 'Failed to stage the portable toolchain.'
}
pwsh -NoProfile -File "$PSScriptRoot/collect-licenses.ps1" -Destination "$stage/licenses"
if ($LASTEXITCODE -ne 0) { throw 'License collection failed.' }
$work = (New-Item -ItemType Directory -Path "$root/dist/candidate-$([guid]::NewGuid().ToString('N'))").FullName
$zip = Join-Path $work $name
Write-Host "Compressing $stage"
[IO.Compression.ZipFile]::CreateFromDirectory($stage, $zip)
& "$PSScriptRoot/check-package.ps1" -Archive $zip -Stage $stage
$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
[void](New-Item -ItemType Directory -Force -Path $output)
Copy-Item -LiteralPath $zip -Destination $output
if (!(Test-Path -LiteralPath "$output/$name") -or (Get-FileHash -LiteralPath "$output/$name").Hash -ne $hash) {
    throw 'Archive copy verification failed.'
}
Set-Content -LiteralPath "$output/SHA256SUMS.txt" -Value "$hash  $name" -Encoding ascii
Write-Host "Verified candidate: $output/$name ($hash)"
