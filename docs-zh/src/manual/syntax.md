# 语法参考

从[.ocp 文件](dsl.md)开始写一首曲子。数值写法见[单位与位置](units.md)。

## 读懂一个块

```ocp
@project "Tide"
  tempo: 108
    @9:1 112

@preset piano | source: soundfont, program: 0
  effects:
    - room | reverb: decay=1.4s, mix=15%

@clip rise
  - keys | preset: piano, ch: 1
    @0 [D4 F4] h mf
    @2 A4 q v=90 // accent
@track "Piano"
  clip: rise [1:1 - 2:1], x2
```

子项在所属块下缩进，退回上一层就结束该块。标量属性可写在标题的 `|` 后，也可单独缩进成行。每个属性只写一次。格式化时顺序固定，标志放在最后。

| 符号 | 用法 |
|---|---|
| `@` | 后接关键字时开始一个块，后接数字或时间单位时指定时间点。在均衡器数值中分隔增益与频率，如 `2dB@60Hz` |
| `[a - b]` | 一次播放的放置范围或段落范围 |
| `[D4 A4]`、`[kick hat]` | 同时发声的事件共用时值。时值不同时在同一时间点分行写 |
| `[a, b]`、`{key: value}` | 列表和映射用逗号分隔，标题、放置属性和联动行也一样 |
| `:` 和 `=` | 属性用 `:`。事件附加项和效果器参数用 `=`，前者以空格分隔，后者以逗号分隔 |
| `-`、`->` | 短横线开始一个乐器、输出或插入效果器条目，箭头引出联动目标 |
| `"…"`、`//` | 带空格的名称用双引号括起。引号外的双斜杠开始行尾注释 |

`effects:` 等键在下方开启列表。子块也能带标题，如 `tune: | scale: inherit`，下方缩进写修音决定。`mute`、`hold`、`x2` 等标志各自占一个列表项。乐段属性写在顶层 `@clip` 定义中，放置属性写在轨道的 `clip:` 行上，紧跟放置范围。每个定时事件都要以显式位置开头。

## 块与名称

| 块 | 所属内容 |
|---|---|
| `@ocp`、`@project` | 可选的首行版本号，以及工程标题、速度、拍号、调性、摇摆和导出设置 |
| `@section`、`@marker` | 可带 `label:` 的命名范围，或命名时间点 |
| `@preset`、`@kit` | 音源、设置和输出效果器，两者共用一套名称 |
| `@clip` | 乐段在顶层定义，名称在工程内唯一。乐器名称仅在所属乐段内有效 |
| `@track` | 有名称的时间线轨道，可带 `color:` 和 `mute`。每行 `clip:` 放置都引用顶层乐段定义 |
| `@group` | 工程内唯一的组名。`members:` 引用放置名称。`link:` 可选 `move`、`duplicate` 和 `range` |
| `@control_source`、`@control_link` | 命名的输出取样点，以及所声明的源或 MIDI 控制器的一个或多个目标 |
| `@bus`、`@master` | 返回通道和最终输出。效果器标签仅在所属链内有效 |

用唯一的 `name:` 命名乐段放置，便于分组或侧链引用。其余属性有 `offset:`、`loop:` 或次数、`fade_in:`、`fade_out:`、`fade_in_curve:`、`fade_out_curve:`、`crossfade:`、`trim:`、`stereo_offset:`、`take_group:`、`take:` 和 `mute`。`check` 接受这些摆放语法。播放支持取决于[乐段类型](../arrangement.md)。

## 地址 {#addresses}

从左向右读。句点选择下一级对象或参数。下表展示地址语法。播放支持[部分目标](../automation.md)。

| 示例 | 目标 |
|---|---|
| `preset(p).filter.cutoff` | 共享音色参数 |
| `preset(p).out(main).fx1.mix` | 预设主输出的第一个插入效果器 |
| `clip(c).keys.filter.cutoff` | 单个乐器的参数 |
| `clip(c).keys.mix.vol`、`clip(c).keys.mix.pan`、`clip(c).keys.mix.to(room)` | 主输出电平、声像和路由电平 |
| `clip(c).kit.out(kick).mix.vol` | 所选输出。也可用 `pan` 或 `to(room)` |
| `clip(c).kit.out(out2).fx(duck).ratio` | 所选端口上带标签的插入效果器 |
| `clip(voice).mix.to(room)` | 采样路由。用 `vol` 或 `pan` 控制采样输出 |
| `bus(room).vol`、`bus(room).pan`、`bus(room).to(hall)` | 返回电平、声像和路由电平 |
| `bus(room).fx1.mix` | 总线插入效果器 |
| `master.vol`、`master.fx(limit).ceiling` | 主输出电平和带标签的插入效果器 |

用 `main`、`outN` 或唯一名称选择端口，名称可加引号，如 `out("Snare Top")`。条目中写 `- kit.out2`。用 `fx1` 按从 1 开始的位置选择，或用 `fx(duck)` 在重排后仍按标签选择。乐器名后的 `mix`、`out(…)`、`fxN` 和 `fx(…)` 为保留段。外部插件参数写作 `"Cutoff"#41`，显示名称改变时仍按数字编号绑定。

在 `routes:` 中，`room` 是 `bus(room)` 的简写。辅助输入写 `room.fx(duck).sidechain1`，输出插入效果器的辅助输入写 `clip(c).keys.out(main).fx(duck).sidechain1`。控制取样点写到端口为止，如 `from: clip(c).kit.out(kick)`。

## 迁移 {#migration}

请先复制文件。先转换音源和事件的归属，再放置乐段、重新连接路由。格式化需要有效输入，无法自动升级旧版工程文件。

