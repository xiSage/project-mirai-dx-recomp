# Repository guidelines

Read `AGENTS.local.md` if present for workstation-specific instructions. Never commit it.

## Development

- Follow [CONTRIBUTING.md](CONTRIBUTING.md). Use English for shared code comments and keep the English and Simplified Chinese versions of public documentation in sync.
- Never commit or distribute game files, keys, extracted assets, generated title libraries, or private notes.
- Keep changes to vendored code separate from unrelated edits. Do not reformat the vendored workspace.

## Build and verify

- Always set `MIRAI_NO_AUDIO=1` in the child environment for scripted game runs, including windowed automation. Do not change the player's volume settings or mute the system.
- Run `pwsh scripts/build.ps1` to build the host. No game files are required.
- Changes to `overrides/` require rebuilding the title library. With a local game dump, prepare the tool once with `pwsh tools/3dsrecomp/pin.ps1`, then run `pwsh scripts/build.ps1 -Dll`.
- Check both artifacts with `pwsh scripts/check-build.ps1` or use `-HostOnly` for the host alone.
- Run `pwsh scripts/check.ps1` before committing. Report any checks that could not be run.
