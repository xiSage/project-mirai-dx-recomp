# Points git at scripts/hooks (the versioned location) so the pre-commit check runs.
#
#   pwsh scripts/install-hooks.ps1
#
# This only writes the local git config; `.git/hooks` keeps its samples and is untouched.
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$hook = Join-Path $PSScriptRoot 'hooks\pre-commit'
if (-not (Test-Path $hook)) { throw "no pre-commit script at $hook" }

& git config core.hooksPath scripts/hooks
if ($LASTEXITCODE -ne 0) { throw "git config exited $LASTEXITCODE" }

Write-Host ("core.hooksPath = {0}" -f (& git config core.hooksPath))
Write-Host 'the pre-commit hook now runs: pwsh scripts/check.ps1 -NoTest'
Write-Host 'skip once with: git commit --no-verify'
