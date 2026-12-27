# Contributing to Project Mirai DX Recomp

[中文](CONTRIBUTING.zh-CN.md)

This project hosts code that 3dsrecomp generates from Project Mirai
Deluxe (Japanese release). The repository does not contain the game, a ROM, or decrypted
game assets. Original code in this repository is released under the MIT License.

Players do not need this development setup: a portable preview package carries the host,
recompiler and compiler. See [Packaging and release candidates](#packaging-and-release-candidates)
for that candidate and its maintainer workflow. This file covers building from source, checks
and packaging.

## Requirements

- Windows 10 or 11 (x64), Git, and PowerShell 7 (`pwsh`)
- Current stable Rust with the MSVC toolchain, installed through rustup
- Visual Studio Build Tools with the MSVC C++ toolchain and CMake; the `sdl3` dependency
  builds SDL3 from source
- `llvm-nm` for the no-interpreter guardrail: `rustup component add llvm-tools-preview`
  is enough, or install LLVM
- Python 3 through `uv`, only for the optional audio checks

Run the commands below from the repository root.

A portable package needs none of the developer tools above. It needs Windows x64, the
Microsoft Visual C++ 2015–2022 Redistributable (x64), a Vulkan-capable GPU and audio output,
and the player's own decrypted dump. See
[Packaging and release candidates](#packaging-and-release-candidates).

## Build

Game files are not needed to build the host or to run the checks in the next section.

### Host

```pwsh
pwsh scripts/build.ps1
```

This builds `target\release\mirai-host.exe` with
`cargo build --release -p mirai-host`.

On Windows, `sdl3-sys` copies `SDL3.dll` into `target\release` when its build script runs.
If a cached target directory was pruned of files at that level while its build output
remains, `build.ps1`, `check.ps1` and `stage-preview.ps1` run `scripts/restore-sdl3.ps1`
to copy the DLL back from `target\release\build\sdl3-sys` before using the host.

### Title library

The title library needs your own legally obtained, decrypted dump of the Japanese
Project Mirai Deluxe ROM. Game files are gitignored and never shipped. Neither the host
nor the launcher downloads tools or game files automatically.

Install a C compiler (GCC or Clang) on PATH. Before the first `-Dll` build, fetch and build the pinned 3dsrecomp frontend once:

```pwsh
pwsh tools/3dsrecomp/pin.ps1
```

This clones the pinned 3dsrecomp checkout, applies the patches under
`tools/3dsrecomp/patches/`, and builds the frontend under `.build/tools/`.

```pwsh
pwsh scripts/build.ps1 -Dll -Rom "<path-to-your-dump.cci>"
```

Without `-Rom`, the default dump path is `rom/mirai.cci`. Generation and compilation
take several minutes and write
`.build/recomp/000400000014A800/000400000014A800.dll`. Use `-SkipHost` to build only
the library.

The title library embeds `overrides/`, so changing `overrides/` requires `-Dll`.
Changing `crates/` requires only the host build. Both artefacts must come from the same
tree.

### Freshness stamps

`scripts/build.ps1` records a content hash of each artefact's sources in
`.build/stamps.json`.

```pwsh
pwsh scripts/check-build.ps1
pwsh scripts/check-build.ps1 -HostOnly
```

The script exits with status 1 when an artefact is missing, stale, or has no stamp; it
exits 0 when both stamps match the current tree.

## Checks and tests

### Game-less checks

```pwsh
pwsh scripts/check.ps1
```

This is the same command CI runs. It does not need a ROM or the title library. It runs:

1. `cargo fmt --check` on the workspace crates (`mirai-host`, `host-ui`, `ctr-rom`,
   `core-link`, `title-mirai`)
2. `cargo clippy --release` on `mirai-host` and `host-ui`, with warnings treated as errors
3. `cargo test --release` on `mirai-host` and `host-ui`
4. `scripts/check-no-interp.ps1 -Release`, which builds `crates/core-link` as a staticlib
   and asserts that its symbols contain no CPU interpreter

The guardrail uses `llvm-nm`; the script looks on `PATH`, in rustup's
`llvm-tools-preview` component, and under `%ProgramFiles%\LLVM\bin`. If none has it,
install LLVM or run `rustup component add llvm-tools-preview`, or run
`pwsh scripts/check-no-interp.ps1 -Release -Nm <path>` directly. `check.ps1` also
accepts `-NoTest` and `-SkipGuardrail`.

Do not run `cargo fmt --all`: it would reformat the vendored upstream code under
`vendor/`, making updates to the upstream fork harder to review.

### Audio smoke tests (optional, needs the game)

With a built title library, you can run the headless audio tests:

```pwsh
pwsh scripts/audio-smoke.ps1 -Fast
pwsh scripts/audio-smoke.ps1
```

They feed scripted inputs from `scripts/audio-cases/` to the host, capture audio and
logs under `.scratch/smoke/`, and check stop frames, engine voice events, and minimum
RMS in fixed windows through `scripts/audio-compare.py`. `-Fast` runs the short title
screen case; the full run takes several minutes. These tests need the game's title
library and are not run in CI. Do not commit captures under `.scratch/`.

### Pre-commit hook

```pwsh
pwsh scripts/install-hooks.ps1
```

This sets `core.hooksPath` to `scripts/hooks`. The pre-commit hook runs
`pwsh scripts/check.ps1 -NoTest` (formatting, clippy, and the guardrail). Skip it once
with `git commit --no-verify`. Disable it with `git config --unset core.hooksPath`.

## Packaging and release candidates

The portable preview package is for players who do not have a development environment. It
contains `mirai-host.exe`, `SDL3.dll`, `tools\3dsrecomp.exe`, `overrides\`, the documentation and
license notices, plus a pinned LLVM-MinGW toolchain under `tools\toolchain\` that includes
`tools\toolchain\bin\clang.exe`. It contains no game files, ROM, keys, save data or generated
title library. A user installs only the Microsoft Visual C++ 2015–2022 Redistributable (x64)
and supplies their own decrypted dump.

A packaged build takes its compiler only from `tools\toolchain\bin\clang.exe`. When it starts the
recompiler, it sets `CC` to that absolute path and a `PATH` containing only
`tools\toolchain\bin` and the Windows system folders, so a compiler installed on the developer
machine does not leak in. Source builds keep using `CC` or the compilers found on `PATH`.

The commands below run from the repository root and need no game files. `scripts/build.ps1`
builds the host, `scripts/check.ps1` runs the checks, `tools/3dsrecomp/pin.ps1` builds the pinned
frontend, `scripts/prepare-toolchain.ps1` fetches and verifies the compiler, and
`scripts/package.ps1` assembles the candidate. Run them in this order:

```pwsh
pwsh scripts/build.ps1
pwsh scripts/check.ps1
pwsh tools/3dsrecomp/pin.ps1
pwsh scripts/prepare-toolchain.ps1
pwsh scripts/package.ps1 -Version v0.1.0-preview.1
```

`scripts/prepare-toolchain.ps1` downloads the pinned LLVM-MinGW (UCRT, Windows x64) archive,
checks its pinned size and SHA-256, and extracts it to `.build/toolchain` by default. It never
modifies an existing destination: a matching extraction is reused after an exact file-by-file
check, and a mismatch fails. The archive is cached under `.build/downloads`; `-Destination`
selects another folder, `-ArchivePath` uses a local archive and `-VerifyOnly` checks an existing
extraction.

`scripts/package.ps1` refuses to run when `dist/release` exists and is not empty, so old files
cannot enter a new candidate. It calls `scripts/stage-preview.ps1` to assemble an allow-listed
directory under `dist/preview-<id>`, adds the toolchain there, collects third-party license
texts under `licenses/`, writes the ZIP, validates it with `scripts/check-package.ps1` and
writes the checksum file. `stage-preview.ps1` alone is a local smoke-test layout, not a release.
The packaging command above produces:

- `dist/release/project-mirai-dx-recomp-v0.1.0-preview.1-windows-x64.zip`
- `dist/release/SHA256SUMS.txt`

Do not put game files, generated title libraries, local settings or other developer files in a
staging directory. `check-package.ps1` rejects forbidden names, unexpected files and content
mismatches, and smoke-tests the extracted host, recompiler and compiler.

### Workflow rehearsal and draft release

`.github/workflows/release.yml` runs the same commands on `windows-latest` without game files.
It has two triggers:

- **Manual rehearsal**: dispatch the `Release` workflow and enter a version such as
  `v0.1.0-preview.1`. Only the packaging job runs. It uploads the ZIP and `SHA256SUMS.txt` as
  the `release-package-<version>` artifact (kept for 14 days) and creates no release.
- **Tag draft**: pushing a `v*` tag runs the packaging job and then creates a GitHub **draft**
  release with the verified ZIP and `SHA256SUMS.txt`. The workflow verifies the checksum and tag
  before calling `gh release create ... --draft --verify-tag`. The draft is not public until a
  maintainer reviews it and publishes it.

The version must match `vMAJOR.MINOR.PATCH` or that form with a prerelease suffix. Rehearse the
workflow manually before pushing a tag. Local `dist/release` output, workflow artifacts and
draft releases are not published releases; do not describe them as released until the release
is public.

## Continuous integration

`.github/workflows/ci.yml` runs on `windows-latest` for pushes, pull requests, and
manual runs. It installs Rust with `rustfmt`, `clippy`, and `llvm-tools-preview`, then
builds the host with `pwsh scripts/build.ps1` and runs `pwsh scripts/check.ps1`. CI uses
no game files and does not run the audio smoke tests.

## Guidelines

- Never commit ROMs, decrypted dumps, keys, extracted game assets, or save files. Use
  the existing `.gitignore` entries for `/rom/`, `.build/`, and `.scratch/`.
- Keep changes focused, follow the surrounding style, and run `pwsh scripts/check.ps1`
  before opening a pull request.
- Leave `vendor/` alone unless you are updating its upstream pin.
- When changing `overrides/`, rebuild the title library with `-Dll`; when changing
  `crates/`, rebuild the host.
- Use the English issue templates for bugs and feature requests. Include your Windows
  and Rust versions, reproduction steps, and relevant logs with personal paths removed.

## License

Original code in this repository is released under the MIT License. Vendored code under
`vendor/` keeps its own licenses and attribution; see [third-party notices](THIRD_PARTY_NOTICES.md).
