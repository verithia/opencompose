# OpenSynth

OpenSynth（`builtin.open_synth`）是内置合成器。轨道通过预设来使用它：

```ocp
@preset bass
  source: builtin
  plugin: "builtin.open_synth"
  params: {osc.a.waveform: 1, osc.a.level: 0.74, sub.level: 0.42, filter.cutoff: 740Hz, filter.resonance: 0.32, filter.env.amount: 3.8, amp.attack: 0.004s, amp.decay: 0.18s, amp.sustain: 0.62, amp.release: 0.14s, voice.mono: true, voice.legato: true, voice.glide: 0.07s, output.gain: 0.26}
```

`params:` 是由音色参数组成的扁平 `key: value` 映射。桌面应用中的音色编辑器（见[主窗口](gui.md)）写入的也是同一份映射，用界面调节和手写文本完全通用。`voice.mono`、`lfo.sync`、`mod.N.bipolar`、`fx.N.enabled` 等开关均支持 `true`/`false` 或 `1`/`0`。

编辑器的所有下拉选项、标签与编号均与引擎参数定义保持一致，因此引擎支持的调制源、调制目标、滤波器模型、扭曲（warp）模式和效果器模块都能在编辑器中找到。本章列出的枚举编号与编辑器一致。

实时试听时，按住琴键调整截止频率或将锯齿波切换为正弦波，音符会继续发声；切换到颗粒或频谱引擎、更换效果器或批量加载参数时，当前试听会停止，再次按键即可听到新音色。

## 出厂预设 {#factory-patches}

编辑器标题栏中的预设字段显示当前工程预设的名称，名称后较小的标签记录其来源（出厂预设名、用户库条目或导入的文件名）。

