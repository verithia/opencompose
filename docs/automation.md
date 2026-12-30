# Automation

Use an automation clip to change one parameter over time. Put the target on the definition, write points relative to its start and place it on any row. Moving the clip changes when it writes. Moving it between rows leaves the target intact.

```ocp
@project
  tempo: 120
@preset pad | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 1200Hz}
@clip chord
  - keys | preset: pad
    @0 [D3 F3 A3] w mp
@clip brighten | automation: clip(chord).keys.filter.cutoff
  @0 1200Hz curve=smooth
  @2 4000Hz
  @4 1200Hz
@track "Keys"
  clip: chord [1:1 - 2:1]
  clip: brighten [1:1 - 2:1]
```

Normalized OpenSynth lanes span each control's full range, including every
choice on a selector. In an automation clip, write a percentage for a
normalized position or use the control's native units, as in `1200Hz` above.
In a score lane, a bare value from 0 to 1 is a normalized position.

## Map numeric inputs to effect parameters

Use a `mapping(...)` on an envelope to convert a raw control signal into the unit of a continuous effect parameter. The following example writes a gain multiplier. The point curve changes the timing of the fade. The mapping changes the response of the gain control.

```ocp
@bus aux
  effects:
    - amp | gain: factor=1
@clip fade | automation: bus(aux).fx(amp).factor, mapping(exponential, curvature=2, scale=1.5)
  @0 0 curve=exponential curvature=3
  @3q 0.75
@track row
  clip: fade [0q - 3q]
```

1. Write each input as a bare number. The point curve interpolates these numbers to give `x`.
2. With `input_quantization_steps=N`, the mapping uses `z = floor(x * N) / N`. Otherwise `z = x`. N must be an integer from 1 through 1,000,000.
3. A linear mapping returns `offset + scale * z`. An exponential mapping with curvature k replaces z in that expression with `expm1(k * z) / expm1(k)`. Zero curvature gives the linear response. Scale defaults to 1 and offset to 0.

For example, `mapping(linear, scale=19980, offset=20, input_quantization_steps=8)` converts a 0–1 input to 20–20,000 Hz in eight equal intervals. The entire output must fit the parameter's range. Use a built-in continuous parameter or the slot wet fraction on a bus, master or main instrument output. Mapped envelopes reject unit-bearing points, discrete parameters, faders, hosted parameter IDs and auxiliary outputs. LFO and recorded lanes do not accept this mapping.

## Point timing and ownership

A curve attribute shapes the segment leaving that point. For example, `curve=exponential curvature=-3` changes the speed of the transition. Give every point an explicit position. The last point sets the inferred length. For one point at zero supply a positive `length:`.

An ordinary placement releases its target at the end. Add `hold` to retain its last value until another writer takes over. Avoid overlapping writers for the same target. A local sound lane on one instrument takes ownership of its sound parameters for the whole use. Other instruments can still inherit lanes addressed to `preset(pad)`.

When you edit an output effect for one placement, the Clip editor can give its instrument a private copy of the preset. Select **Copy preset automation** before editing to give the new preset its own copies of the automation clips at their original positions. Without that option, the editor reports any inherited automation the instrument loses. The original preset keeps its control links. A clip-local lane stays with the clip.

| To change | Address example |
|---|---|
| OpenSynth parameter | `clip(chord).keys.filter.cutoff` |
| Main fader | `clip(chord).keys.mix.vol` |
| Bus insert | `bus(hall).fx(air).mix` |
| Master fader | `master.vol` |

