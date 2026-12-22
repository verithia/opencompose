# Audio clips

Use a sample clip to place a recording, an effect or a stem. Keep the media file beside the project or in a subfolder. Put the path on the definition and the timeline range on the placement.

```ocp
@project "Radio edit"
  tempo: 120

@clip intro | sample: "media/intro.flac", vol: -3dB
  gain: -2dB

@track "Tape"
  clip: intro [1:1 - 3:1], offset: 250ms, fade_in: 5ms, fade_out: 120ms
  clip: intro [3:1 - 5:1], trim: -4dB
  @clip alt [3:1 - 5:1], take_group: "verse", take: 2, mute | sample: "media/take2.wav"
```

Here, both uses share the same gain. Only the first skips the first quarter-second and fades at the edges. Only the second has a quieter trim. The alternate take stays silent until you unmute it.

## Edit a sample in the timeline

Double-click the sample in the timeline (or open its definition from Resources) to edit **Output** and **Sample playback** side by side in the clip editor. When several placements share a clip, the default edit affects all of them; choose **This occurrence** to isolate a single hit.

- **Output** controls `vol:` (output level) and `routes:` independently of source processing. Select an existing destination to replace that route, use **Add send** (`Shift+B`) for a parallel send or **Create bus** to route to a new bus, adjust each send's level dial, or remove every route to disconnect the clip (`routes: []`).
- **Sample playback** controls source gain (`gain:`), polarity, reverse, speed, stretch, pitch and formants, then commits with **Apply** (or discards pending edits with **Cancel**). One undo restores the previous settings and any shared link.

Each playback dial displays its current value directly below the face; turn it with the wheel or arrow keys, or drag vertically. Double-click a dial or press F2 to type an exact value. **Enter** stages it and **Escape** leaves the field without changing anything. A typed value only has to be one the file accepts, so a stretch of 8 stays 8 even though the dial ends at 4. Clear the **Source tempo** field and press **Enter** to remove a source tempo. The options are switches.

For a drum loop, enter the recording's **Source tempo** before turning on **Follow project tempo**. For a faster vocal, raise **Speed** and leave **Keep Pitch** enabled. **Stretch** scales duration, so setting both speed and stretch to 2 leaves the duration unchanged. Use the source editor for the crop, gain points and warp markers.

With **Keep Pitch** on, raising pitch by an octave doubles the stretch the engine needs. For example, at normal speed, a stretch of 3 and a pitch shift of +12 semitones require a ratio of 6. The maximum is 4. Lower the stretch or the pitch, then apply again. The editor checks the playback rate and export checks the chosen output rate.

## Three time origins

| To change | Write | Time origin |
|---|---|---|
| When a sound starts | `[1:1+20ms - 3:1+20ms]` | Project start |
| Which part of the file belongs to the definition | `source_range: [1s - 6s]` | Original media, before transforms |
| Where each pass starts reading | `offset: 250ms` | Clip playback after transforms |

Move both range endpoints equally to delay a complete attack. Use an offset to skip material at the front. To repeat, set the range for one pass and use a count or a total `loop:` length. See [Arrangement](arrangement.md).

## Source processing

```ocp
@clip voice | sample: "media/take.wav", routes: [master]
  source_range: [1s - 6s]
  gain: -2dB
  gain_envelope:
    @0s -3dB
    @1.5s 0dB
    @4s -1dB
  pitch: -2st
  preserve_formants: true
```

Gain points are relative to `gain:`. Their positions stay in the original file even when the played region changes. Interpolate between points and hold the nearest value outside them. The point at zero still shapes the start of the crop. [Tune notes](vocal-tune.md) use the same original-file clock.

Use `stretch:` for a duration ratio, `pitch:` for a pitch shift and `invert: true` for polarity inversion. A placement can have separate fades and curves, crossfade, trim, stereo offset and take metadata. A sample's `vol:`, `pan:` and `routes:` belong to its output.

Playback reads the original file from the start of `source_range:` up to, but excluding, its end. With `reverse: true` the last selected frame plays first. A speed of `2` halves the duration. Pitch stays constant by default. Use `keep_pitch: false` for tape-style speed changes. An explicit `pitch:` shifts either result.

For example, `source_range: [1s - 6s]`, `reverse: true` and `speed: 2` give 2.5 seconds of playback. A placement with `offset: 250ms` skips the first quarter-second of this result on every pass. A shortened final pass plays from the same point. With `bypass_processing: true`, the crop and placement still apply, while source gain, polarity, reversal, speed, stretch and pitch processing are bypassed.

