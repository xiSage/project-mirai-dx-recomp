# ![Project Mirai DX Recomp](assets/brand/logo.svg)

《初音未来：未来计划 豪华版》（日版）的原生宿主运行时。宿主运行由
[3dsrecomp](https://github.com/fearkov/3dsrecomp) 提前重编译的游戏代码，并提供这款游戏需要的
窗口、输入、音频、GPU 和操作系统服务。它不是通用 3DS 模拟器：只实现这一款游戏用到的服务。

[English](README.md) · [用户指南](docs/user.zh-CN.md) · [User guide（英文）](docs/user.md)

## 预览状态

这是开发中的预览版。功能、设置和文件格式都可能变化，也还不是面向普通用户的成品。你可以
使用 Windows x64 便携预览包，也可以从源码树构建。两种形式都不包含游戏文件、ROM、解密密钥、
存档或生成的标题库。

便携包按候选版本组装。只有出现在项目的 Releases 页面并附带匹配的 `SHA256SUMS.txt` 时，才算
已发布版本；`dist/release/` 下的本地输出、工作流 artifact（产物）和草稿发布都不是公开版本。

## 需要准备

- Windows x64。构建脚本和启动器内的重编译流程都按 Windows 编写，其他平台不在脚本支持
  范围内。
- 使用便携包时需要 Microsoft Visual C++ 2015–2022 Redistributable (x64)。这是运行库，
  不是开发环境，也不随包提供。从源码构建则需要 [CONTRIBUTING.zh-CN.md](CONTRIBUTING.zh-CN.md)
  列出的工具链。
- 自己合法取得、已经**解密**的日版镜像，格式为 CCI、3DS、CIA 或 CXI。见
  [法律与游戏文件](#法律与游戏文件)。
- 支持 Vulkan 的显卡和驱动（默认构建使用 Vulkan 渲染器），以及用来发声的音频输出设备。

## 支持范围

| 项目 | 本次预览 |
| --- | --- |
| 作品 | 仅日版《未来计划 豪华版》：标题 ID `000400000014A800`，产品编号 `CTR-P-BRXJ` |
| 游戏文件 | 自己准备已解密的 CCI / 3DS / CIA / CXI 镜像，包含可执行代码和 RomFS |
| 平台 | Windows x64 |
| 宿主服务 | 这款游戏用到的系统服务：启动与文件访问、显示与 GPU 输出、HID 输入、音频输出和存档 |
| 存档 | 原游戏格式的存档写入磁盘；窗口模式持久保存，无窗口运行相互隔离 |
| 音频 | 流式音乐与试听、音效、语音均由宿主解码和混音 |
| 显示 | 单窗口或双窗口；上下堆叠、左右并排、大上、大下和单屏布局 |
| 输入 | 键盘、手柄、鼠标在触摸屏上的点击与拖动、手柄体感、可自定义按键 |
| 设置 | 启动器和设置页内置九种语言，也可以添加自定义语言文件 |
| 不支持 | 其他地区版本、其他游戏、加密镜像、实体卡带、在线功能、3DS HOME 菜单和系统小程序 |

这张表说明宿主实现了哪些部分，并不保证每种游戏模式在每台机器上都能正常运行。

## 快速开始

### 便携预览包

便携包不需要开发环境：不用安装 Rust、Visual Studio、Windows SDK、CMake、PowerShell 构建
脚本或单独的 C 编译器。包内带有重编译器 `tools\3dsrecomp.exe` 和固定在 `tools\toolchain\` 下的 C 工具链，
其中包括 `tools\toolchain\bin\clang.exe`。包内不包含游戏文件或标题库，启动器也不会下载它们。

把压缩包解到你有写入权限的目录，保留文件和文件夹结构，运行 `mirai-host.exe`。点
**Choose file and recompile**（选择文件并重编译），选中自己解密的日版镜像，等后台重编译完成。
启动器会记住这个文件并显示游戏预览，之后点 **Start game**（开始游戏）即可。以后再启动会直接
复用已经构建好的标题库。

便携版宿主重编译时只用 `tools\toolchain\bin\clang.exe`，不使用 `CC` 或 `PATH` 里的编译器，
也不会运行源码流程的脚本。`mirai-host.exe` 旁边要保留 `tools\3dsrecomp.exe`、
`tools\toolchain\` 和 `overrides` 文件夹。生成的标题库放在用户缓存里，不放在仓库的 `.build`
文件夹。两种布局见[用户指南](docs/user.zh-CN.md#文件位置)。

### 从源码构建

前置依赖与完整构建步骤见 [CONTRIBUTING.zh-CN.md](CONTRIBUTING.zh-CN.md)。简言之，在 Windows
上准备好 Git、PowerShell 7、当前稳定版 Rust、MSVC 工具链、CMake 和 C 编译器：

```pwsh
# 1. 构建宿主
pwsh scripts/build.ps1

# 2. 首次使用前获取并构建固定版本的 3dsrecomp 前端
pwsh tools/3dsrecomp/pin.ps1

# 3. 启动宿主（打开启动器）
.\target\release\mirai-host.exe
```

宿主和启动器都不会下载重编译器或游戏文件；在源码仓库里，要自己先运行一次 `pin.ps1`，再做
第一次重编译。

在启动器里点 **Choose file and recompile**（选择文件并重编译），选中自己解密的日版镜像，等
后台重编译完成。启动器会记住这个文件并显示游戏预览，之后点 **Start game**（开始游戏）即可。
以后再启动会直接复用已经构建好的标题库。也可以在命令行构建标题库：
`pwsh scripts/build.ps1 -Dll -Rom "<镜像路径>"`。

`--play` 跳过启动器，直接开始游戏。`--headless` 不打开窗口，用于脚本和诊断。

## 操作

键盘默认绑定如下，所有按键都能在设置页里改：

| 3DS 按键 | 键盘 | 3DS 按键 | 键盘 |
| --- | --- | --- | --- |
| A / B / X / Y | L / K / I / J | L / R | Q / E |
| Start / Select | Enter / Backspace | 十字键 | W / S / A / D |
| 摇杆 | 方向键 | | |

手柄默认开启（按位置对应面部按键，另有肩键、Start/Back、十字键和左摇杆）。鼠标相当于触摸
下屏的一根手指。游戏中按 `Esc` 或 `F10`（手柄 Guide 键）打开设置；`F11` 切换全屏，`F1`
轮换屏幕布局，`F2` 在单窗口和双窗口之间切换，`F3` 轮换窗口倍率。完整的操作和设置说明见
[用户指南](docs/user.zh-CN.md)。

## 存档

窗口模式下，宿主把存档放在 `%LOCALAPPDATA%\mirai-dx\data\saves\000400000014A800`，启动时会
打印实际目录 `archive: save directory ...`。备份进度时先退出游戏，再复制整个目录。设置环境
变量 `MIRAI_ARCHIVE_DIR` 可以改用其他目录；无窗口运行如果没有设置它，只把存档放在内存里，
不会动你的真实存档。

## 诊断

`MIRAI_LOG`、`MIRAI_INPUT`、`MIRAI_STOP_AT`、`MIRAI_NO_AUDIO`、`MIRAI_WAV`、
`MIRAI_SOUND_LOG`、`MIRAI_VIDEO_LOG`、`MIRAI_FRAME_LOG` 等环境变量可打开日志、脚本输入、
音频录制和画面采样。[用户指南](docs/user.zh-CN.md#诊断与自动化)列出了常用开关、命令行选项和
输入脚本写法。

## 法律与游戏文件

本仓库和便携包都不包含游戏、ROM、解密密钥、游戏素材或生成的游戏代码。使用宿主前需要你
自己合法拥有日版游戏，并自行导出已解密的镜像；不要下载或分享他人导出的镜像。解密由你自行
负责，也受你所在地区的法律约束。本项目不提供密钥或解密工具。

本仓库的原创代码以 MIT 许可证发布（见 [LICENSE](LICENSE)）。引入的第三方组件沿用各自的
许可证，见 [THIRD_PARTY_NOTICES.zh-CN.md](THIRD_PARTY_NOTICES.zh-CN.md)。《未来计划 豪华版》
及其角色归各自权利人所有，本项目与权利人没有关联，也未获其认可。

## 参与贡献与更多文档

- [参与贡献](CONTRIBUTING.zh-CN.md) · [Contributing（英文）](CONTRIBUTING.md)
- [第三方声明](THIRD_PARTY_NOTICES.zh-CN.md) · [Third-party notices（英文）](THIRD_PARTY_NOTICES.md)
- [用户指南](docs/user.zh-CN.md) · [User guide（英文）](docs/user.md)
