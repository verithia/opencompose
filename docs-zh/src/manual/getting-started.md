# 快速上手

本教程带你从源码构建 OpenCompose，在桌面应用中创建入门示例，并用命令行渲染仓库里的示例工程，无需签名安装包。

## 准备工作

- Rust 1.95.0（edition 2024），这是当前支持的构建基线。
- Node.js LTS 及 npm。
- 所用平台的 Tauri 构建依赖（在 macOS 上请安装 Xcode Command Line Tools）。
- SoundFont 音色库（可选）。桌面安装包自带 MIT 许可的 `FluidR3Mono_GM.sf3`，GM 预设无需额外下载即可发声；命令行渲染如需外部音色库，可传入 `--soundfont <path>`。仅使用 OpenSynth 和插件的工程不需要 SoundFont。

SoundFont 预设不需要额外系统库，引擎自带读取与播放支持。

## 构建并运行图形界面

在仓库根目录下安装前端依赖，然后运行 Tauri 开发命令。Tauri 会先启动 Vite，等它就绪后再打开应用。

```sh
cd crates/oc-gui/frontend
npm ci
npm run tauri dev -- --release
```

打开工程后，选择**文件 → 切换工作区…**，可以再次查看启动时的工作区和工程列表。关闭选择窗口会保留当前工程。在编辑器中也可以选择**文件 → 创建入门示例**。

在工作区选择界面中点击**创建入门示例**并指定新文件名。工程使用内置乐器，按**空格键**即可播放。已有文件不会被覆盖。

选择**打开工程文件…**可重新打开该工程，或打开仓库里的其他 `.ocp` 示例。请在另一个终端中回到仓库根目录，构建命令行工具来检查和渲染这些示例。

```sh
# 命令行
cargo build --release -p oc-cli
./target/release/ocp --help
```

可执行文件名为 `ocp`。直接运行 `cargo build --release` 还会构建语言服务器 `ocp-lsp`，VS Code 扩展会用到它。

## 命令行示例工程

先从 `examples/opensynth_showcase.ocp` 开始。文件约 100 行，包含三个内置 OpenSynth 音色，无需 SoundFont 或第三方插件。

```sh
./target/release/ocp validate examples/opensynth_showcase.ocp
./target/release/ocp render examples/opensynth_showcase.ocp \
    --output /tmp/showcase.wav --sample-rate 48000
```

也可以渲染 `examples/dynamic_eq.ocp`：它每小节触发一次测试音（共四小节），并通过主输出上的六段动态 EQ，方便对比动态滤波与固定增益效果：

```sh
./target/release/ocp render examples/dynamic_eq.ocp \
    --output /tmp/dynamic_eq.wav --sample-rate 48000
```

## 其他常用命令

```sh
ocp check song.ocp                       # 检查文档
ocp validate song.ocp                    # 检查播放支持、媒体和效果器
ocp fmt song.ocp > formatted.ocp         # 不改动原文件并保留注释
ocp export examples/dynamic_eq.ocp --format midi -o tone.mid
ocp midi2ocp input.mid -o song.ocp
```

`ocp fmt` 会输出规范文本并保留 `//` 注释，同时统一空白与声明顺序。比较输出后再决定是否用 `-w` 覆盖原文件。`ocp parse --json` 和 `ocp export --format json` 均可导出工程数据。详见[命令行](cli.md)。

## 先试试这五件事

1. 运行 `ocp parse examples/opensynth_showcase.ocp`，查看轨道数量及各轨道上的乐段数量；再运行上面的 `validate` 做播放预检，通过时会输出文件路径。
2. 渲染整曲。上面的 `ocp render` 会把包含主输出效果的完整混音离线渲染为 48 kHz WAV 文件。
3. 复制示例，在文本编辑器中找出引用 `glass_pad` 的乐器，再查看预设中第一个调制槽的来源和目标。
4. 改一个数字。调低副本中 `mod.1.amount` 的值，运行 `ocp check` 后把副本渲染到另一文件，比较调制深度。
5. 导出分轨。`ocp render examples/opensynth_showcase.ocp -o /tmp/mix.wav --stems /tmp/stems` 会写出主输出处理前的通道和总线信号，以及 `stems.json` 清单。此例包含三个乐器分轨和两条由插入效果生成的总线分轨。合并文件前请留意 stderr 中是否有渲染或延迟告警。

接下来请读 [.ocp 文件](dsl.md)。如果想先在应用里上手，请读 [主窗口](gui.md)。
