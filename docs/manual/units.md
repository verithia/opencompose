# Units and positions

Write the number and its unit together. Case matters: use `250ms` and `-3dB`.
The meaning of a bare number depends on where it appears—see
[Bare numbers](#bare-numbers) below.

## Musical time

One quarter note is `1q` in every meter. There is no bar unit.

| Spelling | Quarter notes | Use |
|---|---|---|
| `w`, `h`, `q` | 4, 2, 1 | Whole, half, quarter |
| Ordinal N | 4/N | 1 through 128, including `1st`, `2nd` and `3rd` |
| `8th`, `16th`, `32nd`, `64th`, `128th` | 1/2, 1/4, 1/8, 1/16, 1/32 | Straight subdivisions |
| `6th`, `12th`, `24th`, `48th`, `96th` | 2/3, 1/3, 1/6, 1/12, 1/24 | Triplet grid |
| `5th`, `10th`, `20th` and `7th`, `14th`, `28th` | 4/N | Quintuplets and septuplets |
| `q.`, `q..` | 1.5, 1.75 | Dots also work on other musical units |
| `3*8th`, `2w`, `16/3q`, `w/3` | 1.5, 8, 16/3, 4/3 | Count, multiply or divide a unit |
| `q3:2` | 2/3 | Tuplet, event duration only |
| `q~8th` | 1.5 | Tie, event duration only |

You can type `th` for any ordinal. The formatter writes `2th`, `21th` and `32th` as `2nd`, `21st` and `32nd`. Count three eighths with `3*8th`. The fraction `3/8th` instead evaluates to `3/16q`.

## Other units

| Quantity | Write | Meaning |
|---|---|---|
| Elapsed time | `s`, `ms` | Seconds or milliseconds. No sample frames |
| Tempo | `96` | Quarter notes per minute. Omit the suffix |
| Meter | `4/4`, `7/8` | Power-of-two denominator up to 64 |
| Key | `D minor`, `F# major` | Tonic and mode |
| Swing | `50%` | Straight at 50% |
| Pitch | `C-1` through `G9`, `#` or `b`, `st`, `ct` | Use semitones for `transpose:` and `pitch:`, optionally with cents as in `-2st+15ct` |
| Level | `dB`, `-inf`, `%` | Silence at `-inf`. Linear amplitude at 100% equals 0dB |
| Loudness and true peak | `LUFS`, `dBTP` | Integrated loudness and true peak |
| Pan | `-1` to `1` | Left through center (0) to right |
| Frequency | `Hz`, `kHz` | Hertz and kilohertz |
| Ratio | `4:1` | Effect attributes only |
| Device parameter | `%` or native unit | Percentage of the parameter range. Use physical units only when the device supplies them |
| MIDI | `v=1` to `v=127`, `ppp` to `fff`, `cc0` to `cc127`, `ch: 1` to `ch: 16` | Controller and pressure values run from 0 to 127 or use a percentage of 127 |
| Repeat count | `xN` | Positive integer |

## Bare numbers

| Slot | Meaning |
|---|---|
| Position | Quarters, only when the number stands alone |
| Event duration | Fraction of a whole note. `1/4` is `q` and `3/8` is `q.`. For one whole note write `w` or `4q`. Integers fail |
| `length:`, `step:`, `offset:`, `loop:`, fades | Quarters. The formatter adds the unit |
| Tempo | Quarters per minute |
| Pan, `v=`, `ccN`, `ch` | Each control's own scale |
| Parameter | Built-in device's native unit or normalized 0–1 for a hosted parameter |

## Positions and ranges

Write `@` before a point. Omit it inside a range. In `[17:1-8th - 18:1]` the first minus subtracts an eighth note. The second separates the endpoints. Keep spaces on both sides of the separator and nowhere inside either expression. The end is exclusive and must follow the start.

| Form | Examples | Evaluation |
|---|---|---|
| Lone number | `@0`, `@1.5` | Quarters from the origin |
| Unit terms | `@5q+3*8th`, `@16/3q`, `@q.` | Sum signed terms. Multiplication and division bind first |
| Bar and beat | `@17:3+8th`, `@17:1-16th` | Both start at 1. In 6/8, beat 6 is valid and bar 2 starts at 3q |
| Elapsed time | `@2.5s`, `@1:1+250ms`, `@4q+20ms` | Convert the musical sum to time, then add the elapsed sum |

| Origin | Where | Allowed forms |
|---|---|---|
| Project start | Placements, sections, markers and clock or key changes | All four, using the project tempo and meter maps |
| Clip start | Notes, hits, controllers, automation | Quarters, units and elapsed time at the placement. Omit bar and beat |
| Original file start | Sample gain envelope and tune notes | Seconds or milliseconds only |

The parser rejects `@5+8th`, `@5q+1/8` and `@1/4`. Write `@5q+8th` or `@1/4q` as appropriate. Replace `@(5+1/3)q` with `@16/3q`. You cannot divide by a unit or zero, use a negative result, count past the last beat or specify a range by length. Use the [migration table](syntax.md#migration) for older beat notation.

Time expressions allow up to eight terms, with coefficients and denominators up
to 1,000,000. Keep hand-written musical decimals within four places and reduced
denominators within 128 to avoid warnings. Exact generated fractions such as
`@487/997q` retain finer timing, and elapsed decimals keep their precision.
