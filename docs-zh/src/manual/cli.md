# 命令行

`ocp` 是 OpenCompose 的命令行工具，用来解析、检查、格式化、导出、渲染和转换 `.ocp` 工程，也可以查看引擎所用的插件注册表和设备注册表。

```sh
cargo build --release -p oc-cli
./target/release/ocp --help
```

每个子命令失败时都以非零状态退出，并在 stderr 上输出原因。有两个全局参数可用于任何子命令：`--debug` 写入一份带调试细节的诊断日志，`--perf` 在这份日志里加入渲染和各阶段的耗时。`ocp` 会在 stderr 上打印日志路径。

## 子命令

| 命令 | 用途 |
|---|---|
| `parse` | 读取并检查工程，输出摘要或完整工程 JSON。 |
| `check` | 检查文档语法、引用、单位和语义，无需媒体文件。 |
| `validate` | 在文档检查后预检播放支持、媒体和效果器参数。 |
| `fmt` | 输出或写回规范格式。 |
| `export` | 把工程导出为 JSON 或标准 MIDI 文件。 |
| `render` | 离线混音并输出音频文件，可同时输出分轨。 |
| `bounce` | 在一段拍位范围内渲染单条轨道经过效果器后的信号。 |
| `clip align` | 把多个录音乐段对齐到参考录音，并写入偏移与拉伸比例。 |
| `vocal analyze`、`vocal apply` | 分析一个音频乐段的音高，或烘焙已保存的修音决策。 |
| `level` | 预览电平调节器的增益变化，不修改工程文件。 |
| `randomize` | 为工程中的 OpenSynth 预设生成带种子的随机变体。 |
| `play` | 通过音频设备播放工程，可接入实时 MIDI。 |
| `midi` | MIDI 导入、导出、端口列表和监视。 |
| `midi2ocp` | 面向批量数据集生成的精简 SMF 转 `.ocp` 转换器。 |
| `batch-midi2ocp` | 把一个目录里的 SMF 批量转换为 `.ocp`。 |
| `batch-data` | 把一个目录里的 SMF 批量转换为（`.ocp`，WAV）数据集对。 |
| `generate-midi` | 生成合成 MIDI 文件。 |
| `devices list` | 列出内置设备及其参数结构。 |
| `validate-builtin-effects` | 构建混音器信号图，但不渲染音频。 |
| `scan` | 扫描已安装的插件包；`--rescan` 会重试被隔离的插件包，`--bundle PATH` 重试单个插件包。 |
| `resolve-plugin` | 用渲染器的注册表解析插件 id、名称或路径。 |
| `plugin-params` | 列出 VST3 或 VST2 插件的全部参数。 |
| `plugin-preset import` | 把 `.ffp` 预设导入一个 VST3 插件实例。 |
| `plugin install` | 解析、下载、校验并安装一个目录条目。 |
| `plugin migrate-vst2` | 把 VST2 FXB 二进制块（chunk）音色库转换为 VST3 预设。 |
| `plugin conformance` | 对每个已安装的插件包运行 VST3 一致性测试。 |
| `compile-project` | 把完整的工程 JSON 编译为规范的 OCP。 |
| `plugin-index` | 构建、校验远程插件索引，或为其生成签名密钥。 |
| `sample` | 搜索采样目录并下载一个采样。 |
| `session` | 发现、启动、连接桌面或独立会话宿主并调用工程工具（见[终端会话指南（英文）](../../terminal-sessions.html)）。 |

## 为终端工具调用添加说明 {#describe-a-terminal-tool-call}

在会话的宿主、工作区、工程及对话参数之外，使用 `ocp session call NAME --id ID --description "查看副歌编排"`。请通过标准输入或 `--file` 提供工具参数。

