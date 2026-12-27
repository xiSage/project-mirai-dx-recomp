# Asserts that a build artefact carries no CPU interpreter: the release host must be a
# native recompilation host, not an emulator with a recompiler bolted on.
#
#   pwsh scripts/check-no-interp.ps1                    # build crates/core-link (default features) and assert
#   pwsh scripts/check-no-interp.ps1 -SelfTest          # build it w/ `interp` and assert the check fails on it
#   pwsh scripts/check-no-interp.ps1 -Binary <file>     # assert on a given archive/object instead
#   pwsh scripts/check-no-interp.ps1 -Release           # same, on the release profile
#   pwsh scripts/check-no-interp.ps1 -Nm <file>         # use a specific llvm-nm
#
# The artefact is `crates/core-link`: the smallest product that links `zakuro-core` and everything under
# it. A staticlib is used instead of an exe or dll because a PE image keeps its symbol names in a .pdb
# only, and llvm-nm reads nothing from one; a "pass" there would be vacuous. Point -Binary at any rlib,
# object or .a that is worth asserting on.
#
# What counts as interpreter: any symbol of the `zakuro-interp` crate, plus the raw `zakuro-cpu`
# instruction modules `arm` and `thumb` for a tree that is only half split. Rust v0 mangling puts the
# crate after a disambiguator and before it its name's length:
#   _RNvNtNtCs990nlXaz61q_13zakuro_interp3arm5media13dual_multiply
#   _RINvNtCsgYuwpKJ8gbS_10zakuro_cpu3arm7execute...
# The optional `interp` feature of crates/core-link links the interpreter so the self-test can prove
# that the assertion is able to fail.
[CmdletBinding()]
param(
    [string]$Binary = '',
    [string]$Nm = '',
    [string[]]$Patterns = @('13zakuro_interp', '10zakuro_cpu3arm', '10zakuro_cpu5thumb'),
    [switch]$SelfTest,
    [switch]$Release
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot

function Find-LlvmNm([string]$Requested) {
    if ($Requested) {
        if (-not (Test-Path -LiteralPath $Requested)) { throw "no llvm-nm at $Requested" }
        return (Resolve-Path -LiteralPath $Requested).Path
    }
    $fromPath = Get-Command llvm-nm -CommandType Application -ErrorAction Ignore
    if ($null -ne $fromPath) { return $fromPath.Source }

    $names = @('llvm-nm.exe', 'llvm-nm')
    # rustup's llvm-tools-preview puts llvm-nm beside the target's library directory
    $libdir = & rustc --print target-libdir
    if ($LASTEXITCODE -eq 0 -and $libdir) {
        $bin = Join-Path (Split-Path -Parent ([string]$libdir).Trim()) 'bin'
        foreach ($name in $names) {
            $candidate = Join-Path $bin $name
            if (Test-Path -LiteralPath $candidate) { return $candidate }
        }
    }
    # a normal LLVM install on Windows
    if ($env:ProgramFiles) {
        foreach ($name in $names) {
            $candidate = Join-Path $env:ProgramFiles "LLVM\bin\$name"
            if (Test-Path -LiteralPath $candidate) { return $candidate }
        }
    }
    throw "no llvm-nm found; install LLVM or run 'rustup component add llvm-tools-preview', or pass -Nm <path>"
}

$Nm = Find-LlvmNm $Nm

if (-not $Binary) {
    $profile = if ($Release) { 'release' } else { 'debug' }
    Write-Host ("building crates/core-link ({0}{1})" -f $profile, $(if ($SelfTest) { ', interp' } else { '' }))
    $cargoArgs = @('build', '-p', 'core-link')
    if ($Release) { $cargoArgs += '--release' }
    if ($SelfTest) { $cargoArgs += @('--features', 'interp') }
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $($cargoArgs -join ' ') exited $LASTEXITCODE"
    }
    # a staticlib is core_link.lib on msvc, libcore_link.a elsewhere
    $candidates = @(
        (Join-Path $root "target\$profile\core_link.lib"),
        (Join-Path $root "target\$profile\libcore_link.a")
    )
    $built = @($candidates | Where-Object { Test-Path $_ })
    if ($built.Count -eq 0) {
        throw "no core-link staticlib under target\$profile; did the crate stop being a staticlib?"
    }
    $Binary = $built[0]
}
if (-not (Test-Path $Binary)) {
    throw "no artefact at $Binary"
}

$symbols = @((& $Nm $Binary) -split "`r?`n" | Where-Object { $_.Trim() })
if ($LASTEXITCODE -ne 0) {
    throw "llvm-nm exited $LASTEXITCODE on $Binary"
}
if ($symbols.Count -eq 0) {
    throw "llvm-nm read no symbols from $Binary; a pass here would prove nothing (pass an archive/object, a .pdb-backed image has no names to read)"
}

$hits = @()
foreach ($pattern in $Patterns) {
    $matched = @($symbols | Where-Object { $_ -match $pattern })
    $hits += $matched
    Write-Verbose ("{0}: {1} symbols" -f $pattern, $matched.Count)
}

$total = $symbols.Count
if ($SelfTest) {
    if ($hits.Count -eq 0) {
        throw "self-test failed: $Binary has no interpreter symbols, so a silent pass on a release build proves nothing"
    }
    Write-Host ("self-test ok: {0} interpreter symbols seen in {1} ({2} symbols read)" -f $hits.Count, $Binary, $total)
    return
}

if ($hits.Count -gt 0) {
    $shown = $hits | Select-Object -First 10 | ForEach-Object { $_.Trim() }
    throw ("{0} carries {1} interpreter symbols, the split regressed:`n  {2}" -f $Binary, $hits.Count, ($shown -join "`n  "))
}
Write-Host ("ok: {0} has no interpreter symbols ({1} symbols read)" -f $Binary, $total)
