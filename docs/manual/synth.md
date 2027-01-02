# OpenSynth

OpenSynth (`builtin.open_synth`) is the built-in synthesizer. A track plays it
through a preset:

```ocp
@preset bass
  source: builtin
  plugin: "builtin.open_synth"
  params: {osc.a.waveform: 1, osc.a.level: 0.74, sub.level: 0.42, filter.cutoff: 740Hz, filter.resonance: 0.32, filter.env.amount: 3.8, amp.attack: 0.004s, amp.decay: 0.18s, amp.sustain: 0.62, amp.release: 0.14s, voice.mono: true, voice.legato: true, voice.glide: 0.07s, output.gain: 0.26}
```

`params:` is a flat `key: value` map of patch fields. The patch editor in the
window (see [the window](gui.md)) writes the same map, so a patch you build with
the mouse and one you type are interchangeable. A switch such as `voice.mono`,
`lfo.sync`, `mod.N.bipolar` or `fx.N.enabled` accepts `true`/`false` or
`1`/`0`, and the two spellings mean the same value.

The editor's dropdowns, labels, and numeric IDs are generated directly from the
engine's parameter schema, so the editor offers every modulation source,
destination, filter model, warp ID, and FX module that the engine accepts. The
IDs in this chapter match that catalog.

When you hold a note in a live audition, individual edits such as a cutoff
change or a switch from saw to sine keep the note sounding. Switching to a
granular or spectral engine, replacing an effect or loading a batch of settings
ends the audition. Press the key again to hear the edited preset.

## Factory patches

The patch field in the workbench header shows the name of the project preset.
The smaller label after it records where the values came from: a factory patch
name, a user-library entry or an imported file name.

