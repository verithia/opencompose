# Multi-output instruments and MIDI channels

An instrument receives one event stream and can expose several audio ports. Select the MIDI channel where you write the events. Select audio ports in separate entries under the same clip.

```ocp
@preset drums | source: clap, plugin: "example.drum"
  effects:
    out(main):
      - dynamic_eq: high_cut_freq=8kHz, high_cut_enabled=true
    out(2):
      - compression: ratio=2:1
@clip beat
  - kit | preset: drums, ch: 10
    @0 C2 q f
    @1 D2 q mf ch=6
  - kit.out2 | vol: -3dB, routes: [snare]
@track "Drums"
  clip: beat [1:1 - 2:1]
@bus snare | routes: [master]
```

This example needs an installed instrument with a second output. Configure the instrument to emit the desired sounds there. Selecting a port never changes the device's internal mix.

## Channel selection

Use `ch:` from 1 through 16 on an instrument. `channel:` formats as `ch:`. A note's `ch=` overrides that channel for the note, including its release. In the example the first note uses 10 and the second uses 6. Public channel numbers start at one. The MIDI adapter handles zero-based wire numbers.

## Which ports are connected

| What you write | Connected ports |
|---|---|
| Instrument alone | Main, with default routing |
| Instrument plus `- kit.out2` | Only the second output |
| Instrument with `vol: 0dB` plus `- kit.out2` | Main and second output |

Write main mix fields on the declaration itself. A qualified entry references an existing instrument. It cannot declare another preset or hold events. A main port that includes the selected output can double the same sound. Check the device's port list and listen to each return separately.

## Named ports and effects

```ocp
@clip split
  - kit | preset: drums
    @0 [kick hat] 8th f
  - kit.kick | routes: [low]
  - kit.hat | routes: [room]
```

The event `kick` selects a pad. The entry `kit.kick` selects an audio port with that name. An address spells the same port `clip(split).kit.out(kick)`. Name a quoted port with `out("Snare Top")`. A bare insert list in `effects:` applies to main. Do not also write `out(main):` for the same chain.

For a supported multi-output instrument, use a numbered port such as `out2` when creating automation in the mixer. The lane identifies both the output and the labelled insert. If the plug-in on that output changes, check the receiver before playing. A named port needs the instrument's output layout before the host can resolve it. See [Mixer routing](mixer-routing.md) for sends and tap points.

## Diagnose a silent return

1. Confirm the note's MIDI channel, pitch and velocity in the instrument. Check the release channel too. A channel number describes a MIDI stream and does not select a stereo pair.
2. Check the output list after loading the saved instrument state. VST3 rechecks buses after restoring state. CLAP reads the audio ports extension. An instrument can report a different layout after loading a preset.
3. Check the bus path to master and its mute state. If the dry sound doubles, remove the main return or turn off the extra sound in the instrument. If inserts seem silent, check which port owns the chain. The main chain processes only main.

## Host and renderer

The host flattens wide buses into consecutive stereo pairs. `out2` maps to pair index 1. Sixteen stereo buses supply sixteen pairs. One plugin instance processes each block once and returns all requested pairs. CLAP and VST3 negotiate output buffers at load and reuse them. Cache entries distinguish the channel and pair.

Streaming playback and offline rendering both check auxiliary sends against the restored instrument's port layout. When a requested pair is absent, the error reports the requested output and the available stereo pair count.

When auditioning a named output, the host checks the selected instrument’s complete port list. A name must be unique even if only one of two matching ports is routed. Use a numbered output for duplicate names or a plug-in without a verified name list. A tap can only listen to a connected output.

The CLI, session host and desktop use the same engine path to load CLAP instruments for offline clip renders. Selection happens before instantiation. Each retained performance gets its own instance on the application main thread. The render cache restores its state and parameters once per pass. A live score editor keeps its own instances and forks them for offline work.

A streaming source reserves one interleaved stereo buffer per pair. When a pair bypasses main inserts, a delay of `channel latency − plugin latency` keeps the pair aligned with main. The buffers clear each block. The offline and streaming graphs apply the same send balance, mute and master processing. In a two-bus constant-output test the auxiliary returns agree within 0.000001 per sample.
