# ![Project Mirai DX Recomp](assets/brand/logo.svg)

Native host runtime for *Hatsune Miku: Project Mirai Deluxe* (Japanese release). The host runs
game code recompiled ahead of time by [3dsrecomp](https://github.com/fearkov/3dsrecomp) and
provides the window, input, audio, GPU and operating-system services the title needs. It is not a
general-purpose 3DS emulator: only services this one title uses are implemented.

[简体中文](README.zh-CN.md) · [User guide](docs/user.md) · [用户指南（中文）](docs/user.zh-CN.md)

## Preview status

This is a development preview. Features, settings and file formats may change, and this is not
a finished consumer product. You can use a portable Windows x64 preview package or build from
the source tree. Neither form contains game files, ROMs, decryption keys, save data or generated
title libraries.

The portable package is assembled as a release candidate. It is a published release only after
it appears on the project's Releases page with a matching `SHA256SUMS.txt`; local output under
`dist/release/`, workflow artifacts and draft releases are not public releases.

## What you need

- Windows x64. The build scripts and the in-launcher recompile flow are written for Windows;
  other platforms are not covered by the scripts.
- For the portable package, the Microsoft Visual C++ 2015–2022 Redistributable (x64). This is a
  runtime library, not a development environment, and is not bundled. Building from source
  instead needs the toolchain listed in [CONTRIBUTING.md](CONTRIBUTING.md).
- Your own legally obtained, **decrypted** dump of the Japanese release in CCI, 3DS, CIA or CXI
  format. See [Legal and game files](#legal-and-game-files).
- A Vulkan-capable GPU and driver (the default build uses the Vulkan renderer), and an audio
  output device for sound.

## Supported scope

| Area | In this preview |
| --- | --- |
| Title | Japanese *Project Mirai Deluxe* only: title ID `000400000014A800`, product code `CTR-P-BRXJ` |
| Game files | Your own decrypted CCI / 3DS / CIA / CXI dump with executable code and RomFS |
| Platform | Windows x64 |
| Host services | The system services used by the title: boot and file access, display and GPU presentation, HID input, audio output, and save data |
| Saves | Original game save files kept on disk; persistent in window mode, isolated in headless runs |
| Audio | Streaming music and previews, sound effects and voices decoded and mixed by the host |
| Display | Single window or two windows; stacked, side-by-side, large-top, large-bottom and single-screen layouts |
| Input | Keyboard, gamepad, mouse/touch on the bottom screen, gamepad motion, configurable bindings |
| Settings | Launcher and settings page in nine languages, plus user-supplied language files |
| Not supported | Other regions, other games, encrypted dumps, physical cartridges, online features, the 3DS HOME menu and system applets |

This list describes what the host implements, not a guarantee that every game mode behaves
correctly on every machine.

## Quick start

### Portable preview package

The portable package needs no development environment: you do not install Rust, Visual Studio,
the Windows SDK, CMake, PowerShell build scripts or a separate C compiler. It carries the recompiler
`tools\3dsrecomp.exe` and a pinned C toolchain under `tools\toolchain\`, including
`tools\toolchain\bin\clang.exe`. It contains no game files or title library, and the launcher
does not download them.

Extract the archive to a folder you can write to and run `mirai-host.exe`; keep its files and
folders together. Click **Choose file and recompile**, pick your decrypted Japanese dump, and
wait for the background recompile to finish. The launcher remembers the file and shows the game
preview; then click **Start game**. Later runs reuse the built title library.

The portable host uses only `tools\toolchain\bin\clang.exe` for recompiling. It does not take a
compiler from `CC` or from `PATH`, and it does not run the source-build scripts. Leave
`tools\3dsrecomp.exe`, `tools\toolchain\` and the `overrides` folder beside `mirai-host.exe`.
Generated title libraries go to the per-user cache instead of the repository's `.build` folder.
The [user guide](docs/user.md#where-the-host-looks-for-files) describes both layouts.

### From source

Prerequisites and full build instructions are in [CONTRIBUTING.md](CONTRIBUTING.md). In short, on
Windows with Git, PowerShell 7, current stable Rust, the MSVC toolchain, CMake and a C compiler:

```pwsh
# 1. Build the host
pwsh scripts/build.ps1

# 2. Fetch and build the pinned recompiler frontend once
pwsh tools/3dsrecomp/pin.ps1

# 3. Start the host (the launcher opens)
.\target\release\mirai-host.exe
```

The host and launcher do not download the recompiler or game files; in a source checkout you run
`pin.ps1` yourself before the first recompile.

In the launcher click **Choose file and recompile**, pick your decrypted Japanese dump, and wait
for the background recompile to finish. The launcher remembers the file and shows the game preview;
then click **Start game**. Later runs reuse the built title library. You can also build the library
from the command line with `pwsh scripts/build.ps1 -Dll -Rom "<path-to-dump>"`.

`--play` skips the launcher and starts the game directly. `--headless` runs without a window; it
is intended for scripted and diagnostic runs.

## Controls

Default keyboard bindings (all can be changed in the settings page):

| 3DS control | Key | 3DS control | Key |
| --- | --- | --- | --- |
| A / B / X / Y | L / K / I / J | L / R | Q / E |
| Start / Select | Enter / Backspace | D-pad | W / S / A / D |
| Circle Pad | Arrow keys | | |

A gamepad is enabled by default (face buttons by position, shoulders, Start/Back, D-pad, left
stick). The mouse acts as a finger on the bottom screen. Press `Esc` or `F10` (or the gamepad
Guide button) to open settings in game; `F11` toggles fullscreen, `F1` cycles the screen layout,
`F2` switches between one and two windows, and `F3` cycles the window scale. The complete controls
and settings reference is in the [user guide](docs/user.md).

## Saves

In window mode the host stores saves in `%LOCALAPPDATA%\mirai-dx\data\saves\000400000014A800`
and prints the actual directory as `archive: save directory ...` at startup. To back up your
progress, quit the game and copy the whole directory. Set `MIRAI_ARCHIVE_DIR` to use another
directory; headless runs without it keep saves in memory and leave your real saves alone.

## Diagnostics

`MIRAI_LOG`, `MIRAI_INPUT`, `MIRAI_STOP_AT`, `MIRAI_NO_AUDIO`, `MIRAI_WAV`, `MIRAI_SOUND_LOG`,
`MIRAI_VIDEO_LOG`, `MIRAI_FRAME_LOG` and others switch on logs, scripted input, audio capture and
frame captures. The [user guide](docs/user.md#diagnostics-and-automation) lists the common
switches, command-line options and input-script syntax.

## Legal and game files

This repository and the portable package do not contain the game, a ROM, decryption keys, game
assets or generated game code. To use the host you need a copy of the Japanese game that you
legally own and your own decrypted dump of it; do not download or share dumps. Decrypting a dump
is your responsibility and is subject to the laws where you live. The project does not provide
keys or decryption tools.

Original code in this repository is released under the MIT License (see [LICENSE](LICENSE)).
Vendored and third-party components keep their own licenses; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). *Project Mirai Deluxe* and its characters are the
property of their respective rights holders. This project is not affiliated with or endorsed by
them.

## Contributing and more documentation

- [Contributing](CONTRIBUTING.md) · [参与贡献（中文）](CONTRIBUTING.zh-CN.md)
- [Third-party notices](THIRD_PARTY_NOTICES.md) · [第三方声明（中文）](THIRD_PARTY_NOTICES.zh-CN.md)
- [User guide](docs/user.md) · [用户指南（中文）](docs/user.zh-CN.md)
