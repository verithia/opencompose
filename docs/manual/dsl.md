# The .ocp file

Start with a two-bar piano part. Put the notes in one clip and play the same part twice. The second placement is quieter only if you give it its own processing or change the automation. Editing the notes changes both plays.

The `@ocp` version line is optional. Formatting a project preserves its existing version.

```ocp
@ocp "0.1.0"

@project "Night crossing"
  tempo: 96
  time_signature: 4/4
  key: D minor

@preset piano | source: soundfont, program: 0

@clip answer | length: 8q
  - keys | preset: piano, vol: -3dB, routes: [master, hall: 20%]
    D4 q mp
    F4 q mp
    [A4 D5] h mf
    @4 E4 q mp
    F4 q mp
    D4 h p

@track "Piano"
  clip: answer [1:1 - 3:1], name: first
  clip: answer [3:1 - 5:1], name: second

@bus hall
  effects:
    - reverb: decay=1.8s, mix=100%

@master | vol: -1dB
```

Read [Syntax reference](syntax.md) for block shapes, addresses and the migration table. Look up durations and time expressions in [Units and positions](units.md).

## Project clock

Starting tempos and tempo changes accept 1–999 quarter notes per minute (BPM). A meter sets the number and size of notated beats. Indent changes under the starting value. Sections and markers label the timeline. Only placements schedule sound.

```ocp
@project "Changes"
  tempo: 96
    @9:1 112
  time_signature: 4/4
    @17:1 7/8
  key: D minor
    @9:1 F major
@section verse [1:1 - 9:1] | label: "Verse"
@marker "Lift" @9:1
```

## Presets and Create from

A preset supplies the sound for every instrument that references it. Give a SoundFont its `program:` or identify a device by its `source:` and `plugin:`. Use `params:` for overrides. Give an independent variation a new name and copy its settings. A [kit](../drum-kit.md) also supplies a preset.

