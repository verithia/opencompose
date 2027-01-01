# `builtin.sampler`（SFZ 子集） {#builtinsampler-sfz-subset}

`builtin.sampler` 是引擎内置的基于文件的采样器。工程预设可以直接使用它，`builtin.open_synth` 中导入的采样振荡器层和多重采样振荡器层也通过它发声。

## 支持的输入 {#supported-input}

- WAV（8、16、24、32 位 PCM，以及 32 位浮点）。
- FLAC。
- 使用交错、非分块 PCM 的 AIFF 和 AIFF-C。AIFF-C 也可使用浮点 PCM。音频块大小或偏移量字段非零的文件暂不支持。
- 解码器按 `.wav`、`.wave`、`.flac`、`.aif`、`.aiff` 和 `.aifc` 扩展名选择。其他扩展名的文件会通过文件头识别 FLAC 和 AIFF，其余文件按 WAV 读取。
- 超过两个声道的文件只保留前两个声道。
- 单个解码后的采样最多 64 Mi 个采样值，SFZ 文件最大 4 MiB。
- 采样的采样率可以与工程不同。播放时用线性插值重采样，所用的比率综合了音符、区域的调音以及文件采样率与输出采样率之比。
- 所有文件都在构建采样器时解码。`Sampler::next_stereo` 既不分配内存，也不解码。

## 支持的 SFZ 子集 {#supported-sfz-subset}

头部：

- `<control>`：只支持 `default_path`，即其后各采样路径的文件夹前缀；
- `<global>` 和 `<group>`：其后各区域继承的默认值，group 的值优先于 global；
- `<region>`：一个采样区域。

| 操作码 | 含义 |
|---|---|
| `sample` | 采样路径，相对于 SFZ 所在文件夹或某个搜索根目录。带空格的路径不必加引号。 |
| `key`、`lokey`、`hikey` | 键位区域，可写 MIDI 编号或音名（`C4` 为 60）。没有 `pitch_keycenter` 时，`key` 同时设定根音。 |
| `lovel`、`hivel` | 力度区域。 |
| `pitch_keycenter` | 根音。既没有它也没有 `key` 时，根音为 60。 |
| `tune` | 调音，单位为音分。 |
| `volume` | 增益，单位为 dB，最大线性增益为 256。 |
| `pan` | −100 到 100。 |
| `amp_veltrack` | 力度对音量的影响程度，0 到 100%，默认 100。 |
| `offset` | 开始播放的帧。 |
| `end` | SFZ 区域播放的最后一帧，使用非负帧编号。 |
| `loop_start`、`loop_end` | SFZ 循环包含这两个端点对应的帧。不写时循环整个采样。 |
| `loop_mode` | `no_loop`（默认）、`one_shot`、`loop_continuous`、`loop_sustain` 或 `loop_pingpong`（也接受 `pingpong`）。 |
| `seq_position`、`seq_length` | 轮换位置和循环长度；整个采样器所有区域共用一个序列。 |
| `group`、`off_by` | 止音组。 |
| `ampeg_attack`、`ampeg_decay`、`ampeg_release` | 振幅包络时间，单位为秒。释放默认 0.05 秒。 |
| `ampeg_sustain` | 延音电平，取值为 0 到 100%。`50` 表示一半电平，`100` 表示完整电平。原生音色补丁以 0 到 1 的比例保存此电平。 |
| `ampeg_release_shape` | 释放曲线的弯曲程度，−20 到 20；默认 0，即直线淡出。 |

解析器会把所有不支持的头部和操作码，以及所有无法使用的区域（没有 `sample`、找不到文件、区域上下颠倒）收集到 `SamplerPatch::diagnostics` 中，并在构建采样器时记入日志。无效的数值会使 SFZ 加载失败，错误中会列出行号和操作码。采样器在解码采样之前验证增益、调音和包络设置。用于静音触发的 SFZ 值 `end=-1` 不受支持，也会触发此诊断。

## 力度、调音与弯音 {#velocity-tuning-and-pitch-bend}

