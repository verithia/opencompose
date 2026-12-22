# 快速上手

本教程从源码构建 OpenCompose，在桌面应用中创建入门示例，并用命令行渲染仓库里的片段示例。不需要签名的安装包。

## 准备工作

- Rust 1.95.0（edition 2024）。这是支持的构建基线。
- Node.js LTS 及 npm。图形界面前端使用 SolidJS 和 Vite。
- 所用平台的 Tauri 构建依赖。在 macOS 上请安装 Xcode Command Line Tools。
- SoundFont 音色库（可选）。图形界面安装包自带 MIT 许可的 `FluidR3Mono_GM.sf3`，GM 预设无需下载即可发声。用命令行渲染时如需外部音色库，传入 `--soundfont <path>`。只用原生合成器和插件的工程不需要音色库。

Rust 1.95.0 是本地测试过的基线，CI 会在 macOS、Linux 和 Windows 上检查这个编译器版本。更旧的编译器能否构建本项目没有经过测试。

原生 CI 任务还会编译以下组合：不带 MP3 导出的图形界面和命令行，分别启用插件托管和 MP3 导出的引擎，以及本地采样提供程序的运行器。这些任务只做编译检查，不能说明每个平台、架构或可选功能组合在运行时都正常。

SoundFont 预设不需要任何系统库，引擎自带读取器和播放器。

## 构建并运行图形界面

在仓库根目录下安装前端依赖，然后运行 Tauri 开发命令。Tauri 会先启动 Vite，等它就绪后再打开应用。

```sh
cd crates/oc-gui/frontend
npm ci
npm run tauri dev -- --release
```

打开工程后，选择**文件 → 切换工作目录…**，可以再次查看启动时的目录和工程列表。关闭选择窗口会保留当前工程。在编辑器中也可以选择**文件 → 创建入门示例（乐谱）**。

在工作区选择界面中点**创建入门示例（乐谱）**，指定新的文件名。工程使用内置乐器。按 **Space** 播放。已有文件不会被覆盖。

选择**打开乐谱工程**重新打开入门示例。默认的**打开工程文件**操作会打开片段工程，包括仓库里的 `.ocp` 片段示例。请在另一个终端中回到仓库根目录，构建命令行工具来检查和渲染这些示例。

```sh
# 命令行
cargo build --release -p oc-cli
./target/release/ocp --help
```

可执行文件名为 `ocp`。直接运行 `cargo build --release` 还会构建语言服务器 `ocp-lsp`，VS Code 扩展会用到它。

## 命令行示例工程

先从 `examples/opensynth_showcase.ocp` 开始。它大约一百行，使用三个 OpenSynth 音色补丁，不需要 SoundFont，也不需要插件。

```sh
./target/release/ocp validate examples/opensynth_showcase.ocp
./target/release/ocp render examples/opensynth_showcase.ocp \
    --output /tmp/showcase.wav --sample-rate 48000
```

`examples/dynamic_eq.ocp` 每小节触发一次测试音，共四小节。主输出上的六段动态 EQ 便于比较动态滤波与固定增益。

```sh
./target/release/ocp render examples/dynamic_eq.ocp \
    --output /tmp/dynamic_eq.wav --sample-rate 48000
```

## 其他常用命令

```sh
ocp check song.ocp                       # 检查文档
ocp validate song.ocp                    # 检查播放支持、媒体和效果器
ocp fmt song.ocp > formatted.ocp          # 保留源文件和注释
ocp export examples/dynamic_eq.ocp --format midi -o tone.mid
ocp midi2ocp input.mid -o song.ocp
```

`ocp fmt` 输出规范文本并保留 `//` 注释，同时规范化空白与声明顺序。比较两个文件后再决定是否用 `-w` 覆盖原稿。`ocp parse --json` 和 `ocp export --format json` 都输出工程数据。详见[命令行](cli.md)。

## 构建文档站点

```sh
scripts/docs.sh build    # 手册输出到 book/，API 参考输出到 book/api/
scripts/docs.sh serve    # 在 http://127.0.0.1:3000 上提供手册
```

## 先试试这五件事

1. 用 `ocp parse examples/opensynth_showcase.ocp` 查看轨道及每行的放置次数。再运行上面的 `validate` 命令做播放预检，成功时会显示输入路径。
2. 渲染。上面的 `ocp render` 会把包含主输出处理的混音离线写成 48 kHz WAV。
3. 复制示例，在文本编辑器中找出引用 `glass_pad` 的乐器，再查看预设中第一个调制槽的来源和目标。
4. 改一个数字。调低副本中 `mod.1.amount` 的值，运行 `ocp check` 后把副本渲染到另一文件，比较调制深度。
5. 导出分轨。`ocp render examples/opensynth_showcase.ocp -o /tmp/mix.wav --stems /tmp/stems` 会写出主输出处理前的通道和总线信号，以及 `stems.json` 清单。此例包含三个乐器分轨和两条由插入效果生成的总线分轨。合并文件前请检查 stderr 中的延迟补偿警告。

接下来请读 [.ocp 文件](dsl.md)。如果想先在应用里上手，请读 [主窗口](gui.md)。
