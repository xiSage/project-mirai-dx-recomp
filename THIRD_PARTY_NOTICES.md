# Third-Party Notices

This repository includes and adapts third-party software and data. This file records their origins, copyright notices, and license terms. It does not change the licenses of those components.

The license for the project's own code is stated separately in [LICENSE](LICENSE). Nothing in this file grants or changes a license for the project's own code or for any third-party component.

## 1. Zakuro (`vendor/zakuro`)

- Upstream: <https://github.com/fearkov/zakuro>
- Pinned revision: `fdf67b29b6398a7ad0dc2309b09ea4c03c45e9d8` (workspace version 0.2.32)
- License: MIT
- Copyright: Copyright (c) 2026 fearkov

The vendored tree contains `zakuro-common`, `zakuro-fs`, `zakuro-cpu`, `zakuro-gpu`, and `zakuro-core`, together with `zakuro-interp`, which was split out of `zakuro-cpu` in this repository. The copy is modified from upstream: the front-end crate is not included, the `recomp-abi` dependency points to `vendor/recomp-abi`, the CPU interpreter was moved into `zakuro-interp`, and some code has been removed in staged cleanups. The upstream copyright and permission notice is kept in [vendor/zakuro/LICENSE.zakuro](vendor/zakuro/LICENSE.zakuro) and reproduced below.

```text
MIT License

Copyright (c) 2026 fearkov

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## 2. recomp-abi (`vendor/recomp-abi`)

- Upstream: <https://github.com/fearkov/3dsrecomp>
- Pinned revision: `4b6de5d884b0d8bc337e16c07b84a0824e55a0e1`
- Source directory: `abi/`
- License: MIT, declared by upstream in its root `Cargo.toml` and `abi/Cargo.toml`
- Copyright notice: not stated upstream

These files are not an unmodified upstream copy. They are based on upstream `abi/` at the pinned revision and include local changes made by this project:

- `recomp.h` has the host interface changes recorded in `tools/3dsrecomp/patches/0003-host-interface.patch`, including the host hook, the `<stdio.h>` and `<stdlib.h>` includes, and the NaN-site debug probe.
- `src/lib.rs` adds the matching `hook` field to `Host`.
- `Cargo.toml` adds the local `[workspace]` marker that makes this directory its own workspace root.

Upstream declares `license = "MIT"` in its manifests, but as of 2026-12-27 it provides neither a LICENSE file nor a copyright line; the pinned upstream revision contains no `LICENSE`, `COPYING`, or `NOTICE` file either. The copyright holder and year for the upstream portions are therefore not established by upstream and need to be confirmed there.

The MIT terms declared by upstream are reproduced below. No copyright line has been added on behalf of upstream.

```text
MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## 3. Code adapted into this project

The following files outside `vendor/` contain code adapted from the upstream projects above. Their upstream notices and the license terms in sections 1 and 2 continue to apply.

- `crates/ctr-rom/src/lib.rs` is adapted from `src/rom.rs` of `fearkov/3dsrecomp` at revision `4b6de5d884b0d8bc337e16c07b84a0824e55a0e1`. Upstream declares MIT but provides no LICENSE file or copyright notice, as described in section 2.
- The audio port in `crates/host/src/audio/` is adapted from Zakuro's `dsp_voices` and `dsp_mixer` modules (MIT, Copyright (c) 2026 fearkov; see section 1).
- `tools/3dsrecomp/patches/` contains patches written by this project for upstream 3dsrecomp. They are applied at build time to a separately fetched checkout at the pinned revision above. The repository does not store the 3dsrecomp source tree; the patched upstream code remains under upstream's MIT declaration, as described in section 2.

## 4. Data and references

This fork omits the upstream community cheat database. The shared-font character set is generated independently from valid EUC-JP pairs (both bytes 0xA1–0xFE) and CP932 extension row 0x8740–0x879E, sorted and deduplicated by Unicode code point. No game font is included.

Zakuro credits Citra, Azahar, 3dbrew and Luma3DS as technical references. Those projects retain their respective licenses; references do not imply endorsement or a license to redistribute their code.

## 5. Other third-party dependencies

Third-party crates locked in `Cargo.lock`, and native libraries brought in by those crates at build time (for example the SDL3 family), are not under `vendor/` and are not itemized in this file. Their copyright and license notices ship with the respective packages. Anyone distributing binaries or source bundles must include the notices and license texts required by those packages.