在工程预设中，力度按 `1 − (1 − velocity / 127) × amp_veltrack / 100` 决定音量。导入的振荡器层沿用其来源格式的力度规律。

`pitch_keycenter` 设定区域的根音，`tune` 以音分为单位偏移它。音符、调音和文件采样率合成为一个播放比率，所以以其他采样率录制的采样仍会以写定的音高播放。

弯音范围为 ±2 个半音，作用于整个通道：一次弯音会移动该通道上所有按住的声部，包括叠加的区域。单个音符的微调请写在 `tune` 中，不要在同一通道上再加一次弯音。

采样器响应延音踏板（CC 64）、全部声音关闭（CC 120）、重置所有控制器（CC 121）和全部音符关闭（CC 123）。全部音符关闭会松开当前按住的琴键，并遵循延音踏板状态。重置所有控制器会松开虚拟踏板并将弯音轮归中。用全部声音关闭可立即停止所有声部。

## 循环、释放与轮换 {#loops-release-and-round-robin}

- `no_loop` 播放到 `end`，收到音符关闭时进入释放。
- `one_shot` 忽略音符关闭，播放到 `end` 或采样末尾。
- `loop_continuous` 在循环点之间循环，直到释放结束。
- `loop_sustain` 在琴键或延音踏板保持音符时循环。音符进入释放阶段后，采样从当前位置继续往后播放。
- `loop_pingpong` 先正向播放到循环终点，再反向播放到循环起点，然后再正向播放。它和 `loop_continuous` 一样，音符关闭后仍继续循环，直到释放结束。

循环可以包含采样的最后一帧。省略 `loop_end` 时，循环范围延伸到区域末尾。回绕接缝处的分数帧在循环的最后一帧和第一帧之间插值。往返循环在包含的两个端点处反射，即使单次播放步进跨过循环多次也是如此。

除 `one_shot` 外，所有模式都在音符关闭或松开延音踏板时开始释放（`ampeg_release`）。

`ampeg_release_shape` 弯曲释放曲线。为 0 时淡出是一条直线；负值开始时下降更快，正值更慢。释放过程中电平遵循 `1 - expm1(shape × progress) / expm1(shape)`，在 0 处退化为直线。它可以写在区域、组或全局头部中。

轮换使用整个采样器共用的一个计数器，每次音符开启都会让它前进一步。在与某个音符匹配的区域中，循环长度取最大的 `seq_position` 或 `seq_length`。`seq_position` 等于计数器在该循环中所处位置的区域会发声，所有没有 `seq_position` 的匹配区域也一起发声。

## 止音与复音 {#choke-and-polyphony}

带有 `group = N` 的区域会停止此前启动的声部中带有 `off_by = N` 的区域。把 `off_by` 设置在需要被该组停止的区域上。声部会立即停止，可能产生咔嗒声。同一次音符开启触发的各层会一起播放。

采样器有 64 个声部。全部占满时，新音符会替换最早的声部。

播放回退时（例如定位），采样器会重置：所有声部停止，轮换计数器、弯音和延音恢复为初始值。已解码的采样仍保留在内存中。

## 工程参数 {#project-parameters}

```ocp
@preset pad
  source: builtin
  plugin: "builtin.sampler"
  params: { sampler.sfz_file: "pad.sfz", sampler.root: "samples", sampler.gain: 1.0 }
```

预设用以下三个参数之一指定来源。同时设置了多个时，按列表顺序以第一个为准：

| 参数 | 来源 | 采样搜索文件夹 |
|---|---|---|
| `sampler.sfz_text` | 内联的 SFZ 文本，保存在已存的音色补丁中。 | 工程文件夹，然后是 `sampler.root`。 |
| `sampler.sfz_file` | 一个 SFZ 文件。 | SFZ 文件所在的文件夹，然后是 `sampler.root`。 |
| `sampler.sample_file` | 覆盖整个键盘的单个采样。 | 无，直接使用该路径。 |