| 旧写法 | 新写法 |
|---|---|
| 轨道内的 `@clip`、乐段的 `step:`、缺少位置的事件 | 将乐段定义移到顶层，用 `clip:` 引用，并明确写出每个事件的原有起点 |
| `@pattern`、`@phrase`、`events:`、`hits:` | `@clip` 下写 `- keys \| preset: p`，再缩进写事件。两个关键字别名只接受乐段主体 |
| 轨道或乐段上的 `instrument:`、`preset:`、`engine:`、`engine_params:` | 用 `source:`、`plugin:` 或 `program:` 和 `params:` 定义 `@preset p`，在乐器条目中引用 |
| 轨道上的 `channel:`、`ch:`、`transpose:` | 在乐器上写 `ch: 1` 和 `transpose: -12st`。这里也接受 `channel:` |
| 轨道上的 `mix:`、`vol:`、`volume:`、`pan:`、`effects:` | 输出上写 `vol:` 和 `pan:`，预设或总线上写 `effects:` |
| `port:`、`pair:`、`output:`、`send(…)`、`route:`、轨道上的 `routes:` | 用 `- keys.out2 \| routes: [master, room: 25%]` 选择声明的端口。检测信号送到 `room.fx1.sidechain1` |
| `extends:`、`patch:` | 将继承设置复制到独立预设中。外部起点用 `create_from: native("Soft")` 或 `create_from: file("soft.vstpreset")` |
| `playlist_rows:`、`playlist_lane:`、放置的 `id:` | 建立 `@track` 行，把放置移到对应行，用唯一的 `name:` 标识 |
| 段落的 `repeat:` 或 `flags:` | 用 `x2` 循环或复制放置。逐事件写 `articulation=` |
| `muted:`、`solo:`、`solo_mode:` | 在轨道、放置或总线上写独立标志 `mute`。独奏仅在试听时使用 |
| `@audio_clip`、音频的 `file:` 和 `track:` | 用 `@clip voice \| sample: "voice.wav"` 定义，再放到时间线轨道上 |
| 定义中的 `offset:`、`loop:`、`trim:`、`fade_in:`、`fade_out:`、淡入淡出曲线、`crossfade:`、`stereo_offset:`、`take_group:`、`take:` | 将这些字段移到放置范围后。裁剪媒体用 `source_range:`。微调用范围内的实际时间项替代 `placement_start:` 和 `placement_end:` |
| `@vocal_tune`、`@vocal_harmony` | 使用采样子块 `tune:` 和 `harmony:`。和声音量写 `vol:` |
| `@automation`、`@gain_automation`、`gain_automation:`、轨道或总线上的 `automation:` | 放置 `@clip fade \| automation: bus(room).vol` 并写局部时间点。用乐段乐器地址替换 `track(…)` 目标 |
| `performance:`、`@grace`、`vibrato=` 和踏板行 | 直接写音符与控制器变化。倚音用短音符，踏板用 `cc64`。原始事件流和颤音修饰符没有直接对应写法 |
| `1:2:3`、`1:2.5`、鼓击 `kick 2:2` | 在 4/4 中分别写 `1:2+3*16th`、`1:2+8th` 和 `@1.5 kick`。其他拍号需重新计算。原细分单位为记谱拍的四分之一 |
| `96bpm`、`-3db`、不带单位的 `bend 1` | 写成 `96`、`-3dB` 和 `bend 1st`。即便为零也要写音高单位 |
| `grid_offset_beats`、`timing_offset_beats`、`midi_note` | 在事件位置加精确偏移。MIDI 音符在鼓组打击垫上定义 |
| 逗号分隔的音符、`ornament=`、`glissando=`、渐强渐弱、`text=` | 使用方括号音组或分别指定时间。展开装饰音。用力度或自动化表示渐强。用注释保留说明 |
| `sidechain=`、`route: control`、`lane(…)` 和 `macro(…)` 链接源 | 发送到插入输入，用 `@control_source` 取输出信号或选择 `cc(…)`。共享轨道改为各目标独立乐段 |
| `mpe:`、`solo_safe:`、`pdc:`、`latency:`、`smart_disable:`、`display_name:`、`pan_law:` | 优先使用设备或会话控件。直接为轨道命名。轨道没有对应的混音覆盖属性 |
| `placement_start_quantization:`、`gain_envelope_interpolation:`、`stretch_to:`、`fit_crop:`、采样 `mode:` | 使用放置端点、源时间增益点和 `stretch:` 比例。必须保留特定算法或插值时请先渲染音源 |
| 打击垫 `tune:`、`cents:`、`pan:`、`release:`、`reverse:`、`voice:` 及层 `gain:` | 设置[鼓组参数](../drum-kit.md)，例如 `params: {pad.kick.tune: -12}`。只有一层时，将该层与打击垫的 dB 增益相加 |

### OCPC 快照中的 SoundFont 演奏 {#soundfont-performance-in-score-snapshots}

要渲染 `.ocpc` 快照中已有的有序 `performance:` 事件流，请在轨道上引用明确声明 `source: soundfont` 的预设。在预设中用 `file:` 指定音色库，或为 `ocp render` 传入 `--soundfont`。同一时刻的音色切换与音符指令按事件流中的原始顺序执行。MIDI 通道 10（快照中为 `ch9`）选择打击乐音色库 128。

未设置循环的采样可在 `note_on` 后自然播放至结束，无需单独发送 `note_off`。`cc 123 0` 让该通道的发声进入释放阶段。音符关闭后的释放由 SoundFont 分区包络决定，与指令中的释放力度无关。

离线渲染会拒绝包含释放阶段在内需要超过十分钟的 SoundFont 声源轨道。
