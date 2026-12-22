# .ocp 文件

先写两小节钢琴。音符放进一个片段，在时间轴上播放两次。若要让第二次更轻，可单独处理该次放置或调整自动化。编辑音符会同时改变两次演奏。

`@ocp` 版本行可以省略。格式化工程时会保留原有的版本号。

```ocp
@ocp "0.1.0"

@project "Night crossing"
  tempo: 96
  time_signature: 4/4
  key: D minor

@preset piano | source: soundfont, program: 0

@clip answer | length: 8q
  - keys | preset: piano, vol: -3dB, routes: [master, hall: 20%]
    D4 q mp
    F4 q mp
    [A4 D5] h mf
    @4 E4 q mp
    F4 q mp
    D4 h p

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

起始速度和速度变化均接受 1–999 BPM，以每分钟四分音符数计算。拍号决定记谱拍的数量和单位。变化点在初始值下方缩进。段落和标记用于标注时间轴，放置决定声音何时出现。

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

预设为引用它的乐器提供音色。SoundFont 用 `program:` 选音色，设备用 `source:` 和 `plugin:` 标识。用 `params:` 覆盖参数。要独立修改变体，可另起名称并复制设置。[鼓组](../drum-kit.md)也是预设。

要渲染已有的有序 MIDI 事件流，请参阅[乐谱快照中的 SoundFont 演奏](syntax.md#soundfont-performance-in-score-snapshots)。

```ocp
@preset dusk | source: builtin, plugin: "builtin.open_synth"
  params: {synth_version: 2, filter.cutoff: 1400Hz}

@preset pluck | source: vst3, plugin: "vst3.example"
  create_from: native("Bank/Soft")
  state: "resources/presets/pluck.ocstate"
```

**创建来源**记录外部音色的初始化方式。原生音色选择用 `native("Bank/Soft")`，预设文件用 `file("sounds/soft.vstpreset")`。捕获原生状态时保留选择器，用独立的 `state:` 路径固定快照。引用的文件应随工程保存。上面的插件和音色库只演示语法，实际使用需安装对应资源。

## 音符与鼓击

每个乐器的游标都从零开始。默认的 `step: follow` 让游标前进到音符或休止符的末尾。省略时值时一律为一个四分音符，前一个音再长也一样。`step: 8th` 让每行前进一个八分音符，长音可以与下一个音重叠。显式时间点也能将游标往回移。最晚的结束点决定推算长度。空片段需要正的 `length:`。

```ocp
@clip duet | step: q
  - left | preset: piano, ch: 1, transpose: -12st
    [D3 A3] h p
    rest
    F3 q mf articulation=accent
  - right | preset: piano, ch: 2
    @0 D5 q v=85
    @1.5 F5 8th mp ch=3
```

用力度记号或 `v=` 指定力度。`ch=` 仅影响一个事件。鼓击用鼓垫名代替音高，时间规则一致。选择音源支持的演奏法。单音弯音写 `bend=50ct`，并检查预设的弯音范围。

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

用 `cc64` 控制延音。通道压力作用于整个通道，复音压力指定琴键。按音程弯音时，即使为零也要写 `st` 或 `ct`。`50ct` 与 `0.5st` 相等。原始弯音轮值从 −8192 到 8191，中心为 0。编辑器可保留这些行。上面的完整示例包含暂时无法播放的控制信息。

使用 `builtin.sampler` 或默认 `builtin.open_synth` 音色演奏普通音符时，支持开关式延音踏板（`cc64 127` 踩下，`cc64 0` 松开）。有踏板事件的 OpenSynth 片段只能有一处启用的放置。采样器片段可以有多处启用的放置，彼此之间须留出间隔。可用 `loop:` 连续重复。踏板和音符同时开始时，请先写踏板事件。每轮从偏移处开始时，各通道会恢复该位置应有的踏板状态。最后一轮结束时，仍踩下的踏板会松开，尾音自然衰减。

暂不支持播放其他控制器事件、半踏板、MPE、受控声部上的单音弯音、表情或奏法、有冲突的乐器自动化，以及非 50% 的摇摆。导出 MIDI 时，独立踏板要使用不同通道，且每四分音符的刻度数须足以精确表示事件位置。

## 轨道与放置

轨道是时间轴的一行。可在行上写 `color:` 和 `mute`。声音、采样和自动化片段可以放在任意行。可复用的定义不带范围。内联片段同时给出定义和一次放置。

```ocp
@track "Pickups"
  @clip pickup [5:1-8th - 5:1]
    - keys | preset: piano
      A4 8th p
  @clip swell [5:1 - 6:1], fade_in: 50ms | sample: "audio/swell.wav"
