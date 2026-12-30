# .ocp 文件

先写两小节钢琴：把音符放进同一个乐段，再在轨道上放置两次。因为两处放置共享同一乐段，修改音符会同步更新两遍演奏；若想让第二遍更轻，可单独调节该处增益修整或添加自动化。

用首条声明 `@ocp` 指定工程版本。手写源码时可以省略，格式化时会保留原有版本行，也不会补写缺失的版本行。关于缺省版本和工程升级，参见[工程版本与兼容性规范（英文）](../../versioning.html)。

```ocp
@ocp "0.1.0"

@project "Night crossing"
  tempo: 96
  time_signature: 4/4
  key: D minor

@preset piano | source: soundfont, program: 0

@clip answer | length: 8q
  - keys | preset: piano, vol: -3dB, routes: [master, hall: 20%]
    @0 D4 q mp
    @1 F4 q mp
    @2 [A4 D5] h mf
    @4 E4 q mp
    @5 F4 q mp
    @6 D4 h p

@track "Piano"
  clip: answer [1:1 - 3:1], name: first
  clip: answer [3:1 - 5:1], name: second

@bus hall
  effects:
    - reverb: decay=1.8s, mix=100%

@master | vol: -1dB
```

块的写法、地址和迁移表见[语法参考](syntax.md)。时值和时间表达式见[单位与位置](units.md)。

## 工程时钟

起始速度和速度变化均接受 1–999 BPM（每分钟四分音符数）。拍号决定记谱拍的数量与单位；变化点在初始值下方缩进。`@section`（编曲段落）和 `@marker`（标记）只用于标注时间线上的结构区间和位置，移动或删除它们不会移动乐段内容；只有轨道上的乐段实例（`clip:` 放置）决定声音何时出现。

```ocp
@project "Changes"
  tempo: 96
    @9:1 112
  time_signature: 4/4
    @17:1 7/8
  key: D minor
    @9:1 F major
@section verse [1:1 - 9:1] | label: "Verse"
@marker "Lift" @9:1
```

## 预设与创建来源

预设为引用它的乐器提供音色。SoundFont 用 `program:` 选音色，设备用 `source:` 和 `plugin:` 标识，用 `params:` 覆盖参数。要独立修改变体，可另起名称并复制设置。[鼓组](../drum-kit.md)也是一种预设。

```ocp
@preset dusk | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 1400Hz}

@preset pluck | source: vst3, plugin: "vst3.example"
  create_from: native("Bank/Soft")
  state: "resources/presets/pluck.ocstate"
```

`create_from:`（创建来源）记录外部音色的初始化方式：原生音色选择用 `native("Bank/Soft")`，预设文件用 `file("sounds/soft.vstpreset")`。捕获原生状态时保留选择器，并用独立的 `state:` 路径固定快照；引用的文件应随工程保存。上面的插件和音色库仅演示语法，实际使用需安装对应资源。

## 音符与鼓击

每个音符、鼓击、休止符和控制器事件都要以乐段内的位置开头，例如 `@0` 或 `@1.5`。同一和弦或一组同时触发的鼓击共用一个起点。各行的起点独立于其他行的时值和位置，所以起点不同的音符也能重叠。省略音符或休止符的时值时，默认为一个四分音符。乐段的默认长度由最晚结束的事件决定。空乐段必须指定大于零的 `length:`。

```ocp
@clip duet
  - left | preset: piano, ch: 1, transpose: -12st
    @0 [D3 A3] h p
    @1 rest q
    @2 F3 q mf articulation=accent
  - right | preset: piano, ch: 2
    @0 D5 q v=85
    @1.5 F5 8th mp ch=3
```

用力度记号或 `v=` 指定力度，`ch=` 仅影响单个事件。鼓击用打击垫名代替音高，时间规则一致。选择音源支持的演奏法；单音弯音写 `bend=50ct` 并核对预设的弯音范围。

## 控制器事件

```ocp
@clip gestures | length: 4q
  - keys | preset: piano
    @0 cc64 127
    @0 D4 h mf
    @1 pressure 80%
    @1 poly D4 40%
    @1.5 bend 50ct
    @2 bend raw=0
    @2 cc64 0
```

用 `cc64` 控制延音，通道压力作用于整条通道，复音压力指定琴键。按音程弯音时，即使为零也要写 `st` 或 `ct`（`50ct` 与 `0.5st` 相等）；原始弯音轮值从 −8192 到 8191，中心为 0。编辑器会保留所有控制器行；注意上方示例用于展示语法，其中部分控制事件暂不支持实际播放。

### 播放控制器事件

在 OpenSynth 复音乐器的预设里，先为控制器指定调制目标。只写控制器事件不会自动改变音色。下例用调制轮升高音高，乐段重复时回到原来的音高。

```ocp
@preset lift | source: builtin, plugin: "builtin.open_synth"
  params: {mod.1.source: 9, mod.1.destination: 1, mod.1.amount: 1}
@clip gesture
  - lead | preset: lift, ch: 3
    @0 cc1 0
    @0 A3 h
    @1 cc1 127
@track Lead
  clip: gesture [0 - 2], x2
```

| 写法 | OpenSynth 调制源 | 初始值 |
|---|---|---|
| `cc1` | 调制轮（9） | 0 |
| `pressure` | 触后压力（8） | 0 |
| `cc74` | 音色（28） | 64，位于中点 |

