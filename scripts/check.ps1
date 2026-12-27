# Runs the checks that have caught regressions in this tree. Exit code 1 on any failure.
#
#   pwsh scripts/check.ps1                  # fmt + clippy (host, host-ui) + tests + no-interp guardrail
#   pwsh scripts/check.ps1 -NoTest          # what scripts/hooks/pre-commit runs
#   pwsh scripts/check.ps1 -SkipGuardrail   # skip the staticlib symbol check (about one extra build)
#
# The pre-commit hook is installed once with: pwsh scripts/install-hooks.ps1
[CmdletBinding()]
param(
    [switch]$NoTest,
    [switch]$SkipGuardrail
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $failures = 0

    function Invoke-Step([string]$name, [scriptblock]$action) {
        Write-Host ("== {0}" -f $name)
        & $action
        if ($LASTEXITCODE -ne 0) {
            Write-Host ("FAIL {0} (exit {1})" -f $name, $LASTEXITCODE) -ForegroundColor Red
            $script:failures++
        }
    }

    # Only this workspace's own crates: vendor/ is a fork with its own upstream style and
    # `cargo fmt --all` would rewrite it (about 24k lines) on every run.
    Invoke-Step 'cargo fmt --check (workspace crates)' {
        cargo fmt --check -p mirai-host -p host-ui -p ctr-rom -p core-link -p title-mirai
    }
    Invoke-Step 'cargo clippy (mirai-host, host-ui, warnings are errors)' {
        cargo clippy --release -p mirai-host -p host-ui --all-targets -- -D warnings
    }
    if (-not $NoTest) {
        Invoke-Step 'cargo test (mirai-host, host-ui)' {
            & (Join-Path $PSScriptRoot 'restore-sdl3.ps1')
            cargo test --release -p mirai-host -p host-ui
        }
    }
    if (-not $SkipGuardrail) {
        Invoke-Step 'scripts/check-no-interp.ps1 -Release' {
            & (Join-Path $PSScriptRoot 'check-no-interp.ps1') -Release
        }
    }

    if ($failures -gt 0) {
        Write-Host ''
        Write-Host ("{0} check(s) failed" -f $failures) -ForegroundColor Red
        exit 1
    }
    Write-Host ''
    Write-Host 'checks passed' -ForegroundColor Green
}
finally {
    Pop-Location
}
