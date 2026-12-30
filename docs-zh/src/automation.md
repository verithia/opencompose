# 自动化

用自动化乐段让一个参数随时间变化。在定义上写目标，相对乐段起点写各点，再放到任意轨道；移动乐段可改变写入时间，换轨不会改变目标。

```ocp
@project
  tempo: 120
@preset pad | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 1200Hz}
@clip chord
  - keys | preset: pad
    @0 [D3 F3 A3] w mp
@clip brighten | automation: clip(chord).keys.filter.cutoff
  @0 1200Hz curve=smooth
  @2 4000Hz
  @4 1200Hz
@track "Keys"
  clip: chord [1:1 - 2:1]
  clip: brighten [1:1 - 2:1]
```

OpenSynth 的归一化自动化覆盖每个参数的完整范围，包括选择器的所有选项。在自动化乐段中，用百分比表示归一化位置，也可以用参数原有的单位，如上面的 `1200Hz`。在乐谱自动化通道中，0 到 1 之间不带单位的数值表示归一化位置。

## 把数值输入映射到效果器参数 {#map-numeric-inputs-to-effect-parameters}

在包络上写 `mapping(...)`，可将原始控制信号转换为连续效果器参数使用的单位。以下示例控制增益倍数。点上的曲线决定淡入的快慢，映射则决定增益如何响应输入。

```ocp
@bus aux
  effects:
    - amp | gain: factor=1
@clip fade | automation: bus(aux).fx(amp).factor, mapping(exponential, curvature=2, scale=1.5)
  @0 0 curve=exponential curvature=3
  @3q 0.75
@track row
  clip: fade [0q - 3q]
```

1. 每个输入点都写不带单位的数字。先按点上的曲线插值得到 `x`。
2. 如果指定了 `input_quantization_steps=N`，则取 `z = floor(x * N) / N`。否则取 `z = x`。N 必须是 1 到 1,000,000 之间的整数。
3. 线性映射的输出是 `offset + scale * z`。指数映射将式中的 z 换成 `expm1(k * z) / expm1(k)`，其中 k 是映射的曲率。曲率为零时按线性映射计算。`scale` 默认为 1，`offset` 默认为 0。

例如，`mapping(linear, scale=19980, offset=20, input_quantization_steps=8)` 将 0 到 1 的输入映射到 20 至 20,000 Hz，分为八个等宽区间。所有输出都必须在参数允许的范围内。可选取总线、主输出或乐器主输出上的内置连续参数或效果器插槽的湿声比例。映射包络不接受带单位的点、离散参数、推子、外部插件参数编号或辅助输出。LFO 和录制通道不支持此映射。

## 时间点与归属

曲线属性影响从该点出发的线段。例如 `curve=exponential curvature=-3` 会改变过渡快慢。每个点都要明确指定位置。末点决定推算长度。若只有零时刻的点，须给出正的 `length:`。

普通放置结束时释放目标。加上 `hold` 可以保持末值，直到另一写入源接管。同一目标的写入时间应避免重叠。给某个乐器写局部音色自动化后，该次使用的音色参数都由局部控制。其他乐器仍可继承指向 `preset(pad)` 的自动化。

| 调节对象 | 地址示例 |
|---|---|
| OpenSynth 参数 | `clip(chord).keys.filter.cutoff` |
| 主输出推子 | `clip(chord).keys.mix.vol` |
| 总线插入效果器 | `bus(hall).fx(air).mix` |
| 主输出电平 | `master.vol` |

