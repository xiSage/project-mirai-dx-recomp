# 用户指南

本指南说明如何使用 **Project Mirai DX Recomp** 当前预览版，适用于 Windows x64 便携预览包，
也适用于从源码构建的副本。它是《初音未来：未来计划 豪华版》（日版）的原生 Windows 宿主：
运行由 3dsrecomp 提前重编译好的游戏代码，不是通用 3DS 模拟器，只实现这款游戏用到的系统服务。

[English](user.md) · [README](../README.zh-CN.md)

## RecompLauncher

在 RecompLauncher 中启用开发者工具，用 **Add a build** 选择解压后的 Windows 便携包目录，
不要选择源码目录。在 Easy Setup 中选择自己的日版已解密 `.cci`、`.cia` 或 `.cxi` 文件。
首次构建可能需要几分钟。请保留原文件，点击 Play 后会跳过宿主启动器，但仍需从原文件读取游戏数据。
游戏页面可调整渲染倍率和帧率。Easy Setup 将 `config.toml`、`saves/` 和 `build/` 放在启动器的游戏数据目录下，
不会自动导入独立运行时的存档。只有 `saves/` 标记为需要备份。

## 状态与运行条件

- 项目处于开发中的预览阶段。功能、设置和文件格式都可能变化。
- 便携包按候选版本组装。只有出现在项目的 Releases 页面并附带匹配的 `SHA256SUMS.txt` 时，
  才算已发布版本；`dist/release/` 下的本地输出、工作流 artifact（产物）和草稿发布都不是
  公开版本。
- 便携包面向 Windows x64，需要 Microsoft Visual C++ 2015–2022 Redistributable (x64)、
  支持 Vulkan 的显卡和驱动，以及用来发声的音频输出设备。它不需要 Rust、Visual Studio、
  Windows SDK、CMake、PowerShell 构建脚本或单独安装的 C 编译器；包内带有重编译器和
  编译器，包括
  `tools\toolchain\bin\clang.exe`。包内不包含游戏文件、ROM、密钥、存档或标题库。
- 从源码构建的副本需要 [CONTRIBUTING.zh-CN.md](../CONTRIBUTING.zh-CN.md) 列出的开发工具链，
  也需要同样的显卡、音频和游戏文件条件。构建脚本和启动器内的重编译流程按 Windows 编写。
- 宿主和启动器都不会下载重编译器或任何游戏文件。便携包自带重编译器和编译器；从源码构建时，
  先用 `tools/3dsrecomp/pin.ps1` 构建重编译器。
