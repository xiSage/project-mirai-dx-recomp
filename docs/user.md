# User guide

This guide covers using the current preview of **Project Mirai DX Recomp**, a native Windows host
for *Hatsune Miku: Project Mirai Deluxe* (Japanese release). It applies to the portable Windows
x64 preview package and to a source checkout. The host runs game code that was recompiled ahead
of time by 3dsrecomp. It is not a general-purpose 3DS emulator: it implements the system services
this title uses.

[简体中文](user.zh-CN.md) · [README](../README.md)

## RecompLauncher

In RecompLauncher, enable Developer tools and use **Add a build** on the extracted
Windows package, not the source tree. In Easy Setup, choose your decrypted Japanese
`.cci`, `.cia` or `.cxi`. The first build can take several minutes. Keep the dump
in place: Play skips the host launcher but still reads the game data from it.
Render scale and frame rate are available on the game page. Easy Setup keeps
`config.toml`, `saves/` and `build/` under the launcher's game data folder;
standalone saves are not imported automatically. Only `saves/` is marked for backup.

## Status and requirements

- The project is a development preview. Features, settings and file formats may change.
- The portable package is assembled as a release candidate. It is a published release only after
  it appears on the project's Releases page with a matching `SHA256SUMS.txt`; local output under
  `dist/release/`, workflow artifacts and draft releases are not public releases.
- The portable package is for Windows x64 and needs the Microsoft Visual C++ 2015–2022
  Redistributable (x64), a Vulkan-capable GPU and driver, and an audio output device for sound.
  It needs no Rust, Visual Studio, Windows SDK, CMake, PowerShell build scripts or separately
  installed C compiler. It carries its recompiler and compiler, including
  `tools\toolchain\bin\clang.exe`, and contains no game files, ROM, keys, save data or title
  library.
- A source checkout needs the development toolchain listed in
  [CONTRIBUTING.md](../CONTRIBUTING.md), plus the same GPU, audio and game-file requirements. The
  build scripts and the in-launcher recompile flow are written for Windows.
- Neither the host nor the launcher downloads the recompiler or any game file. The portable
  package supplies the recompiler and compiler; in a source checkout you build the recompiler
  with `tools/3dsrecomp/pin.ps1` first.
