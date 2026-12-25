# 内置设备

OpenCompose 内置 34 款混音器效果设备。音频引擎、桌面应用的设备选择器和 `ocp devices list` 共用同一份设备目录，因此在任意一处看到的设备都能在其他地方使用。

在桌面应用中，点击设备架上的 `+` 添加设备；在 `.ocp` 中，于 `effects:` 下添加一项：

```ocp
@bus drums
  effects:
    - compression: ratio=3:1, threshold=-12dB, attack=5ms, release=80ms
```

## 参数写法

参数值可以是纯数字，也可以带单位（`dB`、`%`、`Hz`、`ms`、`s`、`ct`）。写入设备未定义的参数名会触发渲染错误。

任意设备项加上 `bypass=true` 可将其旁通并保留现有参数值；参见 [.ocp 文件](dsl.md)中的“效果器”一节。

将发送端的 `routes:` 指向 `drums.fx1.sidechain1`，检测器即可接收外部键控信号，不会把它混入输出。详见[混音器路由](../mixer-routing.md)。

### 连接侧链与创建插件自动化

在乐段编辑器中，从发送端的输出添加路由并选择**连接侧链**，再选择总线、主输出或乐器输出上的目标效果器及其键控输入（乐器效果器可按输出名称或端口号查找）。如需同时听见声源，保留原来的普通发送即可。多条发送可汇入同一个检测器，每个插件效果器一次只能选一个键控端口。更换设备或修改音频配置后，请重新核对输入端口。

要为插件乐器或乐器主输出上的插件效果器创建自动化，可在乐段编辑器中选择目标参数；要为总线或主输出上的插件效果器创建自动化，请打开**混音器**，选择对应通道并展开效果器。在支持参数选取的 CLAP 或 VST3 界面中，也可以点击**选取参数**后直接调节插件旋钮，再点击**创建自动化乐段**（新自动化乐段会在循环选区或当前小节保持捕获值）。CLAP 和 VST3 按插件与参数 ID 绑定；VST2、Audio Unit 和 LV2 请从列表选择名称唯一的参数。乐器参数以及 CLAP/VST3 插入效果器参数采用 0–1 归一化范围，VST2、Audio Unit 和 LV2 插入效果器使用插件原单位。共享乐段的乐器自动化作用于全部放置，只想调整一处时请先创建独立副本。更换插件后原有曲线会暂时停用，换回原插件后恢复生效；撤销会同时移除本次创建的定义与放置。

### 小数与百分比

压缩器和多段压缩器的 `mix=0.4` 与 `mix=40%` 都表示 40% 湿声，自动化控制点也遵循同一规则。`0.4%` 换算成小数是 `0.004`。混响干湿比等取值为 0 到 100 的参数建议写成 `40%`。界面都显示为百分比。

OpenSynth 预设和乐器自动化有各自的单位约定。对于取值为小数的合成器参数，建议直接填写小数。

### 哪些参数可以自动化？

以下设置会改变信号的处理方式。请在设备上直接修改，混音器会重新准备处理路径并对齐其他声部。自动化乐段和控制链接均不能指向这些设置。

| 设备 | 仅限静态设置的参数 |
|---|---|
| 动态均衡器 | `oversample_fir` |
| 齿音消除器 | `band_processing` |
| 限幅器 | `true_peak` |
| 多段压缩器 | `phase_mode`、`band_count`、`slope` |
| 调音器 | `mode` |

预读时间仍可自动化。启用预读自动化后，混音器会为压缩器、限幅器或多段压缩器预留 20 毫秒，为齿音消除器预留 15 毫秒。调节预读时间会改变检测器在这段缓存中的读取位置，保持并行信号对齐。压缩器的 `max_lookahead` 有自动化时也会预留 20 毫秒。

部分设置会使 Breath Split、Resonance 或 Tuner 进入旁通。如果自动化或控制链接可能改变旁通状态，混音器会保持处理历史，并让干声经过相同的延迟。

