#!/usr/bin/env python
"""Checks a host audio capture by the numbers the audio tests assert on.

    uv run python scripts/audio-compare.py rms .scratch/smoke/title.wav \
        --stop-frames 2600 --check 1200:1800:300

    uv run python scripts/audio-compare.py info .scratch/smoke/title.wav
    uv run --with numpy python scripts/audio-compare.py lag a.wav b.wav --frame 1200

`rms` takes one or more `--check FROM:TO:MIN` windows in *video frames*: one host audio
frame is 160 samples and a video frame is `--per-frame` samples (by default the capture
length divided by `--stop-frames`, which is exact because the host stops on a frame
boundary). It prints each window and exits 1 when any window is quieter than its minimum.

The host produces stereo 16-bit WAVs at 32728 Hz; every subcommand accepts any PCM WAV.
`lag` needs numpy (`uv run --with numpy python ...`); the rest uses the standard library.
"""

import math
import sys
import wave
from array import array

DEFAULT_RATE_PER_FRAME = 32728.5 / 60.0


def usage(message=None):
    if message:
        print(message, file=sys.stderr)
    print(__doc__, file=sys.stderr)
    raise SystemExit(2)


def read_wav(path):
    with wave.open(path, "rb") as handle:
        channels = handle.getnchannels()
        width = handle.getsampwidth()
        rate = handle.getframerate()
        frames = handle.getnframes()
        raw = handle.readframes(frames)
    if width != 2:
        usage(f"{path}: only 16-bit PCM is supported, this file has {width * 8}-bit samples")
    samples = array("h")
    samples.frombytes(raw)
    if sys.byteorder == "big":
        samples.byteswap()
    return {"path": path, "channels": channels, "rate": rate, "frames": frames, "samples": samples}


def mix_down(capture):
    samples = capture["samples"]
    channels = capture["channels"]
    if channels == 1:
        return samples
    mono = array("h", bytes(len(samples) // channels * 2))
    for index in range(len(mono)):
        total = 0
        for channel in range(channels):
            total += samples[index * channels + channel]
        mono[index] = total // channels
    return mono


def per_frame(args, capture):
    if "--per-frame" in args:
        return float(args[args.index("--per-frame") + 1])
    if "--stop-frames" in args:
        stop = int(args[args.index("--stop-frames") + 1])
        return capture["frames"] / stop
    return DEFAULT_RATE_PER_FRAME


def command_info(args):
    if not args:
        usage("info needs a wav path")
    capture = read_wav(args[0])
    print(f"{capture['path']}: {capture['frames']} frames, {capture['rate']} Hz, "
          f"{capture['channels']} channel(s), {capture['frames'] / capture['rate']:.2f} s")
    return 0


def command_rms(args):
    if not args:
        usage("rms needs a wav path")
    path = args[0]
    rest = args[1:]
    checks = [value for value in _pairs(rest, "--check")]
    if not checks:
        usage("rms needs at least one --check FROM:TO:MIN")
    capture = read_wav(path)
    mono = mix_down(capture)
    step = per_frame(rest, capture)
    print(f"{path}: {capture['frames']} frames, per video frame {step:.3f} samples")
    failed = 0
    for spec in checks:
        try:
            start_text, end_text, min_text = spec.split(":")
            start, end, minimum = int(start_text), int(end_text), float(min_text)
        except ValueError:
            usage(f"--check wants FROM:TO:MIN, got {spec!r}")
        first = int(start * step)
        last = min(int(end * step), len(mono))
        if first >= last:
            print(f"FAIL f{start}..f{end}: window is past the end of the capture")
            failed += 1
            continue
        total = 0
        for index in range(first, last):
            sample = mono[index]
            total += sample * sample
        rms = math.sqrt(total / (last - first))
        verdict = "ok" if rms >= minimum else "FAIL"
        print(f"{verdict} f{start}..f{end}: rms {rms:8.1f} (min {minimum:.0f})")
        if rms < minimum:
            failed += 1
    return 1 if failed else 0


def command_lag(args):
    try:
        import numpy as np
    except ImportError:
        usage("lag needs numpy: uv run --with numpy python scripts/audio-compare.py lag ...")
    if len(args) < 2:
        usage("lag needs two wav paths")
    if "--frame" not in args:
        usage("lag needs --frame N")
    frame = int(args[args.index("--frame") + 1])
    window = int(args[args.index("--window") + 1]) if "--window" in args else 32768
    first = read_wav(args[0])
    second = read_wav(args[1])
    step = float(args[args.index("--per-frame") + 1]) if "--per-frame" in args else DEFAULT_RATE_PER_FRAME
    position = int(frame * step)
    a = np.frombuffer(mix_down(first).tobytes(), dtype=np.int16).astype(np.float32)[position:position + window]
    b = np.frombuffer(mix_down(second).tobytes(), dtype=np.int16).astype(np.float32)[position:position + window]
    if len(a) < window or len(b) < window:
        print("lag: window is past the end of the capture", file=sys.stderr)
        return 1
    a -= a.mean()
    b -= b.mean()
    correlation = np.correlate(a, b, "full")
    index = int(np.argmax(correlation)) - (window - 1)
    score = float(correlation[index] / (np.linalg.norm(a) * np.linalg.norm(b) + 1e-9))
    print(f"frame {frame}: lag {index:+d} samples ({index / first['rate'] * 1000:+.2f} ms), score {score:.3f}")
    return 0


def _pairs(args, name):
    values = []
    for index, value in enumerate(args):
        if value == name and index + 1 < len(args):
            values.append(args[index + 1])
    return values


def main(argv):
    if len(argv) < 2:
        usage()
    command, args = argv[1], argv[2:]
    handlers = {"info": command_info, "rms": command_rms, "lag": command_lag}
    handler = handlers.get(command)
    if handler is None:
        usage(f"unknown command {command!r}")
    return handler(args)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
