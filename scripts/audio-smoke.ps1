# Runs the host headless on fixed inputs and asserts the audio facts the project relies on.
#
#   pwsh scripts/audio-smoke.ps1              # every case (about five minutes)
#   pwsh scripts/audio-smoke.ps1 -Fast        # only the short title case (about half a minute)
#   pwsh scripts/audio-smoke.ps1 -Case player-roundtrip
#   pwsh scripts/audio-smoke.ps1 -List
#
# Each case: run the host with MIRAI_WAV capturing the mix, require the run to reach its
# stop frame with no "could not identify / decode" lines, require the expected number of
# engine voice events, and require a minimum RMS in named windows (see audio-compare.py).
# Captures and logs land in .scratch/smoke/<case>.{wav,err,out} for inspection.
[CmdletBinding()]
param(
    [switch]$Fast,
    [string[]]$Case = @(),
    [switch]$List
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$hostExe = Join-Path $root 'target\release\mirai-host.exe'
$compare = Join-Path $PSScriptRoot 'audio-compare.py'
$outDir = Join-Path $root '.scratch\smoke'

# The windows are calibrated on this tree's behaviour, not guessed: a regression in the
# stream takeover, the room BGM restart or the music player shows up as a quiet window.
$cases = @(
    @{
        name        = 'title'
        input       = 'title.txt'
        stop        = 2600
        minStreams  = 1
        windows     = @('1200:1800:300')
        description = 'title screen: the first stream starts and plays'
    },
    @{
        name        = 'player-roundtrip'
        input       = 'player-roundtrip.txt'
        stop        = 37200
        minStreams  = 10
        windows     = @(
            '1200:1800:300',    # title music
            '30500:30800:200',  # room BGM after leaving the PV player
            '32700:33000:200',  # the music player's own stream (channel 7)
            '35300:35600:200'   # room BGM after closing the music player
        )
        description = 'PV preview, PV player, room, music player and back'
    }
)

if ($List) {
    foreach ($entry in $cases) {
        Write-Host ("{0,-18} stop {1,-6} {2}" -f $entry.name, $entry.stop, $entry.description)
    }
    exit 0
}

if (-not (Test-Path $hostExe)) {
    throw "no $hostExe; run: pwsh scripts/build.ps1"
}

$selected = if ($Case.Count -gt 0) {
    $missing = @($Case | Where-Object { $name = $_; -not ($cases | Where-Object { $_.name -eq $name }) })
    if ($missing.Count -gt 0) { throw "unknown case(s): $($missing -join ', '); -List shows them" }
    @($cases | Where-Object { $Case -contains $_.name })
}
elseif ($Fast) {
    @($cases | Where-Object { $_.name -eq 'title' })
}
else {
    $cases
}

New-Item -ItemType Directory -Force -Path $outDir | Out-Null

function Clear-MiraiEnvironment {
    Get-ChildItem Env: | Where-Object Name -like 'MIRAI_*' | ForEach-Object {
        Remove-Item ("Env:" + $_.Name)
    }
}

$failures = 0
foreach ($entry in $selected) {
    $name = $entry.name
    Write-Host ("== {0}: {1}" -f $name, $entry.description)
    $inputPath = Join-Path (Join-Path $PSScriptRoot 'audio-cases') $entry.input
    if (-not (Test-Path $inputPath)) { throw "no case input at $inputPath" }
    $wav = Join-Path $outDir "$name.wav"
    $errPath = Join-Path $outDir "$name.err"
    $outPath = Join-Path $outDir "$name.out"
    Remove-Item $wav, $errPath, $outPath -ErrorAction SilentlyContinue

    Clear-MiraiEnvironment
    $env:MIRAI_NO_AUDIO = '1'
    $env:MIRAI_INPUT = $inputPath
    $env:MIRAI_STOP_AT = [string]$entry.stop
    $env:MIRAI_SOUND_LOG = '1'
    $env:MIRAI_WAV = $wav
    try {
        $process = Start-Process -FilePath $hostExe -ArgumentList '--budget', '900000000000' `
            -RedirectStandardError $errPath -RedirectStandardOutput $outPath -PassThru -Wait
    }
    finally {
        Clear-MiraiEnvironment
    }
    if ($process.ExitCode -ne 0) {
        Write-Host "FAIL exit code $($process.ExitCode)" -ForegroundColor Red
        $failures++
        continue
    }

    $log = Get-Content $errPath -Raw
    if ($log -notmatch "stop: frame $($entry.stop) reached") {
        Write-Host 'FAIL the run did not reach its stop frame' -ForegroundColor Red
        $failures++
        continue
    }
    $bad = @(Select-String -Path $errPath -Pattern 'not identified|not in the archive|cannot decode|cannot open|no DSP voice holds')
    if ($bad.Count -gt 0) {
        Write-Host ("FAIL {0} error line(s), first: {1}" -f $bad.Count, $bad[0].Line) -ForegroundColor Red
        $failures++
        continue
    }
    $streams = @(Select-String -Path $errPath -Pattern 'stream voice enabled by the engine').Count
    if ($streams -lt $entry.minStreams) {
        Write-Host ("FAIL {0} stream voice event(s), expected at least {1}" -f $streams, $entry.minStreams) -ForegroundColor Red
        $failures++
        continue
    }

    $checkArgs = @($compare, 'rms', $wav, '--stop-frames', [string]$entry.stop)
    foreach ($window in $entry.windows) { $checkArgs += @('--check', $window) }
    & uv run python @checkArgs
    if ($LASTEXITCODE -ne 0) {
        Write-Host 'FAIL audio window check' -ForegroundColor Red
        $failures++
        continue
    }
    Write-Host ("ok: {0} stream voices, capture {1}" -f $streams, (Split-Path -Leaf $wav)) -ForegroundColor Green
}

if ($failures -gt 0) {
    Write-Host ''
    Write-Host ("{0} case(s) failed; captures and logs are in {1}" -f $failures, $outDir) -ForegroundColor Red
    exit 1
}
Write-Host ''
Write-Host 'all audio smoke cases passed' -ForegroundColor Green