See [Addresses](manual/syntax.md#addresses) for other spellings. The playback adapter rejects auxiliary output automation, route levels and pan. Pitch-bend points need `st` or `ct` within the preset's `bend_range:`; both stepped and continuous curves play back smoothly across direct MIDI and MPE channels.

### Capture a hosted instrument control

In the clip editor, select the instrument and choose **Pick parameter**.
Choose an automatable VST3 or CLAP control from the list, or choose **Open
plug-in editor** and touch a control in its native window. Create a clip
for the current bar or loop region. The clip starts with the control's
current value. Its held value lasts until another writer takes over or the
arrangement ends. The lane targets the selected clip's instrument, which
all uses of that clip share. Creating it is one undo step.

For a hosted insert on the instrument's main output, open its controls in
the same clip editor. Choose a listed control or touch one in the insert's
editor. A captured lane addresses the insert by label. If the slot has no
label, creating the clip adds one as part of the same undo step.

For a bus or master insert, open **Mixer**, select the channel and expand
the insert. VST2, Audio Unit and LV2 instruments and inserts also support
the parameter list. Select a uniquely named control. The lane keeps the
original plug-in selector and parameter name. Instrument values are
normalized to 0–1. VST2 insert values are also normalized. Audio Unit and LV2
inserts use the plug-in's own units.
Audio Units require macOS. Native editor touch capture is available for
VST3 and CLAP.

An insert with an explicit `vst2.` selector on a bus or master can bind a
held lane by zero-based parameter index, for example
`automation: bus(room).fx(duck)."Mix"#7, hold`. The label is for display.
Check that the installed version has the same parameter order. A missing
index fails preparation. A slipped placement can start inside a linear or
stepped segment. Split a curved segment at a control point before trimming.

The saved VST3 and CLAP address uses the control label and native ID, for example
`clip(chord).keys."Cutoff"#42`. The label is for display. The optional
`receiver:` property on a hosted instrument or a labelled instrument, bus or master insert pins the exact
`vst3:cid:<class>` selector, including any installation qualifier, or
`clap:<descriptor-id>`. If the instrument or insert changes to a different receiver,
the clip stays visible and inactive. Restore the original plug-in to
reactivate it, or capture a control on the current plug-in. The source
validator reports inactive bindings so editors and tools can identify them.
Use `hold` for hosted controls. For CLAP and VST3, use normalized values
from 0 to 1 or 0% to 100%. LFO and value mapping are unavailable on these lanes.

## Saved plugin effect state

An external insert accepts `state_hex` (or the format-specific
`vst3_state_hex`, `vst2_state_hex`, `clap_state_hex`, `au_state_hex` or
`lv2_state_hex`) as a quoted hexadecimal string. It restores the plugin's
opaque state before applying numeric control overrides. This preserves settings
that the plugin does not expose as numeric parameters, such as custom curves.
State aliases share one last-write-wins value. The instrument preset's bounded
decoder and identity/integrity envelope checks also apply to inserts.

Use `state_file` or the corresponding format-specific `*_state_file` to keep a
large state in a separate file. Relative paths resolve from the project
directory. Save As collects these files with the other project media. Missing
files, corrupt state, and native restore failures stop the render and identify
the affected insert.

For VST3, `vst3_state_file` also accepts a `.vstpreset` file for the selected
plugin class. OpenCompose restores its processor state before applying the
project's parameter overrides. A plugin that supports separate controller state
also receives its saved controller settings.


## Low-frequency oscillators

At 120 quarters per minute a quarter lasts half a second. Both clips below therefore repeat twice per second. Change tempo and only the musical period follows. Choose exactly one positive speed. A period needs a musical duration.

```ocp
@project
  tempo: 120
@clip pulse | automation: bus(sound).fx1.factor, mode: lfo, rate: 2Hz
  @0 0.5
  @0.5 1
  @1 0.5
@clip sync | automation: bus(sound).fx1.factor, mode: lfo, period: q, phase: 90deg
  @0 0.5
  @0.5 1
  @1 0.5
@bus sound
  effects:
    - gain: factor=1
```

| Option | How to choose |
|---|---|
| `phase:` | `90deg` and `0.25cycles` start a quarter cycle in at the start of the placement. The phase wraps each cycle and continues across placement repeats. Formatting writes degrees. |
| `clock:` | `free` or `transport` selects the time source |
| `retrigger:` | `off`, `note` or `transport` selects the restart event independently of the clock. A repeat alone adds no restart |
| `random:` | Use `fixed` or `occurrence` together with a `seed:`, or omit both |

```ocp
@clip variation | automation: bus(sound).fx1.factor, mode: lfo, period: q, phase: 0.25cycles, clock: transport, retrigger: off, random: fixed, seed: 17
  @0 0.5
  @1 1
```

The last example shows settings you can save. For playback omit `clock`,
`retrigger`, `random`, and `seed`. LFO playback also rejects `hold` and
placement offsets.

## Control links {#control-links}

Use a MIDI CC control link to drive an automatable parameter on a built-in
bus insert. This project maps CC 74 on MIDI channel 1 to the first crossover
of a four-band compressor. The link maps the formula's normalized result
across the crossover's range in Hz. Until you send the controller value, live
playback uses the authored value. Offline renders also use the authored value.

```ocp
@project "Crossover sweep"
@preset voice | source: builtin, plugin: "builtin.open_synth"
@bus routed
  effects:
    - multiband: band_count=four_bands
@clip line
  - lead | preset: voice, routes: [routed]
    @0 C4 q
@track Lead
  clip: line [0 - 1q]
@control_link sweep | from: cc(74, 1)
  -> target: bus(routed).fx1.crossover_1, formula: linear, smoothing: 20ms
```

You can save declared control sources, other link targets and link amounts.
Playback preparation reports those forms as unsupported. For signal-driven
ducking, use a [sidechain](mixer-routing.md).

### Formulas

The formula is one of a fixed set of names, each with a documented mapping.
Every result is clamped to the normalized 0..1 parameter domain.

| Name | Input | Mapping |
| --- | --- | --- |
| `linear` | normalized 0..1 | `y = x` |
| `inverse` | normalized 0..1 | `y = 1 - x` |
| `exponential` | normalized 0..1 | `y = x²` |
| `logarithmic` | normalized 0..1 | `y = √x` |
| `midi_unit` | raw 0..127 | `y = raw / 127` |
| `midi_centered` | raw 0..127 | triangle peaking at 64: `raw/64` below, `(127 - raw)/63` above |

Reserve the last two formulas for MIDI CC. For the other four normalize CC as `raw / 127`.

### Smoothing

Each target is smoothed on its own by a one-pole filter. Effect lane links
move the target every sample, after the source lane's smoothing and the
target's formula:

```
coefficient = 1 - exp(-frames / (seconds * sample_rate))
value += (goal - value) * coefficient
```

At `0 ms` the coefficient is 1, so the target takes the mapped value at once.
One time constant covers 63.2% of the remaining distance.

### Learn and last tweaked

In the editor you arm learn for one target with **Learn CC**. The next CC
creates a link for that controller with exactly one row for the target. Learning
the same target again keeps that row and its settings and adds no new row. A
link with no rows left is removed. The panel remembers the parameter you moved
last, so **+ last** binds it to an existing control in one action, and
**Learn CC** binds it to a new CC.

## Compact exponential segments

```ocp
@bus motion
  effects:
    - gain: factor=1
@clip rise | automation: bus(motion).fx1.factor
  @0 0.2 curve=exponential curvature=-4
  @8 0.8
@track "Gain"
  clip: rise [1:1 - 3:1]
```

For progress `u` in `[0,1]`, the shape is
`E(k,u) = expm1(k*u) / expm1(k)`. At `k=0`, it is exactly `u`.
Positive coefficients accelerate towards the destination; negative coefficients
move earlier. The schema owns the finite coefficient range, currently `[-64,64]`.
The existing `smooth` curve and its `tension` retain their previous meaning.
An omitted curvature is zero; supplying curvature on another curve is invalid.

A mirrored exponential uses three anchors: one at each endpoint and one at the
midpoint. Give the first half coefficient `k` and the second half `-k`.
Restriction to a fraction `[a,b]` of an exponential segment is exact with the
sampled endpoint values and coefficient `k*(b-a)`; a crop crossing a mirrored
midpoint keeps that midpoint. No stored phase window or dense approximation is
needed. Source-format importers must translate incoming/outgoing anchor
conventions before storing these segments.

### Moving delay read positions

Enable `interpolate=true` on a delay when a time curve should scan its
buffer continuously. This is useful for tape slowdown, pitch sweeps, and
moving between earlier beats of an input loop. Set both channels to the same
curve for stereo-linked motion and set feedback to zero when you only want
to replay the input. For example:

```ocp
@bus motion
  effects:
    - delay: time_l=1ms, time_r=1ms, feedback=0%, mix=100%, interpolate=true
@clip left | automation: bus(motion).fx1.time_l
  @0 1ms
  @1 126ms
@clip right | automation: bus(motion).fx1.time_r
  @0 1ms
  @1 126ms
@track "Sweep"
  clip: left [1:1 - 1:2]
  clip: right [1:1 - 1:2]
```

Ramp between taps to avoid a click. Use a separate fader clip to shape the rhythm.

For tempo-synced echoes, set `tempo_sync=true` and write `quarters_l` and
`quarters_r` as fractions of a quarter note. The taps follow tempo changes.
Each tap holds at most two seconds. A delay used without a transport assumes
120 BPM.

```ocp
@bus echoes
  effects:
    - delay: tempo_sync=true, quarters_l=0.75, quarters_r=0.75, routing=ping_pong, feedback=45%, feedback_filter=low_pass, feedback_cutoff=2400Hz, mix=100%
```

Stereo keeps independent channels. Mono averages the input before the two
taps. Swapped exchanges the wet outputs. Ping Pong exchanges the feedback
channels, so the first echo stays on its input side and later echoes alternate.
The feedback filter shapes later echoes after the first tap. Use `dry_gain`
and `wet_gain` to scale their respective Mix outputs. For independently set
dry and wet levels, start at `mix=50%` and set each gain to twice its desired
output level.

## Editor and engine controls

These controls operate on prepared score lanes in the editor. A sampler, instrument or insert must support the parameter before a gesture can drive it. Check the stored clip after editing. A playable lane does not imply support for recording or exporting that parameter.

## Reading a lane back

`oc_dsl::automation::value_at` is the single evaluator. It compiles a lane's
points against the project clock and returns the value at a quarter-note
position, covering the supported curves, per-point tension, the LFO phase and its
cycle controls. It returns no value wherever the lane writes nothing: on a muted
lane, before the first point of a whole-timeline lane and outside a clip's span.
The renderer samples the same curve code. Continuous envelope segments
(including continuous pitch-bend lanes) interpolate along elapsed time resolved
through `ProjectClock` rather than raw beats or MIDI ticks, so playback,
`value_at` readback, lowering ownership validation, and Standard MIDI File
export follow the same curve across tempo changes. Only the one-pole smoother
and the LFO's sample clock hold state, and they stay in the renderer. A lane's
smoothing therefore applies to what the renderer outputs; the value that
`value_at` returns is the unsmoothed target.

The GUI reads lanes through `automation_value_at(target, lane_param,
lane_index, position_beats)`. The command answers with one of two things:

- the driven value, in the effect's own unit, or as the normalized 0..1 position
  for a patch or hosted-plugin lane;
- the reason no lane drives the control: the target has no lane, the parameter
  names more than one lane, the owner is muted, the lane is muted, the
  transport is stopped, or the playhead is outside what the lane writes.

When there is no driven value, panels show the stored value. A driven control
gets a badge and a dashed ring, which disappear when the lane stops driving it
or when you drag the control.

## Writing automation

**Write automation** is a toggle in the toolbar's **Transport settings**
popover. The same action is a registry command, so you can rebind it and run it
from the command palette. It is a single arm for the whole session. The
OpenSynth editor, the device rack knobs and the hosted-plugin parameter panel
all read it. The arm is session state and is never written to the project, the
DSL or a saved file.

With the arm on, dragging a knob records a curve:

- While the transport rolls, the writer takes a sample on every transport poll
  (about 20 Hz) and on every pointer move, then snaps each sample to the
  timeline grid. Each grid cell keeps the last value that landed in it. Holding
  the knob still records a flat line; a slow move records a curve.
- While the transport is stopped, the same gesture writes one point at the
  playhead.
- A press that never changes the parameter writes nothing.

A drag is one undo entry, labelled `write automation`, however many points it
writes. A drag that writes no point adds no undo entry and does not mark the
project as changed.

## The timeline row

Choose **Show automation** in a track's menu to unfold the automation rows under
that track. Bus and master lanes appear after the last track lane, under a strip
that names the owner, because those owners have no track header. A row shows
every lane of its owner, whether effect, patch or control lane, and labels the
target kind, so a `pluginparam_…` name reads as the parameter it encodes.

You author points in the row:

- Double-click to add a point at the snapped position.
- Drag a point to move it on both axes; a ghost shows the new position.
- Press `Delete` to remove the selected point.
- Open the point menu to pick one of the supported curves or set a tension.

Each of these is one command and one undo entry. A drag writes once, on release.
On a muted lane, every one of these edits is refused with
`This lane is muted.` You may move a point outside the lane's span, because the
span limits when the lane writes, and points outside it still shape the curve.

The row's vertical axis is the range the lane's target accepts. You can place
the first point anywhere in that range, and a drag stops at its edges. An effect
lane reads the range from its device schema, a `pluginparam_` lane from the
patch table's physical domain, and a `volume` or `pan` lane from the mixer's
gain or pan range. A target with no known range, such as a hosted plugin or a
control the device table does not list, scales to the points the lane holds.

**Delete** in the row menu and the **Delete lane** button on the device rack's
lane row both call `remove_automation_lane`, so you can delete any lane, with or
without a span. Deleting a lane that is playing removes it from the next graph,
and undo restores it.

## Touch override

While the transport streams, dragging an automated parameter takes it over: the
value under your hand wins and the lane is suppressed. When you release, the
parameter returns to the lane through a fixed 20 ms crossfade, so even a 20 dB
jump does not click. The crossfade length cannot be changed. A touch is live
state and never edits the project. It writes no lane point and changes no
declared value, and offline rendering always evaluates the lane as authored.

The rule is one function in `oc-engine::touch` (`TouchLane::plan`), shared by
effect-parameter lanes and gain clips. The GUI shows a touch as an
accent ring on the knob. Only an effect parameter that a lane actually addresses
is taken over. Any other parameter is edited as usual.

A held touch suspends the lane's one-pole smoother as well as muting the lane.
The lane keeps its clock, but its filtered value stays at the last sample the
lane owned, so the smoother cannot drift towards the curve while your hand holds
the parameter. On release, the 20 ms crossfade blends your value into the lane's
resumed output, and from there the lane's own smoothing time constant carries
the value to the current curve value. The crossfade only hands the parameter
back and adds no smoothing of its own. A 100 ms lane still takes 100 ms to reach
a target that moved during the hold, and the fade stays 20 ms at every lane
setting.

## Choosing a curve

For a segment from `a` to `b`, compute normalized progress `u` and interpolate `a + (b − a) × f(u)`. Values stay in the target's unit. For a step change use `curve=stairs` on the point before the jump.

| Curve | Shape | Use |
|---|---|---|
| `linear` | `u` | Constant speed |
| `stairs` | 0 until the next point | Discrete value |
| `half_sine` | `(1 − cos(πu)) / 2` | Flat ends |
| `smooth` | Smoothstep with `tension` | Rounded approach |
| `exponential` | `E(k,u)` above | Early or late transition |
| `bezier(x1, y1, x2, y2)` | Cubic easing with two control points | Custom transition |

The default `mode: envelope` describes a single curve. A `recorded` clip represents captured values. A repeating `lfo` uses `amount:` for depth. For playback, use a continuous parameter that supports the curve. A fader cannot play a repeating oscillator or a smoothed envelope. Write `curve=bezier(0.25, 0, 0.75, 0)` on a point to shape the segment leaving it. Each coordinate must be between 0 and 1, inclusive. In a mapped envelope, interpolation precedes the mapping. On a fader, the curve interpolates the converted linear gain.

In the clip editor, select the anchor at the start of a segment and choose **Bézier** from **Curve**. Drag either handle or enter its exact time and value coordinates, then select **Apply**. The coordinates are relative to the segment, with its start at `(0, 0)` and its end at `(1, 1)`. When you drag a handle on an existing curve with no other changes in progress, the editor applies the shape on release. Press **Escape** during a drag to discard the preview.

```ocp
@bus sound
  effects:
    - trim | gain: factor=1
@clip wave | automation: bus(sound).fx(trim).factor, mode: lfo, rate: 2Hz
  @0 0.2
  @0.5 1
  @1 0.2
@track "Motion"
  clip: wave [1:1 - 3:1]
```

Connect an instrument to `sound` to hear this example. To diagnose a flat control, verify the target, the active placement, the units and the mute state. A point without a position, a repeated writer for the same target or a position after a held pass can prevent preparation.