## 选择设备

| 设备 | DSL 关键字 | 简介 | 适用场合 |
|---|---|---|---|
| Gain | `gain` | 固定线性增益（`factor`）。 | 仅需微调电平。 |
| Parametric EQ | `eq` | 三段均衡器：低频搁架、中频峰值、高频搁架。 | 用简洁布局快速塑形。 |
| Passive EQ | `passive_eq` | 低频与高频峰值/搁架相互耦合，附带倾斜和空气感搁架。 | 音乐性强的节目均衡。 |
| Dynamic EQ | `dynamic_eq` | 12 个频段加高低切，每段都可设为动态响应。 | 仅在某频段过响时自动衰减或提升。 |
| Compression | `compression` | 通用压缩器，带侧链输入和检测器滤波。 | 控制动态、粘合总线或跟随底鼓闪避。 |
| Multiband Compander | `multiband` | 2 到 4 个频段，每段独立压缩，可调分频点。 | 单段压缩容易导致某个频段抽吸或发闷时。 |
| De-esser | `de_esser` | 分频或全频齿音控制。 | 消除人声或镲片上刺耳的 `s`、`sh` 齿音。 |
| Leveler | `leveler` | 以控制速率平滑跟随响度调节增益，带门限。 | 平衡演奏电平的同时保留瞬态起伏。 |
| Opto Compressor | `opto` | 单旋钮光学压缩器。 | 为人声或贝斯提供平滑、随信号变化的压缩。 |
| FET Compressor | `fet` | 场效应管反馈压缩器，`bias` 决定压缩比。 | 让人声或贝斯在压缩的同时增加染色。 |
| Limiter | `limiter` | 带前瞻和真峰值检测的峰值限制器。 | 在主输出或总线上限制峰值。 |
| Gate | `gate` | 带阈值、保持与衰减范围的向下扩展器。 | 去除串音或收紧带底噪的音源。 |
| Saturator | `saturator` | 驱动与干湿混合。 | 增加厚度或谐波，同时保持电平基本不变。 |
| Iron | `iron` | 变压器风格的非对称饱和，带频带限制。 | 加厚低频并增加谐波密度。 |
| Distortion | `distortion` | 驱动、音色与输出电平。 | 需要明显的失真染色和棱角。 |
| Transfer Shaper | `transfer_shaper` | 可编辑电平映射曲线与干湿混合的波形整形器。 | 自定义波形整形或软削波曲线。 |
| Reverb | `reverb` | 带阻尼与滤波的算法混响。 | 用少量参数快速得到自然空间感。 |
| FDN Reverb | `reverb_fdn` | 精细混响，可调空间、衰减速率、明亮度、特性和距离。 | 需要精细塑造空间结构与尾音衰减时。 |
| Delay | `delay` | 左右时间独立的立体声延迟。 | 制造回声与节奏空间感。 |
| Chorus | `chorus` | 调制合唱叠音。 | 为铺底、吉他或人声增加宽度和动感。 |
| Flanger | `flanger` | 带反馈的短调制延迟。 | 制造扫频喷气感音色。 |
| Phaser | `phaser` | 调制全通陷波。 | 比镶边更柔和的相位律动。 |
| Frequency Shifter | `frequency_shift` | 线性频率偏移器（单位 Hz）。 | 制造金属失谐、频移效果或微妙立体声偏移。 |
| All-pass Phase Section | `allpass` | 一阶全通相位与群延迟处理级。 | 在不改变幅频响应的前提下调整相位。 |
| Vocoder | `vocoder` | 由输入或侧链包络驱动的立体声滤波器组。 | 用语音、打击乐或音源自身频谱塑造合成器音色。 |
| Stereo Width | `stereo_width` | 中/侧宽度调节，100% 时信号不变。 | 展宽立体声音源或收窄为单声道。 |
| Stereo Matrix | `stereo_matrix` | 四个带符号的声道增益，以及声道间最多 500 ms 偏移。 | 交叉混合、反相、交换左右声道或微调声道时间差。 |
| Doubler | `doubler` | 带聚焦高通的短失谐延迟声部。 | 加厚人声或吉他，同时保持低频单声道。 |
| Air Exciter | `exciter` | 从中高频内容合成空气感频段。 | 不依赖 EQ 搁架提升通透感。 |
| Ducked Send | `ducked_send` | 随干声自动闪避的混响返回。 | 让空间感在人声发声时自动退让。 |
| Resonance Suppressor | `resonance` | 削减窄带共振的频谱动态处理器。 | 消除随音符移动的啸叫、哨音或箱声。 |
| Tuner | `tuner` | 吸附到音阶的音高校正器（PSOLA 重合成）。 | 校正人声音高而不破坏共振峰。 |
| Breath Split | `breath_split` | 带周期性检测器的线性相位分频。 | 减弱或提升呼吸声，避免硬门限切断语气。 |
| Plosive | `plosive` | 低频爆破检测器驱动的动态低架滤波。 | 去除 `p`、`b`、`t`、`k` 喷麦声而不削薄元音。 |

