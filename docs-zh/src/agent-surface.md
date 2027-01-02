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

## 为外部工具调用添加说明 {#describe-an-external-tool-call}

要在对话中为工具条目添加标题，请在 `POST /call` 请求中将 `description` 与 `tool` 和 `args` 放在同一层。工具仍按原样接收参数对象。

```json
{"tool":"project_get","args":{"view":"summary"},"description":"查看副歌编排"}
```

使用 MCP 时，请将标题放在 `params._meta["opencompose/description"]` 中。

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"project_get","arguments":{"view":"summary"},"_meta":{"opencompose/description":"查看副歌编排"}}}
```

请使用不超过 160 个 Unicode 字符的单行纯文本，避免写入路径、源码、凭据或其他隐私信息。说明未通过校验时，`/call` 返回 HTTP 400 和 `kind: "invalid_description"`，MCP 返回 JSON-RPC 错误 `-32602`。省略说明或传入 `null` 时，条目显示工具摘要。

桌面端会在调用开始时选定的对话中显示实时活动，并将完成后的条目保存在该对话中。要将直接调用绑定到指定的已保存对话，请在工具和参数之外传入 `session_id` 及其绝对 `project_path`。标题的显示和保存需要有对应的对话。终端用法见[命令行](manual/cli.md#describe-a-terminal-tool-call)。

## 离线音频测量 {#offline-audio-measurements}

在 `/call` 的 `result` 中读取 `measurement_validity`，或解析 MCP 的 `result.content[0].text` 中的 JSON。`oc.audio_measurement_validity.v1` schema 适用于 `audio_analyze` 的电平与频谱、`level_window` 和 `mono_fold` 报告，以及包含测量指标的 `audio_compare` 报告。使用测量值前，检查嵌套的 `valid`、`value`、`reason` 和覆盖率字段。值为 null 时可能附有上界或下界。调用成功时也可能有个别测量项不可用。

比对结果中的 `measurement_validity` 描述输入与对齐后的 PCM。精确电平差在对齐前测量。`measurement_validity.score` 提供按覆盖情况计算的总分与参与计分的权重。原有的 `score` 字段沿用历史定义。对于缺少可识别的有效性 schema 的旧报告，测量是否有数据支持仍属未知。

在终端会话里，一次 `render_range` 就能同时取得主输出、总线返回和汇总后的侧链输入。启用 `stems`、`float_wav` 和 `retain_audio`，并指定 `capture_buses: ["room"]` 和 `capture_detectors: ["bus(room).fx1.sidechain1"]`。这些信号和 `retain_tracks` 指定的优先轨道共用 16 个名额。比较返回的 `native_reference` 之前，先用 `retention_manifest` 核对实际保留的信号。

试听窗口按工程时间定位。整曲导出文件的开头可能有用于对齐各路信号的额外帧。逐采样比较时请使用同步捕获。普通分轨文件仍以文件开头为时间起点。

要排查哪个环节改变了音色，可以给同一段演奏选择不同的取音点。`placement(a).instrument(lead).tap(source)` 取摆放增益之后、输出效果器之前的信号。`.tap(fx1)` 取第一个效果器之后的信号，`.tap(post_fx)` 取整条效果器链之后、声像和推子之前的信号。鼓组的第二个输出可以写成 `placement(a).instrument(kit).out(out2).tap(post_fx)`。只允许选择一条明确的演奏或总线，不能同时要求分轨或干声。用 `clip_evidence.signal_selector` 核对取音点。要分析单独渲染的音频，可以同时启用 `float_wav` 和 `retain_audio`，再传入返回的 `source_render`。

`bus(room).tap(source).range(0s,2s)` 取总线的输入总和。`bus(room).tap(post_fx).range(0s,2s)` 取总线推子之前的处理结果。Bounce 打印会补偿处理延迟。要只试听某个效果器之后的信号，可用 `audition_range` 或 `render_range`。

要单独听一条总线的返回信号，可以给 `audition_range` 或 `render_range` 传入选择器 `bus(room).range(0s,2s)`。取样点在总线推子之后，侧链输入会保留。宿主沿用同步捕获的延迟补偿和工程导出采样率。工程未指定采样率时使用设备采样率。刻意加入的延时和回声会保留。试听副本可以降低采样率。要比较时序，请使用同一次同步捕获的音频引用。

设置 `alignment: "project_clock"` 后，`audio_compare` 需要同步渲染的文件，并使用其完整的原生采样帧范围进行比较。在 `project_clock` 中查看时钟与音频源元数据。候选音频较晚时，`alignment.measured_lag_samples` 为正。实际位移为零。缺少延迟测量依据时，实测延迟为 null。

要比较一次已提交的编辑，在编辑前后渲染同一输出、同一采样帧区间。将两次的 `clock.capture_id` 按参考、候选的顺序填入 `revision_pair`。宿主会核对所选信号及其输入，包括侧链。`project_clock.dependency_changes` 列出编辑引入和移除的媒体。若原路径的采样内容被覆盖，比较会被拒绝。请把新录音另存为新文件。

AI 助手为服务商缩减较大的报告时，会在有限长度的 `measurement_validity_preview` 中保留部分测量项的状态和评分概要。对比报告的 `sample.max_abs_difference` 表示对齐后重叠部分的最大采样差值绝对值。零差值只适用于实际对比的帧、声道和采样率。要查看完整的频段数据与评分分项，请读取原始工具结果，或用 `read_toolcall` 分页读取。

若要同时测量总线输入和第一段效果器输出，在同一次请求中指定 `capture_stages: ["bus(room).tap(source)", "bus(room).tap(fx1)"]`。各测量点共用渲染区间，每个占用一个指定名额。

速度或拍号改变时，可以在按顺序指定两次录制的同时提供 `musical_range: "project.range(5:1,7:1)"`。宿主按各自的时钟测量，分别报告时长和电平，省略波形相似度与延迟估计。要盲听，在会话中用 `audio_compare` 的 `blind` 参数，先用 `op: "prepare"` 取得响度匹配的 A、B 两段试听，再用同一 `pair_id` 及 `op: "judge"` 提交偏好。提交后才能看到来源、测量时段和增益。

要测量特定频段，调用 `audio_analyze`，传入 `band_window: {start: 0.1, duration: 0.5, low_hz: 14000, high_hz: 18000}`。优先用保留的原始音频引用 `native_reference` 作为 `path`。16 kHz 试听副本最多只能保留 8 kHz 以内的频率。`listening_derivation` 记录了声道选择、重采样及带宽上限，录音本身的有效带宽可能更窄。

调用 `audio_analyze` 并传入 `stereo_evidence: {start: 0, duration: 1}`，即可测量最长四秒的片段。读取 `stereo_evidence` 中采用 `oc.audio_stereo_evidence.v1` schema 的报告。报告提供源声道信息、源文件帧范围、频段覆盖率，以及各时间窗的左右声道电平差、相位、相干度、中侧功率和折叠为单声道的损失。若报告需要分页，AI 助手的 `stereo_evidence_preview` 会保留频段覆盖率及一帧示例。

## 编辑回执 {#edit-receipts}

终端会话重连后，若丢失了请求 ID，可用 `recent` 查找近期调用，再用 `progress ID` 取回回执。请求 ID 请使用不含工程内容和敏感信息的标识。再次编辑前，先读取当前工程状态。

AI 助手、`/call` 和 MCP 共用同一套编辑回执。提交后可用顶层的 `revision` 确认修订号。同一事务中的多次操作可能共用一个修订号。回执提供 `content_epoch` 时，可用它区分各次操作的临时状态。确认编辑已保存前，请检查操作是否被拒绝、保存是否出现警告。

以前从乐谱编辑、撤销或重做的结果中读取 `project`、`snapshot` 或 `diff` 的客户端，请改用 `project_extract` 刷新相关子树。需要完整快照时，显式调用 `project_get`。新建和打开工程会返回路径和修订号。编辑段落后请通过 `sections_list` 获取更新后的编排。插件编辑会保留音色或状态的相关信息。连接到同一文档的桌面界面另行接收基于当前版本的增量更新，避免工具结果和对话记录反复携带整份工程。

## 工具目录 {#the-catalog}

<!-- tool-registry: mcp=137 panel=109 -->

工具目录中每个 MCP 工具对应一条记录。内置 AI 助手另外增加三个本地工具，它们的处理函数在智能体循环中，不在 `dispatch` 中：

- `edit_subtree` 提议替换一个子树，由你决定是否接受。在没有人可以询问的一轮中，它会在该轮内直接应用替换。
- `plan_update` 记录对话的目标和计划。展开步骤下的**判断与依据**，可查看此前的工具调用、音频引用、助手的判断和放弃某次尝试的原因。完成标记只表示进度。使用旧结果前，请先核对当前工程。
- `ask_user` 在需要你做决定时问你一个问题。在无人值守的一轮中，它会立即回答当前没有用户（见 [Agent feedback loop](../agent-loop.html)（英文））。

工具按领域分组：工程与编排、轨道、预设、效果器、设备、总线、走带、渲染、分析、MIDI、插件与插件索引、SoundFont、采样、内容、会话、撤销、事务、技能、音频以及系统能力。

`project_search` 是两种接口都提供的只读名称查找工具。调用方在猜测轨道、预设、乐段、总线、段落、标记、效果器或乐句的名称之前，先用已知的词搜索。返回结果是数量有限的命中列表，每条都带有可寻址的 `path`；段落和标记的 `path` 指向 `sections`。

### 按任务查找控件 {#find-controls-for-the-current-task}

用 `devices_catalog {}` 查看内置混音设备编号和控件数量。用 `{"device":"delay","intent":"time"}` 查看延迟设备定义，或用 `{"target":"bus:echo","effect_index":0,"intent":"time"}` 检查已添加的设备。查询插入设备时，结果会按适用性排列控件，并用实际单位显示已写入工程的值。自由时间以毫秒表示，同步时间以四分音符表示。

用 `{"preset":"lead","intent":"decay"}` 查看 OpenSynth 的包络和相关控件。用 `{"preset":"bass","intent":"glide"}`（也可用 `portamento`）查找单音模式、滑音时间和连奏控件。OpenSynth 会优先显示当前信号路径中的相关控件，随后显示需要调整其他设置才能听到变化的相关控件。用 `key` 查找 `"amp.release"` 或 `"mod.3.amount"` 等确切参数，结果会列出可用的枚举选项。在乐段工程中，把返回的 `path`（如 `"preset:1"`）传给 `project_extract`，替换预设时也使用这个路径。`activity` 和 `requires` 描述可听见改动的条件。`value_source` 区分工程中写入的值、设备定义默认值和未知值。引用外部状态文件且未明确设置的值会标记为未知，结果包含 `external_state_unread`。通过 `instrument: "builtin.open_synth"` 配合参数前缀或组名，可以查看底层设备定义和带编号的参数模板。

用 `plugins_params` 检查已加载的外部预设，可选传入 `intent` 或 `query`，用 `id` 精确查找原生参数。结果包含插件报告的参数名称、显示值和访问标志。已知访问标志时，`include_read_only: true` 会同时列出只读或隐藏控件。查询可以读取已有实例，无需加载插件或打开编辑器。

排序后的结果首屏最多提供八个控件。读取下一页时保留相同的筛选条件，将 `next_offset` 作为 `offset` 传入。查询工程状态时，也将返回的 `revision` 和 `content_epoch` 分别作为 `expected_revision` 和 `expected_content_epoch` 传入。工程变化后从头读取。使用 `key` 或原生 `id` 定位要查询或编辑的参数。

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
2. 从目标中选择 `path`，支持的类型有 `clip`、`placement`、`instrument`、`preset`、`effect`、`track` 和 `bus`。用 `project_extract` 提取最小子树。提取结果包含末行的行内注释，追加子项时请将其保留在原行。声明之后的独立注释行不属于编辑范围。新增顶层定义（`@preset`、`@clip`、`@track`、`@bus`、`@section`、`@group` 或 `@master`）请使用 `project_insert`，无需重写根 `project`，回执会直接返回新建目标的编号。
3. 使用 [`query` 和 `edit`](#local-queries-and-edits) 查阅并修改局部内容。通过源码替换修改共享乐段的单个实例时，请先调用 `clip_operation`，传入 `action: "make_unique"`、`name`、`placement_id`、`expected_revision` 和 `expected_content_epoch`，读取新副本编号后再编辑。移动实例使用 `action: "move"`（传 `track_id` 与 `start`，如 `3:1`）。`clip_operation` 还支持 `"mute"`、`"unmute"`、`"trim"`、`"split"`（在指定位置拆分）和 `"duplicate"`（可选 `delta_quarters`）。
4. 使用 `project_validate` 校验候选替换。在内置 AI 面板中通过 `edit_subtree` 提议修改；外部客户端调用 `project_edit`，传入路径、替换文本、`expected_revision` 以及 `project_extract`、`project_context`、`project_get` 或 `project_dsl` 返回的 `base`（或传入完整当前源码 `expected_dsl`，每次只选一种形式）。检查修改回执，需要刷新目标列表时重新读取摘要。
5. 对比工作区内的参考音频时，先使用 `audio_reference_attach` 将工作区内的音频文件导入会话归档，再把返回的 `source_render` 路径传给 `audio_analyze`、`audio_compare`、`analyze_notes`、`audition_clip_source` 或 `audio_clip_transients`。`audition_range` 与 `render_range` 支持 `tracks`、`exclude_tracks`、`clip_id`、`placement_id`、`instrument_id`、`output_id` 和 `dry: true`；当内联试听被截断时，`audition_range` 返回 `next_start_s` 供连续试听，并在 `source_render` 中保留完整未截断的渲染文件。
   单独试听音轨或摆放时，SFZ 检查覆盖选中的乐器和相关侧链。其他无关音轨缺采样不会影响这次检查。若返回 `partial_render: true`，先查看 `missing_sfz_samples`，再决定是否与参考音频比较。完整混音会检查所有未静音的摆放。

调用 `render_compat_report` 可检查当前工程的采样器覆盖。`sampler.unmapped_note` 表示实际琴键或力度没有对应区域，`sampler.partial_sequence` 表示轮询中的部分位置可能静音。两者均为提示。用 `sampler_offset: 0` 逐条查看事件，把返回的 `occurrences` 条数加到 `sampler_coverage.page.offset` 得到下一页偏移量，达到 `sampler_coverage.page.total` 后停止。编辑工程后从头读取。完整摆放区间若返回 `sampler_coverage`，其中包含所选演奏源及保留的侧链。试听较短时间区间时，可另用兼容性报告检查覆盖。

编辑回执和校验结果每页最多提供 8 条警告，警告数组上限为 3 KiB。若还有下一页，请将 `next_warning_offset` 作为 `warning_offset`，用相同的路径和替换内容再次调用 `project_validate`。分页时 `warning_count` 表示总数。若修订号变化，请从头读取。单条乐段警告过大时会标记 `oversized: true`，并保留诊断代码和源码位置，供定位原文。校验错误仍会阻止编辑。

编辑已获取的托管乐器自动化乐段时，请保留原生参数编号和 `receiver:` 插件选择器。更改显示名称会保留同一个目标。如果接收插件已更换，`project_validate` 会返回 `authored.hosted_receiver_changed` 警告，`project_get.authored.dormant_hosted_automation` 会列出未生效的乐段编号。仍可编辑源码，未生效的乐段会暂停参数写入。

### 代理写入简写

保存的乐段工程在顶层定义每个乐段，在轨道上用 `clip: 名称` 放置。每个定时事件都有乐段内的起点。完整工程源码、读取结果和保存的文件均使用这种形式。

通过 `project_insert` 或轨道子树替换提交轨道时，代理写入接口可以展开轨道内的乐段简写。写入乐段时也可使用固定 `step:` 或 `step: follow`。每个乐器从乐段的零点开始，显式位置会重新设定该乐器的游标。固定步长从当前起点前进指定距离。跟随模式按写出的时值前进，省略步长时也采用跟随模式。若无法根据时值推算下一个起点，请明确给出位置或固定步长。

例如，工程中已有 `piano` 预设时，可以将下列轨道块交给 `project_insert`。

```text
@track Keys
  @clip groove [1:1 - 2:1] | step: 8th
    - keys | preset: piano
      C4 q
      E4 8th
