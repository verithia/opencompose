# 智能体接口 {#agent-surface}

运行中的 OpenCompose 会在回环接口上提供一个 HTTP 服务器。脚本、编辑器或模型通过它读取和编辑当前打开的工程，不需要屏幕自动化；内置的 AI 助手调用的也是同一套工具目录。从用户角度的操作说明见[AI 助手与智能体接口](manual/agents.md)；设计约定见 [Agent feedback loop](../agent-loop.html)（英文）。

## 一个服务器，三种接口 {#one-server-three-surfaces}

| 接口 | 路由 | 说明 |
|---|---|---|
| MCP | `POST /mcp` | 协议版本 `2024-11-05` 的 JSON-RPC 2.0：`initialize`、`tools/list`、`tools/call`。 |
| 直接调用 | `POST /call` | 每个请求调用一个工具：`{"tool": "...", "args": { ... }}`。 |
| AI 助手 | `GET /ai/tools`、`GET /ai/toolsets`、`POST /ai/complete` | 内置 AI 助手可用的工具、它的工具集，以及代它执行的一次服务商调用。 |

`GET /health` 不需要令牌即可应答。`GET /tools` 返回完整的工具目录。

三种接口都读取 `tool_registry::catalog`。每个 `ToolSpec` 把描述和 JSON schema 与一个类型化的 `ToolId` 配对。身份表负责线上名称、所属领域、AI 助手可见性、是否修改工程的标志以及审批策略。后端分发对 `ToolId` 做穷尽匹配，每个服务商收到的都是同一份公布的 schema。内置工具集引用这些身份；用户保存的工具集保留原有的线上名称。

参考类和走带类工具用类型化的请求结构体同时完成请求解码和 schema 生成。为了兼容，它们的外部解码器保留可选的 `null` 值并忽略扩展字段。AI 助手按它公布的对象 schema 校验，拒绝未知字段。没有参数的工具会忽略外部调用者发来的任何载荷，而它在 AI 助手中的 schema 只接受空对象。解码失败时，内部会保留类型化的工具身份、错误码和已知字段，现有的走带响应和参考结果保持原来的线上格式。

```text
tool_registry::catalog  ──►  /tools, /mcp tools/list, /ai/tools
        │                              │
        ▼                              ▼
agent_api::dispatch  ◄──  POST /call, POST /mcp tools/call, panel calls
```

## 离线音频测量 {#offline-audio-measurements}

在 `/call` 的 `result` 中读取 `measurement_validity`，或解析 MCP 的 `result.content[0].text` 中的 JSON。`oc.audio_measurement_validity.v1` schema 适用于 `audio_analyze` 的电平与频谱、`level_window` 和 `mono_fold` 报告，以及包含测量指标的 `audio_compare` 报告。使用测量值前，检查嵌套的 `valid`、`value`、`reason` 和覆盖率字段。值为 null 时可能附有上界或下界。调用成功时也可能有个别测量项不可用。

比对结果中的 `measurement_validity` 描述输入与对齐后的 PCM。精确电平差在对齐前测量。`measurement_validity.score` 提供按覆盖情况计算的总分与参与计分的权重。原有的 `score` 字段沿用历史定义。对于缺少可识别的有效性 schema 的旧报告，测量是否有数据支持仍属未知。

设置 `alignment: "project_clock"` 后，`audio_compare` 需要同步渲染的文件，并使用其完整的原生采样帧范围进行比较。在 `project_clock` 中查看时钟与音频源元数据。候选音频较晚时，`alignment.measured_lag_samples` 为正。实际位移为零。缺少延迟测量依据时，实测延迟为 null。

AI 助手为服务商缩减较大的报告时，会在有限长度的 `measurement_validity_preview` 中保留部分测量项的状态和评分概要。要查看完整的频段数据与评分分项，请读取原始工具结果，或用 `read_toolcall` 分页读取。

调用 `audio_analyze` 并传入 `stereo_evidence: {start: 0, duration: 1}`，即可测量最长四秒的片段。读取 `stereo_evidence` 中采用 `oc.audio_stereo_evidence.v1` schema 的报告。报告提供源声道信息、源文件帧范围、频段覆盖率，以及各时间窗的左右声道电平差、相位、相干度、中侧功率和折叠为单声道的损失。若报告需要分页，AI 助手的 `stereo_evidence_preview` 会保留频段覆盖率及一帧示例。

## 编辑回执 {#edit-receipts}

AI 助手、`/call` 和 MCP 共用同一套编辑回执。提交后可用顶层的 `revision` 确认修订号。同一事务中的多次操作可能共用一个修订号。回执提供 `content_epoch` 时，可用它区分各次操作的临时状态。确认编辑已保存前，请检查操作是否被拒绝、保存是否出现警告。