`ocp devices list --json` 输出每个设备的完整参数列表。带有 `"static_only": true` 的参数只允许在效果器上直接设置，不能作为自动化或控制链接的目标。

把声码器放在载波所在的轨道或总线上。指定侧链即可用另一条轨道作为调制信号；没有侧链时，输入同时提供两路信号。可以选择 12 到 48 个频段，用 Attack 和 Release 控制包络跟随调制信号的紧密程度。Mix 混入干的载波信号，Output Gain 调整湿声电平。

Stereo Matrix 让每个输出都取自两个输入。两个直通增益默认为 100%，两个交叉增益默认为 0%。负增益会让该路贡献反相。负的 `offset` 延迟左声道，正的偏移延迟右声道。`delay_before_matrix=true` 会在混合之前延迟输入；默认延迟选定的输出。偏移取整到最近的采样帧，不会给另一个声道加延迟补偿。

## 动态

Compression 是通用压缩器，参数包括 `threshold`、`ratio`、`attack`、`release`、`knee`、`range`、`makeup`、`lookahead`、`max_lookahead`、`detector`、`detector_hpf`、`stereo_link`、`hold`、`auto_release`、`auto_makeup` 和 `mix`；`ratio` 写作 `3:1`。

默认的峰值检测（`detector=peak`）适合捕捉瞬态。均方根检测（`detector=rms`）更关注持续的能量，先对滤波后的左右声道分别以 10 毫秒时间常数跟踪均方值并开方，再进行立体声联动。两种检测方式切换时会用 10 毫秒平滑过渡。

六个可选的检测器频段（`sidechain_eq1_on` 到 `sidechain_eq6_q`）只过滤检测器读取的信号，不影响音频本身。例如将 `sidechain_eq1_type` 设为 `high_shelf`、频率 6 kHz、`sidechain_eq1_gain` 设为 12 dB，压缩器就能像齿音消除器一样工作；`low_cut` 频段则可以让低频不触发检测器。这些频段默认关闭。

Multiband 将信号分成 `band_count` 个频段（`two_bands`、`three_bands`、`four_bands`），分频点为 `crossover_1..3`，另有 `slope`（`6db` 到 `48db`）和 `phase_mode`（`minimum`、`dynamic`、`linear`）。

用自动化乐段可以调整已启用的分频点，频率单位为 Hz。两段用第一个分频点，三段用前两个，四段用全部三个。最小相位和动态相位会平滑跟随频率变化。线性相位每 512 帧读取一次目标频率，用一个周期准备滤波器，再用下一个周期完成过渡。48 kHz 下每个周期约 11 毫秒。如果一次短促的变化完全落在两次读取之间，可能听不到这次变化。移动分频点会保留正在通过滤波器的声音，设备延迟不变。

