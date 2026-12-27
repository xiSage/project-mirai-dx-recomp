# Contributing to Project Mirai DX Recomp

[中文](CONTRIBUTING.zh-CN.md)

This project hosts code that 3dsrecomp generates from Project Mirai
Deluxe (Japanese release). The repository does not contain the game, a ROM, or decrypted
game assets. Original code in this repository is released under the MIT License.

## Requirements

- Windows 10 or 11 (x64), Git, and PowerShell 7 (`pwsh`)
- Current stable Rust with the MSVC toolchain, installed through rustup
- Visual Studio Build Tools with the MSVC C++ toolchain and CMake; the `sdl3` dependency
  builds SDL3 from source
- `llvm-nm` for the no-interpreter guardrail: `rustup component add llvm-tools-preview`
  is enough, or install LLVM
- Python 3 through `uv`, only for the optional audio checks

Run the commands below from the repository root.

## Build

Game files are not needed to build the host or to run the checks in the next section.

### Host

```pwsh
pwsh scripts/build.ps1
```

This builds `target\release\mirai-host.exe` with
`cargo build --release -p mirai-host`.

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

### Test a standalone layout

After building the host and pinned frontend, run `pwsh scripts/stage-preview.ps1`.
Launch the staged executable from another working directory. The script copies an
explicit list of files to a new folder under `dist/`, never a game or generated title
library. This is a local test, not a release: a C compiler is still required, and
binary dependency notices must be reviewed before distribution.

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
