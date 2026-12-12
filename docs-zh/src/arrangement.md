# 编排

先写一遍的范围，再决定它占多长时间。在 4/4 拍下，下面的低音播放两遍，每遍四个四分音符。加花在第二遍的最后一拍开始。段落和标记只作定位，移动它们不会移动音乐。

```ocp
@project
  time_signature: 4/4
@preset bass | source: soundfont, program: 33
@section verse [1:1 - 3:1] | label: "Verse"
@marker "Fill" @2:4
@clip walk
  - bass | preset: bass
    D2 q mf
    A2 q mp
    C3 h mf
@track "Bass"
  clip: walk [1:1 - 2:1], name: opening, x2
  @clip fill [2:4 - 3:1], name: pickup
    - bass | preset: bass
      F2 8th f
      G2 8th f
@group intro | members: [opening, pickup], link: [move, duplicate]
```

## 单遍范围与总长度

| 放置后缀 | 单遍 4q 时的结果 |
|---|---|
| 省略 | 播放一遍，随终点编辑改变 |
| `x2` 或 `loop: x2` | 总长 8q，格式化写作 `loop: 8q` |
| `loop: 6q` | 完整一遍再加半遍 |
| `loop: 3s` | 三秒实际时间，可跨越速度变化 |

后缀只能选一种。修改单遍长度时，显式总长度保持不变。重新输入次数可重新计算。每遍都应用相同的 `offset:`。若内容提前结束，乐器不再触发新事件，自动化保持末值到该遍结束。

## 联动编辑

给要分组的每次放置命名。组内选择始终联动。默认联动移动和复制。加入 `range` 可联动边界编辑。分组不产生音频连接。要重复含多次放置的段落，请一起复制这些放置。要单独修改共享片段的某一次演奏，请为该次放置复制一份定义。

## 插件看到的时间 {#mapped-time-seen-by-plugins}

每次放置保留其工程时间。工程速度和拍号决定小节边界。走带循环只改变播放位置，不会修改放置长度或向文件添加播放次数。详见[标记与循环区域](manual/markers.md)。