其他写法见[地址](manual/syntax.md#addresses)。播放适配器会拒绝辅助输出自动化、路由电平和声像。弯音点需写 `st` 或 `ct`，且需位于预设的 `bend_range:` 范围内；阶梯与连续曲线均可在普通 MIDI 通道和 MPE 成员通道上平滑播放。

### 获取托管乐器的控件

在乐段编辑器中选择乐器，然后单击**选取参数**。从列表选取一个可自动化的 VST3 或 CLAP 控件，或选择**打开插件编辑器**并在原生窗口中操作目标控件，即可在当前小节或循环区间创建自动化乐段。乐段以控件的当前值开始，并将末值保持到下一个乐段接管或编排结束；自动化指向所选乐段的乐器（同一乐段的各处放置共享该乐器），整个操作只需撤销一步。

对于乐器主输出上的托管插入效果器，在同一乐段编辑器中打开该效果器的控件，可从列表选取或在插件界面中直接操作。自动化按标签引用该槽位；若槽位尚无标签，创建乐段时会自动添加标签，整个操作只需撤销一步。

要选择总线或主输出上的插入效果器参数，请打开**混音器**，选择通道并展开效果器。VST2、Audio Unit 和 LV2 的乐器与插入效果器均可从列表选择名称唯一的参数，自动化绑定到原插件选择器和参数名（乐器参数采用 0–1 归一化数值，VST2、Audio Unit 和 LV2 插入效果器保留插件原单位）。Audio Unit 仅限 macOS；VST3 和 CLAP 支持在原生界面中直接操作控件捕获自动化。

VST3 和 CLAP 保存的地址包含控件名称与原生编号（如 `clip(chord).keys."Cutoff"#42`）。托管乐器及带标签插入效果器的可选 `receiver:` 属性固定精确的 `vst3:cid:<class>` 或 `clap:<descriptor-id>` 选择器。更换插件后原有乐段仍可见但暂停写入，换回原插件即可恢复，或从当前插件重新选取。托管参数自动化须带 `hold`，CLAP/VST3 参数采用 0–1 或 0%–100% 归一化值，且不支持 LFO 或数值映射。

## 保存的插件效果器状态 {#saved-plugin-effect-state}

外部插入效果接受 `state_hex`（或针对格式的 `vst3_state_hex`、`vst2_state_hex`、`clap_state_hex`、`au_state_hex` 和 `lv2_state_hex`），值为带引号的十六进制字符串。它会在应用数值控制覆盖之前恢复插件的不透明状态，从而保留插件没有以数值参数公开的设置，例如自定义曲线。这些状态别名共用一个值，以最后一次写入为准。乐器预设的有界解码器以及标识和完整性封装检查，同样适用于插入效果。

用 `state_file` 或对应的针对格式的 `*_state_file`，可以把较大的状态放在单独的文件中。相对路径从工程目录解析。“另存为”会把这些文件与工程的其他媒体一起收集。文件缺失、状态损坏或原生恢复失败都会让渲染停止，并指出受影响的插入效果。

对 VST3，`vst3_state_file` 也接受为所选插件类保存的 `.vstpreset` 文件。OpenCompose 先恢复它的处理器状态，再应用工程中的参数覆盖。支持独立控制器状态的插件还会收到保存的控制器设置。


## 低频振荡器

每分钟 120 个四分音符时，一个四分音符为半秒，因此以下两个乐段每秒都重复两次。改变速度时，只有音乐周期会随之变化。必须且只能指定一个正的速率或周期，周期需使用音乐时值。

```ocp
@project
  tempo: 120
@clip pulse | automation: bus(sound).fx1.factor, mode: lfo, rate: 2Hz
  @0 0.5
  @0.5 1
  @1 0.5
@clip sync | automation: bus(sound).fx1.factor, mode: lfo, period: q, phase: 90deg
  @0 0.5
  @0.5 1
  @1 0.5
@bus sound
  effects:
    - gain: factor=1
```

| 选项 | 选择方法 |
|---|---|
| `phase:` | `90deg` 和 `0.25cycles` 均使放置从四分之一周期处开始。相位在每个周期回绕，放置重复时连续推进。格式化时写度数。 |
| `clock:` | `free` 或 `transport` 选择时钟来源 |
| `retrigger:` | `off`、`note` 或 `transport` 独立于时钟决定重启事件。重复本身不触发重启 |
| `random:` | `fixed` 或 `occurrence` 必须与 `seed:` 一起写，也可以同时省略 |

```ocp
@clip variation | automation: bus(sound).fx1.factor, mode: lfo, period: q, phase: 0.25cycles, clock: transport, retrigger: off, random: fixed, seed: 17
  @0 0.5
  @1 1
```

最后一个例子展示可保存的设置。播放时请省略 `clock`、`retrigger`、`random` 和 `seed`。LFO 播放也会拒绝 `hold` 和放置偏移。

## 控制联动 {#control-links}

使用 MIDI CC 联动可以控制内置总线插入效果中支持自动化的参数。下例将 MIDI 通道 1 的 CC 74 映射到四频段压缩器的第一个分频点。联动将公式输出的归一化数值转换到分频点的 Hz 范围。在发送控制器数值前，实时播放使用工程中设定的参数值。离线渲染也使用工程中的参数值。

```ocp
@project "Crossover sweep"
@preset voice | source: builtin, plugin: "builtin.open_synth"
@bus routed
  effects:
    - multiband: band_count=four_bands
@clip line
  - lead | preset: voice, routes: [routed]
    @0 C4 q
@track Lead
  clip: line [0 - 1q]
@control_link sweep | from: cc(74, 1)
  -> target: bus(routed).fx1.crossover_1, formula: linear, smoothing: 20ms
```

可以保存已声明的控制源、其他联动目标和联动幅度。准备播放时会报告这些形式暂不受支持。需要由信号驱动的闪避效果时，可用[侧链](mixer-routing.md)。

### 公式 {#formulas}

公式取自一组固定的名称，每个名称都有明确的映射。所有结果都会钳制到 0..1 的归一化参数域。

| 名称 | 输入 | 映射 |
| --- | --- | --- |
| `linear` | 归一化 0..1 | `y = x` |
| `inverse` | 归一化 0..1 | `y = 1 - x` |
| `exponential` | 归一化 0..1 | `y = x²` |
| `logarithmic` | 归一化 0..1 | `y = √x` |
| `midi_unit` | 原始值 0..127 | `y = raw / 127` |
| `midi_centered` | 原始值 0..127 | 在 64 处达到峰值的三角形：以下为 `raw/64`，以上为 `(127 - raw)/63` |

最后两个公式用于 MIDI CC。其余四个公式使用 `raw / 127` 归一化。

### 平滑 {#smoothing}

每个目标各自用一个单极点滤波器平滑。效果器自动化轨道链接在来源自动化轨道的平滑和目标公式之后，逐采样移动目标：

```
coefficient = 1 - exp(-frames / (seconds * sample_rate))
value += (goal - value) * coefficient
```

`0 ms` 时系数为 1，目标立即取得映射后的值。一个时间常数覆盖剩余距离的 63.2%。

### 学习与最近调整 {#learn-and-last-tweaked}

在编辑器中，用 **学习 CC** 为一个目标开启学习。下一个 CC 会为该控制器创建链接，并为该目标写入恰好一行。再次学习同一个目标会保留这一行及其设置，不会新增一行。没有任何行的链接会被删除。面板会记住你最后移动的参数，所以 **+ 最近参数** 可以一步把它绑定到已有的控制源，**学习 CC** 则把它绑定到新的 CC。

## 紧凑的指数段 {#compact-exponential-segments}

```ocp
@bus motion
  effects:
    - gain: factor=1
@clip rise | automation: bus(motion).fx1.factor
  @0 0.2 curve=exponential curvature=-4
  @8 0.8
@track "Gain"
  clip: rise [1:1 - 3:1]
```

对 `[0,1]` 内的进度 `u`，形状为 `E(k,u) = expm1(k*u) / expm1(k)`。`k=0` 时恰好等于 `u`。正系数向终点加速，负系数提前移动。有限的系数范围由参数表决定，目前为 `[-64,64]`。原有的 `smooth` 曲线及其 `tension` 含义不变。省略曲率即为 0；在其他曲线上给出曲率是无效的。

镜像指数曲线用三个节点：两端各一个，中点一个。前半段系数为 `k`，后半段为 `-k`。把一段指数曲线截取到其中的 `[a,b]` 部分是精确的：使用采样得到的端点值和系数 `k*(b-a)`。跨过镜像中点的裁剪会保留该中点。不需要存储相位窗口，也不需要稠密近似。源格式导入器在存储这些段之前，必须先换算进出节点的约定。

### 移动延迟的读取位置 {#moving-delay-read-positions}

希望时间曲线连续扫过延迟缓冲区时，在延迟上开启 `interpolate=true`。这适用于磁带减速、音高扫频，以及在输入循环的前几拍之间移动。要让立体声联动，把两个声道设成同一条曲线；只想重放输入时，把反馈设为零。例如：

```ocp
@bus motion
  effects:
    - delay: time_l=1ms, time_r=1ms, feedback=0%, mix=100%, interpolate=true
@clip left | automation: bus(motion).fx1.time_l
  @0 1ms
  @1 126ms
@clip right | automation: bus(motion).fx1.time_r
  @0 1ms
  @1 126ms
@track "Sweep"
  clip: left [1:1 - 1:2]
  clip: right [1:1 - 1:2]
```

用斜坡在抽头之间过渡，避免咔哒声。用单独的推子片段控制节奏。

要做速度同步的回声，设置 `tempo_sync=true`，并以四分音符的分数写 `quarters_l` 和 `quarters_r`。抽头跟随速度变化，每个抽头最多两秒。没有走带时使用的延迟按 120 BPM 计算。

```ocp
@bus echoes
  effects:
    - delay: tempo_sync=true, quarters_l=0.75, quarters_r=0.75, routing=ping_pong, feedback=45%, feedback_filter=low_pass, feedback_cutoff=2400Hz, mix=100%
```

Stereo 保持两个声道独立。Mono 在两个抽头之前把输入取平均。Swapped 交换两路湿声输出。Ping Pong 交换反馈声道，所以第一次回声留在输入所在的一侧，之后的回声左右交替。反馈滤波器在第一个抽头之后塑造后续回声。`dry_gain` 和 `wet_gain` 分别缩放 Mix 的两路输出。要分别设定干声和湿声电平，从 `mix=50%` 开始，把每个增益设为期望输出电平的两倍。

## 编辑器与引擎控制

这些控件用于编辑器中准备好的内部自动化轨道。只有采样器、乐器或插入效果器支持该参数，手势才能驱动它。编辑后请检查保存的片段。可播放的轨道未必支持录制或导出相应参数。

## 读回自动化轨道的值 {#reading-a-lane-back}

`oc_dsl::automation::value_at` 是唯一的求值器。它按工程时钟编译自动化轨道的节点，返回某个四分音符位置上的值，涵盖支持的曲线、逐节点张力、LFO 相位及其周期控制。凡是自动化轨道不写入的地方，它都不返回值：静音的自动化轨道、整条时间线自动化轨道的第一个节点之前，以及片段区间之外。渲染器采样同一份曲线代码。连续包络曲线段（包括连续弯音自动化轨道）按 `ProjectClock` 解析出的经过时间插值，而不是按原始拍数或 MIDI tick 插值，因此走带播放、`value_at` 读回、降级归属校验与标准 MIDI 文件导出在跨越速度变化时遵循同一条轨迹。只有单极点平滑器和 LFO 的采样时钟有状态，它们留在渲染器中。所以自动化轨道的 smoothing 作用于渲染器的输出，`value_at` 返回的是未经平滑的目标值。

图形界面通过 `automation_value_at(target, lane_param, lane_index, position_beats)` 读取。该命令返回以下两者之一：

- 被驱动的值，使用效果器自己的单位；音色或托管插件的自动化轨道则返回 0..1 的归一化位置；
- 没有自动化轨道驱动该控件的原因：目标没有自动化轨道、参数对应多条自动化轨道、所属对象被静音、自动化轨道被静音、走带停止，或播放头不在自动化轨道写入的范围内。

没有被驱动的值时，面板显示保存的值。被驱动的控件会带一个标记和一个虚线圈，自动化轨道停止驱动或你拖动该控件时，它们会消失。

## 写入自动化 {#writing-automation}

**写入自动化**是工具栏 **走带设置** 弹出面板中的一个开关。同一个操作也是命令注册表中的命令，所以可以重新绑定快捷键，也可以在命令面板中运行。整个会话只有这一个开关。OpenSynth 编辑器、设备架上的旋钮和托管插件的参数面板都读取它。它是会话状态，不会写入工程、DSL 或保存的文件。

开关打开后，拖动旋钮会记录一条曲线：

- 走带运行时，写入器在每次走带轮询（约 20 Hz）和每次指针移动时取一个样，再把每个样吸附到时间线网格上。每个网格单元保留最后落入其中的值。按住旋钮不动会记录一条水平线，慢慢移动会记录一条曲线。
- 走带停止时，同样的手势在播放头处写入一个节点。
- 按下但没有改变参数的操作不写入任何内容。

一次拖动是一个撤销步骤，标签为 `write automation`，无论写入了多少个节点。没有写入任何节点的拖动不会产生撤销步骤，也不会把工程标记为已修改。

## 时间线上的自动化行 {#the-timeline-row}

在轨道菜单中选择 **显示自动化**，即可在该轨道下展开自动化行。总线和主输出的自动化轨道显示在最后一条轨道的自动化轨道之后，位于一条标明所属对象的横条下方，因为这些对象没有轨道头。一行会显示所属对象的全部自动化轨道，包括效果器、音色和控制自动化轨道，并标明目标类型，所以 `pluginparam_…` 这样的名字会显示为它所编码的参数。

在自动化行中编辑节点：

- 双击，在吸附后的位置添加一个节点。
- 拖动节点，可在两个方向上移动；虚影显示新位置。
- 按 `Delete` 删除选中的节点。
- 打开节点菜单，选择支持的曲线之一或设置张力。

每个操作都是一个命令、一个撤销步骤。拖动只在松开时写入一次。已静音的自动化轨道会拒绝以上所有编辑，并提示 `该轨道已被静音。`你可以把节点移到区间之外，因为区间只限制何时写入，区间外的节点仍影响曲线。

自动化行的纵轴是目标可接受的范围。第一个节点可以放在范围内任意位置，拖动到边缘时会停住。效果器自动化轨道从设备参数表读取范围，`pluginparam_` 自动化轨道从音色参数表的物理取值域读取，`volume` 或 `pan` 自动化轨道读取混音器自己的增益或声像范围。没有已知范围的目标（例如托管插件，或设备参数表中没有列出的控件）按自动化轨道中现有的节点缩放。

自动化行菜单中的 **删除** 和设备架上自动化轨道行的 **删除自动化轨道** 按钮都调用 `remove_automation_lane`，所以任何自动化轨道都能删除，无论有没有区间。删除正在播放的自动化轨道，会把它从下一个音频图中移除，撤销可以恢复。

## 触摸接管 {#touch-override}

走带流式播放时，拖动一个有自动化的参数会接管它：你手上的值优先，自动化轨道被暂停。松开时，参数通过固定的 20 ms 交叉淡化交还给自动化轨道，所以即使相差 20 dB 也不会产生爆音。交叉淡化时长不可调整。触摸是实时状态，绝不会修改工程。它不写入任何节点，也不改变任何声明值，离线渲染始终按书写的自动化轨道求值。

这条规则是 `oc-engine::touch` 中的一个函数（`TouchLane::plan`），效果器参数自动化轨道和 增益片段共用。图形界面在旋钮上用一个强调色圆环表示触摸。只有确实被自动化轨道寻址的效果器参数才会被接管，其他参数照常编辑。

按住触摸时，除了让自动化轨道静音，还会暂停它的单极点平滑器。自动化轨道的时钟继续走，但滤波后的值停在它最后控制的那个采样上，所以在你按住参数期间，平滑器不会向曲线漂移。松开时，20 ms 交叉淡化把你的值混入自动化轨道恢复后的输出，之后由自动化轨道自己的 smoothing 时间常数把数值带到当前曲线值。交叉淡化只负责交还参数，本身不做平滑。100 ms 的自动化轨道仍需 100 ms 才能到达按住期间移动过的目标，而无论自动化轨道如何设置，淡化都是 20 ms。

## 选择曲线

从 `a` 到 `b` 的曲线段使用归一化进度 `u`，插值公式为 `a + (b − a) × f(u)`。数值保持目标单位。需要跳变时，在跳变前一点设置 `curve=stairs`。

| 曲线 | 形状 | 用途 |
|---|---|---|
| `linear` | `u` | 匀速变化 |
| `stairs` | 到下一点之前为 0 | 离散值 |
| `half_sine` | `(1 − cos(πu)) / 2` | 端点平缓 |
| `smooth` | 用 `tension` 调整平滑阶跃 | 平滑接近 |
| `exponential` | 上文的 `E(k,u)` | 提前或延后过渡 |
| `bezier(x1, y1, x2, y2)` | 使用两个控制点的三次贝塞尔曲线 | 自定义过渡 |

默认的 `mode: envelope` 描述单条包络。`recorded` 片段表示采集的数值。重复的 `lfo` 使用 `amount:` 设置深度。播放时请选择支持该曲线的连续参数。推子无法播放重复振荡器或经平滑处理的包络。在锚点上写 `curve=bezier(0.25, 0, 0.75, 0)`，即可用两个控制点设置从该点开始的曲线段。每个坐标必须在 0 到 1 之间，含端点。对于映射包络，先插值，再映射。对于推子曲线，先转换为线性增益，再插值。

在片段编辑器中，选择曲线段的起始锚点，然后在**曲线**中选择**贝塞尔**。拖动任一手柄，或输入精确的时间和值坐标，再单击**应用**。坐标相对于曲线段，起点为 `(0, 0)`，终点为 `(1, 1)`。没有其他待应用的更改时，拖动现有曲线的手柄会在松开时应用形状。拖动期间按 **Escape** 可撤销预览。

```ocp
@bus sound
  effects:
    - trim | gain: factor=1
@clip wave | automation: bus(sound).fx(trim).factor, mode: lfo, rate: 2Hz
  @0 0.2
  @0.5 1
  @1 0.2
@track "Motion"
  clip: wave [1:1 - 3:1]
```

将乐器输出接入 `sound` 即可听到效果。如果控制值不变，请核对目标、当前放置、单位和静音状态。没有固定步长的隐式点、同一目标的重复写入者或保持末值时超出单遍的点都可能导致准备失败。
