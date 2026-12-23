# OpenCompose

[English](README.md) · 简体中文

OpenCompose 是一款桌面数字音频工作站（DAW）、人类可读的音乐工程格式（`.ocp`）和音频引擎。你可以在时间线上可视化编曲，也可以直接编辑 `.ocp` 源码，或与 AI 助手在同一份工程上协作。

[源代码](https://github.com/verithia/opencompose) · [反馈问题](https://github.com/verithia/opencompose/issues) · [中文手册](docs-zh/src/manual/README.md)

- **编排与编辑**　支持多乐器复用片段、轨道放置、拆分与复制、速度与拍号映射、工程标记、带力度栏与音符变换的钢琴卷帘、自动化曲线以及采样片段输出路由。
- **音色设计**　内置 OpenSynth（含自定义 LFO 轮廓与完整语音调制目标）、SFZ/WAV 采样器、鼓组和 SoundFont 播放器；在支持的平台可托管 CLAP、VST3、VST2、AudioUnit 和 LV2 插件。
- **混音与渲染**　提供轨道与总线电平表、发送路由、34 款内置混音效果器、侧链路由、延迟补偿，以及离线总混音与分轨导出。
- **与 AI 协作**　支持内置 AI 面板、无窗口内置宿主以及外部智能体服务模式（`ocp session` 与本地 HTTP/MCP）。连接桌面窗口时，外部工具调用会作为独立展开条目实时显示在 AI 面板中。

## 快速开始

请先安装 Rust 1.95.0、带 npm 的 Node.js LTS 以及当前平台的 Tauri 构建依赖，详见[入门指南](docs-zh/src/manual/getting-started.md)。

### 启动桌面应用

```sh
cd crates/oc-gui/frontend
npm ci
npm run tauri dev -- --release
```

在工作区选择器中：

- 选择**打开工程文件…**，打开 [examples/opensynth_showcase.ocp](examples/opensynth_showcase.ocp) 等示例工程，按**空格**即可播放。
- 选择**新建工程**创建空白片段工程，或选择**创建入门示例**生成一份四小节、三条内置合成器轨道的示例工程（无需额外下载）。

### 用命令行检查、格式化和渲染

回到仓库根目录，构建 `ocp` 并渲染 [OpenSynth 示例](examples/opensynth_showcase.ocp)：

```sh
cargo build --release -p oc-cli
./target/release/ocp validate examples/opensynth_showcase.ocp
./target/release/ocp fmt examples/opensynth_showcase.ocp
./target/release/ocp render examples/opensynth_showcase.ocp -o showcase.wav
```

`ocp fmt` 会将 `.ocp` 工程格式化为规范文本并保留 `//` 注释。Windows 下请运行 `target\release\ocp.exe`。若独立渲染需要 SoundFont，请通过 `--soundfont <路径>` 指定音色库。

## 从终端操作会话

想让 OpenCompose 自己调用模型、选择工具并执行任务，可以使用内置 AI 面板。若由外部模型或脚本决定调用哪些工具，使用 `ocp session`，调用工程工具本身无需模型 API 密钥。

以下示例使用 Bash 和 `jq`。从仓库根目录构建配套的命令行和桌面程序，并将它们加入当前终端的搜索路径：

```sh
(cd crates/oc-gui/frontend && npm ci && npm run build)
cargo build --release -p oc-cli -p oc-gui
export PATH="$PWD/target/release:$PATH"
```

### 无窗口运行

下面的命令将示例复制到临时工作区，启动只读宿主，查询工程摘要，最后自动关闭服务。临时目录中会保留工程副本和独立配置。

```bash
(
  set -e
  work=$(mktemp -d)
  export OPENCOMPOSE_CONFIG_DIR="$work/profile" OPENCOMPOSE_AGENT_PORT=0
  cp examples/opensynth_showcase.ocp "$work/song.ocp"
  ready=$(ocp session start --workspace "$work" --project "$work/song.ocp" --title Sketch)
  session() {
    ocp session --host "$(jq -r .host <<<"$ready")" --session "$(jq -r .session <<<"$ready")" \
      --workspace "$work" --project "$work/song.ocp" "$@"
  }
  trap 'session shutdown' EXIT
  session status
  echo '{"view":"summary"}' | session call project_get --id inspect
)
```

长期使用时，请指定自己的工作区和其中已保存的工程。需要编辑权限时，给 `start` 加上 `--allow-edits`。续接已有对话时，保持配置目录和工程不变，将 `--title Sketch` 换成 `--session 会话ID`。

### 连接正在运行的桌面会话

先退出已打开的实例。在仓库根目录运行以下命令，启用桌面会话连接：

```sh
(cd crates/oc-gui/frontend && OPENCOMPOSE_SESSION_ATTACH=1 npm run tauri dev -- --release)
```

打开工作区内已保存的工程，在 AI 面板中选择或新建一个对话（无需先配置模型服务商）。在另一个使用相同配置目录且 `ocp` 位于 `PATH` 中的终端里查询当前会话：

```bash
ready=$(ocp session discover)
echo "$ready" | jq '{mode, workspace, project, session, host}'
```

确认 `mode` 为 `desktop`，且 `workspace`、`project`、`session` 和 `host` 与当前选择一致，再执行连接。连接后可以读取或修改桌面中尚未保存的内容，外部工具调用会作为独立展开条目实时显示在 AI 面板中。执行 `detach` 仅断开连接，桌面窗口保持打开并由你决定何时保存。

```bash
session() {
  ocp session --host "$(jq -r .host <<<"$ready")" --session "$(jq -r .session <<<"$ready")" \
    --workspace "$(jq -r .workspace <<<"$ready")" --project "$(jq -r .project <<<"$ready")" "$@"
}
session attach
session tools | jq '.tools[] | select(.available) | .name'
session detach
```

编辑、撤销和获取试听音频的完整示例见[终端会话指南（英文）](docs/terminal-sessions.md)。直接集成可参考[智能体接口（本地 HTTP 与 MCP）](docs-zh/src/agent-surface.md)。若要在无窗口模式下运行内置智能体，用 `OPENCOMPOSE_HEADLESS=1 oc-gui` 启动服务，再按[无界面宿主指南（英文）](docs/agent-loop.md#headless-agent-host)调用 `POST /ai/turn`。

## 语言服务器与编辑器支持

`.ocp` 语言组件（`oc-device-schema`、`oc-dsl`、`oc-lsp`）与 VS Code 扩展（`editors/vscode-ocp`）与桌面 DAW 同步发布，统一版本号为 `0.1.0`：

```sh
cargo build --release -p oc-lsp --bin ocp-lsp
(cd editors/vscode-ocp && npm ci && npm test)
```

打包 `.vsix` 安装包和配置编辑器的方法见 [editors/vscode-ocp/README.md](editors/vscode-ocp/README.md)。

## 文档

- [用户手册](docs-zh/src/manual/README.md) · [主窗口](docs-zh/src/manual/gui.md) · [命令行](docs-zh/src/manual/cli.md)
- [.ocp 文件格式](docs-zh/src/manual/dsl.md) · [OpenSynth](docs-zh/src/manual/synth.md) · [插件](docs-zh/src/manual/plugins.md)
- [智能体接口](docs-zh/src/agent-surface.md) · [终端会话指南（英文）](docs/terminal-sessions.md) · [AI 与插件配置](docs-zh/src/ai-and-plugins.md)
- [组件参考（英文）](docs/components/index.md) · [贡献指南（英文）](docs/contributing.md) · [发行打包（英文）](docs/release.md)

## 许可

OpenCompose 使用 [GNU Affero 通用公共许可证第 3 版或更新版本](LICENSE)（AGPL-3.0-or-later）。分发修改版或通过网络提供修改版服务时，须按许可证要求提供相应的完整源代码。

下列语言组件可选择遵循 [Apache 2.0](LICENSE-APACHE) 或 [MIT](LICENSE-MIT) 许可证，方便其他编辑器和工具读写 `.ocp` 文件：

- `crates/oc-dsl`　`.ocp` 语法、解析、格式化和序列化
- `crates/oc-device-schema`　设备与合成器参数定义
- `crates/oc-lsp`　语言服务器（`ocp-lsp`）
- `crates/oc-test-support`　语言组件的测试工具
- `editors/vscode-ocp`　VS Code 扩展

各组件的许可见对应的 `Cargo.toml`。第三方依赖和随附资源保留各自的许可，详见[第三方声明](crates/oc-gui/frontend/src-tauri/resources/THIRD_PARTY_LICENSES.txt)和应用的**帮助与关于**页面。

**你的音乐属于你。** 你使用 OpenCompose 创作的工程、音频、MIDI 等作品完全归你所有；软件许可证仅约束软件本身，不限制你将作品用于商业用途。使用第三方素材时仍需遵守相应的授权条款。

"OpenCompose" 名称和标志用于标识本项目。软件许可证不授予使用这些标识的权限，修改版须使用其他名称。