使用 `ocp session batch --id ID` 时，可以在每个条目中与 `tool`、`args` 同层添加可选的 `description`。每个标题使用不超过 160 个 Unicode 字符的单行纯文本，避免填写路径、源码及凭据。标题可以随调用保存到对话中。使用同一请求 ID 重试时，请保留原来的说明。[终端会话工作流程（英文）](../../terminal-sessions.html#edit-undo-and-retrieve-an-audition)

## 查看与检查

```sh
ocp parse examples/opensynth_showcase.ocp
ocp parse --json examples/demo_ballad.ocp > /tmp/ballad.json
ocp check examples/demo_full_featured.ocp
ocp check --json examples/demo_ballad.ocp
ocp validate examples/opensynth_showcase.ocp
ocp fmt examples/demo_ballad.ocp
ocp fmt -w song.ocp
```

`parse` 输出工程名，轨道、乐段、总线和段落的数量，以及每条轨道上的乐段数量。`--json` 输出工程数据。`check` 检查文档语法和引用，即使采样或插件尚未安装也可以运行。

`validate` 还会准备播放数据、检查媒体引用（包括启用的 SFZ 预设缺失的 `sample=` 文件）、解码采样乐段并检查效果器参数。即使文档语法正确且可以保存，某些控制事件仍可能暂不支持播放；遇到这种情况，可保留源文件并在副本中移除不支持的事件后再检查。预检通过并不保证外部插件一定能正常加载。

`check` 和 `validate` 成功时输出 `Valid:` 和输入路径。加 `--json` 可读取 `valid` 和 `diagnostics`。按 `code` 和 `severity` 筛选，存在 `start`、`end` 时，用它们定位 UTF-8 字节区间，包含起点、不含终点。`project.preflight` 表示文档已通过检查，问题出在播放准备阶段。

SFZ 映射诊断 `sampler.unmapped_note` 是警告，`sampler.partial_sequence` 是信息提示。其余预检通过时，`valid` 仍为 `true`。诊断列出受影响的乐段声部、摆放、实际 MIDI 音符和力度，`sampler_coverage` 提供总数。运行 `ocp validate --json --sampler-offset 0 song.ocp` 可逐条查看发生位置。把返回的 `occurrences` 条数加到 `sampler_coverage.page.offset` 得到下一页偏移量，达到 `sampler_coverage.page.total` 后停止。

`fmt` 把规范文本写到 stdout，保留 `//` 注释并规范化空白与声明顺序。`-w` 会原地改写文件。

## 导出

```sh
ocp export examples/demo_ballad.ocp --format json -o /tmp/ballad.json
ocp export examples/dynamic_eq.ocp --format midi -o /tmp/tone.mid
```

`--format` 接受 `json` 和 `midi`。

- JSON 与 `parse --json` 输出相同的工程数据，保留乐段定义和放置。省略 `-o` 时写入 stdout。
- MIDI 必须指定 `--output`，与 `ocp midi export` 共用写入器，导出整个工程为格式 1、每四分音符 480 tick（480 PPQ）。示例导出四个音符，音源和主输出 EQ 不会写入 MIDI；若存在无法在 MIDI 中保留的逐音弯音、表情曲线或奏法，命令会拒绝导出。

不支持 MusicXML 导出，传入 `--format musicxml` 会立即报错退出。

`compile-project` 方向相反。它读取一份完整、规范的工程 JSON（文件路径，或用 `-` 表示 stdin），校验后输出 OCP。如果把这份 OCP 再解析一遍得到的工程状态与输入不完全一致，命令就会失败。

```sh
ocp parse --json song.ocp > song.json
ocp compile-project song.json > song2.ocp
```

## 渲染

将 `.ocp` 工程离线渲染为 WAV、FLAC 或 MP3（相对媒体路径基于工程文件所在目录解析）；`render` 和 `bounce` 也支持二进制 OCPC 工程快照。

使用 `--soundfont` 时请提供自己的音色库路径。示例使用 `soundfonts/bank.sf2`。

```sh
ocp render examples/opensynth_showcase.ocp -o /tmp/showcase.wav --sample-rate 48000
ocp render song.ocp -o /tmp/song.wav --soundfont soundfonts/bank.sf2
ocp render song.ocp -o /tmp/mix.wav --stems /tmp/stems
ocp render song.ocp -o /tmp/song.wav --reruns 3 --require-identical
```

| 选项 | 含义 |
|---|---|
| `-o, --output PATH` | 输出文件。默认为 `output.` 加容器的扩展名，例如 `output.wav`。 |
| `--format CONTAINER` | 要写入的容器格式；默认取工程的导出设置，没有则为 WAV。 |
| `--sample-rate HZ` | 采样率，8000 到 192000。默认取工程的导出采样率，没有则为 44100。 |
| `--soundfont PATH` | 为没有工程自带乐器的轨道提供后备 SoundFont；也可从 `OCP_SOUNDFONT` 读取。 |
| `--per-track-mix` | 让每条轨道各自经过完整的混音信号图渲染。 |
| `--output-gain-db DB` | 逐轨渲染时使用的固定输出余量，不能为正。 |
| `--minimum-duration-seconds S` | 导出的最短长度（0 到 600 秒）；不会截掉任何事件。 |
| `--reruns N` | 在 N 个相互隔离的插件实例中渲染并比较输出。 |
| `--require-identical` | 只要有一次重复渲染的字节不同就失败。 |
| `--tail-seconds S` | 编排结束后，乐器释放和效果器尾音合计最多保留 S 秒。省略时保留完整尾音，填 0 时直接截断。 |
| `--pre-roll S` | 每个插件实例按真实时间静默预热的时长（0 到 600 秒，默认 4）。 |
| `--stems DIR` | 为播放通道和总线写出主输出处理前的文件，并写出 `stems.json`。 |
| `--stem-bus NAME` | 配合 `--stems`，只保留指定总线的分轨；可重复以指定多条总线。整个音频图仍然运行。 |
| `--no-track-stems` | 配合 `--stems`，不写出轨道分轨。 |
| `--stem-pre-master` | 配合 `--stems`，另外写出主输出效果器和推子之前的信号。 |
| `--no-stem-analysis` | 配合 `--stems`，跳过 `stems.json` 中的峰值、RMS 和 LUFS 分析，这些字段为 `null`。音频和工程的响度标准化不受影响。 |
| `--no-loudness-normalisation` | 忽略 master 上的 `loudness:`。 |
| `--sample-format`、`--bit-depth` | WAV 或 FLAC 的采样位深。 |
| `--flac-level`、`--mp3-bitrate`、`--mp3-vbr` | FLAC 压缩级别和 MP3 码率设置。 |
| `--dither`、`--no-dither` | 打开 WAV 抖动；或在工程启用抖动时仍将其关闭。 |
| `--resample-quality STEP` | 重采样质量档位，0（最快）到 7（最好）。 |
| `--report` | 输出渲染文件的峰值、真峰值、RMS、峰值因数和综合响度。 |
| `--allow-partial` | 当启用的 SFZ 采样器缺少采样文件时仍允许导出，并明确打印部分导出提示。 |

一条轨道可能对应多个播放通道，因此 `render` 会分别报告编排行数与渲染流数。同一乐段中乐器的多处放置会独立处理音频和尾音，再汇入同一个通道分轨；乐器插入效果也可能生成额外的总线分轨。请根据 `stems.json` 的 `mix_sum_member` 选择用于还原混音的分轨，避免把原信号和处理后的信号重复相加。即使导出成功，也请查看 stderr 中的延迟补偿警告。

`--stems` 只做一次导出，不能与 `--reruns`、`--require-identical`、`--per-track-mix` 或 `--output-gain-db` 同时使用。

`--report` 解码写出的 WAV、FLAC 或 MP3 并测量电平。混音读数取自量化前，有损编码或削波可能改变文件的实测电平。配合 `--stems` 时报告的是混音；配合 `--reruns` 时报告的是保留下来的那一次。

只写出几条诊断用分轨、不要轨道分轨和测量：

```sh
ocp render song.ocp -o mix.wav --stems taps \
  --stem-bus drums --stem-bus music --no-track-stems \
  --stem-pre-master --no-stem-analysis
```

指定的总线必须在任何内置设备加载之前就已存在。完整的路由、侧链和主输出处理仍会运行。所选分轨相加未必等于完整混音，而 `pre_master` 已经包含全部内容，所以绝不要把它与其他分轨相加。

分轨导出会先在临时存储中编码并检查每个文件（包括混音），再替换已发布的文件。如果某个分轨被拒绝，原有文件保持不变。如果替换某个文件失败，已做的替换会被撤销；文件夹中的其他文件不受影响。

容器、位深、抖动以及 MP3 采样率和码率表见[导出格式](../export-format.md)。命令行参数会覆盖工程的导出设置。

异步加载内容的插件若在内容就绪前就触发音符，可能渲染出静音。`--pre-roll` 为插件预留真实时间预热（`--pre-roll 0` 关闭预热）；AudioUnit 和 Rosetta 下的 Intel VST2 乐器会先收到一个初始预热块并在工程播放开始前重置，其他格式则仅静默等待而不推进振荡器相位。`--reruns N --require-identical` 用于验证输出可复现性，而非异步加载完成与否，参见[故障排查](troubleshooting.md)。

## 单轨渲染

```sh
ocp bounce song.ocp --track lead --from 9:1 --to 17:1 --output /tmp/lead.wav
```

用 `--track` 选择名称唯一、至少有一个有效音源的轨道。乐段中有多件乐器时，导出文件包含它们的合奏。同一乐段在其他轨道上的放置不会混入。所选轨道上的重复放置和重叠声部保留各自的时间与电平。

对于 DSL 工程，渲染轨道前会检查整个文档的引用，并准备所选轨道及其上游音源。摆放处理和采样器媒体检查也遵循这个范围。

`bounce` 将各音源在插入效果之后、推子之前的信号相加，写入立体声 32 位浮点 WAV。引擎会处理选区之前的音频，保留乐器和效果器的状态。发送、总线和主输出处理不计入结果。乐段工程会包含受支持的主输出内置插入效果器。需要效果前分支或外部侧链时，请保留实时路由并渲染完整混音。`--from` 和 `--to` 采用 `bar:beat[:subdivision]` 格式，含起点、不含终点。

| 选项 | 含义 |
|---|---|
| `--track NAME` | 要渲染的轨道（必填）。 |
| `--from POS` | 范围的起始拍位，写作 `bar:beat[:subdivision]`。 |
| `--to POS` | 范围的结束位置（不含），写法相同。 |
| `-o, --output PATH` | 输出 WAV，32 位浮点（必填）。 |
| `--sample-rate HZ` | 渲染采样率。默认取工程的导出采样率，没有则为 44100。 |
| `--soundfont PATH` | 为没有工程自带乐器的轨道提供后备 SoundFont；也可从 `OCP_SOUNDFONT` 读取。 |

文件保留超过 0 dBFS 的峰值，不加抖动，不做响度标准化，也不削波。试听高电平文件前请调低监听音量。具体语义与效果器烘焙规则见[音频乐段的渲染与合并](../audio-clip.md#11-bounce-and-consolidate)。

## 对齐录音乐段

```sh
ocp clip align song.ocp lead-take take-a take-b
ocp clip align song.ocp lead-take take-a --output aligned.ocp
ocp clip align song.ocp lead-take take-a --dry-run
ocp clip align song.ocp lead-take take-a --invert
```

`clip align` 将多遍录音对齐到参考录音。每个采样乐段只放置一次并关闭循环，参考录音保持原始起点、速率和极性。对齐基于原始文件测量，请先移除 `source_range:`、反向播放、变速、`keep_pitch: false`、移调、时间扭曲和立体声偏移；静音录音也会参与测量。

命令会把开头裁剪量写入放置的 `offset:`、把速率校正写入采样乐段的 `stretch:`，并输出对齐后的相关系数；加上 `--invert` 时，系数低于 `-0.25` 会自动设置 `invert: true`。

`--sample-rate` 指定分析采样率（默认 48000），写入的秒数与比例与分析采样率无关。全部录音分析完成后才会写入，任何一条失败都不会改动原工程。默认原地更新输入文件；`--output` 写到新文件，`--dry-run` 仅输出报告。

对齐校正采用线性映射（固定起点偏移加恒定播放速率），不会对音频做非线性时间扭曲。超出 `0.25..=4.0` 的比例会被拒绝，超过 ±10% 的速度校正会给出警告。设计细节见[录音对齐与拼接（英文）](../../comping.html)。

## 预览电平调节器

```sh
ocp level song.ocp --track lead
ocp level song.ocp --track lead --json
```

选择名称唯一、只包含一个有效乐器音源的轨道，并将 `leveler` 放在乐器主输出效果链末尾（要求整条链独立、启用，不含旁通、侧链或额外发送）。

命令保留前置插入效果并暂时移除调节器来渲染输入，再按 10 ms 间隔计算增益变化并精简可由线性插值在 0.05 dB 内还原的点，输出增益范围、控制点数与精简前后数量。

| 选项 | 含义 |
|---|---|
| `--track NAME` | 要预览的轨道（必填） |
| `--json` | 输出结构化报告，`project_out` 为 `null` |
| `--sample-rate HZ` | 分析采样率，默认 48000 |
| `--soundfont PATH` | 为需要音色库的音源指定 SoundFont |

本命令仅用于预览，不会修改工程文件或调节器设置；调整参数后重新运行即可。详见[电平调节与光电压缩（英文）](../../vocal-comp.html)。

## 播放与 MIDI

```sh
ocp midi list
ocp midi monitor --input "IAC Driver Bus 1"
ocp play song.ocp
ocp play song.ocp --midi-in "IAC Driver Bus 1" --midi-out "IAC Driver Bus 1" --midi-clock --midi-thru
```

`midi list` 列出输入和输出端口及其编号。需要指定端口的地方，填名称或编号都可以。`midi monitor` 输出带时间戳的事件。

`play` 先离线渲染工程，再通过桌面应用设置中保存的音频设备播放结果。实时播放支持内置、OpenSynth 和 SoundFont 轨道；乐器为托管插件的轨道不参与。参见[实时 MIDI](../midi-live.md)。

```sh
ocp midi import song.mid --out song.ocp --json-summary
ocp midi import song.mid --out song.ocp --split-channels --keep-empty
ocp midi export song.ocp --out song.mid --format 1 --ppq 480 --tracks 0-2 --json-report
ocp midi2ocp song.mid -o song.ocp
ocp batch-midi2ocp midi/ -o ocp_out/ --flatten
ocp batch-data midi/ -o training_data/ --soundfont soundfonts/bank.sf2
ocp generate-midi -o data/midi_raw -c 100 --seed 42
```

`midi import` 可按通道拆分、保留空轨，并输出导入摘要。导入后先运行 `ocp check`。控制器事件可以保存和导出，但播放准备可能会拒绝。用 `--tracks` 导出时，所选行需要对应一段连续且独立的 MIDI 音源。其他行共用同一音源时，可导出整个工程。

`midi2ocp` 使用精简批量转换规则，省略 `-o` 时输出到 stdout；`batch-data` 需要 SoundFont，每生成一个 `.ocp` 同步渲染对应 WAV。

## 设备与插件

```sh
ocp devices list
ocp devices list --json
ocp validate-builtin-effects song.ocp --sample-rate 48000
ocp resolve-plugin "org.surge-synth-team.surge-xt"
ocp plugin-params "/Library/Audio/Plug-Ins/VST3/Example.vst3"
ocp plugin-params "/Library/Audio/Plug-Ins/VST/Example.vst"
ocp plugin-params "org.example.eq" --json
ocp plugin-preset import "org.example.eq" preset.ffp
ocp plugin migrate-vst2 old.fxb --source-name Example --plugin Example.vst3 -o new.vstpreset
ocp plugin conformance
ocp plugin conformance --plugin "/Library/Audio/Plug-Ins/VST3/Example.vst3" --format json
```

`devices list` 从共享设备目录中输出每款设备的 id、类别、参数数量与显示名称；需要稳定的机器可读输出时请加上 `--json`。

`validate-builtin-effects` 只构建音频信号图进行 DSP 预检。它保留外部插件的槽位供自动化和检测信号路由使用，渲染时才加载插件。编写内置效果器的设置时，请使用该设备所声明的参数和单位。

`resolve-plugin` 要求在 VST3、VST2、CLAP、LV2 和内置设备中恰好匹配一个，并以 JSON 输出它的元数据。在 macOS 上，AudioUnit 组件 id（例如 `aufx:lpas:appl`）、插件包路径或 `au:Name` 会在系统的 AudioUnit 注册表中查找。按 id 或名称找到的匹配，路径为空。

`plugin-params` 加载一个 VST3 或 VST2 插件并列出全部参数。VST3 插件的表格显示 id、名称、单位、范围、默认值、步数和标志位；VST2 插件显示编号、名称、标签、默认值和当前值，VST2 的值归一化到 0..1。如果同时装有同名的 VST3，传入 `.vst` 路径即可选中 VST2 版本。

`plugin-preset import` 读取 `.ffp` 预设，把其中的参数值应用到指定的 VST3 插件上。它报告解析、映射和应用的参数数量，并列出未映射、被拒绝以及回读不一致的参数。`--json` 以 JSON 输出报告。

`plugin migrate-vst2` 把 VST2 FXB 音色库转换为 VST3 预设。音色库必须是带二进制块（chunk）的格式且当前程序为第一个。给出原 VST2 插件的名称（据此推导 VST3 类 id）和已安装的 VST3 插件包。命令选择匹配的类；如果插件包恰好声明了一个替代类，则选择它。新的实例加载转换后的状态后，命令写出一个新的 `.vstpreset`；在 `vst3_state_file` 中指定这个文件。插件包没有匹配的类、状态校验不通过或输出文件已存在时，命令失败。转换在单独的进程中运行，时限为十秒。

`plugin conformance` 为每个 VST3 插件包启动一个子进程，以表格、JSON 或 Markdown 输出逐步骤的结果。测试项和 JSON 结构见 [VST3 一致性测试](../../vst3-conformance.html)（英文）。

## 插件索引

```sh
ocp plugin-index keygen --out /tmp/index-keys
ocp plugin-index build --catalog catalog.json --out dist/ --key /tmp/index-keys/plugin-index.key
ocp plugin-index verify dist/ --public-key /tmp/index-keys/plugin-index.pub
```

`keygen` 生成一对 Ed25519 密钥。`build` 写出 `index.json`、它的签名和压缩后的目录。`verify` 校验签名和目录哈希。

## 采样

```sh
ocp sample search "snare drum" --kind drum --limit 5
ocp sample search "vinyl loop" --min-seconds 1 --max-seconds 4 --channels 2 --json
ocp sample pull "commons:File:Snare drum unmuffled.ogg" --dest media/samples
FREESOUND_API_KEY=... ocp sample search "riser" --provider freesound
```

`search` 列出每个结果的类型、时长、声道数、采样率、许可和署名行。结果的许可被拒绝时，会说明原因。

`pull` 解析 id 并下载文件，然后校验声明的大小和 sha256。它写出音频文件、一个记录许可和署名行的 `.json` 附带文件，以及一份回执。

Wikimedia Commons 是默认来源，不需要密钥。Freesound 需要 API 密钥，提供 128 kbps 的试听版本。GUI 的**采样**面板可以通过 OAuth2 连接 Freesound 并下载原始文件。`ocp sample providers` 列出当前构建支持的来源。存储布局、许可规则和工具名称见[采样](../samples.md)。

`ocp sample slices loop.wav --first-key 60` 会为每个 WAVE 提示点生成一个切片区域并输出 SFZ 预设；`--gated` 让切片跟随音符长度，`--json` 则输出帧范围。参见[采样器](../sampler.md)。

## 区间渲染与分析

窗口渲染、音频分析和 A/B 对比工具（`render_range`、`audio_analyze`、`audio_compare`）属于运行中桌面应用/无界面宿主的智能体接口，而非 `ocp` 命令行子命令；详见[AI 助手与智能体接口](agents.md)。