Click the field (or its `▾`) to open the preset browser. It lists the factory
bank and a **User library** section, grouped by category, with a search box.
**LOAD** does something else: it opens a file picker and imports one external
preset file into the current project preset (see [Preset import](#preset-import)).

The instrument ships with four original patches (`Init`, `Neon Bass`,
`Glass Pad`, `Pulse Pluck`) and 62 category presets: ten bass, ten lead, twelve
pad, nine pluck, eight keys, six brass and seven fx. The factory section
therefore lists 66 patches. [OpenSynth factory presets](../factory-presets.md)
lists them with the use each one is written for. A header labels each category,
and a dot marks the row the current preset was loaded from.

In a terminal session, call `device_presets_list` with
`device: "builtin.open_synth"`. Filter by `source` and `query`, then use
`next_offset` to continue. Use a listed factory id to retrieve an authored
`preset_source` declaration, including the voice settings and resets from
the editor. Add the declaration with `project_insert`, or replace an
existing preset with `project_edit` while keeping its name and track references.
The profile user-library results show metadata from up to 256 directory entries. To reuse a user patch in a
terminal project, load it in the desktop browser and use Save As to collect
its state and media into that project.

### Lifecycle

A patch belongs to the project. It does not point back into the factory bank.

- **Rename…** renames the project preset and updates instrument references in the same undo step.
- **Duplicate** and **Save as…** copy the preset's parameters and effect chain
  and point the players at the copy. The copy and the original are independent,
  so editing one never changes the other.
- **Save to library…** writes the effective patch to the user library under the
  name you enter. The library saves the OpenSynth voice, including settings
  you left at their defaults, the built-in effects, wavetables and any samples
  it uses. You can reload it after moving the source project.
  - To move a library, copy its whole directory, including `assets/`, and set
    `OCP_PRESET_LIBRARY_DIR` to the new location before you launch the app.
    Existing projects remember the location they loaded from, so reload the
    library patch in those projects.
  - **Save As…** copies project-relative voices and samples. When you
    save to a new path, both clip and score projects copy OpenSynth
    voices from the active library and their samples into
    `media/patches/library/`. Keep this folder next to the saved project.
    Other absolute paths still point to their original files.
    In a clip project, undoing **Collect OpenSynth patches** restores
    the original library references. Redo uses the local copies again.
    To transfer a voice on its own, use **Share preset…**.
  - Removing a browser entry leaves its collected assets in place for projects
    that already use them.
  - Hosted effects still need their plugins and external content.
- **Share preset…** writes one `.ocppatch` file with the effective OpenSynth
  voice, its local samples, the authored parameter overrides and the insert
  chain. On the other machine, choose **Load** in the OpenSynth editor and select
  the file. The app adds it to the library and loads it into the selected preset.
  If the name is taken, the app adds a numbered copy. Hosted inserts still need
  their installed plugins and external content.

  Library and shared presets cannot depend on a local plugin state file or an
  external transfer curve. Embed the state or the curve before saving. A
  compressor or another insert keyed from a project track or bus cannot travel
  in a self-contained preset. Before you share, remove the external sidechain
  source or switch the insert to its internal detector. The app also refuses to
  load a bundle that has an external key, because it would otherwise bind the key
  to an unrelated track on the receiving side.

  The portable format carries a voice and a single main insert chain. Saving
  reports settings it cannot represent, including a project-level pitch bend
  range or separate insert chains on other outputs. Loading a voice leaves
  the destination's controller settings in place. If the voice file or a
  required sample is missing, the current preset and undo history stay intact.

For an agent, the same operations are `preset_bundle_export` and
`preset_bundle_import`. They exchange numbered files through the `handoff/`
folder of the saved project. Export needs a committed project snapshot. Import
loads an existing OpenSynth project preset as one undoable edit and keeps a copy
in the library. [The agent workflow](../agent-loop.md) lists the arguments.

When an OpenSynth preset inherits from another preset, the editor shows the
effective parameter values. Moving a control writes an override to the selected
child. Inherited inserts appear ahead of the child's own inserts. To edit those
inserts, select the parent.

### Whole-patch load and the reset rule

A load replaces the whole preset in one undo entry: the parameters, the
preset's `effects:` chain, and its source label. It does not merge with
previous values. Every key the loaded patch does not declare falls back to the
`Init` default (covering oscillators, sub, filters, all four envelopes, LFOs,
modulation slots, macros, and the step sequencer); likewise, `fx.count: 0`
clears the synth FX rack. Loading A, then B, then A restores A's exact
parameter set.

Each key appears once, so loading the same patch twice leaves the parameters
unchanged. If a patch names an unknown key, the load is rejected and the error
lists the unknown keys inside the synth editor as well as in the status bar.

### Browsing and audition

In the browser:

- `↑` and `↓` move the highlight.
- **Enter** loads the highlighted patch, and a double click loads the row under
  the pointer.
- **Esc** or a click outside closes the browser and leaves the preset as it was.

While a load is running, the header field, **LOAD** and the row auditions are
disabled until the write returns, so a double click cannot submit two
overlapping edits.

The `▶` button on a row auditions that patch without loading it. The candidate
is rendered with its own `effects:` chain and loudness-matched to the factory
bank reference (−17.2 LUFS, with peak headroom protection) so stepping through
the list lets you compare timbre rather than volume. See
[Synth output levels](../synth-levels.md) for loudness details.

An audition plays only the patch itself (including its built-in FX chain),
without track inserts, buses, or master processing. Every row plays the same
six-note phrase. Starting another audition replaces the current one, and `■`,
**Esc**, or closing the browser stops it without modifying the project or undo
history.

### User library

The library lives in `~/.opencompose/presets`, or in the directory named by
`OCP_PRESET_LIBRARY_DIR`. Each patch is stored as a `.ocp-preset` file holding
its name, category, tags, source label, parameters and effect chain. For
OpenSynth the entry also refers to the voice state in `assets/`. Keep this
directory with the entry, or use **Share preset…** for a single file. If a
save fails, the previous entry stays intact.

Saving under an existing name replaces that entry. Two names that sanitize to
the same filename receive distinct suffixes so neither overwrites the other.
Unreadable files are skipped with a warning while the rest of the library
loads, and duplicate names keep the first file with a warning.

## Oscillators

OpenSynth has three oscillators (A, B and C), a sub oscillator, a noise source
and a ring modulator.

Waveform automation can switch between sine, saw, square, triangle and
wavetable. Granular and spectral oscillators need a source sample in the
patch. To switch to or from either engine, load a prepared preset at the
change. If the sample cannot be loaded, the error identifies oscillator A,
B or C so you can check that oscillator's source.

| Key | Meaning |
|---|---|
| `osc.<x>.waveform` | `0` sine, `1` saw, `2` square, `3` triangle, `4` wavetable, `5` granular, `6` spectral |
| `osc.<x>.level` | 0–1 |
| `osc.<x>.pitch_track` | wavetable pitch follows MIDI notes at 1 (default). At 0 the oscillator uses MIDI note 0 as its base and still responds to tuning and pitch modulation |
| `osc.<x>.velocity_min`, `osc.<x>.velocity_max` | inclusive MIDI note-on velocity bounds, 0–127 by default |
| `osc.<x>.semitones` | coarse tuning (A: ±48, B/C: −24…+24) |
| `osc.<x>.pan` | −1…1 |
| `osc.<x>.pulse_width` | 0.05–0.95 |
| `osc.<x>.wavetable_position` | 0–1 frame position |
| `osc.<x>.warp_mode`, `.warp_amount`, `.warp_var` | first warp slot |
| `osc.<x>.warp2_mode`, `.warp2_amount`, `.warp2_var` | second warp slot |

`<x>` is `a`, `b` or `c`. Warp acts on the phase before the wavetable readout,
per voice, so it changes the timbre of each note. `warp_amount` sets the depth
and `warp_var` is the secondary control of the shape. The second slot
(`warp2_*`) applies another map on top of the first.

`warp_mode` is a numeric id:

| Ids | Family |
|---|---|
| `0` | off |
| `1` | sync |
| `2`–`10` | bend, PWM, asymmetry, flip and delay line |
| `11` | Remap 1 preserves the original phase |
| `12`–`16` | remap, quantize and even/odd |
| `17`–`18` | inactive filter warps |
| `19`–`32` | waveshapers |
| `33`–`50`, `53`–`56` | inactive FM and PD modes |
| `51`–`52` | cross-oscillator PD with a one-frame delay |
| `57` | Self PD offsets the oscillator phase using its own waveform |
| `58`–`59` | cross-oscillator AM with a one-frame delay |
| `60`–`65` | inactive AM and RM modes |
| `66`–`69` | partial RM support, fixed gain of `1 - amount` |

The editor marks modes that leave the signal unchanged with **(no effect)**.
Project validation warns about these choices. **(partial)** on RM means the
amount controls gain only. Cross-oscillator PD and AM use the previous-frame
mono output of another oscillator before its level control. OSC selects the
first other oscillator in A/B/C order and OSC2 selects the second. The delayed
signal allows mutually modulated oscillators and approximates the source
warp response.

Granular and spectral oscillators require a loaded patch containing the sample
for that oscillator. Authored validation warns when the project declares no
patch source. Playback refuses a missing required source and identifies the
oscillator. For controls with named options you can write the catalogue label
(case insensitive) or its numeric ID. For example, `osc.a.waveform: sine` and
`osc.a.waveform: 0` select the same waveform. Quote labels containing spaces.
Unknown labels fail validation.

Sub-oscillator keys are `sub.level`, `sub.semitones`, `sub.fine`, `sub.pan`,
`sub.waveform` (`0` sine, `1` round rect, `2` triangle, `3` saw, `4` square,
`5` pulse), `sub.initial_phase` and `sub.contiguous_phase`. The noise source and
the ring modulator have `noise.level`, `noise.pan` and `ring.level`.
The sub and noise pan controls scale from −1 (left) to +1 (right).

`wavetable.file` (or `osc.a.wavetable_file`, `osc.b.wavetable_file`, `osc.c.wavetable_file`) loads a custom wavetable per oscillator; the wavetable browser in the editor sets oscillator A. Similarly, `osc.<slot>.granular.sample` and `osc.<slot>.spectral.sample` (along with `osc.<slot>.granular.*` and `osc.<slot>.spectral.*` controls) author native granular and spectral oscillators directly in `.ocp` without an external state document. Relative paths resolve against the project directory, as described under Presets in the [DSL manual](dsl.md).

Each pitched voice of oscillators A, B and C fades across the last 4% of the
output band and falls silent when its fundamental reaches half the sample rate.
At 48 kHz this fade runs from 23,040 Hz to 24,000 Hz. The oscillator keeps
advancing its phase. The check uses the pitch of each detuned voice before
sync and is independent of oversampling. It does not remove all high harmonics
introduced by waveform shaping. The sub oscillator uses its own band-limited tables.

## Unison

| Key | Applies to |
|---|---|
| `unison.voices` (1–16), `unison.detune` (0–100 ct), `unison.width` (0–1) | oscillator A |
| `osc.b.unison`, `osc.b.detune`, `osc.b.width` | oscillator B |
| `osc.c.unison`, `osc.c.detune`, `osc.c.width` | oscillator C |

Each unison voice starts at its own deterministic phase. The phase is seeded by
the oscillator slot and the voice index; the note and the mix do not affect it.
Detune and width then spread the voices. A layer at zero detune keeps every voice
on the shared start phase, so the voices stay coherent and do not cancel.

## Filters

There are two filters, each with its own model and mode, plus a filter envelope.

| Key | Meaning |
|---|---|
| `filter.cutoff` | 20 Hz–20 kHz |
| `filter.resonance` | 0–1 |
| `filter.drive`, `filter.wet` | pre-filter saturation drive, dry/wet |
| `filter.level_out`, `filter2.level_out` | wet output faders, 0–2 with unity at 1 |
| `filter.mode` | `0` low-pass, `1` band-pass, `2` high-pass, `3` notch, `4` peak, `5` formant, `6`–`10` SVF morphs (`LP/HP`, `LP/BP/HP`, `LP/Notch/HP`, `LP/Peak/HP`, `BP/Peak/Notch`), `11` HP12 dual-peak, `12` DJ mixer, `13` band-reject |
| `filter.model` | see below |
| `filter.variation`, `filter2.variation` | morph/formant/comb-damping/spread variation, 0–1 |
| `filter.keytrack`, `filter.keytrack.origin` | cutoff follows pitch; origin in MIDI notes |
| `filter.env.amount` | filter envelope depth, −8…+8 |
| `filter.routing` | `0` serial (F1→F2), `1` parallel, `2` reverse serial (F2→F1) |
| `filter2.*` | second filter; `filter2.enabled` (0/1) switches it on |

Each output fader applies its squared value to the filtered signal before the
wet/dry mix. At full wet, a level of 0 mutes that filter branch. With serial
routing, filter 1 feeds its mixed output into filter 2.

Filter models (`filter.model`):

- `0` two-pole state variable
- `1` four-pole ladder
- `2` dirty ladder
- `3`/`4` legacy three-pole and one-pole ladders
- `5` first-order tap
- `6`/`7` three-pole and four-pole state-variable cascades
- `8`–`11` ladder taps at 6, 12, 18 and 24 dB per octave
- `12`/`13` Phase 24 P/N, four all-pass stages
- `14`/`15` Phase 36 P/N, six all-pass stages
- `16`/`17` Phase 48 P/N, eight all-pass stages
- `18`/`19` Comb +/−
- `20`/`21` Damped Comb +/−
- `22` All-pass
- `23`/`24` High-pass Damped Comb +/− (`CombH6P`/`CombH6N`)
- `25`/`26` Low-pass Damped Comb +/− (`CombL6P`/`CombL6N`)
- `27` Scream (asymmetric feedback-saturated SVF)
- `28` Wasp (dual-stage saturated SVF)

Select Peak mode (`4`) to change the level around the cutoff while passing
the frequencies on either side. The two-pole and four-pole state-variable
models give the peak a broad or narrow shape. The import review marks peak
filter variation as unavailable.

Phase models move several notches with one cutoff control. P adds the shifted
signal and N subtracts it. Changing polarity exchanges the peaks and nulls.
Resonance feeds back the shifted signal. The low-pass, high-pass, band-pass
and notch selector has no effect on these models.

The all-pass model shifts phase around the cutoff while preserving signal
magnitude. Its phase response is an approximation on import. Mode,
resonance and variation do not affect the all-pass model.

Comb cutoff sets the spacing of the resonances. Polarity moves the peaks by
half that spacing. Resonance increases feedback. For the damped models,
Variation opens the feedback bandwidth as you raise it. Use matrix destination
`90` for Filter 1 Variation or `91` for Filter 2 Variation. The mode selector
has no effect on comb responses. Playback prepares comb histories for filters
selected in the preset or declared automation lanes. A live edit that selects a
comb model without prepared history requires a reload.

Both filters offer the same models. The resonance law, passband trim and
measured slope of each family are in
[Filter character](../filter-character.md).

## Envelopes

| Envelope | Keys |
|---|---|
| Amplitude | `amp.attack`, `amp.decay`, `amp.sustain`, `amp.release`, `amp.curve` |
| Filter | `filter_env.attack`, `.decay`, `.sustain`, `.release`, `.curve` (+ `filter.env.amount`) |
| Env 3 | `env3.attack`, `.decay`, `.sustain`, `.release`, `.curve` |
| Env 4 | `env4.attack`, `.decay`, `.sustain`, `.release`, `.curve` |

The shared `curve` control bends every stage of its envelope. Imported patches
can carry separate attack, decay and release curves. Setting `curve` applies
the shared shape to all three stages. The amplitude attack has a 1 ms floor,
so a zero attack still starts from silence. The modulation envelopes keep
instant attacks. See [Modulation](../modulation.md).

## LFOs

There are ten LFOs. LFO 1 uses `lfo.*`, and LFOs 2–10 use `lfo2.*` … `lfo10.*`
with the same fields.

| Key | Meaning |
|---|---|
| `lfo.rate` | 0–100 Hz |
| `lfo.rate_x10` | multiply the free rate by ten |
| `lfo.shape` | `0` curve, `1` path, `2` chaos A, `3` chaos B, `4` random hold |
| `lfo.shape.points`, `.x`, `.y`, `.curve` | breakpoint shape (arrays; the editor draws it) |
| `lfo.sync`, `lfo.sync_div` | tempo sync; `sync_div` indexes the 43-step ladder in beats (entry 22 = one beat) |
| `lfo.division` | retired six-step selector, kept for old patches |
| `lfo.retrigger`, `lfo.phase` | retrigger on note-on; start phase in degrees |
| `lfo.smooth`, `lfo.rise`, `lfo.delay` | one-pole smoothing, fade-in delay and rise |
| `lfo.bend` | retired whole-cycle phase skew |
| `lfo.pitch` | LFO 1 only: direct vibrato depth in cents |

The shape output is unipolar, 0–1. The `bipolar` flag of a mod slot recenters it.
Custom breakpoint contours can be authored directly as numeric arrays in `params`:

```ocp
@preset contour | source: builtin, plugin: "builtin.open_synth"
  params: {lfo.shape: 1, lfo.shape.points: 3, lfo.shape.x: [0, 0.25, 1], lfo.shape.y: [0.1, 1, 0.2], lfo.shape.curve: [0.5, 0.2, 0.8]}
```

## Mod matrix and macros

The routes are `mod.1` … `mod.64`. Each one has these fields:

```ocp
@preset motion | source: builtin, plugin: "builtin.open_synth"
  params: {mod.1.source: 0, mod.1.destination: 4, mod.1.amount: 0.2, mod.1.curve: 0, mod.1.slew_up: 0.01s, mod.1.slew_down: 0.05s}
```

| Field | Meaning |
|---|---|
| `mod.N.source` | `0` LFO 1, `1` filter envelope, `2` velocity, `3`–`6` macro 1–4, `7` keytrack, `8` aftertouch, `9` mod wheel, `10` step sequencer, `11`–`19` LFO 2–10, `20` env 3, `21` env 4, `22`–`25` macro 5–8, `26` amp envelope, `27` pitch bend, `28` timbre (CC74), `29`–`38` LFO 1–10 path Y, `39`–`40` note random 1–2, `41`–`42` alternate 1–2, `43` constant, `44` note number |
| `mod.N.destination` | `0` filter cutoff, `1` global pitch, `2` oscillator mix, `3` resonance, `4` stereo width, `5` pulse width A, `6` ring mod level, `7` wavetable position A, `8` oscillator B tuning, `9` filter drive, `10` oscillator C level, `11` wavetable position C, `12`–`14` filter 2 cutoff/resonance/drive, `15` voice amp, `16`–`21` warp and warp-2 amounts A/B/C, `22` wavetable position B, `23`–`34` source density/position/morph/bend A/B/C, `35` oscillator A level, `36` noise level, `37` sub level, `38` filter wet, `39` filter 2 wet, `40`–`42` oscillator pitch A/B/C, `43`–`45` oscillator fine tune A/B/C, `46`–`48` oscillator pan A/B/C, `49`–`64` Env 1–4 attack/decay/sustain/release in groups of four, `65`–`67` oscillator A/B/C unison detune, `68` sub pitch, `69` sub fine tune, `70`–`79` LFO 1–10 rates, `80` filter 1 output level, `81` filter 2 output level, `82`–`89` macro 1–8 values, `90`–`91` filter 1 and 2 variation, `92` sub pan, `93` noise pan, `94` noise color, `95`–`124` LFO 1–10 phase/rise/delay |
| `mod.N.amount` | −1…1 |
| `mod.N.pitch_range` | 0…96 semitones (default `12`; full-scale depth for global pitch, oscillator pitch A/B/C and sub pitch) |
| `mod.N.bipolar` | recenter a unipolar source on zero |
| `mod.N.curve` | −1…1 shaping exponent around identity |
| `mod.N.slew_up`, `mod.N.slew_down` | one-pole rise/fall in seconds |
| `mod.N.aux`, `mod.N.aux_invert` | second source that multiplies the route depth: `0` none, `1`–`45` the source ids above plus one; `aux_invert` applies `1 − x` to unipolar values and `−x` to bipolar values |

Filter output modulation adds up to two fader units at full depth before
clamping the fader to 0–2.

Each voice destination has a stable numeric id shared by `.ocp`
project routes, macro learn, and the editor's destination menu.

Choose the oscillator A, B or C pitch target to tune that oscillator within
each voice, including any sample layers assigned to that oscillator. The sub
has its own pitch and fine-tune targets. Fine tune has a fixed full-scale depth
of 100 cents. Global pitch also tunes the sub and sample layers. Oscillator B
tuning at destination `8` has a fixed full-scale depth of 24 semitones.
An oscillator pan route adds to its stereo balance. At center both channels
keep their level. At either end the opposite channel reaches silence.

Unison detune changes the spacing of the selected oscillator's unison voices.
A route signal of +1 adds 100 cents to the distance from the center pitch to
the outermost voice. OpenSynth clamps that distance to 0–100 cents. Use at
least two unison voices to hear the change. Granular and spectral sources use
separate engines without this unison control. For the destination selector's
normalized automation, the current full range maps ID 0 to 0 and the final destination ID to 1.

You can modulate attack, decay, sustain and release independently on all four
envelopes. Depth adds to the knob position in its 0–1 range. Sustain maps
linearly to level. Attack and decay map cubically to 0–10 seconds, and release
maps cubically to 0–20 seconds. An envelope that modulates itself or another
envelope uses the preceding sample's output.

LFO rate destinations change the shared clock. Use an LFO, step modulator,
macro or mod wheel as either input. A route signal of +1 doubles the rate
and −1 halves it. In sync mode, the multiplier applies to the rate calculated
from the current tempo and selected division, including dotted and triplet
values. Rate changes retain the current phase. A free rate of zero stays stopped.

A route to a macro adds its signal to the macro's authored value and clamps
the result to 0–1. Other routes can read that effective value, including
routes to other macros. Choose shared inputs such as a macro, LFO, step
modulator or mod wheel. Per-note sources have no effect, as do routes that
close a macro feedback cycle.

The macros are `macro.1` … `macro.8`. The step sequencer has `step.rate`,
`step.sync`, `step.division` and `step.smoothing`.

The FX rack has its own modulation slots, `fxmod.N.*`, with the fields `source`,
`parameter`, `fx_index`, `amount` and `bipolar`. Note that `fxmod.N.fx_index` is
**0-based** (`0` targets `fx.1`, `1` targets `fx.2`, and so on), whereas `fx.N.*`
slots are 1-based, and `mod.N.aux` is offset by +1 from `mod.N.source` (`0` is
none, `1` is LFO 1). Imported primary transfer
curves shape the source before bipolar centering and auxiliary scaling.
Keep the original preset or a native patch document to preserve the curves.

Note random sources hold independent values for the duration of each note.
The alternate sources return complementary 0 and 1 values on successive
note-ons. Replaying the same notes reproduces the source values. The note
number source maps MIDI notes 0 to 127 to values 0 to 1. Constant returns 1.

## Voice and quality

| Key | Meaning |
|---|---|
| `voice.mono` | monophonic |
| `voice.polyphony` | max voices |
| `voice.legato` | legato note changes |
| `voice.glide` | glide time in seconds |
| `quality.oversampling` | `0`…`2` |
| `osc.start_phase`, `osc.random_phase` | oscillator start phase and its random spread |
| `tuning.reference_hz`, `tuning.transpose`, `tuning.fine` | tuning |
| `mpe.enabled`, `mpe.bend_range`, `mpe.lower_first`/`lower_last`, `mpe.upper_first`/`upper_last` | MPE zones |
| `voice.amp` | voice level before the FX rack. 0.5 is unity. Destination 15 adds to the starting level, even at zero. |
| `output.gain` | authored patch output level, as a linear fraction |

Automatic loudness trim can compensate for changes to the authored patch gain.
For a mix balance change, set the track volume. To keep a controlled gain
comparison, pin `output.loudness_trim_db` to a bare number in dB. For example,
`output.loudness_trim_db: 0` applies unity trim. See [OpenSynth levels](../synth-levels.md).

For a synchronized comparison across edits, a self-contained portable
patch loaded with `open_synth_state_file` can supply file evidence when you pin
the trim. If the patch reads sibling samples, uses an external wavetable or
depends on automatic calibration, use the capture for listening. Keep the
original patch file and give an intentional state replacement a new filename.

## The synth FX rack

The rack runs after the voice sum and before the output stage, and holds up to
16 modules.

```ocp
@preset motion | source: builtin, plugin: "builtin.open_synth"
  params: {fx.count: 2, fx.1.type: delay, fx.1.mix: 0.3, fx.1.feedback: 0.35, fx.1.time: 0.375s, fx.2.type: reverb, fx.2.mix: 0.2, fx.2.size: 0.55}
```

- `fx.count` sets the length of the chain. Slots count from 1.
- `fx.N.type` is the module label or its numeric index: `drive`, `compressor`,
  `eq3`, `delay`, `reverb`, `chorus`, `distortion`, `phaser`, `flanger`,
  `filter`, `utils`, `split`, `split3`, `split_ms`, `bode`, `parallel`,
  `hyperd`, `conv`, `multiband`.
- `fx.N.enabled` (0/1) bypasses a module.
- Set only `fx.N.<name>` controls declared for the selected module. Use the
  OpenSynth catalog's FX module parameter list for the keys and units. For
  example, the rack Reverb exposes `size`. The mixer reverb uses its own schema.
- Delay uses `fx.N.time` in seconds when `fx.N.quarters` is zero. Set
  `fx.N.quarters` to a positive number of quarter notes to follow project tempo.
- `split`, `split3`, `split_ms` and `parallel` take the slots that follow them as
  child chains.
- `conv` accepts `fx.N.ir_file` with a project-relative or absolute audio file
  path (WAV, FLAC or AIFF) to load a custom impulse response.

The app creates a module only for a slot that has a `type`. A parameter on a slot
without a type has no effect.

The catalog knows all 19 module types. Ten of them have their own controls in the
editor: `drive`, `compressor`, `eq3`, `delay`, `reverb`, `chorus`, `distortion`,
`phaser`, `flanger` and `filter`. The other nine run in the rack and keep the
parameter values stored in the patch, but the editor has no controls for them
yet.

In the synth Chorus, two delay taps can reinforce one another. Above 30%
feedback the return gain rises more gradually, keeping the combined loop
gain at or below 0.9 even when both taps coincide. Wet/dry mixing uses a
continuous equal-power quarter-sine crossfade (`cos`/`sin`) so moving `mix`
off zero introduces no level step.

Delay introduces zero dry-path latency; its minimum delay already exceeds the
interpolation kernel half-width, so dry and wet align without shifting the
track in PDC. Rack effect pools (reverb, delay, chorus, flanger, bode,
convolution, distortion and HyperD) are allocated lazily on the control plane
when a patch uses them and retained across live edits.

## Preset import

**LOAD**, and the **IMPORT PRESET** action on the OSC page, open a file picker
and import one external preset file into the current project preset. The file
name becomes the provenance label in the workbench header. The path is
stored as `serum_file`, so a reopened project still names its source file.

The external importer reads `.SerumPreset` files. The factory bank, the user
library, and portable `.ocppatch` bundles use their own load paths.
Importing older `.fxp` files is unsupported.

An external import replaces the current OpenSynth patch in one undo step.

- The importer applies mapped parameters, modulation routes, and internal
  rack effects (`fx.N.*`).
- Parameters that the previous patch declared and the file does not are removed,
  so they fall back to defaults. The source label changes in the same undo
  entry. The project preset's host `effects:` chain keeps its existing effects.
- `wavetable.file` and `open_synth_state_file` are cleared, because the imported
  wavetable comes from the source file.
- The imported file is not auditioned. Only a successful load changes the
  project. If the file has an unsupported format, cannot be read or does not
  parse, the workbench shows the file name and the parser's reason, and the
  preset stays as it was.
- The picker reopens in the folder of the last import, which is stored locally.
  The first import opens wherever the platform dialog defaults to.

The engine maps the preset when the project loads. `serum_file` therefore stays
the source of truth for state the numeric parameters cannot hold: custom
wavetables, sample layers and the arpeggiator. Keep the file where the project
can find it. If you set `serum_root`, it must point to an existing directory.
Playback validation and render report a load error when a required sample or
named wavetable cannot be loaded.

How the mapping behaves:

- When conversion has findings, review them before choosing **Replace preset**.
  The review shows unsupported features, approximations, and missing assets,
  with their scope and whether the relevant controls are enabled, disabled, or
  of unknown activity. It groups repeated findings and counts any beyond the
  display limit. Canceling keeps the current preset.
- The importer can route pitch, fine tuning, and pan to oscillator A, B, or C
  independently for native wavetable, granular, and spectral sources. Pitch
  uses semitones, fine tuning uses cents, and pan uses balance. The imported
  depth uses the scale shown in the import review. Coarse tuning spans
  24 semitones at full depth. Octave modulation is continuous and spans
  four octaves at full depth.
- An imported geometric LFO path runs its X and Y coordinates on one clock.
  Use the normal LFO source for X and the corresponding **LFO Y** source
  for Y. Both coordinates start at the selected phase. Path smoothing
  approximates the original response with a time constant capped at 500 ms.
  The Y source produces zero without a geometric path. The importer
  approximates path segments with a spline and modulation input curves with
  up to eight points and individual segment bends. Review the findings for unsupported
  shapes and routing controls.
- Wavetable oscillators can import their own unison detune route. The importer
  converts depth around the stored spread to approximate the source curve in
  cents. OpenSynth limits the resulting half-span to 100 cents. Sample,
  multisample, granular, spectral, noise, and sub sources and unverified legacy
  depth encodings remain outside this mapping.
- With no source destination specified, oscillator A feeds filter 1 and
  the other sources bypass the voice filters. Explicit routes select the
  destination for their source.
- Level modulation can open an enabled source whose fader starts at zero.
  A disabled source remains silent.
- Successfully imported sample and multisample oscillators keep their A, B,
  or C slot. Their level route can modulate that layer, including one that
  starts at zero. Level changes reach the layer before the owning voice's
  envelope and filter. Ordinary sampler regions keep their stored gain.
  Stereo layers retain both channels. Pitch, fine tuning and balance follow
  the owning oscillator. Sample unison detune routes remain unsupported.
  The review lists missing media.
- Envelope time routes follow the OpenSynth time curve. For the imported
  amplitude and filter envelopes, sustain modulation moves the fader before
  its position is squared to obtain linear gain.
- A send set to 50% feeds one eighth of the signal into its effects.
  The return fader adjusts the level after processing. An exclusive send
  omits the dry branch. Each oscillator send taps its own signal before filtering
  and follows the voice envelope.
  Each filter send taps its wet/dry output.
- The rack filter applies drive to the wet input. Peak mode shapes the region around
  cutoff and passes both outer bands. Variation sets the peak response's passband trim.
  Imported rack cutoff routes add offsets across the full logarithmic cutoff
  range before clamping. Retain the source-backed preset or native patch to
  preserve that range. Different filter models may share an OpenSynth
  implementation. Review the reported approximations before relying on a
  particular resonance or distortion character.
- Imported LFO point routes with global sources can move the X and Y
  coordinates of geometric paths and the timing, value or outgoing bend
  of curve points. Timing changes preserve the order of adjacent points.
  Keep the source-backed preset or a native patch document to retain point
  assignments. Import diagnostics identify unsupported assignments.
- File-backed noise sources play their stereo sample through the noise
  level, pan and filter routing. The sample can play once or loop, with pitch
  tracking and a per-note start position. Keep the source asset accessible
  when you move the preset. Import diagnostics identify missing assets and
  approximated playback controls.
- LFO rate routes with global sources retain their signed normalized depth.
  Synced routes shift position on the imported rhythmic grid, including its
  dotted and triplet settings. Free-rate routes shift the normalized control
  before it maps to Hz, so a positive offset can start an LFO set to zero.
  Keep the source-backed preset or a native patch document to retain these
  rate controls. Editing the selected sync division switches that LFO to
  OpenSynth's octave-based rate modulation. Import diagnostics report
  omitted routes with per-voice sources.
- Macro value routes with global sources use an additive offset. Import
  diagnostics mark this mapping as an approximation and report per-voice
  or cyclic macro routes separately.
- The imported rack Delay keeps separate left and right echo times and their
  offsets. Stereo echoes repeat independently. In ping-pong mode, the right
  echo follows the left, and each cycle spans both times. Each tap spans
  1 ms–1.2 s. Synced times follow project tempo using approximate straight
  divisions. Free times use an approximate conversion to seconds. Import
  diagnostics cover alternate routing modes, bandwidth, and modulation of
  right-channel time, offsets or synced divisions.
- Some controls are deliberately not mapped: the Bode **Blur** and
  **Delay Balance** controls, **Retrig** (a rack after the voices receives no note
  events), **Beat Sync** for other rack effects, and some
  multiband compressor controls.
- Rack modulation uses the highest current envelope value across active
  voices. Imported auxiliary sources change the route depth live, including
  an inverted ModWheel. The input curve applies before inversion. Routes to an effect’s output level add their offsets in the fader
  coordinate before it is squared to obtain linear gain.
- Imported note-source Ratio mode on wavetable oscillators retains the saved
  multiplier and adds the saved and modulated frequency offsets in Hz.
  Oscillator pitch dependencies and live ratio shaping produce import
  diagnostics. When the resulting frequency is negative, playback approximates
  it with the corresponding positive frequency and forward phase.
- Reverb uses the OpenSynth algorithm and applies the mapped pre-delay where
  available. Imported size routes modulate the decay through the rack's
  0–1 size control. The render reserves room for the longest decay whenever
  a size route can change it.
- Each bus processes its own stereo sum. A source can feed a filter or the
  main path and send to either bus at the same time. A direct output bypasses the
  rack and stays aligned to the rack latency. A send-level route modulates
  its own fader before converting the result to gain, even when the saved
  fader is at zero. Keep the source-backed preset or a native patch document
  to retain these routes.
- Imported mod routes get the neutral `curve` and `slew` defaults, because the
  importer has no scaling law for them.
- The intermediate **wet** positions of the Utils module use the shared amplitude
  crossfade. Fully wet and fully dry are exact.

The engine-side mapping and its limits are documented in
[utility, split and frequency-shift effects](../fx-utils-split-bode.md).
