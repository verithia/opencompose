# 装饰音

把装饰音写成有明确时值的音符。写颤音时，将一个四分音符分给主音和上方邻音。写下波音时，短暂触及下方邻音后回到主音。写延长音时，增加音符时值，并检查放置范围能覆盖新的终点。

```ocp
@project "Ornaments"
  tempo: 120
  key: C major
@preset piano | source: soundfont, program: 0
@clip line
  - keys | preset: piano
    @0 C4 16th mf
    @0.25 D4 16th mp
    @0.5 C4 16th mf
    @0.75 D4 16th mp
    @1 E4 16th mf
    @1.25 D4 16th mp
    @1.5 E4 8th mf
    @2 G4 h. mf
@track "Keys"
  clip: line [1:1 - 3:1]
```

## 琶奏和弦

给和弦成员分别指定起点。下例三个音都在 1q 结束。修改偏移量可调节琶奏速度。若要同时奏响三个音，写 `@0 [C4 E4 G4] q mf`。

```ocp
@clip roll
  - keys | preset: piano
    @0 C4 q mf
    @16th E4 8th. mf
    @8th G4 8th mf
```

用[音乐单位](manual/units.md)可在变速时保持节奏比例。若要保留固定的演奏时间差，可用 `@20ms` 等实际时间项。

## 选择邻音

在 C 大调，B4 的上方自然邻音是 C5，E4 的上方自然邻音是 F4。半音阶音型使用相邻半音。检查每次放置时生效的调性。显式音高不会随工程调性改变。

若要让颤音回到起始音高，请选用奇数个等长音符。三个 `12th` 填满 1q。若过快而起音不清晰，可减少音符数或保留主音。若要延长末音，只需改变它的时值，后续音符的起点保持不变。

```ocp
@clip turn
  - keys | preset: piano
    @0 B4 12th mf
    @12th C5 12th mp
    @2*12th B4 12th mf
    @1 A4 h mf
```
