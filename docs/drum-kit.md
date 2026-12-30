# Drum kit

Choose `@kit` when a sound needs named pads. Each pad maps one name to a note. Each layer maps a velocity window to a sample file. Give the kit a unique preset name and reference that name from an instrument.

```ocp
@kit basic | max_voices: 32
  params: {pad.kick.tune: -12, pad.open_hat.reverse: true}
  pad kick | note: C2, gain: -2dB, decay: 0.35s, one_shot: true
  pad snare | note: D2
  pad closed | note: F#2, gain: -3dB, choke: 2
  pad open_hat | note: A#2, gain: -4dB, choke: 2
  layer kick | low: 1, high: 127, sample: "samples/kick.wav"
  layer snare | low: 1, high: 63, sample: "samples/soft-a.wav"
  layer snare | low: 1, high: 63, sample: "samples/soft-b.wav"
  layer snare | low: 64, high: 127, sample: "samples/hard.wav"

@clip beat
  - drums | preset: basic, ch: 10
    @0 [kick closed] 8th f
    @0.5 open_hat 8th mp
    @1 [snare closed] 8th v=96
    @1.5 snare 8th v=42
    @2 kick q f
    @3 snare q v=45
@track "Drums"
  clip: beat [1:1 - 2:1], x4
```

The first hit plays two pads together. The open hat begins half a quarter later. A closed hat cuts it on beat two. Every position is relative to the start of the clip. The range repeats the whole bar, including the gap after a short hit.

## Pad settings

| Property | How to use it |
|---|---|
| `note:` | Give each pad a MIDI note number or pitch such as `C2` |
| `gain:` | Set the pad level before the instrument fader |
| `decay:` | Set the time to decay by 60dB. Zero retains the sample envelope |
| `one_shot:` | Use `true` to play through release or `false` for a gated note |
| `choke:` | Use the same nonzero group for mutually exclusive pads |

## Velocity layers and round-robin

Place samples relative to the project folder. Use inclusive ranges from 1 to 127. In the example, velocities up to 63 alternate between two soft files. Higher velocities select the hard file. Matching layers rotate in declaration order using a per-pad trigger count. If a velocity falls in a gap, the nearest playable window wins. A tie selects the first declared window and leaves the count unchanged.

A MIDI note-on with velocity zero acts as a note-off. A gated voice runs its release and a one-shot continues. Layer rotation and the choke group respond to positive-velocity hits.

## Choke groups and polyphony

A hit in a nonzero choke group fades the group's sounding voices over 4ms. When a kit reaches its voice limit, the quietest voice fades over 8ms. The oldest wins a tie. The sampler keeps fading voices separate from newly triggered voices. Keep simultaneous hits within the kit's voice budget to avoid cutting tails.

A positive-velocity trigger can choke its group when the pad has no playable layer or fallback voice. MIDI CC123 releases all gated voices using their pad releases. MIDI CC120 fades all kit voices to silence within 8ms, including one-shots and voices already fading. When several events share a sample, they run in their incoming order.

A pad name in an event must exist in the kit. Selecting an output by the same name is a separate operation. See [Multi-output instruments](multi-output-routing.md) for playback restrictions.

The renderer defaults to 32 voices with a maximum of 64. The following measurements describe the sampler engine. The kit’s `params:` map lowers the kick by 12 semitones and reverses the open hat. The middle path component names the pad. For a single layer, add the gains in decibels. A +3 dB pad and a −6 dB layer give `gain: -3dB`. If layers need different levels, adjust the samples individually first.

## Envelope and level laws

The values below come from the `oc-synth` and `oc-engine` tests at 48 kHz.

| Quantity | Law | Test result |
|---|---|---|
| Attack | linear, 0.5 ms | 24 frames |
| Decay | `level *= 0.001^(1 / (decay × rate))`, −60 dB over `decay` | `decay: 0.1s`: 0.500 at frame 30, −60.0 dB at frame 4,790 |
| Gate release | linear over `release` from the level at note-off | a 10 ms release is silent after 480 frames |
| Choke fade | linear over 4 ms | below 0.001 (−60 dBFS) after 192 frames; largest step between samples below 0.01 |
| Steal fade | linear over 8 ms | largest step between samples below 0.02; the quietest voice (velocity 10) is the one moved to a fade slot |
| End of a voice | the voice stops at `level <= 1e-5` | −100 dB relative to full scale |
| Velocity | `velocity / 127`, linear | layers at 0.1 and 0.4 stay 4× (12 dB) apart at velocities 63 and 64 |
| Pitch | `2^((tune + cents/100) / 12)` × file rate / output rate | one octave up doubles the playback ratio |
| Timing | hits on the project clock | at 120 BPM, the kick lands on frame 0 and the snare on frame 24,000 |

Reverse is applied once when the sample is decoded, so the audio callback does
not branch on it.

## Rendering and export

- Offline rendering (`render_cache::render_builtin_project`) sends
  `builtin.drumkit` tracks to `oc_synth::drumkit::try_render_track_with_warnings`.
- Streaming playback uses `BlockSource::DrumKit`, which decodes once and
  renders blocks without allocating. A seek resets every voice and every
  round-robin counter.
- `RenderCache` records the state of every `layer.*.sample` file, so replacing
  a sample on disk marks the track as changed and renders it again.
- The tail reported to the renderer accounts for each sample's duration at
  the pad's tuned playback rate and the pad's release. Pads without samples
  use their synthesised voice's tail. The reported tail is capped at 30 seconds.

For a synchronized comparison across edits, the capture verifies the file
versions used to measure kit tails and prepare kit voices. A missing sample
or a file that changes during preparation leaves that tap unverified. You
can still listen to the render and compare simultaneous taps from one capture.

## The Drum Kit panel

The **Drum Kit** bottom panel (`K`) shows the kit of the selected track. Without
one, it shows the selected kit preset, or else the first kit in the project.
The header shows the kit's name, its number of pads and its voice count.

- The grid shows at least 16 pads, sorted by note. A kit can declare fewer
  (empty slots stay silent and accept a sample) or more (the grid grows).
- Each pad shows its name, the file name of its first sample, its note, its
  number of layers and round-robin samples, and its choke group.
- Clicking a pad plays it at velocity 110 through the kit instrument, flashes
  it and selects it.
- Dropping a WAV or FLAC file on a pad replaces the sample of its first layer.
  Dropping it on an empty slot creates a pad at the next free note.
- The inspector beside the grid edits **Gain dB**, **Pan**, **Tune st**,
  **Cents**, **Decay s**, **Release s**, **Choke group**, **Mode**
  (**one-shot** or **gate**) and **Reverse**, and lists the layers with their
  velocity windows.
- Note-ons arriving from a live MIDI input flash the matching pad.

Every sample drop and inspector edit uses the same preset command as the rest
of the app, so you can undo it.
