# License materials

`scripts/collect-licenses.ps1` copies the license files shipped with each package.
Some published crates leave their license files out of the package archive, and some
packages carry third-party notices only inside data files. For those, the script reads
the matching `<name>-<version>` directory here and records the material in the generated
manifest.

These files are license texts only. They are copied verbatim from the upstream repository
at the commit recorded in the crate's `.cargo_vcs_info.json`, unless noted otherwise.

| Material directory | Source |
| --- | --- |
| `egui-0.38.0`, `ecolor-0.38.0`, `emath-0.38.0`, `epaint-0.38.0`, `egui_system_font_provider-0.38.0`, `epaint_default_fonts-0.38.0` | `https://github.com/emilk/egui` at `21a8dcf42b84f2e8cbdcfd8b2b414488535d0d67` (`LICENSE-MIT`, `LICENSE-APACHE`) |
| `accesskit-0.25.2` | `https://github.com/AccessKit/accesskit` at `f3026222559c7f5f46d8f25cb7404de68eb149f0` (`LICENSE-APACHE`, `LICENSE-MIT`, `LICENSE.chromium`) |
| `dasp_sample-0.11.0` | `https://github.com/rustaudio/sample` at `97c3bb9b2363c0b46ac1633858bf1054fd02a980` (`LICENSE-APACHE`, `LICENSE-MIT`) |
| `profiling-1.0.18` | `https://github.com/aclysma/profiling` at `8271551172eb6fa4cba47369aedd93790c623df9` (`LICENSE-APACHE`, `LICENSE-MIT`) |
| `spirv-0.4.0+sdk-1.4.341.0` | `https://github.com/gfx-rs/rspirv` at `8afc3d0ac8e158128cd1410bb2e4b4c26ab11bb4` (`LICENSE`) |
| `recomp-abi-0.1.0`, `recomp3ds-0.1.0` | MIT terms declared in the upstream `Cargo.toml` files; upstream provides no LICENSE file and no copyright line. The text matches the MIT terms in `THIRD_PARTY_NOTICES.md`. |
| `read-fonts-0.46.0` | Adobe BSD-style notice text from the package's `data/glyphlist.txt` and `data/zapfdingbats.txt` headers (identical in both files; `LICENSE.adobe-glyph-list`). |