以前从乐谱编辑、撤销或重做的结果中读取 `project`、`snapshot` 或 `diff` 的客户端，请改用 `project_extract` 刷新相关子树。需要完整快照时，显式调用 `project_get`。新建和打开工程会返回路径和修订号。编辑段落后请通过 `sections_list` 获取更新后的编排。插件编辑会保留音色或状态的相关信息。连接到同一文档的桌面界面另行接收基于当前版本的增量更新，避免工具结果和对话记录反复携带整份工程。

## 工具目录 {#the-catalog}

<!-- tool-registry: mcp=131 panel=103 -->

工具目录中每个 MCP 工具对应一条记录。内置 AI 助手另外增加三个本地工具，它们的处理函数在智能体循环中，不在 `dispatch` 中：

- `edit_subtree` 提议替换一个子树，由你决定是否接受。在没有人可以询问的一轮中，它会在该轮内直接应用替换。
- `plan_update` 记录对话的目标和计划。
- `ask_user` 在需要你做决定时问你一个问题。在无人值守的一轮中，它会立即回答当前没有用户（见 [Agent feedback loop](../agent-loop.html)（英文））。

工具按领域分组：工程与编排、轨道、预设、效果器、设备、总线、走带、渲染、分析、MIDI、插件与插件索引、SoundFont、采样、内容、会话、撤销、事务、技能、音频以及系统能力。

`project_search` 是两种接口都提供的只读名称查找工具。调用方在猜测轨道、预设、乐段、总线、段落、标记、效果器或乐句的名称之前，先用已知的词搜索。返回结果是数量有限的命中列表，每条都带有可寻址的 `path`；段落和标记的 `path` 指向 `sections`。

## AI 助手可以调用什么 {#what-the-panel-may-call}

AI 助手能调用哪些工具由 `ToolId` 元数据决定，与传输方式无关。AI 助手只公布已启用的工具，外加 `edit_subtree`、`plan_update` 和 `ask_user`。拒绝某个工具时，拒绝信息会写明该工具被排除的原因。

AI 助手排除以下工具：

- 读写任意文件路径或列出文件系统路径的工具：`project_open`、`project_save`、`midi_import_preview`、`midi_import_apply`、`midi_export`、`plugins_save_state` 和 `sampler_assets`。
- `project_new`，因为它会替换当前会话。
- 进程级的插件操作和原生窗口：`plugins_scan`、`plugins_load`、`plugins_open_gui`、`plugins_close_gui` 和 `plugins_has_gui`。
- 写入应用内容目录和 SoundFont 文件夹的工具：`content_library_register`、`content_library_remove`、`content_library_rescan`、`soundfont_install` 和 `soundfonts_remove`，以及需要联网刷新的 `plugin_index_refresh`。
- 主机音频配置和设备级静音：`audio_devices`、`audio_config`、`transport_mute` 和 `transport_unmute`。
- 不限长度的渲染：`render_offline` 和 `render_stems`。请改用 `render_range`；加上 `stems: true` 后，它能对一个时间窗口完成同样的工作。
- 通过 `project_edit` 整体替换子树，这类操作必须走 `edit_subtree` 提议。
- `sessions_delete`，它会删除已保存的对话。
- `system_capabilities` 的 `plugin_formats` 列出当前宿主可渲染的外部插件格式。具体插件是否安装请查插件清单。支持某种格式不代表插件授权、架构或编辑器一定可用。

## 工程结构与乐段编辑 {#clip-projects}

所有 `.ocp` 工程均采用统一的乐段文档模型。桌面应用的**新建工程**、**创建入门示例**和**打开工程文件…**都会打开或创建 `.ocp` 工程。外部客户端调用 `project_new` 或 `project_open` 时直接读写 `.ocp` 工程（传入绝对路径和当前修订号；`clips: true` 仅保留作兼容，`clips: false` 会被拒绝）。不指定 `template: "starter"` 时，新建工程默认为空。AI 助手直接编辑当前打开的文档。

