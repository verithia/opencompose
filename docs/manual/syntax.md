# Syntax reference

Start with [The .ocp file](dsl.md) to write a song. See [Units and positions](units.md) for numeric forms.

## Reading a block

```ocp
@project "Tide"
  tempo: 108
    @9:1 112

@preset piano | source: soundfont, program: 0
  effects:
    - room | reverb: decay=1.4s, mix=15%

@clip rise
  - keys | preset: piano, ch: 1
    @0 [D4 F4] h mf
    @2 A4 q v=90 // accent
@track "Piano"
  clip: rise [1:1 - 2:1], x2
```

Indent each child under its owner. Return to the previous indentation to end a block. A header can carry scalar properties after `|` or put them on separate indented lines. Specify each property at most once. The formatter chooses a stable order and puts flags last.

| Symbol | Use |
|---|---|
| `@` | A keyword opens a block. A number or time unit starts a position. Inside an EQ value it separates gain and frequency, as in `2dB@60Hz` |
| `[a - b]` | One pass through a placement or a section span |
| `[D4 A4]`, `[kick hat]` | Simultaneous events share a duration. Write separate lines at the same position for different durations |
| `[a, b]`, `{key: value}` | Lists and maps use commas. So do headers, placement properties and link rows |
| `:` and `=` | Use `:` for a property. Use `=` for event attributes separated by spaces and effect attributes separated by commas |
| `-`, `->` | A dash starts an instrument, output or insert. An arrow introduces a link target |
| `"…"`, `//` | Quote names with spaces. Outside quotes a double slash starts a comment through the end of the line |

A key such as `effects:` opens a list below it. A sub-block can also have its own header, as in `tune: | scale: inherit` with indented note decisions. A flag such as `mute`, `hold` or `x2` occupies a list item by itself. Write clip properties on the top-level `@clip` definition and placement properties after the range on a track's `clip:` line. Start each timed event with an explicit position.

## Blocks and names

| Block | What it owns |
|---|---|
| `@ocp`, `@project` | Optional version on the first line, then title, tempo, meter, key, swing and export settings |
| `@section`, `@marker` | A named range with optional `label:`, or a named point |
| `@preset`, `@kit` | One shared namespace for sound sources, settings and output effects |
| `@clip` | A top-level definition with a project-wide name. Each instrument name is local to that clip |
| `@track` | A row with a name, optional `color:` and `mute`. Each `clip:` placement references a top-level definition |
| `@group` | Project-wide group name. `members:` names placements. `link:` accepts `move`, `duplicate` and `range` |
| `@control_source`, `@control_link` | A named output tap, then one or more targets of a declared source or a MIDI controller |
| `@bus`, `@master` | Return channels and the final output. Effect labels are local to a chain |