```

范围指定一遍的跨度。`offset:` 改变片段内的读取起点。`loop:` 指定总播放长度。次数和分组见[编排](../arrangement.md)，裁剪和偏移的区别见[音频片段](../audio-clip.md)。

## 效果器 {#effects}

在预设、总线或主输出的 `effects:` 下添加插入效果器。排列顺序就是信号路径。预设可以[按输出分别设置效果链](../multi-output-routing.md)。给插入效果器命名可固定自动化目标。

```ocp
@bus space | vol: -4dB, routes: [master]
  effects:
    - air | reverb: decay=2s, mix=100%
    - compression: threshold=-10dB, ratio=2:1
```

钢琴示例保留干声，并把 20% 送到共享混响。省略 `routes:` 时默认接到主输出。用 `routes: []` 明确断开连接。取样位置和侧链见[混音器路由](../mixer-routing.md)，随时间改变参数见[自动化](../automation.md)。

## 再编辑一遍乐曲

以下片段可加到开头的钢琴工程中。定义放在顶层。每个片段都需要一次放置才能听到。先在钢琴行添加 `clip: colour [5:1 - 6:1]`。如要保留原来的演奏，请勿更改原定义。

```ocp
@clip colour
  - keys | preset: piano
    @0 C4 q. mp
    @0 G4 h mf
    @1.5 F4 8th v=76
    @2 E4 8th v=84
    F4 8th v=92
    G4 q v=100
```

开头两个音符的结束时间不同。显式的 `@1.5` 让上方的 G 在 F 响起后继续发声。最后三个音符逐渐增强，输出推子不变。要让一个长音连续渐强，可为乐器的混音电平添加单独的[自动化片段](../automation.md)。要改变音区，可以改写音高，或在独立乐器上用整半音设置 `transpose:`。非整半音移调和超出 MIDI 范围的音高无法准备播放。

| 意图 | 写法 | 效果 |
|---|---|---|
| 同时奏出和弦 | `[C4 E4 G4] h mp` | 三个音高共用时值与力度 |
| 缩短发声 | `D4 q f articulation=staccato` | 跟随模式下，下一隐式事件仍前进一个四分音符 |
| 写入三连音 | `D4 q3:2 mp` | 三个这样的音符占两个四分音符 |
| 跨拍延音 | `E4 q~8th p` | 一次起音，持续附点四分音符 |
| 留出间隙 | `rest 8th` | 跟随模式下前进一个八分音符 |

倚音可在拍前放入短音。滑奏可用一串偏移递增的音符。琶音与颤音见[装饰音](../ornaments.md)。力度从 `ppp` 依次经过 `pp`、`p`、`mp`、`mf`、`f`、`ff` 到 `fff`。极轻的起音使用力度 1。静音请写休止。

## 读懂示例中的演奏提示

先运行 `ocp check` 检查文档，再运行 `ocp validate` 检查播放支持。示例中的 `//` 注释是演奏提示。`ocp fmt` 会保留 `//` 注释；但工程 JSON 不包含注释，请保留原稿。

| 在示例中查找 | 会听到什么，如何调整 |
|---|---|
| `demo_ballad.ocp` 中钢琴的 A4 | 按标注的力度起音。演奏者可在起音 0.2 秒后加入 4.5 Hz、15 音分的颤音。播放不会自动加入颤音或逐音力度渐变。给整个预设加低频振荡器会影响相邻音符 |
| `demo_electronic.ocp` 中的主音 | 为了演示截止频率扫动，Neon Drive 将 GM 音色编号 81 换成 OpenSynth 锯齿波。低音和铺底保留 GM 编号 38 和 89。请指定 GM 音色库，具体音色随库而变 |
| `demo_full_featured.ocp` 中的铺底与铜管 | 七个三和弦从片段起点开始，每隔两个四分音符进入。铜管最后的降 E 位于放置的结束点，默认听不到。延长放置即可听到。歌词只作注释 |
| `free_clap_plugins.ocp` 与 `free_plugin_warning_cases.ocp` | 四小节依次从 `@0`、`@4`、`@8`、`@12` 开始。每次重写 `@0` 都会回到片段开头。按注释在插件中设置参数，音色名须与本机音色库对应 |

MIDI CC74 控制音色亮度，具体效果由接收端决定。请勿把数值直接填到滤波器截止频率。示例省略了无法播放的亮度曲线、SoundFont 和外部插件的截止频率曲线。20 轨基准工程保留音量自动化，声像固定。若必须保留逐音表情，请在支持该控制的乐器中渲染并导入[采样片段](../audio-clip.md)。

## 保存与分享

格式化前保留原文件。格式化会规范别名、属性顺序和单位。大幅修改后请比较放置、命名目标及引用。重命名片段时更新所有使用它的放置与地址。重命名预设时检查乐器引用与自动化。删除总线前先改接输入发送。

采样、波表、插件状态与预设文件请随工程一起保存。合法文档也可能依赖缺失的插件或不可读的文件。先检查相对于工程目录的路径，再核对设备标识和音色库。播放提示不支持某项设置时，请保留可编辑版本，另取副本简化后渲染。