- You need your own legally obtained, decrypted dump of the Japanese release. See
  [Legal and game files](#legal-and-game-files).

## Supported scope

| Item | Support |
| --- | --- |
| Title | Japanese *Project Mirai Deluxe*: title ID `000400000014A800`, product code `CTR-P-BRXJ` |
| Game files | Decrypted CCI, 3DS, CIA or CXI dumps that contain the title's code and RomFS |
| Platform | Windows x64 |
| Launcher and settings | Game file selection, background recompiling, game preview, settings page, nine built-in languages and user language files |
| Display | Single window or two windows, several layout modes, window scaling, fullscreen, sharp/smooth/pixelated filtering, render scale |
| Video timing | Original cadence by default; optional higher frame rate across scenes |
| Audio | Music streams and previews, sound effects and voices through the host's own decoder and mixer; selectable output device and buffer size |
| Input | Keyboard, gamepad, mouse as touch on the bottom screen, gamepad motion as console tilt |
| Saves | Original game save data on disk in window mode; optional persistent directory for headless runs |
| Not supported | Other regions or other games, encrypted dumps, physical cartridges, online services, the 3DS HOME menu and system applets |

The host implements the services the title uses. This is not a statement that every game mode or
every machine configuration is covered.

## Building and starting

### Portable package

Extract the whole archive to a folder you can write to and run `mirai-host.exe`; the working
directory does not matter. Keep the files together: `tools\3dsrecomp.exe`, `tools\toolchain\`
and `overrides\` must stay beside the host. The package includes the recompiler, `SDL3.dll` and a
pinned C toolchain under `tools\toolchain\`, including `tools\toolchain\bin\clang.exe`.

No build step or development environment is needed. When the launcher recompiles a dump, the
portable host gives the recompiler `tools\toolchain\bin\clang.exe` as its compiler and a `PATH`
containing only `tools\toolchain\bin` and the Windows system folders. It does not use `CC` or a
compiler from your `PATH`. The Microsoft Visual C++ 2015–2022 Redistributable (x64) must still be
installed. The package contains no game files or title library.

### From source

Build the host and the title library as described in [CONTRIBUTING.md](../CONTRIBUTING.md). From a
PowerShell prompt at the repository root:

```pwsh
pwsh scripts/build.ps1                          # build the host
pwsh tools/3dsrecomp/pin.ps1                    # once: fetch and build the recompiler frontend
.\target\release\mirai-host.exe                 # open the launcher
```

You can also build the title library without opening the launcher:

```pwsh
pwsh scripts/build.ps1 -Dll -Rom "<path-to-your-dump>"
```

### Where the host looks for files

The host locates its files relative to `mirai-host.exe`; the working directory is not used. A
directory that contains `tools\3dsrecomp.exe` or `overrides\` beside the host executable is
treated as a packaged build. Otherwise an executable under `<repository>\target\...` belongs to
the source checkout that contains `tools/3dsrecomp\pin.ps1` and `overrides\`.

| | Source checkout | Packaged build |
| --- | --- | --- |
| Recompiler | `.build\tools\3dsrecomp\target\release\3dsrecomp.exe`, built by `pwsh tools/3dsrecomp/pin.ps1` | `tools\3dsrecomp.exe` beside the host |
| C compiler | from `CC` when set; otherwise the first of `gcc`, `clang` or `cc` on `PATH` that runs | `tools\toolchain\bin\clang.exe` beside the host; `CC` and the compiler search on `PATH` are not used |
| Overrides | `overrides\` in the repository | `overrides\` beside the host |
| Title library | `.build\recomp\000400000014A800\000400000014A800.dll`; if that file is missing, `%APPDATA%\3dsrecomp\000400000014A800.dll` is tried next | `%LOCALAPPDATA%\mirai-dx\cache\<version>\recomp\000400000014A800\000400000014A800.dll` |

`<version>` is the host version shown on the About page. `--lib` replaces the title library
lookup entirely.

The game dump comes from `--rom` when given, then from the file saved by the launcher; without
either, the host looks for `rom\mirai.cci` in the repository (source checkout) or beside the
executable (packaged build).

### The launcher

Running `mirai-host.exe` with no arguments opens the launcher. It shows a title preview taken
from the game's banner and icon once a title library is available.

1. Click **Choose file and recompile** and select your decrypted Japanese dump. The launcher
   checks the file and starts the recompile in the background; this can take several minutes.
   You can open **Settings** while it runs. Closing the launcher while a recompile is in progress
   waits for that recompile to finish. The launcher does not download the recompiler or compiler:
   a portable package supplies both, while a source checkout builds the recompiler with
   `pwsh tools/3dsrecomp/pin.ps1` first.
2. A rebuilt library replaces the old one only after it has been validated. If the recompile
   fails, the previous working library is kept.
3. When the build has finished, the launcher remembers the selected file and shows the preview.
   Click **Start game** to begin.

The next launch reuses the built library. When the launcher is running, the game starts inside
the launcher window and uses the window layout from the settings.

### Command line

```
mirai-host.exe [--rom <dump>] [--lib <dll>] [--budget <instructions>]
               [--slice <instructions>] [--entry <hex>]
               [--window | --play | --headless] [--picture <png>]
               [--config <toml>] [--dump <address>:<bytes>]
```

| Option | Meaning |
| --- | --- |
| `--rom <dump>` | Game dump to use. Takes priority over the path saved by the launcher. |
| `--lib <dll>` | Use this recompiled title library instead of searching the usual places. |
| `--window` | Open the launcher, or with diagnostic options run the window directly. |
| `--play` | Skip the launcher and start the game immediately, using on-disk saves. |
| `--headless` | Run without a window. Diagnostic options select this automatically. |
| `--budget <n>` | CPU instruction budget. `0` only loads the image and prints the report. Default `100000`. |
| `--slice <n>` | Instructions between scheduling checks. Default `10000`. |
| `--entry <hex>` | Override the entry point for a diagnostic run. |
| `--picture <png>` | Write a PNG of the top screen when the run ends. The bottom screen is written with a `-bottom` suffix. |
| `--config <toml>` | Use this settings file instead of the default one. |
| `--dump <address>:<bytes>` | Dump a memory range to the console at the end of the run (hexadecimal). |

The default locations for the recompiler, overrides, title library and game dump are listed in
[Where the host looks for files](#where-the-host-looks-for-files). A run started with `--window`
and diagnostic options but without an explicit budget stays open until you close the window. If
the emulated CPU stops making progress, the console prints a `watchdog:` line with the stalled
PC, thread and counters.

## Controls

### Keyboard defaults

All bindings can be changed in the settings page. The default layout is:

| 3DS control | Key | 3DS control | Key |
| --- | --- | --- | --- |
| A | L | B | K |
| X | I | Y | J |
| L | Q | R | E |
| Start | Enter | Select | Backspace |
| D-pad up / down / left / right | W / S / A / D | Circle Pad up / down / left / right | Up / Down / Left / Right |

Key names in the settings file follow SDL key names, such as `L`, `Return`, `Backspace`, `Up`.

### Gamepad defaults

A gamepad is enabled by default. Buttons are matched by position by default (A = East, B = South,
X = North, Y = West), with L/R on the shoulders, Start/Back mapped to Start/Select, the D-pad to
the D-pad, and the left stick to the Circle Pad. The gamepad's motion sensor can drive the game's
motion input; see [Settings page](#settings-page). Button names in the settings file are SDL
gamepad button names such as `East`, `South`, `North`, `West`, `LeftShoulder`, `RightShoulder`,
`Start`, `Back`, `DPadUp`, `DPadDown`, `DPadLeft`, `DPadRight`.

### Mouse, touch and text entry

- The mouse acts as a finger on the bottom screen: click and drag over the bottom screen to touch.
  In two-window mode, touch input follows the bottom-screen window.
- When the game asks for text, `mirai-host.exe` shows its own name box instead of the 3DS software
  keyboard. It supports pasting, IME composition and `Enter` to confirm; `Esc` cancels. The
  player name must not be empty and is limited to 31 UTF-16 code units. The game does not receive
  input while the box is open.

### In-game shortcuts

These work while the settings page is closed:

| Shortcut | Action |
| --- | --- |
| `Esc` or `F10` | Open settings |
| `F11` | Toggle fullscreen |
| `F1` | Cycle screen layout |
| `F2` | Toggle single window / two windows |
| `F3` | Cycle window scale |

A connected gamepad can also open settings with its Guide button. While the settings page is
open, the game does not receive input; `Esc` or `F10` there saves and returns.

## Settings page

The settings page is available from the launcher and from inside the game. It has five sections:
**Window**, **Video**, **Input**, **Audio** and **About**. Every page shares the same footer:
**Save and Return** (or **Save Now**), **Restore Defaults**, and a saved/error status area.
If saving fails you are offered **Retry** or **Return Only**. **Restore Defaults** asks for
confirmation and resets window, video, input and audio settings, including custom bindings, then
saves immediately.

Inside the game the page also offers **Quit game** and **Return to launcher**, each with a
confirmation prompt that warns unsaved progress will be lost. Quitting from the launcher warns
that the launcher will close after any ongoing compilation finishes.

### Window

- **Single window / Dual windows**: show both screens in one window or in two separate windows.
- **Layout**: stacked, side by side, large top, large bottom, top only, or bottom only.
- **Scale**: auto (whole-number scaling), fit to desktop, or 1× to 4×.
- **Filter**: sharp, smooth or pixelated.
- **Fullscreen** and **Always on top**.

The layout, window mode, scale and fullscreen can be cycled in game with `F1`, `F2`, `F3` and
`F11`. Monitor and position for each screen are configurable in the settings file; see
[Settings file](#settings-file).

### Video

- **Render scale** (1 to 8): multiplies the internal rendering resolution while the window size
  stays the same. Higher values look sharper and cost more GPU time. It **takes effect after
  restarting the host**.
- **Variable frame rate** and **Target frame rate** (60, 90 or 120): see
  [High frame rate](#high-frame-rate-and-render-scale).
- **Show debug info**: after returning to the game, the top-left corner shows the frame rate,
  button state and last touch position.

### Input

The page has **Keyboard**, **Gamepad** and **Motion** tabs.

- **Keyboard**: lists every console button and the four Circle Pad directions. Click a binding,
  then press the new key. `Esc` cancels the capture. If the key is already used elsewhere, it is
  moved from the old binding.
- **Gamepad**: enable or disable the gamepad, see whether one is connected, set the stick
  deadzone (0 to 0.5, default 0.15), set the trigger threshold (default 10000), and change
  button bindings the same way as for the keyboard.
- **Motion**: enable motion, set sensitivity (0.1 to 3.0, default 1.0) and invert X, Y or Z. The
  gamepad motion sensor is used to simulate tilting the console. Motion requires the gamepad to
  be enabled.

### Audio

- **Output volume** and **Mute**.
- **Output device**: choose a device from the list (use **Refresh list** to rescan), or type a
  full device name and choose **Apply device**. The system default is used when no device is
  chosen. If the selected device is missing or cannot be opened, the host reports the problem
  and continues without sound until you choose a working device or the system default.
- **Audio buffer (frames)**: 1 to 8, default 1. This is roughly 17 ms of audio at 60 Hz and does
  not include device latency. If audio stutters, try 2 or 3.

`MIRAI_NO_AUDIO=1` runs without opening an audio device. `MIRAI_WAV=<path>` records the host's
stereo mix to a 32728 Hz WAV file; see [Diagnostics and automation](#diagnostics-and-automation).

### About

- **Interface language**: follow the system locale, choose one of the built-in languages, or pick
  a language file you added. Built-in languages are Simplified Chinese, Traditional Chinese,
  Japanese, Korean, English, French, German, Italian and Spanish. Choosing a language applies
  immediately and is written to `[ui] language` in the settings file.
- **Language files**: shows the folder where additional language files are read from, with a
  copy-path button. See [Adding a language](#adding-a-language).
- **Host information**: version, rendering backend and font, per-window size and scale.
- **Settings file**: shows the full path of the settings file in use, with a copy-path button,
  and lists the in-game shortcuts.

## Settings file

The host uses `config.toml` in the `config` folder of the application's data directory
(`%APPDATA%\mirai-dx\config\config.toml` on Windows). The About page shows the exact path of the
file in use. Use `--config <toml>` to start with a different file. The host writes the file when
you save in the settings page and when the window closes.

A missing or malformed section falls back to its defaults and the host prints a warning; a file
that is not valid TOML falls back to all defaults. Bindings with unknown keys or buttons, or
duplicates, are dropped with a warning. Numeric values are clamped to the ranges below.

```toml
[window]
mode = "dual"                 # "single" | "dual"
layout = "side_by_side"       # "stacked" | "side_by_side" | "large_top" | "large_bottom" | "top_only" | "bottom_only"
scale = "auto"                # "auto" | "fit" | "x1" | "x2" | "x3" | "x4"
filter = "sharp"              # "sharp" | "smooth" | "pixels"
fullscreen = false
always_on_top = false

[video]
render_scale = 1              # 1..8, restart required
variable_fps = true
target_fps = 90               # 60 | 90 | 120

[audio]
buffer_frames = 2             # 1..8
volume = 0.8                  # 0..1
mute = false

[ui]
language = "zh-Hans"          # empty means follow the system locale
```

| Section / key | Values | Default |
| --- | --- | --- |
| `window.mode` | `single`, `dual` | `single` |
| `window.layout` | `stacked`, `side_by_side`, `large_top`, `large_bottom`, `top_only`, `bottom_only` | `side_by_side` |
| `window.scale` | `auto`, `fit`, `x1` … `x4` | `auto` |
| `window.filter` | `sharp`, `smooth`, `pixels` | `sharp` |
| `window.fullscreen`, `window.always_on_top` | boolean | `false` |
| `window.x`, `window.y`, `window.top.*`, `window.bottom.*` | saved monitor, position and fullscreen state | unset |
| `video.render_scale` | 1 to 8 | `1` |
| `video.variable_fps` | boolean | `false` |
| `video.target_fps` | 60, 90, 120 | `60` |
| `input.keyboard.keys.<button>` | SDL key name | L/K/I/J/Q/E for A/B/X/Y/L/R; Return and Backspace for Start/Select; W/S/A/D for the D-pad; Up/Down/Left/Right for the Circle Pad |
| `input.gamepad.enabled` | boolean | `true` |
| `input.gamepad.buttons.<button>` | SDL gamepad button name | East, South, North, West, LeftShoulder, RightShoulder, Start, Back, DPadUp, DPadDown, DPadLeft, DPadRight |
| `input.gamepad.deadzone` | 0 to 0.5 | `0.15` |
| `input.gamepad.trigger_threshold` | 0 to 32767 | `10000` |
| `input.motion.enabled` | boolean | `true` |
| `input.motion.sensitivity` | 0.1 to 3.0 | `1.0` |
| `input.motion.invert_x`, `invert_y`, `invert_z` | boolean | `false` |
| `audio.device` | device name; empty for the system default | empty |
| `audio.buffer_frames` | 1 to 8 | `1` |
| `audio.volume` | 0 to 1 | `1.0` |
| `audio.mute` | boolean | `false` |
| `debug.overlay` | boolean (same as **Show debug info**) | `false` |
| `ui.language` | language code, empty to follow the system | empty |
| `ui.game_file` | game file remembered by the launcher | `--rom` overrides it |

## Adding a language

Built-in strings live in the host UI's `languages` folder in the source tree
(`crates/host-ui/languages`; `en.toml` is the reference for keys). To add or override a language
without rebuilding:

1. Open the **About** page and note the language files folder, which is the `languages` folder
   next to the settings file. It is created if it does not exist.
2. Copy `en.toml` into that folder under a new name and translate the values.
3. Set the top-level `name` (the name shown in the language list). Optionally set `code`, a
   BCP 47 language code such as `pt-BR`; if omitted it defaults to the file name.
4. Keep the keys under `[strings]` unchanged. Placeholders such as `{name}` and `{count}` must be
   kept as they are.
5. Restart the host and choose the language in **About**.

Language files are read at startup. A key you do not provide falls back to English; unknown keys
are ignored with a warning. A file whose `code` matches a built-in language overrides only the
strings it provides. If several files use the same code, they are loaded in file-name order and
the later file wins.

## Saves and backups

In window mode (`mirai-host.exe`, `--play`, or `--window`) the game writes its save data to:

```
%LOCALAPPDATA%\mirai-dx\data\saves\000400000014A800
```

The host prints the actual folder at startup, for example `archive: save directory ...`. Inside,
files are stored under hexadecimal names derived from the game's archive paths; leave those names
as they are. The game's save set is the main save `/bk_m2r.bin` (32,514 bytes), the extended save
`/ex_m2r.bin` (1,651,768 bytes) and `/gamecoin.dat` (20 bytes). Keep the main and extended saves
together.

- **Back up**: quit the game first, then copy the whole save folder somewhere safe.
- **Restore**: quit the game, copy the folder back, and start the host again.
- **Use another folder**: set `MIRAI_ARCHIVE_DIR` to a directory. Window and headless runs then
  use that directory directly; it is created if missing. This is also a convenient way to test
  with a separate save set.
- **Headless isolation**: a headless run without `MIRAI_ARCHIVE_DIR` keeps save data in memory
  only and never writes to your real save folder.

When starting from fresh save data, enter a non-empty player name, choose a partner and a room,
and wait for the game to finish writing its first save before quitting. Saving happens through
the game's own menus.

## High frame rate and render scale

The **Variable frame rate** option (`[video] variable_fps`) is off by default, which keeps the
title's original cadence (about 59.83 Hz). When it is enabled, choose **Target frame rate** 60,
90 or 120. The change takes effect in window mode without restarting the host.

- The host updates and presents both screens at the higher rate. It does not generate
  interpolated frames; the picture is not smoothed.
- The main loop uses the requested rate without checking menu names. A stalled song clock
  (for example, during a song pause) restores the original wait until playback advances.
- Cameras follow the game's animation curves, so hard cuts are sampled at whole frames.
  Character idle, blinking and action blending share the original cadence across scenes, while
  walking, turning, stick-controlled camera speed and menu key repeat follow elapsed time.
- 90 and 120 are the faster settings; if frames drop or audio crackles, lower the target or the
  render scale.
- Input is polled more often at higher rates. Menu response and transition durations can differ
  slightly, and the same input sequence is not guaranteed to produce the same score or rank as
  the original cadence. Use a separate save set for frame-rate experiments.

`MIRAI_VIDEO_LOG=1` prints the points where the host switches cadence; `MIRAI_LCD=1`,
`MIRAI_FRAME_LOG_ALL=1` and `MIRAI_AUDIO_LOG=1` help inspect screen updates and audio buffers.
To compare behaviour, use measurements tied to game time (audio interrupts at the same song
time, touch-to-feedback latency, scoring), not only the frame rate reported by the window.
`MIRAI_SNAPSHOT` uses GPU read-back, so do not combine it with performance tests.

**Render scale** (`[video] render_scale`, 1 to 8) raises the internal rendering resolution of
both screens without changing the window size. It requires a restart. Higher values are sharper
and use more GPU time; lower them if the host drops frames.

## Diagnostics and automation

### Headless and scripted runs

Headless runs (`--headless`, or diagnostic options without `--window`) do not create a window.
By default they run as fast as they can instead of following real time, so audio recorded that
way is faster and higher-pitched than normal. Set `MIRAI_PACE=1` to pace a headless run at the
original cadence (about 59.83 Hz). Windowed runs are paced automatically.

```pwsh
# Script a short run with a separate save folder, no real-time pacing
$env:MIRAI_INPUT = 'scripts/audio-cases/title.txt'
$env:MIRAI_STOP_AT = '2600'
$env:MIRAI_ARCHIVE_DIR = "$env:TEMP\mirai-test-save"
$env:MIRAI_NO_AUDIO = '1'
.\target\release\mirai-host.exe --headless
```

Environment variables apply to the current PowerShell session; set or remove them before the
next run. `MIRAI_STOP_AT` counts frames presented by the host.

### Common environment variables

| Variable | Effect |
| --- | --- |
| `MIRAI_LOG=off\|error\|warn\|info\|debug\|trace` | GPU and vendored library logging to the console |
| `MIRAI_UI_LOG=1` | Launcher and settings events prefixed with `ui:` |
| `MIRAI_SETTINGS=1` | Open the settings page when the host starts |
| `MIRAI_ARCHIVE_DIR=<dir>` | Use this save directory in window and headless runs |
| `MIRAI_INPUT=<file>` | Run scripted input silently, including windowed runs. Mixing and WAV capture still work. |
| `MIRAI_STOP_AT=<frame>` | Stop after the given number of presented frames |
| `MIRAI_NO_AUDIO=1` | Set for all automated runs, even without an input file. Skips the audio device without changing the player's volume. |
| `MIRAI_WAV=<file>` | Write the host's stereo mix to a 32728 Hz WAV file |
| `MIRAI_SOUND_LOG=1` | Log sound events |
| `MIRAI_FS=1` | Log file-system activity, including reads and writes |
| `MIRAI_APT_TRACE=1` | Log APT activity and text-input events |
| `MIRAI_VIDEO_LOG=1` | Log frame-rate switch points |
| `MIRAI_HEADLESS_FPS=60` | Test high frame rates without a window (60, 90 or 120; unset for original timing) |
| `MIRAI_LCD=1` | Log screen-buffer updates |
| `MIRAI_FRAME_LOG=1` | Log frames longer than 25 ms or shorter than 10 ms |
| `MIRAI_FRAME_LOG_ALL=1` | Log every frame's timing |
| `MIRAI_AUDIO_LOG=1` | Log audio queue and buffer statistics |
| `MIRAI_PACE=1`, `MIRAI_NO_PACE=1` | Pace headless runs at about 59.83 Hz, or force pacing off |
| `MIRAI_SNAPSHOT=<dir>`, `MIRAI_SNAPSHOT_FROM=<frame>`, `MIRAI_SNAPSHOT_EVERY=<n>` | Write a PNG for each screen from the given frame, every `n` frames |
| `MIRAI_DUMPS=<frame>:<addr>:<len>[;...]`, `MIRAI_DUMP_DIR=<dir>` | Dump memory ranges at chosen frames into a directory |
| `MIRAI_DUMP=<file>:<addr>:<len>` | Dump a memory range to a file at the end of the run |
| `MIRAI_PEEK=<addr>:<len>[,...]` | Print memory at the end of the run; lengths should be a multiple of 4 |
| `MIRAI_AUDIO_LATENCY_MS=<ms>` | Override the audio queue target, up to 120 ms |
| `MIRAI_AUDIO_CPAL=1` | Use the alternative audio output path |

Addresses are hexadecimal. The host also accepts further internal tracing variables; those are
mainly useful when investigating a specific subsystem.

### Input scripts

`MIRAI_INPUT` points to a plain-text script. The host reads it as the run progresses, one complete
line at a time. Appending lines to the file while the host is running adds commands; rewriting it
with a shorter file restarts reading from the beginning. Blank lines and lines starting with `#`
are ignored.

| Command | Effect |
| --- | --- |
| `at <frame> <command>` | Run `<command>` at the given presented frame |
| `press A[,B,...]` | Hold the listed buttons (`a b x y l r up down left right start select`) |
| `release` | Release held buttons |
| `touch X Y` | Touch the bottom screen at pixel `X`, `Y` |
| `untouch` | Lift the touch point |
| `circle X Y` | Set the Circle Pad to `X`, `Y` (each axis roughly −150 to 150) |
| `text <characters>` | Type text into the host's text box |
| `enter` | Confirm the text box |
| `backspace`, `escape` | Delete a character, or cancel the text box |
| `home` | Send a HOME notification to the game |
| `close` | Send an order-to-close notification |
| `dump` | Print a thread and register report to the console |

A touch stays down until `untouch`. In headless runs a pressed button stays held until `release`.
In windowed runs the host re-samples physical input every poll, so a simulated hold must be
re-issued each frame if the script needs to keep the button down while the window is active.

```
# Example: touch a spot on the bottom screen, then press A
at 600 touch 158 210
at 603 untouch
at 900 press A
at 906 release
```

Frame numbers in a script count display interrupts. At target frame rate 60 this matches the
original cadence. At 90 or 120, scale frame differences from a switch point by 1.5 or 2
respectively; recalculate after returning to a screen that keeps the original speed. The same
frame number therefore refers to a different amount of game time at 90 or 120 than at 60, so a
script written for one rate may fire its commands at different moments when run at another.

`scripts/audio-cases/title.txt` and `scripts/audio-cases/player-roundtrip.txt` in the source tree
are small examples to start from.

## Legal and game files

- This repository does not include the game, a ROM, decryption keys, game assets or generated
  game code.
- You need a copy of the Japanese game that you legally own, and your own decrypted dump of it.
  Do not download or share dumps. Decrypting is your responsibility and is subject to the laws
  where you live; the project provides neither keys nor decryption tools.
- Original code in this repository is released under the MIT License; see [LICENSE](../LICENSE).
  Vendored and third-party components remain under their own licenses; see
  [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md).
- *Project Mirai Deluxe* and its characters belong to their respective rights holders. This
  project is not affiliated with or endorsed by them.

## More documentation

- [README](../README.md) · [README（中文）](../README.zh-CN.md)
- [Contributing](../CONTRIBUTING.md) · [参与贡献（中文）](../CONTRIBUTING.zh-CN.md)
- [Third-party notices](../THIRD_PARTY_NOTICES.md) · [第三方声明（中文）](../THIRD_PARTY_NOTICES.zh-CN.md)
- [User guide（中文）](user.zh-CN.md)