每个频段提供 `enabled`、`threshold`、`range`、`ratio`、`attack`、`release`、`knee`、`makeup`、`lookahead`、`solo` 和 `mute`。`mix` 控制整体干湿比。

要抬高弱音，将该频段的 `range` 设为正值，再设置下限阈值 `threshold_below` 和向上压缩比 `ratio_below`。例如，`band1_threshold_below=-40dB, band1_ratio_below=2, band1_range=6dB` 可将第一频段的提升量限制在 6 dB 以内。混合干湿信号时，两路经过相同的分频相位处理。干湿比为零时，输出仅做延迟对齐的原始信号。

- 静态 `lookahead` 设为零时，除分频器本身的延迟外不增加额外延迟。所有频段共用一条延迟线，各频段的 `lookahead` 仅改变各自检测器的读取位置。
- `solo` 通过静音其他频段来单独试听某一段；`mute` 始终优先于 `solo`。

频段检测器和外部键控详见[多段压扩器（英文）](../../multiband.html)。

De-esser 使用 `threshold`、`range`、`attack`、`release`、`high_frequency`、`low_frequency`、`band_processing`（`wide_band` 或 `split_band`）、`stereo_link` 和 `lookahead`，还支持以下模式：

- `threshold_mode`（`absolute` 或 `relative`）与 `relative_threshold`：相对模式将频段电平与缓慢变化的节目电平进行比较。
- `detector`（`sidechain` 或 `in_band`）：频段内模式将检测器置于分频之后。
- `sibilance_band`（`auto`、`5_khz` 到 `9_khz`）：固定频段会同时移动侧链拐点和分频点。
- `band_estimation`（`off` 或 `learn`）与 `band_override`（Hz）：`learn` 自动从录音中识别齿音频段。
- `segment_detection`（`off` 或 `on`）：开启后只在齿音段执行衰减。

各模式说明见[齿音消除模式（英文）](../../deesser-modes.html)。

Limiter 提供以下参数：

- `ceiling`：−12 到 0 dB。
- `release` 与 `release_mode`（`fast`、`auto`、`punch` 或 `sustain`）。
- `lookahead` 为 0 到 20 毫秒。真峰值模式最少需要 94 帧延迟（48 kHz 下约 1.96 毫秒）。需要零延迟时，请关闭真峰值模式并将预读固定为零。
- `true_peak`：默认开启。
- `oversampling`：`4x`、`8x` 或 `16x`（默认 `4x`）。
- `link`：0 到 100%。默认 100% 时由同一个检测器联动控制左右声道；0% 时各声道独立限制。

延迟补偿会自动对齐前瞻延迟，保证经限制器处理的主输出不错位。释放风格与实测说明见[母带限制器（英文）](../../limiter.html)。

Gate 是噪声门，参数包括 `threshold`、`attack`、`hold`、`release` 和 `range`。

Leveler 以控制速率平滑调节增益，参数包括 `target`（目标响度）、`speed`（dB/s）、`range`、`window`（响度积分时间）、`gate` 和 `gate_release`，在平衡响度的同时保留音源峰值因数。

Opto 是光学压缩器，`peak_reduction` 决定压缩力度，另有 `release` 和 `makeup`。参见[电平调节与光电压缩（英文）](../../vocal-comp.html)。

FET 的参数包括 `drive`、`attack`、`release`、`output` 和 `bias`（0 到 100%，决定压缩比位置），详见[FET 压缩器（英文）](../../vocal-fet.html)。

## 均衡器（EQ）

Parametric EQ（`eq`）采用固定三段布局：`low_freq`、`low_gain`、`mid_freq`、`mid_gain`、`q`、`high_freq` 和 `high_gain`。

Passive EQ（`passive_eq`）包含以下部分：