See [SoundFont performance in score snapshots](syntax.md#soundfont-performance-in-score-snapshots) to render an existing ordered MIDI stream.

```ocp
@preset dusk | source: builtin, plugin: "builtin.open_synth"
  params: {synth_version: 2, filter.cutoff: 1400Hz}

@preset pluck | source: vst3, plugin: "vst3.example"
  create_from: native("Bank/Soft")
  state: "resources/presets/pluck.ocstate"
```

**Create from** records how to initialize a hosted sound. Use `native("Bank/Soft")` for a native selection or `file("sounds/soft.vstpreset")` for a preset file. When you capture the native state, keep the selector intact. The separate `state:` path pins the snapshot. Keep the referenced files with the project. The plugin and bank above illustrate the syntax and require a matching installation.

## Notes and hits

Each instrument has its own cursor starting at zero. With `step: follow`, the default, a note or rest advances to its end. Omitting its duration gives it one quarter, even after a longer note. With `step: 8th` each line advances an eighth, so a long note can overlap the next. An explicit point moves the cursor even when it goes backwards. The latest end determines the inferred length. Give an empty clip a positive `length:`.

```ocp
@clip duet | step: q
  - left | preset: piano, ch: 1, transpose: -12st
    [D3 A3] h p
    rest
    F3 q mf articulation=accent
  - right | preset: piano, ch: 2
    @0 D5 q v=85
    @1.5 F5 8th mp ch=3
```

Use dynamics or `v=` for velocity. `ch=` changes a single event. For drums use pad names in place of pitches. Both use the same timing rules. Choose an articulation the source supports. Use `bend=50ct` for an individual note and check the preset's bend range.

## Controller events

```ocp
@clip gestures | length: 4q
  - keys | preset: piano
    @0 cc64 127
    @0 D4 h mf
    @1 pressure 80%
    @1 poly D4 40%
    @1.5 bend 50ct
    @2 bend raw=0
    @2 cc64 0
```

Use `cc64` for sustain. Channel pressure applies to the channel and poly pressure names a key. For a musical bend write `st` or `ct` even at zero. `50ct` and `0.5st` are equal. A raw wheel value runs from −8192 to 8191 with centre 0. The editor preserves these lines. The complete example requires controls that playback cannot deliver yet.

Playback accepts binary sustain (`cc64 127` down and `cc64 0` up) for plain notes on `builtin.sampler` and the default `builtin.open_synth` patch. For Open Synth, give the controlled clip one active placement. A sampler clip may have several active placements with a gap between them. Use `loop:` to repeat it. Put a pedal change before any simultaneous attacks. Each pass enters with the pedal state at its offset on each channel. At the final end any held pedal lifts and releases decay normally.

Playback refuses other controllers, half-pedal, MPE, per-note bends or expression, articulations on the controlled part, competing instrument automation and swing other than 50%. MIDI export needs separate channels for independent pedals and enough ticks per quarter to preserve the timing.

## Tracks and placements

A track is a timeline row. Use `color:` and `mute` on the row. Put each sound, sample or automation clip on any row. A reusable definition has no range. An inline clip combines a definition and one placement.

```ocp
@track "Pickups"
  @clip pickup [5:1-8th - 5:1]
    - keys | preset: piano
      A4 8th p
  @clip swell [5:1 - 6:1], fade_in: 50ms | sample: "audio/swell.wav"
```

A range sets one pass. `offset:` moves the reading position inside the clip. `loop:` gives the total playback length. See [Arrangement](../arrangement.md) for counts and groups and [Audio clips](../audio-clip.md) for the difference between a crop and an offset.

## Effects {#effects}

Put inserts in `effects:` on a preset, bus or master. The order is the signal path. A preset can have [separate chains by output](../multi-output-routing.md). A named insert gives automation a stable target.

```ocp
@bus space | vol: -4dB, routes: [master]
  effects:
    - air | reverb: decay=2s, mix=100%
    - compression: threshold=-10dB, ratio=2:1
```

The piano example keeps the dry path and sends 20% to a shared reverb. Omit `routes:` to connect to master by default. Use `routes: []` for an intentional disconnection. See [Mixer routing](../mixer-routing.md) for tap points and sidechains and [Automation](../automation.md) to change a parameter over time.

## A second pass through the piece

The examples below are fragments to add to the piano project above. Put definitions at the top level. To hear them, give each clip its own placement. Start with `clip: colour [5:1 - 6:1]` on the Piano row. To keep the row's existing notes unchanged, leave the original definition alone.

```ocp
@clip colour
  - keys | preset: piano
    @0 C4 q. mp
    @0 G4 h mf
    @1.5 F4 8th v=76
    @2 E4 8th v=84
    F4 8th v=92
    G4 q v=100
```

The first two notes have different ends. The explicit `@1.5` leaves the upper G ringing over F. The final three notes get louder without changing the output fader. For a continuous swell through a held note, use a separate [automation clip](../automation.md) on the instrument's mix level. For a wider interval, write the new pitches, or set `transpose:` in whole semitones on a separate instrument. Fractional transposition and pitches outside MIDI range cannot be prepared for playback.

| Intention | Write | Result |
|---|---|---|
| Strike a chord | `[C4 E4 G4] h mp` | Three pitches share one duration and dynamic |
| Shorten a gate | `D4 q f articulation=staccato` | The next implicit event still advances a quarter in follow mode |
| Enter a triplet | `D4 q3:2 mp` | Three such notes take two quarters |
| Sustain across a beat | `E4 q~8th p` | One attack lasting a dotted quarter |
| Leave a gap | `rest 8th` | Advance by an eighth in follow mode |

For a grace note, start the short note just before the beat. For a slide, place a series of notes at increasing offsets. See [Ornaments](../ornaments.md) for a rolled chord and trill. Dynamics run from `ppp` through `pp`, `p`, `mp`, `mf`, `f` and `ff` to `fff`. Use velocity 1 for a very quiet attack. For silence write a rest.

## Reading performance cues in the examples

Run `ocp check` on the document, then `ocp validate` to check playback support. The `//` comments include directions for performers. `ocp fmt` preserves `//` comments; keep the source if you also export project JSON, which omits comments.

| Where to look | What plays and what to try |
|---|---|
| Piano A4 in `demo_ballad.ocp` | The written dynamic sets the attack. A player can add 4.5 Hz vibrato at 15 cents after 0.2 seconds. Playback omits this gesture and the per-note dynamics ramps. A preset-wide LFO would also affect neighboring notes |
| Lead in `demo_electronic.ocp` | Neon Drive uses an OpenSynth saw in place of GM program 81 to demonstrate the cutoff sweep. Bass and pad retain GM programs 38 and 89. Supply a GM bank. The sound varies with the bank |
| Pad and brass in `demo_full_featured.ocp` | Seven triads enter two quarters apart from the start of the clip. The last brass E-flat falls on the exclusive end of the placement. Extend it to hear the note. Lyrics stay in comments |
| `free_clap_plugins.ocp` and `free_plugin_warning_cases.ocp` | Four successive bars begin at `@0`, `@4`, `@8` and `@12`. Repeating `@0` would return to the start of the clip. Set the controls in the plugins as directed in the comments. Patch names must match the installed banks |

MIDI CC74 controls brightness according to the receiver. Copying its values to a cutoff control can change the sound. The examples omit unsupported brightness curves and filter sweeps on SoundFont and hosted instruments. The 20-track benchmark keeps volume automation and uses fixed pan. If you need the exact per-note expression, print audio from an instrument that supports it and import the result as a [sample clip](../audio-clip.md).

## Save and share

Keep a copy of the source before formatting. The formatter normalizes aliases, property order and units. Compare the placements, named targets and references after a large edit. To rename a clip, update every placement and address that uses it. To rename a preset, check both instrument references and automation. To remove a bus, reroute incoming sends first.

Keep samples, wavetables, plugin state and preset files with the project. A valid document may depend on an unavailable plugin or unreadable file. Check paths relative to the saved project first, then the device identity and bank. If playback reports an unsupported setting, keep the editable version and simplify a copy for rendering.
