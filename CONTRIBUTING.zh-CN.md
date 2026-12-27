# 参与 Project Mirai DX Recomp 开发

[English](CONTRIBUTING.md)

本项目为 Project Mirai Deluxe（日版）的重编译代码提供运行环境。仓库不包含游戏
本体、ROM 或解密后的游戏资源。本仓库的原创代码采用 MIT 许可。

玩家不需要这套开发环境：便携预览包自带宿主、重编译器和编译器。候选包和维护者流程见
[打包与候选版本](#打包与候选版本)。本文说明从源码构建、检查和打包。

## 环境要求

- Windows 10 或 11（x64）、Git 和 PowerShell 7（`pwsh`）
- 通过 rustup 安装的当前稳定版 Rust，使用 MSVC 工具链
- Visual Studio Build Tools 中的 MSVC C++ 工具链和 CMake；`sdl3` 依赖会从源码编译
  SDL3
- 解释器符号检查需要 `llvm-nm`：运行 `rustup component add llvm-tools-preview` 即可，
  也可以安装 LLVM
- 只有可选的音频检查需要 Python 3，统一通过 `uv` 调用

以下命令都在仓库根目录执行。

使用便携包不需要上述任何开发工具。它需要 Windows x64、Microsoft Visual C++
2015–2022 Redistributable (x64)、支持 Vulkan 的显卡和音频输出设备，以及玩家自己解密的
镜像。详见[打包与候选版本](#打包与候选版本)。

## 构建

编译宿主和运行下一节的检查都不需要游戏文件。

### 宿主

```pwsh
pwsh scripts/build.ps1
```

脚本执行 `cargo build --release -p mirai-host`，产物是
`target\release\mirai-host.exe`。

在 Windows 上，`sdl3-sys` 的构建脚本运行时会把 `SDL3.dll` 复制到 `target\release`。如果
缓存清理删除了这一层的文件却保留了编译产物，`build.ps1`、`check.ps1` 和
`stage-preview.ps1` 会先运行 `scripts/restore-sdl3.ps1`，从
`target\release\build\sdl3-sys` 把 DLL 复制回来，再使用宿主。

### 标题库

标题库需要你自己合法提取的日版 Project Mirai Deluxe 已解密镜像。游戏文件已被
gitignore 排除，也不会随仓库分发。宿主和启动器都不会自动联网下载工具或游戏文件。

先将 C 编译器（GCC 或 Clang）加入 PATH。第一次用 `-Dll` 构建前，手动获取并编译固定版本的 3dsrecomp 前端：

```pwsh
pwsh tools/3dsrecomp/pin.ps1
```

脚本克隆固定版本的 3dsrecomp，应用 `tools/3dsrecomp/patches/` 下的补丁，并把前端
编译到 `.build/tools/`。

```pwsh
pwsh scripts/build.ps1 -Dll -Rom "<path-to-your-dump.cci>"
```

不传 `-Rom` 时，默认读取 `rom/mirai.cci`。生成和编译需要几分钟，产物写到
`.build/recomp/000400000014A800/000400000014A800.dll`。只构建标题库时加
`-SkipHost`。

标题库内嵌 `overrides/`，因此改动 `overrides/` 后必须加 `-Dll` 重建；改动 `crates/`
只需要重建宿主。两个产物必须来自同一份源码。

### 产物新鲜度

`scripts/build.ps1` 把每个产物所用源码的内容哈希记在 `.build/stamps.json`。

```pwsh
pwsh scripts/check-build.ps1
pwsh scripts/check-build.ps1 -HostOnly
```

产物缺失、落后或没有记录时，脚本以状态 1 退出；两个产物都与当前源码一致时以 0
退出。

## 检查与测试

### 无需游戏的检查

```pwsh
pwsh scripts/check.ps1
```

CI 运行的就是这条命令，不需要 ROM 或标题库。它依次执行：

1. 对工作区各 crate（`mirai-host`、`host-ui`、`ctr-rom`、`core-link`、
   `title-mirai`）运行 `cargo fmt --check`
2. 对 `mirai-host` 和 `host-ui` 运行 `cargo clippy --release`，警告按错误处理
3. 对 `mirai-host` 和 `host-ui` 运行 `cargo test --release`
4. 运行 `scripts/check-no-interp.ps1 -Release`：把 `crates/core-link` 编成静态库，
   断言符号里不含 CPU 解释器

第 4 步需要 `llvm-nm`。脚本会依次查找 `PATH`、rustup 的 `llvm-tools-preview`
组件和 `%ProgramFiles%\LLVM\bin`。都找不到时，请安装 LLVM，或运行
`rustup component add llvm-tools-preview`，也可以直接执行
`pwsh scripts/check-no-interp.ps1 -Release -Nm <path>`。`check.ps1` 还接受 `-NoTest`
和 `-SkipGuardrail`。

不要运行 `cargo fmt --all`，以免重排 `vendor/` 里的上游代码，给后续审查上游变更增加难度。

### 音频冒烟测试（可选，需要游戏）

准备好标题库后，可以运行无窗口音频测试：

```pwsh
pwsh scripts/audio-smoke.ps1 -Fast
pwsh scripts/audio-smoke.ps1
```

测试把 `scripts/audio-cases/` 里的输入脚本交给宿主，把录音和日志写到
`.scratch/smoke/`，再通过 `scripts/audio-compare.py` 检查停止帧、引擎语音事件和若干
固定窗口的最低 RMS。`-Fast` 只跑较短的标题画面用例；完整运行需要几分钟。这些测试
依赖游戏的标题库，CI 不运行它们。不要提交 `.scratch/` 下的录音和日志。

### 提交钩子

```pwsh
pwsh scripts/install-hooks.ps1
```

脚本把 `core.hooksPath` 设为 `scripts/hooks`。pre-commit 钩子运行
`pwsh scripts/check.ps1 -NoTest`，即格式检查、clippy 和解释器符号检查。单次跳过用
`git commit --no-verify`；停用用 `git config --unset core.hooksPath`。

## 打包与候选版本

便携预览包面向没有开发环境的玩家。包内包含 `mirai-host.exe`、`SDL3.dll`、
`tools\3dsrecomp.exe`、`overrides\`、文档和许可声明，以及固定在 `tools\toolchain\` 下的
LLVM-MinGW 工具链，其中包括 `tools\toolchain\bin\clang.exe`。包内不包含游戏文件、ROM、
密钥、存档或生成的标题库。用户只需安装 Microsoft Visual C++ 2015–2022 Redistributable
(x64)，并自备解密的镜像。

打包版只从 `tools\toolchain\bin\clang.exe` 取编译器。启动重编译器时，宿主把 `CC` 设为该
绝对路径，并把 `PATH` 设为只含 `tools\toolchain\bin` 和 Windows 系统目录，因此开发机上的
编译器不会混入。源码构建仍按 `CC` 或 `PATH` 上的编译器查找。

以下命令在仓库根目录执行，不需要游戏文件。`scripts/build.ps1` 构建宿主，
`scripts/check.ps1` 运行检查，`tools/3dsrecomp/pin.ps1` 构建固定版本的前端，
`scripts/prepare-toolchain.ps1` 获取并校验编译器，`scripts/package.ps1` 组装候选包。
按这个顺序运行：

```pwsh
pwsh scripts/build.ps1
pwsh scripts/check.ps1
pwsh tools/3dsrecomp/pin.ps1
pwsh scripts/prepare-toolchain.ps1
pwsh scripts/package.ps1 -Version v0.1.0-preview.1
```

`scripts/prepare-toolchain.ps1` 下载固定版本的 LLVM-MinGW（UCRT，Windows x64）压缩包，
核对固定的大小和 SHA-256，默认解压到 `.build/toolchain`。它不会修改已有的目标目录：内容与
压缩包逐文件一致时直接复用，不一致则报错。压缩包缓存在 `.build/downloads`；`-Destination`
可指定其他目录，`-ArchivePath` 使用本地压缩包，`-VerifyOnly` 核对已有解压目录。

`scripts/package.ps1` 在 `dist/release` 存在且非空时拒绝运行，避免旧文件混入新候选包。它
调用 `scripts/stage-preview.ps1`，在 `dist/preview-<id>` 下按允许清单组装目录，并在其中
加入工具链；随后把第三方许可文本收集到 `licenses/`，写出 ZIP，用
`scripts/check-package.ps1` 校验，并写校验文件。单独运行 `stage-preview.ps1` 得到的只是
本地冒烟测试目录，不是发布版本。上面的打包命令会生成：

- `dist/release/project-mirai-dx-recomp-v0.1.0-preview.1-windows-x64.zip`
- `dist/release/SHA256SUMS.txt`

不要把游戏文件、生成的标题库、本地设置或其他开发文件放进打包目录。`check-package.ps1`
会拒绝禁用名称、意外文件和内容不一致，并对解压出的宿主、重编译器和编译器做冒烟测试。

### 工作流演练与标签草稿

`.github/workflows/release.yml` 在 `windows-latest` 上执行同样的命令，不使用游戏文件。它
有两个触发方式：

- **手动演练**：手动运行 `Release` 工作流并输入版本，例如 `v0.1.0-preview.1`。只运行打包
  作业，把 ZIP 和 `SHA256SUMS.txt` 作为 `release-package-<version>` artifact（产物）上传，
  保留 14 天，不创建 Release。
- **标签草稿**：推送 `v*` 标签会运行打包作业，然后用校验过的 ZIP 和 `SHA256SUMS.txt` 创建
  GitHub **草稿** Release。工作流先核对校验和与标签，再调用
  `gh release create ... --draft --verify-tag`。草稿要由维护者检查并手动发布后才会公开。

版本必须符合 `vMAJOR.MINOR.PATCH` 或带预发布后缀的同一形式。推送标签前先手动演练工作流。
本地 `dist/release` 输出、工作流 artifact 和草稿发布都不是已发布的版本；发布公开之前，
不要把它们写成已发布。

## 持续集成

`.github/workflows/ci.yml` 在推送、拉取请求和手动触发时运行于 `windows-latest`。
它安装带 `rustfmt`、`clippy` 和 `llvm-tools-preview` 的 Rust，先用
`pwsh scripts/build.ps1` 构建宿主，再执行 `pwsh scripts/check.ps1`。CI 不使用任何
游戏文件，也不运行音频冒烟测试。

## 贡献约定

- 不要提交 ROM、已解密镜像、密钥、提取出的游戏资源或存档。相关目录已经写进
  `.gitignore`：`/rom/`、`.build/` 和 `.scratch/`。
- 改动尽量集中，沿用周围代码的风格，提交拉取请求前运行
  `pwsh scripts/check.ps1`。
- 除非更新上游固定版本，否则不要修改 `vendor/`。
- 改 `overrides/` 后用 `-Dll` 重建标题库；改 `crates/` 后重建宿主。
- 问题和功能建议请使用英文问题模板填写，并附上 Windows 和 Rust 版本、复现步骤
  以及去掉个人路径的日志。

## 许可

本仓库的原创代码采用 MIT 许可。`vendor/` 下的第三方代码沿用各自的许可和署名，
详见[第三方组件声明](THIRD_PARTY_NOTICES.zh-CN.md)。