1. 先调用 `project_get`，传入 `{"view":"summary"}`，获取修订号、内容版本号、对象数和回放限制。每次读取分页时，将这两个返回值分别作为 `expected_revision` 和 `expected_content_epoch` 传入。使用 `view: "targets"` 浏览目标，或缩小到具体对象，例如在 `events` 视图中用乐器的 `owner_id` 查阅事件，或在 `active_range` / `coincident_triggers` 视图中按 `start_bar` 与 `end_bar` 查阅区间内生效的放置与重叠触发。将返回的 `next_offset` 作为下一次查询的 `offset`，直到它为 null。每页最多返回 50 个条目，编码后不超过 8,000 字节。如果页面提示数据已过期，请重新读取摘要。空参数仍可获取完整快照，但快照必须符合传输上限。使用 `project_dsl` 获取准确的源码。对象编号只对当前文档有效，结构编辑后可能变化。
2. 从目标中选择 `path`，支持的类型有 `clip`、`placement`、`instrument`、`preset`、`effect`、`track` 和 `bus`。用 `project_extract` 提取最小子树；新增顶层定义（`@preset`、`@clip`、`@track`、`@bus`、`@section`、`@group` 或 `@master`）请使用 `project_insert`，无需重写根 `project`，回执会直接返回新建目标的编号。
3. 修改共享定义会影响每一处使用。若只想改动单个放置实例，先调用 `clip_operation`，传入 `action: "make_unique"`、`name`、`placement_id`、`expected_revision` 和 `expected_content_epoch`，读取新副本编号后再编辑。移动放置使用 `action: "move"`（传 `track_id` 与 `start`，如 `3:1`）；`clip_operation` 还支持 `"mute"`、`"unmute"`、`"trim"`、`"split"`（在指定位置拆分）和 `"duplicate"`（可选 `delta_quarters`）。
4. 使用 `project_validate` 校验候选替换。在内置 AI 面板中通过 `edit_subtree` 提议修改；外部客户端调用 `project_edit`，传入路径、替换文本、`expected_revision` 以及 `project_extract`、`project_context`、`project_get` 或 `project_dsl` 返回的 `base`（或传入完整当前源码 `expected_dsl`，每次只选一种形式）。检查修改回执，需要刷新目标列表时重新读取摘要。
5. 对比工作区内的参考音频时，先使用 `audio_reference_attach` 将工作区内的音频文件导入会话归档，再把返回的 `source_render` 路径传给 `audio_analyze`、`audio_compare`、`analyze_notes`、`audition_clip_source` 或 `audio_clip_transients`。`audition_range` 与 `render_range` 支持 `tracks`、`exclude_tracks`、`clip_id`、`placement_id`、`instrument_id`、`output_id` 和 `dry: true`；当内联试听被截断时，`audition_range` 返回 `next_start_s` 供连续试听，并在 `source_render` 中保留完整未截断的渲染文件。

编辑回执和校验结果每页最多提供 8 条警告，警告数组上限为 3 KiB。若还有下一页，请将 `next_warning_offset` 作为 `warning_offset`，用相同的路径和替换内容再次调用 `project_validate`。分页时 `warning_count` 表示总数。若修订号变化，请从头读取。单条乐段警告过大时会标记 `oversized: true`，并保留诊断代码和源码位置，供定位原文。校验错误仍会阻止编辑。

编辑已获取的托管乐器自动化乐段时，请保留原生参数编号和 `receiver:` 插件选择器。更改显示名称会保留同一个目标。如果接收插件已更换，`project_validate` 会返回 `authored.hosted_receiver_changed` 警告，`project_get.authored.dormant_hosted_automation` 会列出未生效的乐段编号。仍可编辑源码，未生效的乐段会暂停参数写入。

以下是一个完整的根 `project` 替换示例，轨道会演奏两遍：

```ocp
@ocp "0.1.0"
@project "First pass"
  tempo: 110
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    C4 q
    @2 [E4 G4] h mf
@track Keys
  clip: line [1:1 - 2:1], x2
```

桌面端在源码编辑之外同时提供乐段编辑器、预设、鼓组、带 34 款内置设备的混音器、速度/拍号轨和标记编辑。AI 面板把同一轮的编辑归入一个批处理并提供 `undo`，外部客户端也可以在批处理外调用 `redo`。`GET /ai/tools` 与面板应用相同的工作区与工具集筛选，旧版乐谱专用工具请求会被拒绝。

## 工具集 {#toolsets}

一个对话可以把 AI 助手的工具缩小到若干个具名工具集。工具集就是一组工具名称。对话提供你所选工具集的并集，所以取消选择某个工具集，会把它的工具同时从公布的列表和请求中移除。

内置工具集划分了 AI 助手的全部工具，所以每个工具都能被用到。`~/.opencompose/ai/toolsets.json` 可以添加你自己的工具集，但不能重新定义内置 id。如果该文件损坏，AI 助手仍会使用内置工具集正常打开，并记录这个问题。选择只能缩小策略范围：被排除的工具即使出现在某个工具集中，也仍然被排除。

## 技能 {#skills}