```

写入后，源码分别保存乐段定义和放置。固定步长使第二个音从半个四分音符处开始。

```ocp
@preset piano | source: soundfont, program: 0
@clip groove
  - keys | preset: piano
    @0 C4 q
    @0.5 E4 8th
@track Keys
  clip: groove [1:1 - 2:1]
```

以下是一个完整的根 `project` 替换示例，轨道会演奏两遍：

```ocp
@ocp "0.1.0"
@project "First pass"
  tempo: 110
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    @0 C4 q
    @2 [E4 G4] h mf
@track Keys
  clip: line [1:1 - 2:1], x2
```

桌面端在源码编辑之外同时提供乐段编辑器、预设、鼓组、带 34 款内置设备的混音器、速度/拍号轨和标记编辑。AI 面板把同一轮的编辑归入一个批处理并提供 `undo`，外部客户端也可以在批处理外调用 `redo`。`GET /ai/tools` 与面板应用相同的工作区与工具集筛选，旧版乐谱专用工具请求会被拒绝。

### 查询和编辑局部内容 {#local-queries-and-edits}

用 `query` 的 `op: "overview"` 查看与工程区间相交的所有乐段实例。`continues_from_left` 和 `continues_to_right` 分别标出实例是否延伸到区间起点之前或终点之后。用 `op: "placements"` 按起点或相交范围查找实例，用 `op: "events"` 读取事件或自动化关键帧的源码行。查询事件时加上 `resolved: true`，可获取以四分音符为单位的精确乐段位置和工程位置。

选择器以 `project`、`track(Keys)`、`clip(line)` 或 `placement(id)` 开头。在实例后加 `.pass(2)` 选择第二遍播放，在乐段或实例后加 `.instrument(voice)` 选择一个乐器的事件序列。把 `.range(start,end)` 放在最后。查询编曲时也可用 `.section(chorus)` 指定区间。带空格、标点或仅由数字组成的名称要加引号，例如 `clip("Lead A")`。不加引号的数字是当前查询返回的编号。直接查询乐段时使用乐段内位置，例如 `range(0q,4q)`。查询编曲时使用工程时间，例如 `range(5:1,7:1)`。

区间包含起点，排除终点。默认的 `onset` 只选起点位于区间内的事件。用 `range(start,end,overlap)` 还能选中早于区间起点、仍在持续的事件。相交匹配选择整条原始事件。自动化关键帧在两种模式下都按位置匹配，包含起点且排除终点。

分页时保持选择器和返回内容设置一致。把 `next_offset` 作为下一页的 `offset`，并将首条回执中的 `document_start`、`revision` 和 `content_epoch` 分别用作 `document_start`、`expected_revision` 和 `expected_content_epoch`。每次调用 `edit` 也要传入这三个字段。版本过期时重新查询。编辑会匹配完整的选择范围，包括尚未返回的分页条目。

用 `edit` 将声明编辑和事件变换合成一次改动，设置 `op: "batch"` 和 `selector: "project"`，并在外层请求中传入当前的 `document_start`、`expected_revision` 和 `expected_content_epoch`。改动整项声明时，用 `replace` 或 `remove` 的选择器指定完整对象，例如 `preset(keys)`、`clip(line).instrument(voice)`、`track(Keys)`、`placement(first)` 或 `bus(room)`。`replace` 和 `insert` 需要提供完整的 `dsl`。插入会将顶层声明追加到文件末尾，前面的改动可以引用稍后才添加的名称。

要重写单个乐器在某个区间内起奏的事件，可在 `changes` 中加入一项局部 `replace`。下面的例子替换乐段第一个四分音符内起奏的事件，保留从区间外延续进来的音符。

```json
{"op":"replace","selector":"clip(line).instrument(voice).range(0q,1q)","dsl":"@0q C4 8th v=80\n@1/2q E4 8th v=72"}
```

用默认的 `onset` 模式选中已有事件。要只编辑某一遍播放，可指定 `placement(a).pass(2).instrument(voice).range(5:1,5:2)`，需要隔离时在该项加上 `make_unique: true`。此时选择器使用工程时间，写入的每行事件仍须明确标出乐段内的位置，换算后必须落在所选区间内。自动化关键帧用 `transform_points` 编辑。

用 `query` 检查单个接收端的自动化和输入。

- `{"op":"effective_automation","selector":"bus(room)","at":"2:1"}` 返回在该工程位置生效的自动化写入。一起读取 `target_value.value` 和 `target_value.domain`，这里的值是运行时平滑和调制之前的目标值。支持 `master`、总线和摆放上的指定乐器，例如 `placement(a).instrument(voice)`。无法求值时，查看返回状态和工程的播放诊断。
- `{"op":"incoming_routes","selector":"bus(room)"}` 返回总线或主输出的直接输入，包括侧链检测信号。要查询摆放上的侧链输入，可选中该摆放，也可再指定乐器。并行路由拥有不同的 `index`。回执会标记隐含的主输出路由，并列出发送取音点和显式的发送量与声像。翻页时沿用相同的接收端和查询参数。

替换乐器前，用 `query` 查询 `{"op":"preset_check","selector":"clip(line).instrument(voice)","preset":"preset(keys)"}`。这一步只比较一个候选预置，不修改工程。返回 `needs_mapping` 时，先核对缺少的鼓垫、变化的 MIDI 音高和目标鼓垫。长列表要检查截断标记。工程有变化时重新查询。

在批次里用 `{"op":"randomize_preset","selector":"preset(keys)","seed":42}` 随机调整 OpenSynth 音色。初始音色和种子相同时，结果相同。用 `{"op":"macro_learn","selector":"preset(keys)","macro_index":1,"control":"filter.cutoff"}` 绑定宏，编号为 1–8。每个预置在同一批次只能调整一次。重复学习同一映射会解除绑定，重试前先查看 `macro_results`。目标不支持或矩阵已满时，预置保持不变。

让乐器单独使用一份预置时，在批次中加入 `{"op":"make_preset_unique","selector":"clip(line).instrument(voice)","name":"Glass"}`。这会影响 `line` 的所有实例。只改一个实例时，改用 `placement(a).instrument(voice)`，并用 `make_unique: true` 授权拆分共享引用。其他乐器继续使用原预置。默认只复制音色定义。如果乐器会失去原本生效的自动化，宿主会提示。要把预置的自动化乐段和摆放一起复制并指向新预置，请加 `copy_automation: true`。同一批次中还可以紧跟一条 `randomize_preset` 或 `macro_learn`，用新名称指向刚刚创建的预置。

用 `query` 浏览工作区内已保存的工程，传入 `{"op":"preset_library","selector":"project","source_project":"library/keys.ocp","limit":20}`。`presets` 列出名称、类型和效果器数量。用 `next_offset` 作为下一页的 `offset`，直到返回空值。翻页时带上首页的 `source_sha256`、`document_start` 和对应的 `expected_revision`、`expected_content_epoch`，以检查两个工程是否发生变化。

跨工程复用而不立即分配给乐器时，批次中只放 `{"op":"copy_preset","source_project":"library/keys.ocp","preset":"Borrowed"}`。源路径相对于当前工作区。涉及外部文件时先保存目标工程。支持的采样会复制到目标工程的媒体目录，原工程离线后仍可使用。已保存的插件状态也可一并复制。工具无需加载插件即可检查声明的格式，以及 OpenCompose 状态封装内的标识和完整性信息。若 `copied_preset.plugin_dependencies_unverified` 为真，请确认目标环境已安装该插件及其内部引用的音色库。路径不安全或状态归属不明确时会拒绝复制。重名时以 `copied_preset.name` 为准，文件数见 `copied_preset.asset_count`。用 `dry_run` 验证时不会创建文件。

如果希望一次撤销复制和分配两个操作，在同一条 `copy_preset` 中加入乐器的 `selector` 和查询返回的 `source_sha256`。鼓垫名称不同时，用 `pad_map` 指定映射。默认保留目标乐器的宿主效果器链，显式设置 `replace_effects: true` 才会替换。源工程发生变化时要重新查询。

要精确复制一段编排，可用 `{"op":"duplicate_range","selector":"track(Keys).range(1:1,3:1)","at":"5:1","to_track":"track(Echo)"}`。省略 `to_track` 就复制到原音轨。跨全部音轨用 `project.range(1:1,3:1)`，也可用 `project.section(verse)` 指定已命名的区间。`duplicate_range` 和 `move_range` 都取实例与左闭右开区间的交集，包含在区间之前就已开始的实例。互不冲突的区间操作可以放入同一批次。整小节操作要单独提交。移动时保留原位置上区间外的部分。其他实例不会被推移。目标处的速度和拍号生效，七个四分音符的长度保持不变，跨越的小节数可以改变。

跨所有音轨插入空小节可用 `{"op":"insert_bars","selector":"project.range(1:1,3:1)","at":"5:1","make_unique":true}`。源区间决定插入的小节数。要删除整小节，可用 `{"op":"delete_bars","selector":"project.range(5:1,7:1)","make_unique":true}`。这两种操作都会移动后续内容，边界必须在小节起点。只有这两种操作支持 `carry_clock: true`。开启后，插入会复制源区间的速度和拍号变化，删除会移除对应的变化，接回后续内容时恢复其原有的速度和拍号。

先用 `dry_run` 检查切口。拆分已有实例需要在该项中用 `make_unique: true` 授权。拆出的各段仍能共享乐段。切在持续音中间可能会重新触发起音。无法保留联动关系或侧链路由时，宿主会拒绝修改。

在批次里用 `{"op":"move_effect","selector":"bus(room)","from":1,"to":2}` 移动效果器，用 `{"op":"remove_effect","selector":"master","index":1}` 移除效果器。槽位从 1 开始计数。`preset(keys)` 可以加从 1 开始的 `output` 指定输出，默认选主输出。每批对同一条链只能调整一次顺序。自动化、控制映射和侧链会跟随原效果器，按名称引用的标签保持不变。工程版本已变化或无法确认接收端时会拒绝提交。移除效果器时，可以在同一批中删除或替换引用它的自动化乐段和侧链发送方的声明，顺序不限。替换后的声明必须解除引用或改绑到其他目标。只改曲线或发送量会保留旧槽位，整批操作都会被拒绝。控制映射需要提前解绑。

在批次里使用 `{"op":"sample_settings","selector":"placement(hit).pass(2)","make_unique":true,"changes":{"reverse":true,"gain_db":-6,"source_tempo":null}}` 可以只倒放第二遍，降低 6 dB 并清除源速度。宿主按需隔离这一遍，保留摆放长度和原始文件。要修改所有引用，选择 `clip(name)` 并省略 `make_unique`。这里不接受时间范围和乐器选择器。省略字段会保留原值，写入 0 dB 或 `false` 均有效。只有 `source_tempo` 可以用 `null` 清除。其他参数包括 `speed`、`stretch`、`invert`、`pitch_st`、`keep_pitch`、`tempo_follow`、`formant`、`preserve_formants` 和 `bypass_processing`。

默认保留摆放长度。选中一遍并改变播放时长时，如果采样与原窗口长短不一，宿主会提示。要一起调整终点，可以写 `{"op":"sample_settings","selector":"placement(hit).pass(2)","changes":{"speed":2},"make_unique":true,"fit_placement":true}`。只调整长度时可用 `"changes":{}`。重复摆放需要选中具体的一遍。后续摆放的起点保持不动，缩短时可能留空，延长时可能重叠。宿主先按源文件的时间裁切，再按处理后的时间扣除摆放偏移。时长来自已解码的缓存或容器报告的帧数，部分压缩格式可能只提供估计值。无法确定时长时拒绝自动调整。一次撤销会一起还原采样设置、隔离和长度修改。

从多遍录音中选取一句时，先用 `placements` 查询 `track(Vox).range(5:1,7:1,overlap)`。重叠模式能找到起点在选区前的录音。返回的条次信息包括录音组、条次编号、静音状态、偏移、增益、淡入淡出和源文件截取范围。

在工程批次中加入 `{"op":"comp_take","selector":"track(Vox).range(5:1,7:1,overlap)","take_group":"verse","take":2,"crossfade_ms":15}`，可用第二遍录音替换第 5、6 小节，两端各在选区内交叉淡化 15 毫秒。省略 `crossfade_ms` 即直接切换。目标录音必须完整覆盖选区，交叉淡化还要求当前可听的录音跨过两个边界。宿主保留原文件，一次撤销即可恢复。

保存乐段工程后，可以在工程批次里单独提交一项音频写入操作。沿用当前修订号、文档起点和内容版本。

- `{"op":"consolidate","selector":"track(Hits).range(1,4)"}` 按起点选取同轨的采样摆放，合并时保留完整重复和中间的空隙。
- `{"op":"bounce","selector":"placement(key)"}` 将选中的摆放渲染到新轨，只静音原摆放。也可以选择音轨。支持采样乐段、独立的 OpenSynth 声部、直接引用音频文件的内置采样器，以及使用分层采样的鼓组。任一分层文件缺失都会阻止渲染。默认包含释音，设置 `cut_exactly: true` 会在最后一个摆放末尾截断。支持渲染主输出的内置插入效果器。查看 `print.includes_port_inserts` 确认文件是否已包含插入效果。插入效果器的侧链、外部插件、外部状态文件和 SFZ 依赖可能阻止渲染。

要在更早的位置 Bounce，请选择主输出上只有一个乐器的完整摆放。`.tap(source)` 取摆放增益之后、插入效果之前的信号，`.tap(fx1)` 则包含第一个插入效果。生成的总线接管之后的插入效果以及原有声像、推子和发送，使剩余效果只处理一次。查看回执中的 `print.tap`、`print.insert_bus` 和 `print.remaining_inserts`。在效果器链中间取音时，若原输出还有效果前发送，就无法提供所需的干声。源信号取音可以在保留剩余效果的同时继续提供干声发送。

两种操作都在推子前取音，保留原有的输出混音和路由。输出设置不同的声部需要分别处理。静音、编组、录音条次、显式输出端口或相关乐段自动化可能阻止写入。一次最多选择 256 个摆放，生成的双声道 32 位浮点音频上限为 128 MiB。
先用 `dry_run` 查看 `print` 里的摆放、帧数、采样率和尾音时长。提交后 `print.file` 返回 `media/` 下的相对路径。撤销恢复原编排，保留文件供重做使用。比较前后波形时请使用相同采样率的同步浮点分轨。普通试听可能采用设备采样率。

用户可以在[偏好设置](preferences.md)中单独检查并确认删除未使用的渲染文件。助手没有通过编辑操作清理磁盘文件的权限。

重做或从历史记录跳到较新的版本时，应用会核对沿途生成的 WAV 文件大小和 SHA-256。文件缺失、被替换或路径改为符号链接时，工程保持原样。将原文件恢复到 `print.file` 所指的位置，换用新的请求编号重试。一次跳转超出校验上限时，请分步操作。

助手只能逐步撤销或重做当前调用方自己的编辑。下一步属于用户或其他会话时，应重新读取工程再决定如何修改。用户仍可在桌面端操作完整的编辑历史。

更换采样文件后请保留旧文件。跨目录另存时，应用也会复制撤销和重做所需的相对路径采样。若缺失，请先在原路径恢复文件。绝对路径仍指向原位置。

每项 `transform_notes` 或 `transform_points` 都有自己的 `selector` 和嵌套的 `changes`，写法与单独调用事件变换时相同。需要隔离实例或某一遍重复播放时，在该项中传入 `make_unique: true`。外层不传 `make_unique` 和 `event_base`。要保留工程其他位置的并发修改，应在同一版本上读取所有目标，并为批次中的每一项提供对应的校验信息。

| 操作 | 查询 | 写入字段 |
| --- | --- | --- |
| 局部替换事件、变换音符或关键帧 | `events` | `event_base` |
| 替换或删除声明 | `declaration` | `declaration_base` |
| 在顶层声明后插入 | 用 `after` 指向的选择器查询 `declaration` | 把 `insert_base` 填入 `declaration_base` |

例如，先查询 `{"op":"declaration","selector":"track(Keys)"}`。替换前检查 `items[0].dsl`。若返回 `oversized`，请改查更小的目标。要在它后面插入音轨，可用 `{"op":"insert","after":"track(Keys)","dsl":"@track Bass","declaration_base":"…"}`，填入返回的 `insert_base`。目标或插入位置发生冲突时整批拒绝。当 `declaration_base_scope` 为 `current_revision` 时（工程头、预置或总线），替换或删除该声明前如有其他修改，必须重新读取。在末尾追加或没有校验信息时，也要用最新版本提交。

除紧跟预置独立操作、指向新预置的操作外，宿主按编辑前的工程解析选择器。将针对同一对象的一组改动写在同一项中。声明编辑和事件变换覆盖相同源码，或两项声明编辑的范围重叠时，`clip.overlapping_owners` 会给出两项从 1 开始的序号。每批最多 16 项，参数合计不超过 1 MiB。宿主统一校验最终工程，整批可一次撤销。在外层传入 `dry_run: true` 可以只做校验。试运行和提交回执都会在 `declaration_count` 中报告声明编辑的项数，在 `transform_count` 中报告事件变换的项数。

音轨简写和隔离操作可以生成乐段定义。`created_count` 报告实际或预计生成的数量。提交回执的 `created` 列出各乐段的名称、编号、路径和受影响的实例数量。试运行只报告数量，提交后才可使用生成的编号。如果生成的乐段列表会超过 64 项或 64 KiB，请拆成较小的批次。

事件变换的 `changes` 接受 1–256 项改动，按顺序应用于一个乐器的事件序列或一个自动化乐段。`op: "transform_notes"` 支持用 `set_pitch` 修改一个和弦成员的书写音高，传入 `event_id`、从 0 开始的 `member` 和 MIDI 音高 `pitch`。用 `scale_velocity` 按正数 `factor` 缩放匹配音符及鼓点的力度，结果按四舍五入取整。超出 1–127 时会拒绝，除非这项改动明确传入 `clamp: true`。

批量移调用 `{"op":"transpose","semitones":-12}`，按指定 MIDI 音高反转用 `{"op":"invert_pitch","axis":60}`。两者逐一处理和弦成员，保留鼓点。音高超出 0–127 时默认拒绝。显式传入 `clamp: true` 可将结果限制在范围内，`clamped_events` 按事件计数。若多个音符因此落在同一音高，仍需通过工程的重叠音符校验。

用 `{"op":"velocity_ramp","from":48,"to":96}` 按乐段内第一个到最后一个匹配音符或鼓点的起音时间线性改变力度。两端取值均为 1–127，同时起音的事件共用一个值，只有一个起音时间时采用 `from`。`{"op":"reset_velocity"}` 移除显式力度，保留力度记号和演奏法。按秒定位的事件在不同遍次对应不同拍位时，请指定其中一遍做渐变。统一力度和移调仍可应用于所有遍次。

时间编辑使用乐段内的音乐时间。宿主按原始起音选取一次，随后按数组顺序执行。最终起音必须在选区内。和弦成员一起移动，休止符和控制器保持原位。按秒定位的音符移动后以该遍播放时对应的音乐时间写回。

| 操作 | 行为 |
| --- | --- |
| `{"op":"quantize","grid":"1/4q","strength_percent":50}` | 向最近的十六分音符网格移动一半。对齐强度为 0–100 的整数，距离相等时取后一个网格点。 |
| `{"op":"legato","gap":"0q"}` | 将音长接到下一个不同的起音，最后一组保持不变。可留出间隔，但音长必须为正。 |
| `{"op":"shift_time","amount":"-1/6q"}` | 起音提前六分之一个四分音符，音长不变。 |
| `{"op":"stretch_time","anchor":"1q","from":"2q","to":"3q"}` | 以 1q 为锚点，将起音相对锚点的距离和音长乘以 3/2，保持摆放实例的范围。 |
| `{"op":"reverse_time","start":"0q","end":"4q"}` | 在给定时间范围内反转完整的音符区间，范围必须覆盖所有选中音符的结束位置。 |
| `{"op":"humanize","timing":"1/32q","velocity":7,"seed":42}` | 用指定的 32 位无符号种子微调起音和力度。只对时间偏移取最接近的 1/480q。某项幅度为零时该项保持不变。 |

微调时可以显式指定 `clamp: true`，将负起音限制到零，将力度限制在 1–127。选区限制仍然有效。回执中的 `variation_seeds` 按操作顺序列出种子，撤销和重做直接使用已记录的改动。

`op: "transform_points"` 的 `set_value` 接受匹配的 `point_id` 和符合目标单位的值字符串，例如 `"35%"`。删除已有关键点时使用 `delete` 和匹配的 `point_id`。

空区间不会自动产生关键点。要显式添加一个点，在 `changes` 中填写 `{"op":"insert","position":"2q","value":"35%"}`。位置相对于乐段起点，省略 `@`。用秒数定位时应选择具体的摆放实例。新增点必须落在所选区间内，含起点、不含终点。要添加右侧边界点，可以扩大选区或直接选择整个乐段。插入后重新查询关键点 ID。

移动已有关键点时，传入 `{"op":"move","point_id":42,"position":"3/2q"}`，新位置需落在选区内并保持在相邻点之间。用 `{"op":"set_curve","point_id":42,"shape":{"curve":"smooth","tension":0.5}}` 设置从此点开始的曲线。`shape: {}` 清除该点的覆盖设置。贝塞尔曲线用 `shape.bezier` 传入四个单位坐标 `[x1,y1,x2,y2]`，控制点需按从左到右的顺序排列。同一次编辑可移动关键点并调整曲线。`transform.point_neighborhoods` 显示变更前后该点与相邻点的信息，最多列出八组。`point_neighborhoods_truncated` 为真时，请重新查询自动化乐段。

编辑共享的 `clip(...)` 会影响它的全部实例。不带区间或 `.pass(n)` 的 `placement(...)` 选中整个实例，跨多个重复播放段匹配到同一条源码事件时只改一次。用 `.pass(n)` 只改其中一遍。更窄的工程区间必须限定到一遍播放和一个事件序列。编辑需要拆分实例或复制乐段时，用 `make_unique: true` 明确授权。提交后，用回执中的乐段和实例编号查询新的事件或关键帧编号。没有匹配项的编辑会返回 `clip.empty`。`dry_run: true` 会校验同一个请求并报告预期改动，工程和撤销记录保持原样。

单独修改摆放实例后，如果回执中有 `transform.readback_selector`，可把它直接传给新的事件查询，获取修改后的事件或关键点编号。拆分重复段后，原来的第二遍可能已经独立成一个实例。例如，`placement(153).instrument("voice").range(5:1,7:1)`。只有乐段或摆放实例可以指定 `.instrument(...)`，区间或段落写在最后。

### 在同一工程版本上比较方案 {#compare-alternatives-from-one-parent}

在已保存的乐段工程对话中，用 `project_get` 或 `project_dsl` 读取当前 `base`，然后将它连同 `a`、`b` 两个数组传给 `trial_prepare`。数组采用 `edit` 批次中 `changes` 的声明操作格式，每个方案至少包含一项，两组共计最多 16 项。两个方案都从同一个当前工程版本开始。保存回执中的 `trial_id`。

调用 `trial_compare` 时带上该 ID，按工程秒数指定 `start` 和 `end`。试听区间最多八秒，需位于工程前 120 秒内。默认取音点为 `master`。`track(Keys)` 取该轨道行的输出，`bus(room)` 取处理后的总线返回，`detector(bus(room).fx1.sidechain1)` 取汇总后的侧链检测输入。读取 `comparison` 查看按原生帧对齐的测量结果，读取 `listening` 获取响度匹配的两段 WAV。试听文件默认使用 24 kHz 立体声，也可用 `channel` 和 `clip_sample_rate` 更改交付格式。

试听后，单独调用 `trial_adopt`。传入 ID、`candidate: "a"` 或 `candidate: "b"`，以及当前 `expected_revision`。宿主核对工程版本、媒体和编辑权限，将选中的方案写成一条撤销记录。要结束试验并保留当前工程与历史，调用 `trial_discard` 并传入该 ID。

每个当前打开的工程只能保留一组试验，十分钟后过期。每份工程源码最多 512 KiB，每次试验最多支持 32 行音轨、32 条物理渲染轨和共计不超过 32 MiB 的 32 个 WAV 文件。通过工程目录内的相对路径引用 WAV，使用状态可独立重建的内置乐器和最高 48 kHz 的原生采样率。宿主会核对取音点、采样率、音乐时钟和渲染设置。工程或媒体发生变化后请重新准备试验。无法验证设备、输入或取音点时，宿主会拒绝比较。试听片段只在本次调用中交付。可参考[终端示例](../terminal-sessions.html#compare-alternatives-from-one-parent)。

## 工具集 {#toolsets}

一个对话可以把 AI 助手的工具缩小到若干个具名工具集。工具集就是一组工具名称。对话提供你所选工具集的并集，所以取消选择某个工具集，会把它的工具同时从公布的列表和请求中移除。

内置工具集划分了 AI 助手的全部工具，所以每个工具都能被用到。`~/.opencompose/ai/toolsets.json` 可以添加你自己的工具集，但不能重新定义内置 id。如果该文件损坏，AI 助手仍会使用内置工具集正常打开，并记录这个问题。选择只能缩小策略范围：被排除的工具即使出现在某个工具集中，也仍然被排除。

面板中常驻的 `edit` 参数说明包括单个音高、事件行、力度缩放和自动化关键点。调用 `lookup_tools` 并传入 `{"names":["edit"]}` 可加载完整的乐句变换和批量编辑参数。完整说明在本轮结束或被另外四个工具替换后收起。权限和参数校验始终不变。

在乐段工程中，助手每轮默认载入已获准的 `query`、`edit`、`project_extract`、`edit_subtree`、`project_insert` 和 `audition_range` 的参数说明。长结果可以用 `read_toolcall` 分页读取。其他可用工具按类别列在 `lookup_tools` 中。传入 `{"names":["audio_compare"]}` 后，下一次请求就会带上比较工具的参数说明。实际比较仍需单独调用。

要查看某一项操作，可调用 `lookup_tools` 并传入 `{"names":["edit"],"op":"transform_points.insert"}`，或传入 `{"names":["query"],"op":"effective_automation"}`。结果包含 `example`，下一次发给模型的请求会附上该操作的参数说明。下一次查找成功后退出这项聚焦。用当前查询中的 ID 和校验字段替换示例里的值。操作名有歧义时，请写成 `batch.insert` 或 `transform_points.insert`。在终端中可以用 `session schema edit --op transform_points.insert` 获取同样的说明，省略 `--op` 则获取整个工具的说明。

在同一个配置文件中设置 `clip_resident` 并重启应用，可以更改每轮常驻的工具。例如 `{"version":1,"clip_resident":["query","edit"]}` 只预先载入这两项，且仍受已选工具集限制。空数组表示所有工程工具均按需载入。省略该字段可恢复默认设置。配置文件最大为 1 MiB。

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