使用 `sampler.sample_file` 时，以下参数也会生效：`sampler.root_note`（默认 60）、`sampler.loop_start`、`sampler.loop_end` 和 `sampler.loop_mode`。工程参数和原生音色补丁使用半开帧范围。`loop_end` 是循环范围之外的第一帧，`end` 是区域之外的第一帧。无论哪种来源，`sampler.gain`（线性，0 到 256，默认 1.0）和 `sampler.pan`（−1 到 1）都作用于整个音色补丁。

相对路径形式的 `sampler.sample_file`、`sampler.sfz_file` 或 `sampler.root` 都相对于工程文件夹解析。这条规则及其拒绝情况见 [.ocp 文件](manual/dsl.md)中的“预设”部分。不存在的 `sampler.sample_file` 会报错；启用中的 SFZ 内缺失的 `sample=` 文件会在 `ocp validate`、`ocp render`（除非传入 `--allow-partial`）和 GUI 导出预检中报错，报告预设名、SFZ 路径、行号和缺失采样。部分导出时，缺失区域仍占用原定的轮询位置，该位置保持静音。无法解码、没有音频帧或实际是目录的采样文件会导致播放验证和渲染失败，即使传入 `--allow-partial` 也是如此。轮询采样（`seq_length` / `seq_position`）在触发声部前会遍历全部匹配的键位与力度区域，不受声部池上限截断。采样器把最长的释放时间报告为尾音长度，最多 30 秒。

`ocp validate` 和桌面版的兼容性检查会用 `sampler.unmapped_note` 警告提示启用的 SFZ 乐器中没有对应区域的琴键或力度。报告使用摆放产生的实际音高和力度，并给出乐段、乐器和预设。摘要会合并相同的事件，标明首次出现的源音符，并指出某个乐器的所有已检查音符是否均未映射。这些警告不影响工程有效性。映射中有意留下的空位可以保持静音。

`sampler.partial_sequence` 是信息提示，标明该琴键与力度在部分轮询位置可能静音。如果已有匹配区域能在每个位置发声，该音符就已覆盖。覆盖检查只读取映射和采样引用，无需解码 SFZ 采样。命令行播放验证还会准备启用的采样库，以发现解码错误。仅检查源文件的 `ocp check` 不准备采样。同一宿主内的多次检查会在容量限制内复用已编译的映射和琴键、力度匹配结果。每次检查都会重新解析文件引用，核对触发规则，并按当前工程重新定位事件，确保编辑或静音后结果及时更新。

导入的预设把它的 SFZ 文本保存在 `SamplerPatch::sfz` 中，所以没有原始预设文件也能重建映射后的音色补丁。它的采样路径相对于导入预设的内容文件夹及其多重采样文件夹解析。

## 把带标记的 WAVE 文件作为切片播放 {#play-a-marked-wave-file-as-slices}

在 WAVE 文件旁生成一个可编辑的 SFZ，然后把它用作预设的 `sampler.sfz_file`。

```sh
ocp sample slices media/loop.wav --first-key 60 > media/loop.sfz
```

命令按帧顺序为每个提示点分配一个琴键。每个切片播放到下一个提示点之前的一帧，或播放到文件的最后一帧。用 `--gated` 让切片在音符关闭时释放，用 `--json` 查看琴键与帧的映射。编辑 SFZ 中每个 `offset` 和 `end` 即可微调切点，无需修改音频。

## 已知的导入缺口 {#known-import-gaps}

- OpenSynth 支持[颗粒与频谱振荡器](../osc-granular-spectral.html)（英文）和[采样层齐奏](../synth-levels.html)（英文）。导入预设需要能访问采样文件：只含嵌入音频、没有文件路径的振荡器不受支持。
- 采样层遵循所属声部的滤波器路由和振幅包络，然后送入合成器效果器架。
- SFZ 滤波器、`pitch_keytrack`、键位切换、释放采样、`<master>` 和 `<effect>` 头部、超出单个共享计数器的轮换，以及力度层之间的交叉淡化都没有实现。
- 除 `ampeg_release_shape` 外，`ampeg_*` 包络的各段是线性的，不是 SFZ 的曲线形状。