点击该字段（或 `▾`）可打开预设浏览器，按分类列出出厂预设库和**用户库**，并带搜索框。**加载**则打开文件选择器，用于导入外部预设文件（见[预设导入](#preset-import)）。

OpenSynth 自带 4 个原创预设（`Init`、`Neon Bass`、`Glass Pad`、`Pulse Pluck`）和 62 个分类预设：贝斯 10 个、主音 10 个、铺底 12 个、拨弦 9 个、键盘 8 个、铜管 6 个、效果 7 个，共 66 个出厂预设。[OpenSynth 出厂预设](../factory-presets.md)列出了它们的用途与构成；浏览器中每个类别有独立标题，圆点标出当前预设加载自哪一行。

在终端会话中，以 `device: "builtin.open_synth"` 调用 `device_presets_list`。可用 `source` 和 `query` 筛选，并用 `next_offset` 翻页。传入出厂预设 id 可取得 `preset_source` 声明，其中包含编辑器使用的音色与重置设置。用 `project_insert` 添加声明，或用 `project_edit` 替换现有预设并保留名称和轨道引用。当前配置的用户库仅显示元数据，最多扫描 256 个目录条目。如需在终端工程中复用用户预设，请先在桌面浏览器中载入，再用另存为将状态和素材收集到工程中。

### 生命周期

加载后的预设属于当前工程本身，不再反向依赖出厂库。

- **重命名…** 重命名工程预设，并在同一个撤销步骤中更新乐段里的乐器引用。
- **复制**和**另存为…**会复制预设的参数和效果链，并让使用者改用副本。副本与原件完全独立，互不影响。
- **保存到音色库…** 以你输入的名称保存当前生效的音色。OpenSynth 会一并保存沿用的默认设置、内置效果器、波表和所用采样。移动源工程后仍可从音色库载入。
  - 要迁移用户库，请复制整个目录（含 `assets/`），并在启动应用前通过 `OCP_PRESET_LIBRARY_DIR` 指定新位置。已有工程记住的是原加载路径，需要在工程中重新加载库里的预设。
  - **另存为…**会复制用相对路径引用的音色文件及其采样。保存到新路径时，乐段工程和乐谱工程都会把当前音色库中的 OpenSynth 音色及其采样复制到 `media/patches/library/`。移动工程时请带上这个目录。其他绝对路径仍指向原文件。在乐段工程中，撤销 **Collect OpenSynth patches** 会恢复对原音色库的引用，重做后会再次使用工程内的副本。单独传送音色时，请使用**共享音色…**。
  - 从浏览器删除条目时，已收集的资源仍会保留给已经使用它们的工程。
  - 托管的第三方插件效果器仍依赖本机已安装的插件与外部音色库。
- **共享音色…** 会导出单个 `.ocppatch` 文件，打包当前生效的 OpenSynth 音色、本地采样、参数覆盖和插入效果链。在另一台电脑上，点击 OpenSynth 编辑器的**加载**并选中该文件即可加入用户库并载入当前预设（若重名则自动编号）。托管插件仍需目标电脑安装对应插件及素材。

  保存到音色库或共享前，请先把外部插件状态或传递曲线嵌入预设。由工程轨道或总线触发侧链的效果器需要先移除外部侧链源，或切回内部检测。载入含外部侧链的音色包时，应用会拒绝操作，以免误接到其他轨道。

  共享音色包含音色本身和主输出的一条效果器链。如果预设另设了工程内的弯音范围，或在其他输出上挂了效果器，保存时会提示哪些设置无法随音色带走。载入音色会保留目标工程的控制器设置。如果音色文件或所需采样缺失，当前预设和撤销记录都保持不变。

智能体对应的工具为 `preset_bundle_export` 和 `preset_bundle_import`，通过已保存工程下的 `handoff/` 目录交换带编号的文件，参数说明见[智能体反馈循环（英文）](../../agent-loop.html)。

当一个 OpenSynth 预设继承自另一个预设时，编辑器显示生效后的参数值；调整控件会在当前子预设写入覆盖值。继承来的插入效果器排在子预设自有效果器之前，如需修改请选中父预设。

### 整体加载与重置规则

加载预设会在同一个撤销步骤中整体替换该预设：参数、预设的 `effects:` 链和来源标签都会更新，不会与原有参数合并。新预设未声明的参数一律恢复为 `Init` 默认值（涵盖振荡器、副振荡器、滤波器、四个包络、LFO、调制槽、宏和步进音序器）；同理，`fx.count: 0` 会清空合成器效果架。依次加载 A、B、A 会完整恢复 A 的参数集。

每个参数键只出现一次，重复加载同一预设不会产生多余变化。如果参数中包含未知键名，整次加载会被拒绝，并在合成器编辑器和状态栏中列出未知键名。

### 浏览与试听

在浏览器中：

- `↑` 和 `↓` 移动高亮。
- **Enter** 加载高亮预设，双击加载指针所在行。
- **Esc** 或点击外部关闭浏览器，当前预设保持不变。

加载进行期间，标题栏预设字段、**加载**按钮和各行试听按钮会暂时禁用，避免重复提交。

点击某一行上的 `▶` 即可直接试听该预设而不覆盖当前工程设置。试听会连同预设自身的 `effects:` 链一起渲染，并将响度统一匹配到出厂库参考值（−17.2 LUFS，保留峰值余量），方便你专注比较音色而不是音量差异。详见[合成器输出电平（英文）](../../synth-levels.html)。

试听仅播放音色本身（含自带效果链），不经过轨道、总线和主输出效果器。每行播放同一段六音试听乐句；开始新试听会自动替换上一次，`■`、**Esc** 或关闭浏览器即可停止，全程不改动工程也不产生撤销记录。

### 用户库

用户库位于 `~/.opencompose/presets`，也可通过环境变量 `OCP_PRESET_LIBRARY_DIR` 指定目录。每个 `.ocp-preset` 文件保存名称、类别、标签、来源、参数与效果链。OpenSynth 音色还会引用 `assets/` 中的状态文件，移动时请一同复制。要发送单个文件，请使用**共享音色…**。保存中断时，原条目会保留。

使用已有名称保存会覆盖对应条目；若两个名称清理后映射到同一文件名，会自动附加区分后缀互不覆盖。无法解析的文件会被跳过并显示警告，其余条目正常加载；两个文件声明同一名称时保留第一个并给出警告。

## 振荡器

OpenSynth 有三个振荡器（A、B、C）、一个副振荡器、一个噪声源和一个环形调制器。

| 键 | 含义 |
|---|---|
| `osc.<x>.waveform` | `0` 正弦，`1` 锯齿，`2` 方波，`3` 三角，`4` 波表，`5` 颗粒，`6` 频谱 |
| `osc.<x>.level` | 0–1 |
| `osc.<x>.semitones` | 粗调（A：±48，B/C：−24…+24） |
| `osc.<x>.pan` | −1…1 |
| `osc.<x>.pulse_width` | 0.05–0.95 |
| `osc.<x>.wavetable_position` | 0–1 帧位置 |
| `osc.<x>.warp_mode`、`.warp_amount`、`.warp_var` | 第一个扭曲槽 |
| `osc.<x>.warp2_mode`、`.warp2_amount`、`.warp2_var` | 第二个扭曲槽 |

`<x>` 为 `a`、`b` 或 `c`。扭曲在读取波表之前作用于相位，并且按发声单独计算，所以它会改变每个音符的音色。`warp_amount` 设定深度，`warp_var` 是该形状的第二个控制量。第二个槽（`warp2_*`）在第一个槽之上再叠加一种映射。

`warp_mode` 是数字编号：

| 编号 | 类别 |
|---|---|
| `0` | 关闭 |
| `1` | 同步 |
| `2`–`15` | 相位映射：弯曲、PWM、不对称、翻转、延迟线、重映射、量化、奇偶 |
| `17`–`18` | 滤波扭曲；可选，尚未实现 |
| `19`–`32` | 波形整形 |
| `33`–`65` | FM、PD、AM、RM 系列；可选，读取结果不变 |
| `66`–`69` | 固定的 `1 - amount` 增益 |

扭曲模式 `17`–`18` 和 `33`–`65` 当前暂无可闻效果，并在编辑器中标为未启用。工程校验会对无播放效果的选项发出警告。请在 OpenSynth 目录中查看模式的支持状态。
颗粒和频谱振荡器需要加载带有对应振荡器样本的音色。仅选择波形时，该振荡器保持静音。工程没有声明音色来源时，校验会发出警告。

副振荡器的键有 `sub.level`、`sub.semitones`、`sub.fine`、`sub.pan`、`sub.waveform`（`0` 正弦，`1` 圆角矩形，`2` 三角，`3` 锯齿，`4` 方波，`5` 脉冲）、`sub.initial_phase` 和 `sub.contiguous_phase`。噪声源和环形调制器分别有 `noise.level` 和 `ring.level`。

`wavetable.file` 加载自定义波表，由编辑器的波表浏览器设置。相对路径以工程目录为基准解析，详见 [.ocp 文件](dsl.md)中的预设部分。

## 齐奏

| 键 | 作用于 |
|---|---|
| `unison.voices`（1–16）、`unison.detune`（0–100 音分）、`unison.width`（0–1） | 振荡器 A |
| `osc.b.unison`、`osc.b.detune`、`osc.b.width` | 振荡器 B |
| `osc.c.unison`、`osc.c.detune`、`osc.c.width` | 振荡器 C |

每个齐奏声部都从各自确定的相位开始。相位的种子由振荡器槽位和声部序号决定，与音符和混音无关。随后由失谐和宽度把声部展开。失谐为零的一层会让所有声部保持在共同的起始相位上，因此声部之间保持相干，不会相互抵消。

## 滤波器

共有两个滤波器，各自有独立的模型和模式，另外还有一个滤波包络。

| 键 | 含义 |
|---|---|
| `filter.cutoff` | 20 Hz–20 kHz |
| `filter.resonance` | 0–1 |
| `filter.drive`、`filter.wet` | 滤波前输入饱和度（界面显示为**饱和度**）、干/湿比 |
| `filter.mode` | `0` 低通，`1` 带通，`2` 高通，`3` 陷波 |
| `filter.model` | 见下文 |
| `filter.keytrack`、`filter.keytrack.origin` | 截止频率跟随音高；原点以 MIDI 音符表示 |
| `filter.env.amount` | 滤波包络深度，−8…+8 |
| `filter.routing` | `0` 串联（A→F1→F2），`1` 并联 |
| `filter2.*` | 第二个滤波器；`filter2.enabled`（0/1）控制其开关 |

滤波器模型（`filter.model`）：

- `0` 两极点状态变量
- `1` 四极点梯形
- `2` 脏梯形
- `3`/`4` 旧版三极点和单极点梯形
- `5` 一阶抽头
- `6`/`7` 三极点和四极点状态变量级联
- `8`–`11` 每倍频程 6、12、18、24 dB 的梯形抽头

编辑器在两个滤波器上都提供全部十二种模型。各系列的谐振规律、通带修正和实测斜率见[滤波器特性](../../filter-character.html)（英文）。

## 包络

| 包络 | 键 |
|---|---|
| 振幅 | `amp.attack`、`amp.decay`、`amp.sustain`、`amp.release`、`amp.curve` |
| 滤波 | `filter_env.attack`、`.decay`、`.sustain`、`.release`、`.curve`（以及 `filter.env.amount`） |
| 包络 3 | `env3.attack`、`.decay`、`.sustain`、`.release`、`.curve` |
| 包络 4 | `env4.attack`、`.decay`、`.sustain`、`.release`、`.curve` |

`curve` 会弯曲该包络的每一段。振幅包络的最短起音时间为 1 ms，即使设为 0 也会从静音平滑起音（避免爆音）；调制包络保留瞬时起音。参见[调制系统（英文）](../../modulation.html)。

## LFO

共有十个 LFO。LFO 1 使用 `lfo.*`，LFO 2–10 使用 `lfo2.*` … `lfo10.*`，字段相同。

| 键 | 含义 |
|---|---|
| `lfo.rate` | 0–100 Hz |
| `lfo.rate_x10` | 把自由速率乘以十 |
| `lfo.shape` | `0` 曲线，`1` 路径，`2` 混沌 A，`3` 混沌 B，`4` 随机保持 |
| `lfo.shape.points`、`.x`、`.y`、`.curve` | 断点形状（数组；由编辑器绘制） |
| `lfo.sync`、`lfo.sync_div` | 速度同步；`sync_div` 是以拍为单位的 43 级刻度的索引（第 22 级 = 一拍） |
| `lfo.division` | 已停用的六级选择器，为旧预设保留 |
| `lfo.retrigger`、`lfo.phase` | 音符按下时重新触发；起始相位，单位为度 |
| `lfo.smooth`、`lfo.rise`、`lfo.delay` | 单极点平滑、淡入延迟和上升时间 |
| `lfo.bend` | 已停用的整周期相位偏斜 |
| `lfo.pitch` | 仅 LFO 1：直接颤音深度，单位为音分 |

形状输出为单极性，范围 0–1。调制槽的 `bipolar` 标志会把它重新居中。自定义断点轮廓可以直接以数值数组写在 `params` 中：

```ocp
@preset contour | source: builtin, plugin: "builtin.open_synth"
  params: {lfo.shape: 1, lfo.shape.points: 3, lfo.shape.x: [0, 0.25, 1], lfo.shape.y: [0.1, 1, 0.2], lfo.shape.curve: [0.5, 0.2, 0.8]}
```

## 调制矩阵与宏

调制路由为 `mod.1` … `mod.64`，每条路由有以下字段：

```ocp
@preset motion | source: builtin, plugin: "builtin.open_synth"
  params: {mod.1.source: 0, mod.1.destination: 4, mod.1.amount: 0.2, mod.1.curve: 0, mod.1.slew_up: 0.01s, mod.1.slew_down: 0.05s}
```

| 字段 | 含义 |
|---|---|
| `mod.N.source` | `0` LFO 1，`1` 滤波包络，`2` 力度，`3`–`6` 宏 1–4，`7` 键盘跟随，`8` 触后，`9` 调制轮，`10` 步进音序器，`11`–`19` LFO 2–10，`20` 包络 3，`21` 包络 4，`22`–`25` 宏 5–8，`26` 振幅包络，`27` 弯音，`28` 音色（CC74） |
| `mod.N.destination` | `0` 滤波截止频率，`1` 音高，`2` 振荡器混合，`3` 谐振，`4` 立体声宽度，`5` A 脉宽，`6` 环形调制电平，`7` A 波表位置，`8` 振荡器 B 调音，`9` 滤波器饱和度，`10` 振荡器 C 电平，`11` C 波表位置，`12`–`14` 滤波器 2 截止/谐振/饱和度，`15` 发声振幅，`16`–`21` A/B/C 的扭曲与扭曲 2 深度，`22` B 波表位置，`23`–`34` A/B/C 的声源密度/位置/变形/弯曲，`35` 振荡器 A 电平，`36` 噪声电平，`37` 副振荡器电平，`38` 滤波器湿声，`39` 滤波器 2 湿声 |
| `mod.N.amount` | −1…1 |
| `mod.N.pitch_range` | 0…96 半音（默认 `12`；当目标为 `1` 时表示音高调制的满幅深度） |
| `mod.N.bipolar` | 把单极性调制源重新居中到零 |
| `mod.N.curve` | −1…1，以线性为中心的整形指数 |
| `mod.N.slew_up`、`mod.N.slew_down` | 单极点上升/下降时间，单位为秒 |
| `mod.N.aux`、`mod.N.aux_invert` | 与路由深度相乘的第二个调制源：`0` 无，`1`–`29` 为上面的调制源编号加一；`aux_invert` 将其取反 |

所有发声调制目标（`0`–`39`）都具有稳定的数字编号，在 `.ocp` 路由、宏学习与编辑器菜单之间保持一致。

宏为 `macro.1` … `macro.8`。步进音序器有 `step.rate`、`step.sync`、`step.division` 和 `step.smoothing`。

效果架有自己的调制槽 `fxmod.N.*`，字段为 `source`、`parameter`、`fx_index` 和 `amount`。

## 发声与质量

| 键 | 含义 |
|---|---|
| `voice.mono` | 单音 |
| `voice.polyphony` | 最大复音数 |
| `voice.legato` | 连奏换音 |
| `voice.glide` | 滑音时间，单位为秒 |
| `quality.oversampling` | `0`…`2` |
| `osc.start_phase`、`osc.random_phase` | 振荡器起始相位及其随机分布 |
| `tuning.reference_hz`、`tuning.transpose`、`tuning.fine` | 调音 |
| `mpe.enabled`、`mpe.bend_range`、`mpe.lower_first`/`lower_last`、`mpe.upper_first`/`upper_last` | MPE 分区 |
| `output.gain` | 编写的预设输出电平，采用线性比例 |

自动响度微调可能会补偿预设增益的变化。调整混音平衡时，请更改轨道音量。比较增益时，可将 `output.loudness_trim_db` 固定为不带后缀的分贝数值。`output.loudness_trim_db: 0` 表示使用单位增益。

## 合成器效果架

效果架位于各发声求和之后、输出级之前，最多容纳 16 个模块。

```ocp
@preset motion | source: builtin, plugin: "builtin.open_synth"
  params: {fx.count: 2, fx.1.type: delay, fx.1.mix: 0.3, fx.1.feedback: 0.35, fx.1.time: 0.375s, fx.2.type: reverb, fx.2.mix: 0.2, fx.2.size: 0.55}
```

- `fx.count` 设定链的长度。槽位从 1 开始计数。
- `fx.N.type` 是模块标签或其数字索引：`drive`、`compressor`、`eq3`、`delay`、`reverb`、`chorus`、`distortion`、`phaser`、`flanger`、`filter`、`utils`、`split`、`split3`、`split_ms`、`bode`、`parallel`、`hyperd`、`conv`、`multiband`。
- `fx.N.enabled`（0/1）旁通一个模块。
- 只设置所选模块声明的 `fx.N.<name>` 控件。在 OpenSynth 目录的效果模块参数列表中查看键名和单位。比如，机架混响提供 `size`，调音台混响使用独立的参数表。
- `split`、`split3`、`split_ms` 和 `parallel` 把紧随其后的槽位作为子链。

只有设置了 `type` 的槽位才会创建模块。没有类型的槽位上的参数不起作用。

目录收录了全部 19 种模块类型。其中 10 种在编辑器中有专门控件：`drive`、`compressor`、`eq3`、`delay`、`reverb`、`chorus`、`distortion`、`phaser`、`flanger` 和 `filter`。其余 9 种可以在效果架中运行并保留预设中保存的参数值，但编辑器暂未提供独立控件。

## 预设导入 {#preset-import}

**加载**以及振荡器页面上的**导入预设**操作都会打开文件选择器，将外部预设文件导入当前工程预设。文件名会显示为编辑器标题栏中的来源标签，路径则保存为 `serum_file`，重新打开工程后仍可看到源文件名。

导入器支持 `.SerumPreset` 格式的外部预设（出厂预设库和用户库不经此路径加载）。其他扩展名的文件会被拒绝，并提示文件名和支持的格式。

导入属于整体加载，遵循与从浏览器加载相同的规则：

- 由引擎统一解析文件并直接写入工程参数，包含其中的调制路由和内部效果架（`fx.N.*`）。
- 原预设中声明而导入文件未声明的参数会被移除并恢复为默认值；工程预设的 `effects:` 链和来源标签会在同一个撤销步骤中被替换。
- `wavetable.file` 和 `open_synth_state_file` 会被清除，因为导入的波表来自源文件。
- 导入的文件不会自动试听，只有成功加载才会修改工程。若格式不受支持、无法读取或解析失败，编辑器会显示文件名和错误原因，当前预设保持不变。
- 文件选择器会记住上次导入的目录（首次导入使用系统默认位置）。

引擎在加载工程时映射该预设，因此自定义波表、采样层和琶音器等无法仅用数值参数表达的状态仍依赖 `serum_file`；请将源文件保留在工程可访问的位置，移动文件会导致加载错误。

映射行为说明：

- 每个未映射的模块、参数或路由类别都会给出一条去重后的警告，不会静默忽略（例如颗粒与频谱振荡器的细节、部分扭曲模式、个别参数，以及超过效果架 16 个模块上限的预设）。
- 源 `.SerumPreset` 中的部分控件暂不映射：Bode 的 `Blur` 与 `Delay Balance`、`Retrig`（位于发声之后的效果架不接收音符事件）、`Beat Sync`（效果架不接收走带速度）以及部分多段压缩器控件。
- 按声源的总线发送会合并为最响的一路，因为发声之后的效果架只有一路立体声总和。
- 导入的调制路由使用中性的 `curve` 和 `slew` 默认值。
- Utils 模块中间的 `wet` 位置使用通用振幅交叉淡化，全湿和全干为精确值。

引擎侧的映射规则与限制见[实用、分频与移频效果器（英文）](../../fx-utils-split-bode.html)。