- 共用一个拐点的低频提升峰值与低频衰减搁架（`low_freq`、`low_boost`、`low_cut`）。
- 高频峰值（`high_freq`、`high_boost`、`high_q`）。
- 高频搁架衰减（`high_cut_freq`、`high_cut`）。
- 以 1 kHz 为中心的 `tilt`。
- `air` 空气感搁架（`air_freq`、`air`）。

Dynamic EQ（`dynamic_eq`）提供 12 个相同的频段槽位以及独立高低切：

- 每个频段包含 `enabled`、`solo`、`channel`（`stereo`、`mid`、`side`、`left`、`right`）、`type`（`bell`、`low_shelf`、`high_shelf`、`low_cut`、`high_cut`、`notch`、`band_pass`）、`freq`、`q` 和 `gain`，还可设置 `dynamic`、`threshold`、`range`、`attack`、`release` 和 `sidechain`。
- 峰值、陷波和带通频段支持用八度指定带宽，例如 `band1_width=1.25oct` 或 `band1_width=1.25`（默认 0 表示使用 Q）。带宽大于 0 且不超过 8 个八度时，设备会根据实际处理采样率（含过采样）换算 Q 并限制在 0.1 到 20 之间；指定正带宽时应省略同一频段的 Q。
- 一条侧链同时供给所有开启 `sidechain` 开关的频段；频段的 `channel` 决定所处理的信号分量。
- 高低切参数为 `low_cut_enabled`、`low_cut_freq`、`low_cut_q` 及对应的 `high_cut_*`。
- `auto_gain` 用于自动增益补偿。

在桌面应用中，Dynamic EQ 以完整曲线编辑器形式打开（见[主窗口](gui.md)）；点击**添加频段**可启用新槽位。

要使用静态频段，请用该频段的 `enabled` 开关启用它，然后分别设置频率和增益。各频段的动态处理默认关闭。

## 饱和

Saturator 提供 `drive` 和 `mix` 两个参数；Iron 加入了变压器饱和级，参数包括 `drive`、`bias`、`ceiling`、`low_freq`、`high_freq` 和 `output`；Distortion 提供 `drive`、`tone`、`output` 和 `mix`。

## 混响、延迟与调制

Reverb 提供 `decay`、`predelay`、`damping`、`mix`、`modulation`、`early_late`、`stereo_width`、`low_cut` 和 `high_cut`；`predelay` 范围 0–300 ms，可让湿声最多延后 0.3 秒进入。
使用 `damping`、`modulation` 和 `early_late` 调整混响特性。

用 `decay=2s` 指定衰减时间，自动化控制点也可以写时间单位。静态设置中的纯数值（如 `decay=0.7`）控制反馈量。

FDN Reverb（`reverb_fdn`）包含六个衰减频段和六段输出均衡器：

- `space` 控制空间大小，`decay` 以毫秒回读（200 ms 到 10 s）。
- `brightness`（0–100%）倾斜六个衰减频段：0% 高频偏暗，50% 为参考响应，100% 尾音平直通透。
- `character` 控制调制深度，`distance` 控制早期反射比例。
- `damping`（100 − `brightness`）、`modulation`（等同 `character`）和 `early_late`（100 − `distance`）为兼容别名，每对只需设置其一；实际存储字段为 `space`、`brightness`、`character` 和 `distance`。
- 其余参数包括 `decay_rate`、`predelay`、`stereo_width`、`mix`，六个 `decay_band1…6` 微调（dB，默认 0）及其频率/Q/形态，以及六段后置均衡器 `post_eq1…6`。

设计说明见[FDN 混响（英文）](../../reverb-fdn.html)。

Delay 提供 `time_l`、`time_r`、`feedback` 和 `mix`。Chorus、Flanger 和 Phaser 均支持 `rate`、`depth` 和 `mix`，其中 Flanger 和 Phaser 另有 `feedback`。

Phaser 会在应用扫频和级间频率偏移后，逐级限制频率。采样率较低时，各级最高频率为采样率的 45%，以保持反馈稳定。