Give a placement a unique `name:` to reference it from a group or sidechain. Its other fields are `offset:`, `loop:` or a count, `fade_in:`, `fade_out:`, `fade_in_curve:`, `fade_out_curve:`, `crossfade:`, `trim:`, `stereo_offset:`, `take_group:`, `take:` and `mute`. `check` accepts these fields as placement syntax. Playback support depends on the [clip kind](../arrangement.md#split-and-trim-without-losing-the-source).

## Addresses

Read from left to right. A dot selects the next object or parameter. The examples describe address syntax. Playback supports a [subset of targets](../automation.md).

| Example | Target |
|---|---|
| `preset(p).filter.cutoff` | Shared sound parameter |
| `preset(p).out(main).fx1.mix` | First main insert of a preset |
| `clip(c).keys.filter.cutoff` | Parameter of one instrument |
| `clip(c).keys.mix.vol`, `clip(c).keys.mix.pan`, `clip(c).keys.mix.to(room)` | Main level, pan and route level |
| `clip(c).kit.out(kick).mix.vol` | Selected output. You can also use `pan` or `to(room)` |
| `clip(c).kit.out(out2).fx(duck).ratio` | Labeled insert on a selected port |
| `clip(voice).mix.to(room)` | Sample route. Use `vol` or `pan` for the sample output |
| `bus(room).vol`, `bus(room).pan`, `bus(room).to(hall)` | Return level, pan and route level |
| `bus(room).fx1.mix` | Bus insert |
| `master.vol`, `master.fx(limit).ceiling` | Master level and labeled insert |

Select a port by `main`, `outN`, or its unique name, including quoted names such as `out("Snare Top")`. Use `- kit.out2` on an instrument entry inside a clip. Use `fx1` for a one-based slot or `fx(duck)` to follow a label across reordering. Reserve `mix`, `out(…)`, `fxN`, and `fx(…)` after an instrument. For hosted parameters use `"Cutoff"#41`. The numeric ID binds the parameter even if its display name changes.

In `routes:`, `room` abbreviates `bus(room)`. Use `room.fx(duck).sidechain1` for an auxiliary input, or `clip(c).keys.out(main).fx(duck).sidechain1` for an output insert. A control tap stops at the port, as in `from: clip(c).kit.out(kick)`.

## Migration {#migration}

Work on a copy. Convert the source and event owners first, then place the clips and reconnect the routes. Formatting requires valid input and cannot automatically upgrade older project files.

| Earlier spelling | What to write |
|---|---|
| Track-local `@clip`, clip `step:`, events without positions | Move clip definitions to the top level, reference them with `clip:` and write each event’s original onset explicitly |
| `@pattern`, `@phrase`, `events:`, `hits:` | `@clip` with `- keys \| preset: p` and indented events. The two keyword aliases accept only the clip body |
| Track or clip `instrument:`, `preset:`, `engine:`, `engine_params:` | Define `@preset p` with `source:`, `plugin:` or `program:` and `params:`. Reference it from the instrument entry |
| Track `channel:`, `ch:`, `transpose:` | Instrument `ch: 1` and `transpose: -12st`. `channel:` also works there |
| Track `mix:`, `vol:`, `volume:`, `pan:`, `effects:` | Put `vol:` and `pan:` on the output and `effects:` on the preset or bus |
| `port:`, `pair:`, `output:`, `send(…)`, `route:`, track `routes:` | Select the declared port with `- keys.out2 \| routes: [master, room: 25%]`. Route a detector to `room.fx1.sidechain1` |
| `extends:`, `patch:` | Copy inherited settings into an independent preset. Use `create_from: native("Soft")` or `create_from: file("soft.vstpreset")` for an external starting point |
| `playlist_rows:`, `playlist_lane:`, placement `id:` | Create `@track` rows, move placements there and give each a unique `name:` |
| Section `repeat:` or `flags:` | Loop the placement with `x2` or duplicate the placements. Set `articulation=` per event |
| `muted:`, `solo:`, `solo_mode:` | Use the bare `mute` flag on a row, placement or bus. Keep solo in preview |
| `@audio_clip`, `file:` and `track:` on audio | Define `@clip voice \| sample: "voice.wav"` and place it on a row |
| Definition `offset:`, `loop:`, `trim:`, `fade_in:`, `fade_out:`, fade curves, `crossfade:`, `stereo_offset:`, `take_group:`, `take:` | Move these fields after the placement range. For a media crop use `source_range:`. For fine positioning replace `placement_start:` and `placement_end:` with elapsed terms in the range |
| `@vocal_tune`, `@vocal_harmony` | Use sample sub-blocks `tune:` and `harmony:`. Write `vol:` for harmony level |
| `@automation`, `@gain_automation`, `gain_automation:`, track or bus `automation:` | Place `@clip fade \| automation: bus(room).vol` with local point lines. Replace `track(…)` targets with clip instrument addresses |
| `performance:`, `@grace`, `vibrato=` and pedal lines | Write pitched events and controller changes directly. Use short notes for grace notes and `cc64` for pedal. Raw streams and vibrato modifiers have no direct equivalent |
| `1:2:3`, `1:2.5`, drum `kick 2:2` | In 4/4 use `1:2+3*16th`, `1:2+8th` and `@1.5 kick` respectively. Recalculate in other meters. Each old subdivision is a quarter of a notated beat |
| `96bpm`, `-3db`, bare `bend 1` | Write `96`, `-3dB` and `bend 1st`. Even zero needs a pitch unit |
| `grid_offset_beats`, `timing_offset_beats`, `midi_note` | Add an exact term to the event position. Define the MIDI note on a kit pad |
| Comma-separated notes, `ornament=`, `glissando=`, hairpins, `text=` | Use bracketed notes or separate timed events. Spell out ornaments. Use velocities or automation for swells. Keep annotations in comments |
| `sidechain=`, `route: control`, `lane(…)` and `macro(…)` link sources | Send to an insert input, use `@control_source` for output taps or choose `cc(…)`. Replace shared lanes with separate target clips |
| `mpe:`, `solo_safe:`, `pdc:`, `latency:`, `smart_disable:`, `display_name:`, `pan_law:` | Use device or session controls where available. Name the row directly. These mixer overrides have no row equivalent |
| `placement_start_quantization:`, `gain_envelope_interpolation:`, `stretch_to:`, `fit_crop:`, sample `mode:` | Use placement endpoints, source-time gain points and a `stretch:` ratio. Print the source when an exact algorithm or interpolation matters |
| Pad `tune:`, `cents:`, `pan:`, `release:`, `reverse:`, `voice:` and layer `gain:` | Set [kit parameters](../drum-kit.md) such as `params: {pad.kick.tune: -12}`. For one layer, add its gain in dB to the pad gain |

### SoundFont performance in score snapshots {#soundfont-performance-in-score-snapshots}

To render an existing ordered `performance:` stream from an `.ocpc` score
snapshot, use a track with an explicit `source: soundfont` preset. Set `file:`
on the preset or pass `--soundfont` to `ocp render`. Program
changes and note commands at the same time run in the stream's original
order. MIDI channel 10 (`ch9` in the score) selects percussion bank 128.
An unlooped sample can play to its end after `note_on` without a `note_off`.
Use `cc 123 0` to release the channel's voices. The SoundFont zone's envelope
controls release after a note-off regardless of the command's release velocity.
An offline SoundFont render refuses a source lane that needs more than ten
minutes, including its release budget.