- 需要自己合法取得、已经解密的日版镜像。见[法律与游戏文件](#法律与游戏文件)。

## 支持范围

| 项目 | 支持情况 |
| --- | --- |
| 作品 | 仅日版《未来计划 豪华版》：标题 ID `000400000014A800`，产品编号 `CTR-P-BRXJ` |
| 游戏文件 | 已解密、包含游戏代码和 RomFS 的 CCI、3DS、CIA 或 CXI 镜像 |
| 平台 | Windows x64 |
| 启动器与设置 | 选择游戏文件、后台重编译、游戏预览、设置页、九种内置语言和自定义语言文件 |
| 显示 | 单窗口或双窗口、多种布局、窗口缩放、全屏、锐利/平滑/像素化过滤、渲染倍率 |
| 帧率 | 默认保持原始节奏；可跨场景启用高帧率 |
| 音频 | 由宿主自己的解码器和混音器播放音乐流与试听、音效和语音；可选输出设备和缓冲大小 |
| 输入 | 键盘、手柄、鼠标模拟下屏触摸、手柄体感模拟倾斜主机 |
| 存档 | 窗口模式把原游戏存档写入磁盘；无窗口运行可指定持久存档目录 |
| 不支持 | 其他地区版本或其他游戏、加密镜像、实体卡带、在线服务、3DS HOME 菜单和系统小程序 |

宿主实现了这款游戏用到的系统服务，但这不代表每种游戏模式、每种机器配置都能正常工作。

## 构建与启动

### 便携包

把整个压缩包解到你有写入权限的目录，运行 `mirai-host.exe`，当前工作目录不影响启动。要保留
目录结构：`tools\3dsrecomp.exe`、`tools\toolchain\` 和 `overrides\` 必须留在宿主旁边。包内
有重编译器、`SDL3.dll`，以及固定在 `tools\toolchain\` 下的 C 工具链，其中包括
`tools\toolchain\bin\clang.exe`。

不需要构建步骤或开发环境。启动器重编译镜像时，便携版宿主把 `tools\toolchain\bin\clang.exe`
作为编译器传给重编译器，并给重编译器一个只含 `tools\toolchain\bin` 和 Windows 系统目录的
`PATH`，不使用 `CC`，也不使用用户 `PATH` 里的编译器。机器上仍须安装 Microsoft Visual
C++ 2015–2022 Redistributable (x64)。包内不包含游戏文件或标题库。

### 从源码构建

按 [CONTRIBUTING.zh-CN.md](../CONTRIBUTING.zh-CN.md) 的说明构建宿主和标题库。在仓库根目录的
PowerShell 中：

```pwsh
pwsh scripts/build.ps1                          # 构建宿主
pwsh tools/3dsrecomp/pin.ps1                    # 首次执行：获取并构建重编译器前端
.\target\release\mirai-host.exe                 # 打开启动器
```

也可以不打开启动器，直接构建标题库：

```pwsh
pwsh scripts/build.ps1 -Dll -Rom "<镜像路径>"
```

### 文件位置

宿主按 `mirai-host.exe` 所在的位置找文件，不使用当前工作目录。若可执行文件旁边有
`tools\3dsrecomp.exe` 或 `overrides\`，就按打包好的目录处理。否则，位于
`<仓库>\target\...` 下、且仓库里有 `tools/3dsrecomp\pin.ps1` 和 `overrides\` 的可执行文件，
属于源码仓库。

| | 源码仓库 | 打包好的目录 |
| --- | --- | --- |
| 重编译器 | `.build\tools\3dsrecomp\target\release\3dsrecomp.exe`，由 `pwsh tools/3dsrecomp/pin.ps1` 构建 | 宿主旁边的 `tools\3dsrecomp.exe` |
| C 编译器 | 设置了 `CC` 时用它；否则依次尝试 `PATH` 上能运行的 `gcc`、`clang`、`cc` | 宿主旁边的 `tools\toolchain\bin\clang.exe`；不使用 `CC`，也不在 `PATH` 上查找编译器 |
| 覆盖代码 | 仓库里的 `overrides\` | 宿主旁边的 `overrides\` |
| 标题库 | `.build\recomp\000400000014A800\000400000014A800.dll`；这个文件不存在时，接着尝试 `%APPDATA%\3dsrecomp\000400000014A800.dll` | `%LOCALAPPDATA%\mirai-dx\cache\<版本>\recomp\000400000014A800\000400000014A800.dll` |

`<版本>` 是**关于**页显示的宿主版本。`--lib` 会完全代替上面的标题库查找。

游戏镜像优先取 `--rom`，其次取启动器记住的文件；两者都没有时，源码仓库在仓库里找
`rom\mirai.cci`，打包好的目录在可执行文件旁边找。

### 启动器

不带参数运行 `mirai-host.exe` 会打开启动器。有了可用的标题库后，启动器会显示从游戏 banner
和图标生成的标题预览。

1. 点 **Choose file and recompile**（选择文件并重编译），选中自己解密的日版镜像。启动器会
   检查文件并在后台开始重编译，可能需要几分钟。编译期间可以打开 **Settings**（设置）。如果
   编译还没结束就关闭启动器，宿主会等编译完成再退出。启动器不会下载重编译器或编译器：
   便携包自带二者，从源码构建时先用 `pwsh tools/3dsrecomp/pin.ps1` 构建重编译器。
2. 重编译出的库通过校验后才会替换旧库。编译失败时，原来可用的库会保留。
3. 编译完成后，启动器会记住选中的文件并显示预览。点 **Start game**（开始游戏）即可开始。

以后再启动时会复用已经构建好的标题库。从启动器进入游戏时，游戏显示在启动器窗口里，布局
沿用设置页里的选择。

### 命令行

```
mirai-host.exe [--rom <dump>] [--lib <dll>] [--budget <instructions>]
               [--slice <instructions>] [--entry <hex>]
               [--window | --play | --headless] [--picture <png>]
               [--config <toml>] [--dump <address>:<bytes>]
```

| 选项 | 作用 |
| --- | --- |
| `--rom <dump>` | 指定游戏镜像，优先于启动器记住的路径 |
| `--lib <dll>` | 使用指定的标题库，不再按常规位置查找 |
| `--window` | 打开启动器；和诊断选项一起用时直接以窗口方式运行 |
| `--play` | 跳过启动器直接开始游戏，使用磁盘上的存档 |
| `--headless` | 不打开窗口运行。给出诊断选项时会自动启用 |
| `--budget <n>` | CPU 指令预算，`0` 表示只加载镜像并打印报告，默认 `100000` |
| `--slice <n>` | 两次调度检查之间执行的指令数，默认 `10000` |
| `--entry <hex>` | 诊断运行时覆盖入口地址 |
| `--picture <png>` | 运行结束时把上屏写成 PNG，下屏文件名加 `-bottom` 后缀 |
| `--config <toml>` | 使用指定的设置文件，代替默认文件 |
| `--dump <address>:<bytes>` | 运行结束时把一段内存（十六进制地址）打印到控制台 |

重编译器、覆盖代码、标题库和游戏镜像的默认位置见[文件位置](#文件位置)。用 `--window` 加
诊断选项启动、又没有明确给出指令预算的运行，会一直运行到关闭窗口。模拟的 CPU 长时间没有
进展时，控制台会打印 `watchdog:` 行，给出停住的 PC、线程和计数器。

## 操作

### 键盘默认绑定

所有绑定都能在设置页修改。默认布局如下：

| 3DS 按键 | 按键 | 3DS 按键 | 按键 |
| --- | --- | --- | --- |
| A | L | B | K |
| X | I | Y | J |
| L | Q | R | E |
| Start | Enter | Select | Backspace |
| 十字键上 / 下 / 左 / 右 | W / S / A / D | 摇杆上 / 下 / 左 / 右 | Up / Down / Left / Right |

设置文件里的按键名采用 SDL 的按键名，例如 `L`、`Return`、`Backspace`、`Up`。

### 手柄默认绑定

手柄默认开启。按钮默认按位置对应（A = East，B = South，X = North，Y = West），L/R 对应
左右肩键，Start/Back 对应 Start/Select，十字键对应十字键，左摇杆对应游戏里的摇杆。手柄的
体感传感器可以驱动游戏的动作感应，用法见[设置页](#设置页)。设置文件里的按钮名采用 SDL 的
手柄按钮名，例如 `East`、`South`、`North`、`West`、`LeftShoulder`、`RightShoulder`、
`Start`、`Back`、`DPadUp`、`DPadDown`、`DPadLeft`、`DPadRight`。

### 鼠标、触摸与文字输入

- 鼠标相当于触摸下屏的手指：在下屏上点击并拖动就是触摸。双窗口模式下，触摸跟随下屏所在的
  窗口。
- 游戏需要输入文字时，`mirai-host.exe` 会显示自己的输入框，代替 3DS 的软键盘。输入框支持
  粘贴、输入法组合输入，按 `Enter` 确认，按 `Esc` 取消。玩家名不能为空，最多 31 个 UTF-16
  码元。输入框打开期间，游戏收不到输入。

### 游戏内快捷键

以下快捷键在设置页关闭时有效：

| 快捷键 | 作用 |
| --- | --- |
| `Esc` 或 `F10` | 打开设置 |
| `F11` | 切换全屏 |
| `F1` | 轮换屏幕布局 |
| `F2` | 在单窗口和双窗口之间切换 |
| `F3` | 轮换窗口倍率 |

已连接的手柄也可以用 Guide 键打开设置。设置页打开期间，游戏收不到输入；在设置页里按
`Esc` 或 `F10` 会保存并返回游戏。

## 设置页

启动器和游戏内都能打开设置页。设置页分为**窗口**、**视频**、**输入**、**音频**和**关于**五
个部分。每页底部都有 **Save and Return**（保存并返回，或 **Save Now** 立即保存）、
**Restore Defaults**（恢复默认）以及保存状态或错误信息。保存失败时可以选择 **Retry**（重试）
或 **Return Only**（不保存返回）。**Restore Defaults** 会先确认，确认后重置窗口、视频、输入
和音频设置（包括自定义按键），并立即保存。

游戏内的设置页还提供 **Quit game**（退出游戏）和 **Return to launcher**（返回启动器），两者
都会再确认一次，并提示未保存的进度会丢失。从启动器退出时会提示：如果后台还在重编译，启动器
会等编译结束后再关闭。

### 窗口

- **Single window / Dual windows**：两个屏幕显示在一个窗口里，或分成两个窗口。
- **Layout**：上下堆叠、左右并排、大上、大下、只看上屏、只看下屏。
- **Scale**：自动（按整数倍缩放）、适应桌面，或 1× 到 4×。
- **Filter**：锐利、平滑或像素化。
- **Fullscreen**（全屏）和 **Always on top**（置顶）。

布局、窗口模式、倍率和全屏可以在游戏里分别用 `F1`、`F2`、`F3`、`F11` 快速切换。每个屏幕的
显示器和位置只能在设置文件里配置，见[设置文件](#设置文件)。

### 视频

- **Render scale**（渲染倍率，1 到 8）：放大内部渲染分辨率，窗口大小不变。数值越高画面越
  清晰，GPU 开销也越大。修改后**要重启宿主**才生效。
- **Variable frame rate**（可变帧率）和 **Target frame rate**（目标帧率，60、90 或 120）：
  见[高帧率与渲染倍率](#高帧率与渲染倍率)。
- **Show debug info**（显示调试信息）：返回游戏后，左上角显示帧率、按键状态和最近一次触摸
  位置。

### 输入

输入页有**键盘**、**手柄**和**体感**三个标签页。

- **键盘**：列出所有主机按键和摇杆的四个方向。点一项绑定，然后按下新按键。按 `Esc` 取消
  捕获。如果该键已经绑在别处，会从原来的位置移过来。
- **手柄**：启用手柄、查看是否已连接、设置摇杆死区（0 到 0.5，默认 0.15）、设置扳机阈值
  （默认 10000），以及像键盘一样修改按键绑定。
- **体感**：启用或停用体感，设置灵敏度（0.1 到 3.0，默认 1.0），以及反转 X、Y、Z 轴。该项
  用手柄的体感传感器模拟倾斜主机，需要先启用手柄。

### 音频

- **Output volume**（音量）和 **Mute**（静音）。
- **Output device**（输出设备）：从列表中选择设备（**Refresh list** 重新扫描），也可以输入
  完整的设备名再点 **Apply device**。不选设备时使用系统默认设备。选定的设备不存在或打不开
  时，宿主会报告问题并继续静音运行，直到你改用可用的设备或系统默认设备。
- **Audio buffer (frames)**（音频缓冲帧数）：1 到 8，默认 1。按 60 Hz 计算约 17 毫秒，不
  包含设备自身的延迟。声音卡顿时可以试试 2 或 3。

`MIRAI_NO_AUDIO=1` 可以完全不打开音频设备。`MIRAI_WAV=<路径>` 会把宿主混出的立体声写成
32728 Hz 的 WAV 文件，见[诊断与自动化](#诊断与自动化)。

### 关于

- **Interface language**（界面语言）：跟随系统区域设置，或从内置语言和你添加的语言文件中
  选择。内置语言有简体中文、繁体中文、日语、韩语、英语、法语、德语、意大利语和西班牙语。
  选择后立即生效，并写入设置文件的 `[ui] language`。
- **Language files**（语言文件）：显示额外语言文件的读取目录，并提供复制路径按钮。见
  [添加语言](#添加语言)。
- **宿主信息**：版本、渲染后端和字体，以及每个窗口的尺寸和缩放。
- **设置文件**：显示当前设置文件的完整路径和复制路径按钮，并列出游戏内快捷键。

## 设置文件

宿主使用应用数据目录下 `config` 文件夹中的 `config.toml`（Windows 上是
`%APPDATA%\mirai-dx\config\config.toml`）。**关于**页会显示实际使用的文件路径。用
`--config <toml>` 可以改用另一个文件启动。在设置页保存时以及窗口关闭时，宿主都会写入这个
文件。

某个部分缺失或格式不对时，这部分会退回默认值并打印警告；整个文件不是合法的 TOML 时，全部
设置使用默认值。绑定里未知的按键或按钮、以及重复项会被丢弃并给出警告。数值超出范围时会
限制到下表所列的区间。

```toml
[window]
mode = "dual"                 # "single" | "dual"
layout = "side_by_side"       # "stacked" | "side_by_side" | "large_top" | "large_bottom" | "top_only" | "bottom_only"
scale = "auto"                # "auto" | "fit" | "x1" | "x2" | "x3" | "x4"
filter = "sharp"              # "sharp" | "smooth" | "pixels"
fullscreen = false
always_on_top = false

[video]
render_scale = 1              # 1..8，重启后生效
variable_fps = true
target_fps = 90               # 60 | 90 | 120

[audio]
buffer_frames = 2             # 1..8
volume = 0.8                  # 0..1
mute = false

[ui]
language = "zh-Hans"          # 留空表示跟随系统
```

| 部分 / 键 | 取值 | 默认值 |
| --- | --- | --- |
| `window.mode` | `single`、`dual` | `single` |
| `window.layout` | `stacked`、`side_by_side`、`large_top`、`large_bottom`、`top_only`、`bottom_only` | `side_by_side` |
| `window.scale` | `auto`、`fit`、`x1` … `x4` | `auto` |
| `window.filter` | `sharp`、`smooth`、`pixels` | `sharp` |
| `window.fullscreen`、`window.always_on_top` | 布尔值 | `false` |
| `window.x`、`window.y`、`window.top.*`、`window.bottom.*` | 保存的显示器、位置和全屏状态 | 未设置 |
| `video.render_scale` | 1 到 8 | `1` |
| `video.variable_fps` | 布尔值 | `false` |
| `video.target_fps` | 60、90、120 | `60` |
| `input.keyboard.keys.<按键>` | SDL 按键名 | A/B/X/Y/L/R 为 L/K/I/J/Q/E；Start/Select 为 Return/Backspace；十字键为 W/S/A/D；摇杆为 Up/Down/Left/Right |
| `input.gamepad.enabled` | 布尔值 | `true` |
| `input.gamepad.buttons.<按键>` | SDL 手柄按钮名 | East、South、North、West、LeftShoulder、RightShoulder、Start、Back、DPadUp、DPadDown、DPadLeft、DPadRight |
| `input.gamepad.deadzone` | 0 到 0.5 | `0.15` |
| `input.gamepad.trigger_threshold` | 0 到 32767 | `10000` |
| `input.motion.enabled` | 布尔值 | `true` |
| `input.motion.sensitivity` | 0.1 到 3.0 | `1.0` |
| `input.motion.invert_x`、`invert_y`、`invert_z` | 布尔值 | `false` |
| `audio.device` | 设备名；留空使用系统默认设备 | 空 |
| `audio.buffer_frames` | 1 到 8 | `1` |
| `audio.volume` | 0 到 1 | `1.0` |
| `audio.mute` | 布尔值 | `false` |
| `debug.overlay` | 布尔值（与 **Show debug info** 相同） | `false` |
| `ui.language` | 语言代码，留空跟随系统 | 空 |
| `ui.game_file` | 启动器记住的游戏文件 | `--rom` 优先 |

## 添加语言

内置文本保存在源码树的 `crates/host-ui/languages` 文件夹里，`en.toml` 是所有键的参考。
不重新构建也能添加或覆盖语言：

1. 打开**关于**页，记下语言文件目录。它与设置文件在同一目录下的 `languages` 文件夹；不存在
   时会自动创建。
2. 把 `en.toml` 复制到这个目录并改成新文件名，然后翻译各项的值。
3. 设置顶层的 `name`，这就是语言列表里显示的名称。`code` 可填可不填，建议填 BCP 47 语言
   代码，例如 `pt-BR`；不填时使用文件名。
4. `[strings]` 下的键不要改动。`{name}`、`{count}` 这类占位符要原样保留。
5. 重启宿主，在**关于**页选择这个语言。

语言文件在宿主启动时读取。没有提供的键会退回英文；未知的键会被忽略并给出警告。`code` 与
内置语言相同文件只覆盖它提供的字符串。多个文件使用同一 `code` 时按文件名顺序加载，后面的
文件覆盖前面的。

## 存档与备份

窗口模式下（直接运行 `mirai-host.exe`、`--play` 或 `--window`），游戏存档写入：

```
%LOCALAPPDATA%\mirai-dx\data\saves\000400000014A800
```

宿主启动时会打印实际目录，例如 `archive: save directory ...`。目录里的文件用游戏存档路径
转换成的十六进制名称保存，不要改动这些文件名。游戏的存档包括主存档 `/bk_m2r.bin`
（32,514 字节）、扩展存档 `/ex_m2r.bin`（1,651,768 字节）和 `/gamecoin.dat`（20 字节）。
主存档和扩展存档要一起保留。

- **备份**：先退出游戏，再把整个存档目录复制到安全的位置。
- **恢复**：先退出游戏，把目录复制回来，再启动宿主。
- **换一个目录**：把 `MIRAI_ARCHIVE_DIR` 设为一个目录。窗口运行和无窗口运行都会直接使用
  这个目录；不存在时会自动创建。用独立存档做测试时也适合这样做。
- **无窗口隔离**：没有设置 `MIRAI_ARCHIVE_DIR` 的无窗口运行只把存档放在内存里，不会写入
  你的真实存档目录。

从全新的存档开始时，需要输入非空的玩家名、选择搭档和房间，并等游戏写完第一份存档后再退出。
保存通过游戏自己的菜单完成。

## 高帧率与渲染倍率

**Variable frame rate**（`[video] variable_fps`）默认关闭，此时保持标题的原始节奏（约
59.83 Hz）。打开后可以选 **Target frame rate**（目标帧率）为 60、90 或 120。窗口模式下修改
后立即生效，不需要重启宿主。

- 宿主按更高的帧率更新并输出两个屏幕。它不生成插值画面，所以画面不会被额外平滑。
- 主循环直接使用目标帧率，不再依赖菜单名称。歌曲时钟停止推进时（如打歌暂停），
  暂时恢复原始等待时间，直到歌曲继续播放。
- 镜头沿用游戏自己的动画曲线，硬切镜头按整帧采样。不同场景下角色的待机、眨眼和动作混合保持
  原始节奏，行走、转身、摇杆控制镜头的速度和菜单按键重复则按实际经过的时间推进。
- 90 和 120 是更快的档位；如果掉帧或声音破音，请降低目标帧率或渲染倍率。
- 帧率更高时输入采样也更频繁。菜单响应和转场时间可能略有不同，同一段输入也不保证得到与
  原始节奏相同的成绩或评级。试验帧率时建议使用独立的存档。

`MIRAI_VIDEO_LOG=1` 会打印宿主切换节奏的位置；`MIRAI_LCD=1`、`MIRAI_FRAME_LOG_ALL=1` 和
`MIRAI_AUDIO_LOG=1` 可以配合查看画面更新和音频缓冲。比较行为时，要用与游戏时间挂钩的测量
（同一歌曲时间点的音频中断次数、触摸到画面反馈的延迟、得分），而不只是窗口报告的帧率。
`MIRAI_SNAPSHOT` 需要 GPU 回读，测性能时不要同时打开。

**Render scale**（`[video] render_scale`，1 到 8）会提高两个屏幕的内部渲染分辨率，窗口大小
不变，需要重启宿主。数值越高画面越清晰，GPU 开销也越大；掉帧时可以调低。

## 诊断与自动化

### 无窗口运行与脚本

无窗口运行（`--headless`，或没有 `--window` 的诊断选项）不创建窗口。默认情况下它不按真实
时间走，而是尽可能快地执行，所以录下的音频会比正常情况更快、音调更高。设置
`MIRAI_PACE=1` 可以让无窗口运行按原始节奏（约 59.83 Hz）推进。窗口运行会自动按真实时间
推进。

```pwsh
# 使用独立存档目录做一次不吃实时节奏的脚本运行
$env:MIRAI_INPUT = 'scripts/audio-cases/title.txt'
$env:MIRAI_STOP_AT = '2600'
$env:MIRAI_ARCHIVE_DIR = "$env:TEMP\mirai-test-save"
$env:MIRAI_NO_AUDIO = '1'
.\target\release\mirai-host.exe --headless
```

环境变量只对当前 PowerShell 会话有效，下一次运行前要重新设置或清除。`MIRAI_STOP_AT` 统计
宿主已经输出的帧数。

### 常用环境变量

| 变量 | 作用 |
| --- | --- |
| `MIRAI_LOG=off\|error\|warn\|info\|debug\|trace` | 把 GPU 和引入库的日志输出到控制台 |
| `MIRAI_UI_LOG=1` | 输出带 `ui:` 前缀的启动器和设置事件 |
| `MIRAI_SETTINGS=1` | 宿主启动时直接打开设置页 |
| `MIRAI_ARCHIVE_DIR=<目录>` | 窗口运行和无窗口运行都使用这个存档目录 |
| `MIRAI_INPUT=<文件>` | 读取脚本输入并自动静音，包括窗口模式。游戏内部混音和 WAV 录制不受影响。 |
| `MIRAI_STOP_AT=<帧>` | 输出指定帧数后停止 |
| `MIRAI_NO_AUDIO=1` | 所有自动化运行都应设置，即使不使用输入文件。宿主不打开音频设备，不改变玩家音量。 |
| `MIRAI_WAV=<文件>` | 把宿主混出的立体声写成 32728 Hz 的 WAV 文件 |
| `MIRAI_SOUND_LOG=1` | 记录声音事件 |
| `MIRAI_FS=1` | 记录文件系统操作，包括读写 |
| `MIRAI_APT_TRACE=1` | 记录 APT 活动和文字输入事件 |
| `MIRAI_VIDEO_LOG=1` | 记录帧率切换点 |
| `MIRAI_HEADLESS_FPS=60` | 无窗口测试高帧率，可设 60、90 或 120；不设时使用原始节奏 |
| `MIRAI_LCD=1` | 记录屏幕缓冲区更新 |
| `MIRAI_FRAME_LOG=1` | 记录长于 25 毫秒或短于 10 毫秒的帧 |
| `MIRAI_FRAME_LOG_ALL=1` | 记录每一帧的耗时 |
| `MIRAI_AUDIO_LOG=1` | 记录音频队列和缓冲统计 |
| `MIRAI_PACE=1`、`MIRAI_NO_PACE=1` | 让无窗口运行按约 59.83 Hz 推进，或强制不按实时推进 |
| `MIRAI_SNAPSHOT=<目录>`、`MIRAI_SNAPSHOT_FROM=<帧>`、`MIRAI_SNAPSHOT_EVERY=<n>` | 从指定帧起每 `n` 帧为两个屏幕各写一张 PNG |
| `MIRAI_DUMPS=<帧>:<地址>:<长度>[;...]`、`MIRAI_DUMP_DIR=<目录>` | 在指定帧把若干段内存导出到目录 |
| `MIRAI_DUMP=<文件>:<地址>:<长度>` | 运行结束时把一段内存导出到文件 |
| `MIRAI_PEEK=<地址>:<长度>[,...]` | 运行结束时打印内存，长度取 4 的倍数 |
| `MIRAI_AUDIO_LATENCY_MS=<毫秒>` | 覆盖音频队列的目标延迟，最多 120 毫秒 |
| `MIRAI_AUDIO_CPAL=1` | 改用另一条音频输出路径 |

地址按十六进制填写。宿主还识别一些内部跟踪变量，主要在排查特定子系统时使用。

### 输入脚本

`MIRAI_INPUT` 指向一个纯文本脚本。宿主一边运行一边读取，每次读完整的一行。运行中往文件末尾
追加内容会加入新命令；用更短的内容重写文件会让宿主从头重新读取。空行和以 `#` 开头的行会被
忽略。

| 命令 | 作用 |
| --- | --- |
| `at <帧> <命令>` | 在指定的已输出帧执行 `<命令>` |
| `press A[,B,...]` | 按住列出的按键（a b x y l r up down left right start select） |
| `release` | 松开按住的按键 |
| `touch X Y` | 触摸下屏的像素坐标 `X`、`Y` |
| `untouch` | 抬起触摸点 |
| `circle X Y` | 把摇杆拨到 `X`、`Y`（每个轴大约 −150 到 150） |
| `text <字符>` | 在宿主的输入框里输入文字 |
| `enter` | 确认输入框 |
| `backspace`、`escape` | 在输入框里删除一个字符，或取消输入框 |
| `home` | 向游戏发送 HOME 通知 |
| `close` | 发送关闭通知 |
| `dump` | 把线程和寄存器状态打印到控制台 |

一次触摸会一直保持到 `untouch`。无窗口运行中，按下的按键会保持到 `release`。窗口运行中，
宿主每次轮询都会重新读取真实输入，所以脚本要让按键在窗口激活期间持续按住时，必须每帧重新
发送按住命令。

```
# 示例：触摸下屏一个位置，然后按 A
at 600 touch 158 210
at 603 untouch
at 900 press A
at 906 release
```

脚本里的帧号按显示中断计数。目标帧率为 60 时，它与原始节奏一致。目标帧率为 90 或 120 时，
从切换点起的帧数差要分别乘以 1.5 或 2；回到保持原始速度的画面后要重新换算。同一个帧号在
90 或 120 帧下对应的游戏时间与 60 帧时不同，所以按一种帧率编写的脚本换到另一种帧率运行，
命令触发的时刻也会不同。

源码树里的 `scripts/audio-cases/title.txt` 和 `scripts/audio-cases/player-roundtrip.txt`
是可以参考的小例子。

## 法律与游戏文件

- 本仓库不包含游戏、ROM、解密密钥、游戏素材或生成的游戏代码。
- 你需要自己合法拥有日版游戏，并自行导出已解密的镜像。不要下载或分享他人导出的镜像。解密
  由你自行负责，并受你所在地区的法律约束；本项目既不提供密钥，也不提供解密工具。
- 本仓库的原创代码以 MIT 许可证发布，见 [LICENSE](../LICENSE)。引入的第三方组件沿用各自
  的许可证，见 [THIRD_PARTY_NOTICES.zh-CN.md](../THIRD_PARTY_NOTICES.zh-CN.md)。
- 《未来计划 豪华版》及其角色归各自权利人所有。本项目与权利人没有关联，也未获其认可。

## 更多文档

- [README](../README.zh-CN.md) · [README（英文）](../README.md)
- [参与贡献](../CONTRIBUTING.zh-CN.md) · [Contributing（英文）](../CONTRIBUTING.md)
- [第三方声明](../THIRD_PARTY_NOTICES.zh-CN.md) · [Third-party notices（英文）](../THIRD_PARTY_NOTICES.md)
- [User guide（英文）](user.md)