## Align beats and transients

Set `tempo_follow: true, source_tempo: 90` on the sample definition. At 120 BPM the take plays in 75% of its original time. A source tempo alone is informational. If the tempo changes within a playback window, use separate constant-tempo sections or print the processed take first.

Write `warp: 2s -> 3s` to move a transient at file second 2 to second 3. Both sets of times must increase. The engine interpolates on the forward grid, rebases or mirrors it at the crop boundaries and then applies speed and tempo following. Gain points follow the original sound. Placement offsets always address the processed result. Bypass also skips warp, envelope and tempo processing.

[Vocal tuning and harmony](vocal-tune.md) require one untrimmed take at its original speed. Print the result into a new media file before repeating or stretching it.

## Import aligned stems

Export mono or stereo WAV stems from a common start. Keep leading silence, pickups and tails. Save a destination project, choose **File → Import Aligned Stems** and select the WAVs. An optional MIDI file from the same origin supplies the tempo and meter changes. Keep the copied `media/` folder with the project.

## Bounce and consolidate {#11-bounce-and-consolidate}

Bounce prints a rendered interval to a new audio file. Consolidation joins selected material so you can move it as a single piece. Keep the original sources until you have checked the printed file's start, tails and level. Check whether your print includes processing before routing it through the same effects again.

### What reaches the file

| Operation | Printed into audio | Kept live |
|---|---|---|
| Bounce | Source and inserts over the chosen half-open interval | Fader, pan, polarity, sends, bus returns and master |
| Consolidate | Selected clips including gain and fades, from the earliest start through the latest end | Inserts and downstream mixing |

The score editor exposes **Bounce track to audio…** and **Consolidate selection**. Its operations work on an engine channel. Verify the selection first because several instruments can share one placement row. Save the project before either action. The result is a stereo 32-bit float WAV at project rate under `media/` with the first available numbered name. A failed render or a concurrent project edit cancels publication and removes temporary media. Each successful command is one undo step.

- Bounce starts the graph from the beginning for correct insert history. Sample zero of the file corresponds to the selected start. Allow for lookahead latency inside the recorded waveform. A new channel mutes the source. An in-place bounce bypasses printed inserts. If bypass would affect another part, include the whole channel or move that part first.
- Consolidate only clips on the same channel. If an unselected clip or other material overlaps the span, narrow the selection or move that material. Check the reported item and retry.

## Import, preview and recovery

You can import a WAVE file that stores an intact Ogg Vorbis stream in a mode 1 data chunk. OpenCompose reads only that stream. A missing, repeated or truncated data chunk fails the import.

For aligned import use an empty destination without sections. Every stem starts at bar one. MIDI supplies the clock and muted editable parts. Without MIDI the existing clock remains. Save after import. Routing, insert settings and mixer moves need separate transfer.

| Problem | What to check |
|---|---|
| Missing file or waveform | Verify the resolved path and filename next to the saved project. Restore the file and reload |
| Decode failure | Try a complete WAV, AIFF, FLAC, MP3 or Ogg Vorbis file. Split takes longer than 30 minutes. Convert Opus and AAC first |
| A shift works alone but fails with stretch | Keep pitch within ±24st. With pitch preservation, keep `(stretch / speed) × 2^(semitones/12)` between 0.25 and 4. With `keep_pitch: false`, that limit applies to `stretch / speed` alone. Omitted ratios default to 1 |
| Repeated material clicks | Keep fades inside the first and last passes. Align boundaries with a quiet point. The adapter rejects `crossfade:` |

In the score editor, **Preview clip** isolates one clip through its channel while keeping the arrangement cursor parked. Space pauses or resumes. Drag the centre gain line or use Alt+Up and Alt+Down in 0.5dB steps. Alt+0 resets gain. The editor allows −60 to +24dB. Drag a top corner for fades. Use zero to clear or at least 20ms in this editor. The clip menu opens the envelope window. Double-click a line to add a point or a point to remove it. Escape closes the window. A completed drag commits one undo entry. Resolve missing media before editing.

## Streaming and cache

The worker decodes the full clip before playback. Stereo at 48kHz needs about 22MiB per minute and resampling can retain a second copy. Seeking into a clip resumes at the corresponding source frame. Waveforms use cached peaks. Replacing a file in place takes effect on reload. See [Sample rendering and media edits](components/sample-rendering.md) for cache keys, budgets and alignment tests.