Flanger 最多可叠加 8 个调制声部：`delay` 设定扫频下限，`spread` 分散各声部的延迟、深度和速率，`stereo_cross` 将部分湿声交叉送到另一声道（负值反相），`dry_gain` 和 `wet_gain` 在 `mix` 之后对干湿两路进行带符号微调。

Stereo Width 的 `amount` 为 0–200%：100% 保持原样，0% 为单声道，200% 将侧信号加倍。`eq` 和 `passive_eq` 的曲线视图及 `dynamic_eq` 的频谱分析仪见[参数 EQ 与曲线编辑器（英文）](../../eq-editor.html)。

## 人声

Doubler 提供 `voices`、`delay`、`rate`、`depth`、`detune`（音分）、`focus`（让低频保持单声道的高通）和 `mix`。

Air Exciter 只输出新生成的高频信号。要保留干声，可以把信号另送一路到并行总线，调节回送电平来混合。`low_freq` 的范围是 9–12 kHz，`high_freq` 是 14–20 kHz，均包含端点。`amount` 和 `character` 的范围是 0%–100%，`drive` 是 0–24 dB，`output` 是 −12 至 +12 dB。`amount` 或 `drive` 设为零时，回送静音。

Ducked Send 提供 `predelay`、`depth`、`attack`、`release`、`threshold` 和 `width`，将干声路由到检测器输入即可触发闪避。

Resonance Suppressor 提供 `threshold`（突出度，dB）、`depth`（最大衰减）、`selectivity`（12–52 个频段）、`attack`、`release`、`mix` 和 `enabled`；启用时上报 48 ms 延迟，旁通时为 0。算法细节见[共振抑制器（英文）](../../resonance.html)。

Tuner（`tuner`）是吸附到音阶的音高校正器：

- `amount`：0–100%（0 为无损旁通）。
- `retune`：10–300 ms 修正速度。
- `key` 与 `scale`：在 12 种音阶（从 Chromatic 到 Blues）中选择目标音。
- `mode`：在检测音域与延迟之间取舍。`full_range`（Full Range）最低检测到 80 Hz，延迟 40 ms；`low_latency`（Low Latency）从 120 Hz 起检测，延迟 20 ms。
- `enabled`：设备开关。

修音过程保留人声共振峰，并避免在持续音期间产生多余跳变。检测原理与实测数据见[音高校正器（英文）](../../tuner.html)。

Plosive（`plosive`）专门检测 `p`、`b`、`t`、`k` 等低频爆破音，并通过动态低频搁架将其衰减而不削薄元音，延迟为 0：

- `amount`：0–100%（0 为旁通）。
- `threshold`：2–24 dB 能量抬升阈值（默认 6）。
- `frequency`：低架拐点频率，80–150 Hz（默认 120）。
- `release`：10–300 ms（默认 40）。
- `monitor`：监听检测到的爆破频段。

详见[爆破音控制（英文）](../../plosive.html)。

Breath Split（`breath_split`）将呼吸声与人声分离，参数包括 `breath_level`、`voice_level`、`threshold`、`smoothing`、`monitor` 和 `split_frequency`（1.5–6 kHz，默认 2 kHz）；默认设置下为零延迟旁通。详见[呼吸声分离器（英文）](../../breath-split.html)。

推荐的人声处理顺序为：Tuner → Leveler → 清理 EQ → Plosive → Breath Split → Opto → De-esser → Passive EQ → Iron → Resonance Suppressor → Doubler → Air Exciter → 空间效果。详见[人声处理链（英文）](../../vocal-chain.html)。

## 设备架

效果器按设备架中从上到下的顺序串联处理，新添加的设备默认排在链尾。右键点击效果槽可选择**上移**或**下移**调整顺序，点击槽位上的 `×` 或右键菜单中的**移除效果器**可将其移除。在**混音器**中选中**主输出**或任意总线时，右侧检查器内直接嵌入完整的设备架。
