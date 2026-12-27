# Only run on a trusted, freshly built local candidate, never on an external ZIP.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Archive, [Parameter(Mandatory)][string]$Stage)
$ErrorActionPreference = 'Stop'
$files = Import-PowerShellDataFile "$PSScriptRoot/package-files.psd1"
$root = Split-Path -Parent $PSScriptRoot
$test = Join-Path ([IO.Path]::GetTempPath()) "验证 包-$([guid]::NewGuid().ToString('N'))"
Write-Host "Testing extracted archive under $test"
[IO.Compression.ZipFile]::ExtractToDirectory($Archive, $test)
$expected = @(Get-ChildItem -LiteralPath $Stage -Recurse -Force -File)
$actual = @(Get-ChildItem -LiteralPath $test -Recurse -Force -File)
if ($actual.Count -ne $expected.Count) { throw 'Archive file count mismatch.' }
foreach ($item in $actual) {
    $path = [IO.Path]::GetRelativePath($test, $item.FullName).Replace('\','/')
    if ($path -match '(^|/)(\.env(\..*)?|AGENTS\.local\.md|private|rom|\.git)(/|$)|\.(cci|3ds|cia|cxi|sav|tmd|key|pem|pdb|dmp|bcstm|bcwav)$|[0-9a-f]{16}\.dll$') {
        throw "Forbidden file: $path"
    }
    if ($files.ContainsKey($path)) {
        $source = Join-Path $root $files[$path]
    } elseif ($path -match '^tools/toolchain/|^licenses/manifest\.json$|^licenses/.+/(LICENSE|COPYING|NOTICE|UNLICENSE|OFL|LICENCE|COPYRIGHT|AUTHORS|characters_LICENSE)[^/]*$|^licenses/.+\.txt$') {
        $source = Join-Path $Stage $path
    } else { throw "Unexpected file: $path" }
    if ((Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath $item.FullName).Hash) {
        throw "Archive content mismatch: $path"
    }
}
foreach ($path in $files.Keys) {
    if (!(Test-Path -LiteralPath "$test/$path" -PathType Leaf)) { throw "Missing $path" }
}
if (!(Get-ChildItem -LiteralPath "$test/licenses" -File -Recurse)) { throw 'Missing licenses.' }
$oldPath = $env:PATH
Push-Location $test
try {
    $env:PATH = "$test\tools\toolchain\bin;$env:SystemRoot\System32;$env:SystemRoot"
    # Both applications print usage and return a non-zero status by design.
    $PSNativeCommandUseErrorActionPreference = $false
    # Pipe the GUI executable so PowerShell waits for its exit and captures stderr.
    $usage = & .\mirai-host.exe --help 2>&1 | Out-String
    if ($LASTEXITCODE -ne 1 -or "$usage" -notmatch 'usage: mirai-host') { throw "Host failed: $usage" }
    $launcherProfile = Get-Content -LiteralPath './recomplauncher.json' -Raw | ConvertFrom-Json
    if ($launcherProfile.start.program[0] -ne 'mirai-host.exe' -or $launcherProfile.prepare.program[0] -ne 'mirai-host.exe' -or
        $launcherProfile.start.args -notcontains '--play' -or $launcherProfile.start.args -notcontains $launcherProfile.prepare.done[0]) {
        throw 'RecompLauncher setup and play must use the same host and game library.'
    }
    $prepareArgs = $launcherProfile.prepare.args | ForEach-Object { $_.Replace('{input:game}', "$test/missing.cci").Replace('{data}', $test) }
    $response = & .\mirai-host.exe @prepareArgs 2>&1 | Out-String
    if ($LASTEXITCODE -ne 1 -or $response -notmatch 'wrong-input game ') { throw "Easy Setup failed: $response" }
    $usage = & .\tools\3dsrecomp.exe 2>&1
    if ($LASTEXITCODE -ne 2 -or "$usage" -notmatch '3dsrecomp analyze') { throw "Frontend failed: $usage" }
    $compiler = "$test/tools/toolchain/bin/clang.exe"
    @'
#include <stdint.h>
#include <windows.h>
__declspec(dllexport) uint32_t probe(void) { return 42; }
'@ | Set-Content -LiteralPath './probe.c' -Encoding ascii
    & $compiler -O2 -ffp-contract=off -fno-math-errno -w -c probe.c -o probe.o
    if ($LASTEXITCODE -ne 0) { throw 'Portable compilation failed.' }
    & $compiler -shared -o probe.dll probe.o
    if ($LASTEXITCODE -ne 0 -or !(Test-Path ./probe.dll)) { throw 'Portable linking failed.' }
    @'
#include <windows.h>
int main(void) {
    HMODULE module = LoadLibraryW(L".\\probe.dll");
    if (!module) return 1;
    unsigned (*probe)(void) = (unsigned (*)(void))GetProcAddress(module, "probe");
    return !probe || probe() != 42;
}
'@ | Set-Content -LiteralPath './load.c' -Encoding ascii
    & $compiler load.c -o load.exe
    if ($LASTEXITCODE -ne 0) { throw 'Probe loader build failed.' }
    & .\load.exe
    if ($LASTEXITCODE -ne 0) { throw 'Generated DLL load or export check failed.' }
    Write-Host "Verified $($actual.Count) files and isolated compiler smoke test."
} finally {
    $env:PATH = $oldPath
    Pop-Location
}
