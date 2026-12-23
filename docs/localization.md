# Localization

Write a label that lets a musician predict what will change. Suppose the
clip `line` appears twice, as `first` and `reply`. **Rename this placement**
changes the name of one occurrence. **Rename clip** changes the shared
name and preserves existing placement names. A translation that calls
both objects a clip hides the choice.

Use this guide for the desktop interface, onboarding, accessible names,
messages and instructions in the manuals. The [documentation style
guide](style.md#terms) defines the English terms.

## Choose the wording

1. **Check the action.** Follow the control to the operation it invokes.
   Identify the object, the affected range and what survives the action.
   Check the default when nothing is selected. A key name alone can describe
   an older interface.
2. **Preserve the meaning.** Give the same concept a consistent name across
   the resource list, editor, timeline, history and manual. Give different
   meanings of an English word separate translations when needed.
3. **Make the result predictable.** Choose the shortest natural wording
   that preserves the action and its scope. A familiar production term can
   work well on a control. When the term is opaque in the target language,
   describe the operation and put the technical name in the tooltip.
4. **Read the choices together.** Check adjacent commands, their opposites,
   the progress message and the result. Keep the distinction visible before
   the user acts, including when a keyboard or screen reader opens the menu.

## Simplified Chinese terminology

Use the Chinese column for `zh-Hans` labels and the corresponding manual
entries. The distinctions between objects and actions apply in every
language. Choose each locale's idiom independently, including for
Traditional Chinese. When you settle a new term, record its meaning and
one example here so the next contributor can apply the same distinction.

### Project objects and scope

| Concept | 简体中文 | When to use it |
|---|---|---|
| Clip | 乐段 | Keep the noun for all three types, including a single hit. Use 乐器乐段, 采样乐段 or 自动化乐段 when the type matters. |
| Placement | 乐段实例 | One occurrence has its own position, name and mute state. An instance with `x2` still counts as one. Compact scope labels are 仅此处 and 全部 {n} 处. |
| Section / marker | 编曲段落 / 标记 | A section labels a range such as a chorus. A marker labels a point. Moving the label leaves the music in place. |
| Track | 轨道 | One timeline row can hold notes, samples and automation. |
| Instrument / instrument preset | 乐器 / 乐器预设 | An instrument in a clip references a 预设. Use 音色 for sound character. Distinguish reusing a definition from copying one from another project. |
| Pattern | 音型 | Use only for a distinct musical pattern. Check the operation behind the control before naming it. A command that creates a clip reads 新建乐段. |
| Output / bus / master | 输出 / 总线 / 主输出 | An instrument or sample output sends audio. A bus receives and processes it. Name the owner when adding a processor or changing a send. |
| Project / workspace | 工程 / 工作区 | A project is one document. A workspace groups projects and conversations. Use 文件 → 切换工作区… in setup instructions. |
| Preview / playback | 试听 / 播放 | Identify the source or placement you will hear. Distinguish pausing a preview from stopping project playback. |
| Project Playthrough | 工程走带 | Recording a start-to-end timeline preview video with a moving playhead and rendered audio saved as MP4. Use 录制工程走带 for the command and button. |
| Audio excerpt / clipping | 试听片段 / 削波 | A returned excerpt can span multiple tracks. In an export warning, clipping means the signal has reached its level limit. |
| Recall / undo / cancel | 撤回 / 撤销 / 取消 | Distinguish removing messages, undoing project edits and stopping a request. |

To check shared edits, [place a clip twice](arrangement.md) as `first`
and `reply`. The following example explains the distinction in the manual.

> 把乐段 `line` 放到轨道上两次，就有了两个实例 `first` 和 `reply`。
> 修改乐段中的一个音，两处都会变化。移动 `reply`，只有第二处会移动。
> 如果只想改第二处的音符，请先选择“创建独立副本…”。

Use **重命名此处实例…** for the local name and **重命名乐段…** for the
shared name. If the returned audition is short, say **本次试听只返回了所选范围的一部分。**
This tells the reader which audio they received without implying a change
to the clip length.

### Musical controls

| Control | 简体中文 | What the label conveys |
|---|---|---|
| Quantize in the piano roll | 对齐网格 | At full strength, note starts move to the nearest grid line. Use 对齐强度 for the amount. Keep other senses of quantization separate. |
| Humanize in the piano roll | 随机微调 | Small random variations affect start time and velocity in the clip editor. Describe timing alone for a timing-only option. |
| Legato in the piano roll | 连奏 | The edit adjusts note ends. A synth's legato switch controls how the instrument plays overlapping notes. |
| Polyphony / unison voices | 最大复音数 / 齐奏层数 | Playing one note with four layers still uses a single note event. Distinguish the two selectors even when both display numbers. |
| Choke group | 止音组 | A closed hi-hat can cut off an open hi-hat's tail. |
| Filter Drive | 饱和度 | Increasing the input to the filter's saturation stage changes the tone. Use the same term for the modulation destination. |
| Distortion Drive | 失真强度 | The amount of distortion has a separate role from output level and wet mix. |
| Overdrive / generic Drive | 过载失真 / 驱动量 | Use 过载失真 for the processor. Reserve 驱动量 for a parameter without a more specific role. |
| Effect / FX chain | 效果器 / 效果器链 | A compressor is one processor. Changing its order relative to the EQ edits the chain. |
| Audible result / sound effect | 效果 / 音效 | Use 效果 to describe what you hear after processing. Use 音效 for a sound asset such as a recorded impact. |

Pair short labels with tooltips that explain what changes.

| Button | Tooltip or accessible name |
|---|---|
| 对齐网格 | 将音符起点对齐到最近的网格线，保留音符长度。 |
| 随机微调 | 轻微随机调整音符的起始时间和力度，让演奏更自然。 |
| 连奏 | 调整音符长度，使其与下一个音符相接。 |
| + FX | 添加效果器 |

Use **添加到效果器链** when the target is a chain. For a single processor,
use **旁通效果器** or **移除效果器**. Check the whole label after replacing
an abbreviation. The space in **添加 FX** disappears in **添加效果器**.

## Write controls, feedback and instructions

- **Buttons and menus.** Lead with the action. Include the target when a
  nearby control could change another object. Use an ellipsis for a command
  that needs more input. Keep the same wording in the command palette.
- **Tooltips and accessible names.** Explain the gesture, affected selection
  and fallback. Give icon buttons a name that makes sense on its own.
  Keep destructive consequences visible without hovering.
- **Confirmations.** State what will be removed, what will remain and what
  undo or redo can restore. For example, if both actions remove the selected
  message and later messages, show that scope above **Keep project edits**
  and **Undo project edits**. If the actions appear separately, repeat the
  scope in each label.
- **Errors and status.** Say what happened and what the user can do next.
  Distinguish an edit applied in memory from a file saved on disk. Identify
  who refused a request. Preserve uncertainty when reporting an estimate.
- **Numbers and punctuation.** Use the locale's quotation marks, spacing,
  count forms and punctuation. Read the whole sentence after interpolation.
  Keep pitch units, time bases and channel counts accurate. One stereo audio
  frame contains one sample per channel. A sample file is a separate concept.
- **Manuals.** Copy the actual translated menu path and shortcut for the
  relevant platform and focus state. Preserve user-entered names, paths,
  vendor preset names, command flags and runnable project syntax exactly.

## Implement the text

The desktop frontend lives in `crates/oc-gui/frontend/`.

1. Look up the existing key in `src/stores/locales/` and trace every caller.
   Some feature dictionaries supply multiple languages in one row. Reuse a
   key when the meaning, grammatical role and substitutions match. Split the
   key when the same English label represents distinct operations.
2. The dictionary assembled in `src/stores/locales/en.ts` defines the key
   set. Supply each message in `en`, `zh-Hans`, `zh-Hant`, `ja` and `es`.
   English fallback can hide a missing or empty translation. Check each
   locale's own value.
3. Route visible strings, hints, placeholders, accessible names, empty
   states and errors through `i18n.t(...)` in a reactive context. Translate
   complete messages so each language can reorder the arguments. Preserve
   the names and multiplicity of placeholders such as `{name}` and `{n}`.
   Supply every value at the call site. Use a separate short key when a
   control has no name to supply.
4. Keep device parameter identities, units, ranges and choices in
   [the device schema](components/oc-device-schema.md). Change the label
   mapping at its owner and regenerate affected catalogs. Preserve stored
   IDs, parameter paths, DSL tokens and protocol values. Select messages
   from structured outcomes. Never branch on translated text.
5. Update references to a renamed command in onboarding, the relevant
   manual and its existing translation in the same change.

## Verify the change

- Run `npx vitest run src/__tests__/i18n.test.ts` from the frontend directory
  together with the affected component tests. Check actual rendered text
  with zero, one and multiple items, a long name and missing optional data.
  Dictionary coverage alone cannot detect a command that names the wrong
  object.
- Switch languages with the relevant view open. Check that an explicit
  language choice survives a system language change. Verify the same
  controls with keyboard focus, narrow panels, long translations, supported
  UI scales and themes. Keep the distinguishing words visible.
- Try the operation from the documented entry point. Compare the selected
  and unselected cases, including cancellation and failure when applicable.
  Check that the result matches the scope promised in the label.
- Run `scripts/check-docs.sh` from the repository root for manual changes.
  Follow the [contribution guide](contributing.md) for the remaining checks.
