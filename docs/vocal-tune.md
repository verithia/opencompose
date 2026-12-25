# Vocal tuning and harmony

Write pitch decisions under `tune:` on a sample clip. Anchor each decision to the detected onset in the original file. Both placements below use the same corrections even though the second one starts reading later.

```ocp
@project
  key: D minor
@clip lead | sample: "media/lead.wav"
  tune: | scale: inherit, snap: scale, amount: 70%, retune: 40ms
    @0.480s A3 amount=100% retune=10ms
    @2.013s +2st amount=60% start=-30ms
    @5.470s 5@4 start=15ms length=1.08
    @6.100s bypass=true
  harmony: | interval: 2, vol: -7dB, pan: -0.35
@track "Lead"
  clip: lead [1:1 - 5:1]
  clip: lead [5:1 - 9:1], offset: 500ms
```

This example stores editable decisions. The repeated placement prevents direct tuning playback. A single untrimmed take supports one harmony voice. Use `ocp check` for the document and `ocp validate` for playback readiness.

## Preview and print a tuned take

In a copy, remove the second placement above. Keep one untrimmed take. Omit loops, offsets, reverse, stretch, pitch and formant shifts, and warp markers. Place a reference just once as well. Analysis includes muted takes, so avoid loops and repeated sample clips throughout the project.

```sh
ocp vocal analyze take.ocp lead --json
ocp vocal apply take.ocp lead --dry-run --json
ocp vocal apply take.ocp lead --output tuned.ocp
```

Enter the measured onsets under `tune:` and inspect the dry-run report. For this window `ocp render` can render the decisions directly. To keep a processed take, use `--output` to write a project beside the source. It references the processed WAV and removes the applied decisions. `--in-place` replaces the original project. Keep the source and media to undo, edit or repeat the analysis. You can place the resulting [sample clip](audio-clip.md) again.

## Note targets

| Target | Interpretation |
|---|---|
| `A3` | Fixed pitch |
| `+2st` | Move the detected pitch up two semitones |
| `5@4` | Fifth scale degree in the tonic's fourth octave |
| `bypass=true` | Leave the selected note untouched |

Use `scale: inherit` to follow the project key or specify a key such as `scale: G major`. Give scale snapping an explicit key when the project has none. Choose `snap: reference` and supply `reference:` to use a reference instead. A written target takes priority over an automatic choice.

## Amount and timing

Set defaults on the sub-block. Individual notes override them with `=` attributes. `amount` sets the proportion of the pitch correction. `retune` sets the transition time. `start` shifts the note relative to its detected onset, while `length` scales its duration. Keep the original onset as the lookup key after a shift. For example, the note at 2.013 seconds moves 30 milliseconds earlier and retains `@2.013s` as its anchor.

## Harmony voices

Put `harmony:` alongside `tune:`. In a diatonic scale, `interval: 2` moves up two scale steps, giving a third. Negative intervals move down. Choose the voice's level with `vol:` and separate it from the lead with `pan:`. Formatting also accepts `level:` as the harmony level.

Harmony follows the pitch and timing you give the tuned lead. The added voice is silent outside accepted voiced notes.

## Choosing automatic targets

Use an isolated monophonic recording. Align the guide and take on the project timeline before using a reference. A guide an octave away can still give a useful pitch class. A rest in the guide leaves the scale to decide. Give the scale explicitly if you want a stable key across all uses.

```ocp
@project
  key: C major
@clip guide | sample: "media/guide.wav"
@clip main | sample: "media/main.wav"
  tune: | snap: reference, reference: guide, cap: 50ct, window: 35ct, vibrato: preserve
    @0.300s E4 amount=50%
    @0.800s vibrato=flatten
    @1.120s formant=-50ct
@track "Guide"
  clip: guide [1:1 - 3:1]
@track "Main"
  clip: main [1:1 - 3:1]
```

The following rules describe the engine's tuning algorithm. Use them to plan the edits even when the current project cannot be rendered with them.

| Policy | Target selection |
|---|---|
| `off` | Use explicit corrections only |
| `scale` | Use the nearest eligible pitch in the active key |
| `reference` | Follow the covering reference note and use the scale for gaps |
| `auto` | Prefer the reference if specified, otherwise use the scale |

- Match the nearest onset within 30ms. If no note matches, recheck the source and update the anchor. Order anchors by onset and give each note one decision. Never use the start of the analysis frame as the onset. It can precede the attack by about 21ms.
- Bypass takes priority. Confidence below 0.5 suppresses pitch correction. Next come explicit targets, reference notes and finally scale snapping. The scale policy leaves a pitch within 10ct unchanged. The default cap of 100ct protects distant notes. A note 90ct sharp with a 50ct cap stays where it is.
- If two candidates differ in distance by at most the window (35ct by default), prefer the one that preserves the singer's melodic direction. Break ties by distance and then by lower pitch. Simultaneous chords on other rows do not influence this decision.

## Limits and recovery

A note 40ct below its target at `amount=50%` moves up 20ct. For detected pitch `p` in MIDI cents and correction `c`, the frequency becomes `440 × 2^((p + c − 6900) / 1200)` Hz. The shifter reaches ±1200ct. Check octave spelling if a correction approaches that limit. A harmony outside that range fails. Without an active scale its interval counts semitones.

An unchanged pitch amount alone does not guarantee unchanged audio. `flatten` removes measured vibrato and `scale` reduces its depth. For an exact pass through the engine, use zero correction on every note, zero formant shift, `preserve` for vibrato and no timing moves. Keep note formants within ±300ct. Large shifts can blur consonants and change vowel colour.

A 250ms note with `length=1.08` occupies 270ms. Check that its shifted span stays inside the take, clears its neighbours and respects `max_move:`. Reduce the shift or length when there is no space. The engine fills gaps from nearby room sound. A chord or double-tracked part needs separate recordings for independent decisions.

Keep the original recording, editable project and any printed audio together. A new take can invalidate all onset anchors. See [Vocal correction in the engine](components/vocal-correction.md) for timing measurements, vibrato and formant processing, cache identity and bake diagnostics.
