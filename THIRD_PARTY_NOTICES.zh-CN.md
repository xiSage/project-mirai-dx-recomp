# 第三方组件声明

本仓库收录并改编了第三方软件和数据。本文件记录这些组件的来源、版权声明和许可条款，不改动它们各自的许可。

项目自有代码的许可单独规定，见 [LICENSE](LICENSE)。本文件不改变项目自有代码或任何第三方组件的许可。

## 一、Zakuro（`vendor/zakuro`）

- 上游：<https://github.com/fearkov/zakuro>
- 固定提交：`fdf67b29b6398a7ad0dc2309b09ea4c03c45e9d8`（工作区版本 0.2.32）
- 许可：MIT
- 版权：Copyright (c) 2026 fearkov

`vendor/zakuro` 包含 `zakuro-common`、`zakuro-fs`、`zakuro-cpu`、`zakuro-gpu`、`zakuro-core`，以及本仓库从 `zakuro-cpu` 拆出的 `zakuro-interp`。这份拷贝改自上游：未收录上游前端 crate，`recomp-abi` 依赖改为指向 `vendor/recomp-abi`，CPU 解释器拆到 `zakuro-interp`，另有部分代码按计划删除。上游的版权与许可声明保留在 [vendor/zakuro/LICENSE.zakuro](vendor/zakuro/LICENSE.zakuro)，全文如下。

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

## 二、recomp-abi（`vendor/recomp-abi`）

- 上游：<https://github.com/fearkov/3dsrecomp>
- 固定提交：`4b6de5d884b0d8bc337e16c07b84a0824e55a0e1`
- 来源目录：`abi/`
- 许可：MIT，上游在根 `Cargo.toml` 和 `abi/Cargo.toml` 中声明
- 版权声明：上游未提供

这些文件不是上游原样副本，而是以固定提交的上游 `abi/` 为基础，由本项目作了修改：

- `recomp.h` 包含 `tools/3dsrecomp/patches/0003-host-interface.patch` 记录的宿主接口改动，包括宿主 hook、`<stdio.h>` 和 `<stdlib.h>` 头文件，以及 NaN 位置调试探针。
- `src/lib.rs` 在 `Host` 中增加了对应的 `hook` 字段。
- `Cargo.toml` 增加了本地的 `[workspace]` 标记，让这个目录成为独立的 workspace 根。

上游在清单中声明 `license = "MIT"`，但截至 2026-12-27 既没有提供 LICENSE 文件，也没有版权行；固定提交的上游仓库中同样没有 `LICENSE`、`COPYING` 或 `NOTICE` 文件。因此，上游部分的版权持有人和年份无法从上游资料确定，需要向上游确认。

上游声明的 MIT 条款如下。版权行按上游未提供处理，未由本仓库补填。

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

## 三、改编到本项目的代码

`vendor/` 之外还有以下文件改编自上述上游项目。相关上游的版权与许可条款（第一节、第二节）继续适用。

- `crates/ctr-rom/src/lib.rs` 改编自 `fearkov/3dsrecomp` 固定提交 `4b6de5d884b0d8bc337e16c07b84a0824e55a0e1` 的 `src/rom.rs`。上游声明 MIT，但没有 LICENSE 文件和版权行，情况同第二节。
- `crates/host/src/audio/` 的声音与混音移植改编自 Zakuro 的 `dsp_voices` 和 `dsp_mixer` 模块（MIT，Copyright (c) 2026 fearkov，见第一节）。
- `tools/3dsrecomp/patches/` 是本项目为上游 3dsrecomp 编写的补丁，构建时应用到单独拉取的上游固定提交上。本仓库不存放 3dsrecomp 源码树；被补丁修改的上游代码仍按上游声明的 MIT 条款授权，情况同第二节。

## 四、数据与参考资料

本分支不包含上游社区金手指数据库。共享字体字符集独立生成：取 EUC-JP 双字节（两个字节均为 0xA1–0xFE）和 CP932 扩展行 0x8740–0x879E 中的有效字符，按 Unicode 码点排序去重。不包含游戏字体。

Zakuro 将 Citra、Azahar、3dbrew 和 Luma3DS 列为技术参考。各项目保留原有许可，引用不代表获得这些项目的背书或代码再分发许可。

## 五、其他第三方依赖

`Cargo.lock` 锁定的第三方 crate，以及构建时由这些 crate 引入的原生库（例如 SDL3 系列库），不在 `vendor/` 下，也没有在本文件逐项列出。它们各自的版权和许可声明随对应包分发；分发二进制或源码包时，应按这些包的要求随附声明和许可全文。
