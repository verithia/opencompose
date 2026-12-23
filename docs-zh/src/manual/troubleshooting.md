# 故障排查

下面是用户最常报告的故障。每一节先描述你看到的现象，再给出解决办法。

## 插件消失了，工程提示 "plugin not found"

扫描器把结果缓存在 `~/.opencompose/plugin-scan-receipts.json`。这个缓存可能在两方面出问题。

1. 扫描记录过期或被覆盖。同时运行的多个会话会互相覆盖这个文件。如果记录文件是在无法运行扫描辅助进程的主机上写的，里面可能每个插件都是 `failed`。删除这个文件：

   ```sh
   rm ~/.opencompose/plugin-scan-receipts.json
   ```

   然后在侧边栏的 **插件** 标签页中点击 **重新扫描**。如果要并行运行多个会话，用 `OCP_PLUGIN_SCAN_RECEIPTS=/tmp/receipts-<task>.json` 给每个会话指定单独的文件。

2. 超时导致插件包被隔离。扫描超时会记录 `timed_out`，插件随之被隐藏 24 小时。卡住的插件不会再次启动，因为它可能在等待一个对话框。`crashed` 和 `failed` 记录会一直隐藏插件，直到你重新扫描它或它的文件发生变化。要手动重新扫描被隔离的插件：

   ```sh
   OCP_PLUGIN_RESCAN_QUARANTINED=1 ocp resolve-plugin "<plugin id or name>"
   ```

   如果插件包仍然扫描失败，请重新安装它，或者确认宿主程序和插件是为同一架构构建的。

## 插件能加载，渲染出来却没有声音

有些插件在后台线程加载采样内容，加载完成时不发出任何信号。在加载完成前开始的音符，整个时值内都不会发声。

- 给插件留出实际时间的预热：`ocp render song.ocp -o out.wav --pre-roll 8`。
- `--reruns N --require-identical` 证明渲染可以复现，但不证明结果正确：两次渲染可能都开始得太早，结果却逐字节相同。请确认预期的采样层确实能听到。
- AudioUnit 乐器和 Rosetta 下运行的 Intel VST2 乐器会先收到一个不含 MIDI 的初始预热块以触发加载，并在工程播放开始前重置乐器。
- 对其他格式，`--pre-roll` 只是等待指定的时间，并不渲染静音，所以不会推进自由运行振荡器的相位。

## 渲染因效果器参数失败

```text
invalid typed effect parameter: high_gain=+2dB@8kHz (high_gain expects a gain in dB, such as high_gain=0dB)
unsupported effect parameter: high_shelf
```

先用 `ocp check --json song.ocp` 查看语法和引用错误，再用 `ocp validate --json song.ocp` 检查播放准备。若只有后者失败，请查看 `project.preflight` 中的说明，核对设备名称、参数单位和媒体文件。预检通过后，插件加载或实际采样率仍可能影响渲染。

用 `ocp devices list --json` 或[内置设备](devices.md)查找参数名，并明确写出单位（如 `mix=18%`）。复合增益与频率写法可能在进入引擎前就被拒绝；例如要在 10 kHz 把高频搁架衰减 2 dB，请在 `dynamic_eq` 中分别设置 `band4_enabled=true`、`band4_type=high_shelf`、`band4_freq=10kHz`、`band4_gain=-2dB` 和 `band4_q=0.707`。旧版效果器简写规则见[DSL 兼容说明（英文）](../../dsl-compat.html)。

## 音频乐段：找不到文件、长度不对或超出预算