取值范围为 0 到 127。控制器和音符同时开始时，先写控制器。每个通道分别保持各项控制值。从乐段中间开始或重复时，优先采用起点上的控制事件。起点没有写明的值沿用此前最后一次设置，未设置过的用初始值。最后一个音的尾音保留调制效果。

OpenSynth、内置采样器和 SoundFont 的普通音符也支持开关式延音踏板。写 `cc64 127` 踩下，写 `cc64 0` 松开。每次放置独立维护状态，放置结束时自动松开踏板。

这些控制器目前适用于普通音符，不能与 MPE、演奏技法、单音表情或冲突的控制信号混用。此播放路径暂不支持半踏板、单键压力或单独的弯音消息。导出 MIDI 时，请为独立控制的声部分配不同通道，并选择能精确表示事件时间的 PPQ。

## 轨道与放置

轨道是时间线的一行，可在行上写 `color:` 和 `mute`。在顶层用 `@clip` 定义乐器、采样或自动化乐段，即使只放置一次也一样。在轨道下用 `clip: 名称` 引用定义并指定放置范围。定义保存乐段内容，放置决定播放时间。

```ocp
@clip pickup
  - keys | preset: piano
    @0 A4 8th p
@clip swell | sample: "audio/swell.wav"
@track "Pickups"
  clip: pickup [5:1-8th - 5:1]
  clip: swell [5:1 - 6:1], fade_in: 50ms
```

范围指定单遍跨度，`offset:` 改变乐段内的读取起点，`loop:` 指定总播放长度。次数与编组见[编排](../arrangement.md)，裁剪与偏移的区别见[音频乐段](../audio-clip.md)。

## 效果器 {#effects}

在预设、总线或主输出的 `effects:` 下添加插入效果器。排列顺序就是信号路径。预设可以[按输出分别设置效果链](../multi-output-routing.md)。给插入效果器命名可固定自动化目标。

```ocp
@bus space | vol: -4dB, routes: [master]
  effects:
    - air | reverb: decay=2s, mix=100%
    - compression: threshold=-10dB, ratio=2:1
```

钢琴示例保留干声，并把 20% 送到共享混响。省略 `routes:` 时默认接到主输出。用 `routes: []` 明确断开连接。取样位置和侧链见[混音器路由](../mixer-routing.md)，随时间改变参数见[自动化](../automation.md)。

## 进阶编排示例

以下乐段可加入到开头的钢琴工程中：将定义写在顶层，再在钢琴轨道上添加放置（例如 `clip: color [5:1 - 6:1]`），原有乐段定义保持不变。

```ocp
@clip color
  - keys | preset: piano
    @0 C4 q. mp
    @0 G4 h mf
    @1.5 F4 8th v=76
    @2 E4 8th v=84
    @2.5 F4 8th v=92
    @3 G4 q v=100
```

开头两个音符的结束时间不同，显式的 `@1.5` 让上方的 G 在 F 响起后继续发声；最后三个音符逐渐增强而不改变输出推子。要让长音连续渐强，可为乐器的混音电平添加单独的[自动化乐段](../automation.md)。要改变音区，可以直接改写音高，或在独立乐器上以整半音设置 `transpose:`（不支持小数半音移调或超出 MIDI 音域的音高）。

| 意图 | 写法 | 效果 |
|---|---|---|
| 同时奏出和弦 | `@0 [C4 E4 G4] h mp` | 三个音高共用时值与力度 |
| 缩短发声 | `@0 D4 q f articulation=staccato` | 缩短发声，其他事件的起点保持不变 |
| 写入三连音 | `@0 D4 q3:2 mp` | 三个这样的音符占两个四分音符 |
| 跨拍延音 | `@0 E4 q~8th p` | 一次起音，持续附点四分音符 |
| 留出间隙 | `@1 rest 8th` | 在乐段内的第一个四分音符之后开始八分休止 |

倚音可在拍前放入短音，滑奏可用一串偏移递增的音符，琶音与颤音见[装饰音](../ornaments.md)。力度记号从 `ppp` 依次经 `pp`、`p`、`mp`、`mf`、`f`、`ff` 到 `fff`；极轻奏法可使用 `v=1`，可用带位置的 `rest` 标记静音区间。

## 注释与播放限制

先运行 `ocp check` 检查语法与结构，再运行 `ocp validate` 检查播放支持。`//` 注释适合记录演奏说明，`ocp fmt` 会完整保留它们（JSON 导出不包含注释，请保留 `.ocp` 原稿）。

MIDI CC74 控制音色亮度，具体响应取决于音源，请勿将该数值直接用作滤波器截止频率。若必须保留某些音源暂不支持实时播放的逐音表情，可先在支持该表情的乐器中渲染音频并导入为[采样乐段](../audio-clip.md)。

## 保存与分享

格式化前建议保留备份；格式化会规范别名、属性顺序与单位。大幅修改后请核对放置、命名目标及引用：重命名乐段时更新所有放置与地址，重命名预设时核对乐器引用与自动化，删除总线前先改接输入发送。

采样、波表、插件状态与预设文件应随工程一起保存。合法文档也可能依赖缺失的插件或不可读文件；请先检查相对于工程目录的路径，再核对设备标识和音色库。播放提示不支持某项设置时，可保留可编辑原稿，另存副本简化后渲染。