技能是一份简短的参考笔记，模型需要时才会读取。内置技能编译在应用中，`~/.opencompose/ai/skills/<id>.md` 可以添加你自己的技能，但不能重新定义内置 id。索引中不包含笔记正文。`list_skills` 返回每个技能的 id、标题、类别、版本、来源以及阅读时机说明；`read_skill` 返回笔记正文及其引用的面板工具（自动遵循工作区与工具集筛选）。

如果某次拒绝正好有内置技能解释，应答会在错误旁附上 `"skill": "<id>"`，调用方可以读那篇笔记，了解该怎么完成任务。错误文本本身保持不变。

## 事务与修订号 {#transactions-and-revisions}

每个修改类工具都接受 `expected_revision`。如果它与当前修订号不符，调用会失败，较新的工作保持不变。

- `transaction_begin` 为工程、DSL 文本、未保存标志、文件路径和撤销标记创建快照，并返回基准修订号。
- 在打开的批处理中，修改不会逐个发布修订号，批处理内的每次调用 `expected_revision` 都接受基准修订号。
- `transaction_commit` 将有更改的批次发布为一个修订号和一条撤销记录。批次恢复到起始源码时，`content_epoch` 仍可能更新，修订号和撤销记录保持原样。
- `transaction_rollback` 恢复批次开始时的文档和历史。回滚已做出的改动时，修订号可能向前推进，让过期的校验失败。
- 失败的修改不会改变任何东西，批处理保持打开。`dispatch` 把错误作为调用结果返回，之前的编辑仍留在批处理中。客户端直接持有的批处理只会被显式的 `transaction_rollback` 丢弃；提交失败时批处理仍为持有者保持打开。AI 助手或无人值守的一轮在任何结束方式下（包括取消和停止）都会提交它自己的批处理。
- 批次结束后，可使用保存、重做和桌面的历史控件。批次所有者可以用 `undo` 撤回批次内的编辑。

客户端连接到桌面时，事务关闭后会向编辑器发布文档更改。事件遵循桌面的编辑发布约定。HTTP 和 MCP 工具响应各自保留原有格式。

完整的约定，包括智能体对编辑之后才完成的渲染可以作何假设，见 [Agent feedback loop](../agent-loop.html)（英文）。

## 凭据 {#credentials}

服务器绑定 `127.0.0.1` 的 38642 端口，如果被占用，则使用其后二十个端口中第一个空闲的端口。`OPENCOMPOSE_AGENT_PORT` 可以修改基准端口。`~/.opencompose/agent.json` 保存 `{ "port", "token", "pid", "version" }`。以 `X-OpenCompose-Token: <token>` 或 `Authorization: Bearer <token>` 的形式发送令牌。

凭据属于单个进程，绝不会写入工程或日志。

## AI 助手的服务商通道 {#the-panels-provider-path}

`POST /ai/complete` 通过 AI 助手使用的编码器执行一次服务商调用。请求体为 `{provider, messages, tools?, max_tokens?}`，成功时的应答是解码后的线上消息，旁边附 `"ok": true`。

失败时，应答使用该失败类别对应的 HTTP 状态码，请求体为 `{"ok": false, "error": "<message>", "kind", "retryable", "reauth"}`：

| 状态码 | 含义 |
|---|---|
| 400 | 请求格式错误。 |
| 401 | 服务商拒绝了凭据。 |
| 403 | 服务商不允许使用该模型。 |
| 409 | 保存的服务商或端点需要修正。 |
| 429 | 触发速率限制。 |
| 502 | 回复无法使用或被截断。 |
| 503 | 服务商超时或无法连接。 |

`error` 始终是普通字符串，所以在引入失败类别之前编写的调用方仍能正常工作。`retryable` 表示再次发送同一轮是否可能成功，`reauth` 表示操作者是否需要重新登录。该端点从不记录请求或凭据。密钥保存在操作系统的凭据存储中，绝不会写入工程；服务商的设置方法见[AI 助手与智能体接口](manual/agents.md)。

## 添加工具 {#adding-a-tool}

1. 在 `tool_registry/identity.rs` 中添加身份及其元数据。
2. 在 `tool_registry::catalog` 中添加它的 `ToolSpec` 和输入 schema。
3. 在 `agent_api::dispatch` 的穷尽匹配中添加该 `ToolId` 的分支。
4. 在身份元数据中设置 AI 助手可见性。被排除的工具需要写明原因。
5. 把该 `ToolId` 加入负责其领域的内置工具集。
6. 如果这个工具改变了用户可以提出的请求，在[AI 助手与智能体接口](manual/agents.md)中描述它。页面中出现工具目录里没有的工具名时，`scripts/check-docs.sh` 会报错。
