# OpenCompose

[English](README.md) · 简体中文

OpenCompose 是一款数字音频工作站（DAW）。你可以在时间线上编曲，在钢琴卷帘里编辑音符，也可以直接修改可读的 `.ocp` 文本。桌面编辑器、命令行和 AI 助手都能操作同一份工程。

- **编曲**　在片段里组合多个乐器，把片段放到轨道上，编辑音符、自动化曲线、音频波形和淡入淡出。
- **音色设计**　使用 OpenSynth、采样器、鼓组和 SoundFont。支持的平台可加载 CLAP、VST3、VST2、AudioUnit 和 LV2 插件。
- **混音与导出**　设置发送、总线效果和侧链，查看电平，离线导出总混音或分轨。
- **与 AI 协作**　在 AI 面板中提出修改要求，或让外部模型通过终端和 MCP 调用工程工具。

[源代码](https://github.com/verithia/opencompose) · [反馈问题](https://github.com/verithia/opencompose/issues) · [中文手册](docs-zh/src/manual/README.md)

## 启动桌面应用

安装 Rust 1.95.0、带 npm 的 Node.js LTS 和当前平台的 Tauri 构建依赖。详见[入门指南](docs-zh/src/manual/getting-started.md)。在仓库根目录运行以下命令。

```sh
cd crates/oc-gui/frontend
npm ci
npm run tauri dev -- --release
```

在工作区选择器中选择**打开工程文件**，打开 [OpenSynth 示例](examples/opensynth_showcase.ocp)，按空格播放。选择**新建工程**可从空白片段工程开始。如果要写乐谱，选择**创建入门示例（乐谱）**，之后用**打开乐谱工程**重新打开。

## 用命令行检查和渲染

回到仓库根目录运行以下命令，生成 `showcase.wav`。

```sh
cargo build --release -p oc-cli
./target/release/ocp validate examples/opensynth_showcase.ocp
./target/release/ocp render examples/opensynth_showcase.ocp -o showcase.wav
```

Windows 下使用 `target\release\ocp.exe`。若独立渲染需要 SoundFont，用 `--soundfont <路径>` 指定音色库。

## 从终端操作会话

想让 OpenCompose 自己调用模型、选择工具并执行任务，可以使用 AI 面板。若由外部模型或脚本决定调用哪些工具，使用 `ocp session`，调用工程工具本身无需模型密钥。

以下示例使用 Bash 和 jq。从仓库根目录构建配套的命令行和桌面程序，并将它们加入当前终端的搜索路径。

```sh
(cd crates/oc-gui/frontend && npm ci && npm run build)
cargo build --release -p oc-cli -p oc-gui
export PATH="$PWD/target/release:$PATH"
```

### 无窗口运行

下面的命令将示例复制到临时工作区，启动只读会话，查询工程摘要，最后自动关闭服务。临时目录中会保留工程副本和独立配置。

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

长期使用时，请指定自己的工作区和其中已保存的工程。需要编辑时，给 `start` 加上 `--allow-edits`。续接已有对话时，保持配置目录和工程不变，将 `--title Sketch` 换成 `--session 会话ID`。

### 连接正在运行的桌面会话

先退出已打开的实例。在仓库根目录运行以下命令，允许终端连接桌面应用。

```sh
(cd crates/oc-gui/frontend && OPENCOMPOSE_SESSION_ATTACH=1 npm run tauri dev -- --release)
```

打开工作区内已保存的工程，在 AI 面板中选择或新建一个对话。无需先给模型发消息。

在另一个终端使用相同的配置目录，确保 `ocp` 已在搜索路径中，然后查询当前会话。

```bash
ready=$(ocp session discover)
echo "$ready" | jq '{mode, workspace, project, session, host}'
```

确认模式为 `desktop`，工作区、工程、对话和宿主都正确，再执行下列命令。连接后可以操作桌面中尚未保存的内容。最后的 `detach` 只断开连接，桌面窗口保持打开，由你决定何时保存。

```bash
session() {
  ocp session --host "$(jq -r .host <<<"$ready")" --session "$(jq -r .session <<<"$ready")" \
    --workspace "$(jq -r .workspace <<<"$ready")" --project "$(jq -r .project <<<"$ready")" "$@"
}
session attach
session tools | jq '.tools[] | select(.available) | .name'
session detach
```

编辑、撤销和获取试听音频的完整示例见[终端会话指南（英文）](docs/terminal-sessions.md)。直接集成可参考[本地 HTTP 与 MCP 服务](docs-zh/src/agent-surface.md)。若要在无窗口模式下运行内置智能体，用 `OPENCOMPOSE_HEADLESS=1 oc-gui` 启动服务，再按[无界面宿主指南（英文）](docs/agent-loop.md#headless-agent-host)调用 `POST /ai/turn`。

## 文档

- [用户手册](docs-zh/src/manual/README.md) · [快捷键与桌面操作](docs-zh/src/manual/gui.md) · [命令行](docs-zh/src/manual/cli.md)
- [OCP 工程格式](docs-zh/src/manual/dsl.md) · [插件](docs-zh/src/manual/plugins.md) · [AI 与插件配置](docs-zh/src/ai-and-plugins.md)
- [组件参考（英文）](docs/components/index.md) · [贡献指南（英文）](docs/contributing.md) · [发行打包（英文）](docs/release.md)

## 许可

OpenCompose 使用 [GNU Affero 通用公共许可证第 3 版或更新版本](LICENSE)（AGPL-3.0-or-later）。分发修改版或通过网络提供修改版服务时，须按许可证要求提供相应的完整源代码。

下列语言组件可选择遵循 [Apache 2.0](LICENSE-APACHE) 或 [MIT](LICENSE-MIT) 许可证，方便其他编辑器和工具读写 `.ocp` 文件。

- `crates/oc-dsl`　工程语法、解析、格式化和序列化
- `crates/oc-device-schema`　设备与合成器参数定义
- `crates/oc-lsp`　语言服务器
- `crates/oc-test-support`　语言组件的测试工具
- `editors/vscode-ocp`　VS Code 扩展

各组件的许可见对应的 `Cargo.toml`。第三方依赖和随附资源保留各自的许可，详见[第三方声明](crates/oc-gui/frontend/src-tauri/resources/THIRD_PARTY_LICENSES.txt)和应用的**帮助与关于**页面。

**你的音乐属于你。** 软件许可证不限制你将自己的工程、音频、MIDI 等作品用于商业用途。使用第三方素材时仍需遵守相应的授权条款。

OpenCompose 名称和标志用于标识本项目。软件许可证不授予使用这些标识的权限，修改版须使用其他名称。