- `audio clip 'intro': file not found: /project/media/intro.flac` 表示 `sample:` 路径未解析到文件（路径相对于 `.ocp` 文件，不支持绝对路径）。渲染前可先运行 `ocp validate` 检查所有引用。
- 乐段短于音频文件时，只播放开头到乐段结束的部分；长于文件时，文件播完后为静音。`stretch:` 超出 `0.25`–`4.0` 会被拒绝。
- 拆分或修剪启用了 `tempo_follow: true` 的音频乐段时，OpenCompose 会关闭速度跟随，并把当前播放比例保存为 `stretch:` 以保持原有时序。
- 拉伸后的媒体超出内存派生缓存预算（默认 256 MiB，可用 `OCP_DERIVED_CACHE_MEMORY_BYTES` 调整）时会溢出到磁盘缓存；若磁盘缓存也不够，加载会失败：

  ```text
  audio clips need 2600.0 MiB of spooled media, above the available disk
  capacity for the 256.0 MiB derived-media budget
  ```

  请缩短乐段，或用 `OCP_DERIVED_CACHE_BYTES` 提高磁盘上限（默认 2 GiB）。
- 音频乐段无声时，请检查放置或轨道是否静音，并确认采样路径相对于工程目录。

## 混音器与路由

- `Bus routing cycle`：`routes:` 必须构成无环图，请移除形成环路的路由。
- 校验器和桌面应用会拒绝高于 +12 dB 的发送；如需提高电平，请调高总线返回推子。
- 独奏总线时会保留其上游输入与通往主输出的路由，并静音未接入该总线的轨道；若某条轨道在独奏时无声，请检查它的输出与发送去向。

## 各插件格式的特殊情况

- **AudioUnit（macOS）**：支持乐器（`aumu`）、效果器（`aufx`）与音乐效果器（`aumf`），提供单路立体声输出；不支持发生器、混音器、声像器、输出和格式转换单元。AUv2 不支持逐音符 MPE 表情（通道弯音与触后仍可用），详见[AudioUnit 托管（英文）](../../au-hosting.html)。
- **VST3**：部分 VST3 插件不直接响应原始 MIDI CC，建议改用插件暴露的参数进行自动化；暂不透传 MIDI 2.0，速度与拍号变化按音频块边界传入；含额外非标准状态流的插件可能无法完整往返保存。
- **多输出乐器**：离线渲染与实时播放均支持辅助输出；若已加载乐器无法提供所请求的辅助输出对，则仅播放主输出对并打印警告。
- **插件原生界面**：目前已在 macOS 上完成验证；播放期间自动化按音频块更新插件参数。

## 从源码运行：窗口空白

开发构建从 Vite 加载界面，请在 `crates/oc-gui/frontend` 目录下运行 `npm run tauri dev`，以便 Tauri 自动启动 Vite 并在终端输出错误。手动用 Cargo 构建独立发布版前，请先在同一目录执行 `npm run build` 以内嵌前端资源。

## VS Code 扩展找不到语言服务器

扩展会启动 `ocp-lsp`。用 `cargo build`（或 `cargo build --release`）构建它，然后把 `ocp-lsp` 放进 `PATH`，或在扩展设置中把 `opencompose.lsp.path` 设为可执行文件的绝对路径。该设置为空时，扩展会先尝试相对于扩展目录的开发路径。明确指定路径最可靠。

## 导出诊断包

按 **Mod+Shift+D**，或在偏好设置的 **帮助与关于** 页面点击 **导出诊断信息…**。选择 `opencompose-diagnostics-<stamp>.tar.gz` 的保存位置后，应用写出压缩包并在文件夹中显示它。把这个文件附在报告里。

压缩包是 gzip 压缩的 tar 文件，包含以下条目：

| 条目 | 内容 |
|---|---|
| `manifest.json` | 生成时间、应用版本、构建配置，以及每个条目的 `included` 或 `missing` 状态和原因 |
| `logs/recent.log` | 应用内日志 |
| `project/project.ocp` | 当前工程的源文本（如果有） |
| `environment.json` | 操作系统、架构、系统版本、应用版本、构建配置、工程路径、日志路径 |
| `plugins/scan-summary.json` | 插件扫描摘要 |
| `errors/last-error.txt` | 最近一次错误（如果有） |

无法收集的部分会在清单中标为 `missing`，并附上原因。
