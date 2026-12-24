# Built-in devices

OpenCompose ships a library of 34 built-in mixer devices. The engine, the GUI
device picker, and `ocp devices list` all share the same catalog, so any device
listed in one place is available in all of them.

To add a device in the GUI, press `+` in the device rack. In the DSL, add an
entry under `effects:`:

```ocp
@bus drums
  effects:
    - compression: ratio=3:1, threshold=-12dB, attack=5ms, release=80ms
```

## Writing parameters

A parameter value is a bare number or a number with its unit (`dB`, `%`, `Hz`,
`ms`, `s`, `ct`). A parameter name the device does not define is a render
error.

`bypass=true` on any entry takes that device out of the chain and leaves its
controls as they are; see [Effects](dsl.md#effects).

Route an external key to `drums.fx1.sidechain1` in the sending output's `routes:` list. The detector receives that signal without adding it to the mix. See [Mixer routing](../mixer-routing.md).

### Connect a detector and automate a plugin

In the clip editor, add a route from the sending output and choose **Connect
sidechain**. Choose an insert on a bus, the master, or an instrument
output, then select its key input. Look for instrument inserts under their
output name or port number. Keep the normal send to hear the source as well.
Several sends can feed the same detector, and a hosted insert can listen to one
selected key port at a time. Inspect the inputs again after changing the device
or its audio configuration.

For a hosted instrument or main-output insert, select a parameter from the
list in the clip editor. For a bus or master insert, open **Mixer**, select
the channel, and expand the insert. In a supported CLAP or VST3 editor you can
also choose **Pick parameter** and move the control. Choose **Create automation
clip** to hold the captured value over the loop selection or current bar. CLAP
and VST3 bind by plugin and control ID. For VST2, Audio Units, and LV2, pick a
uniquely named control from the list. Instrument automation uses a 0–1 range,
as do CLAP and VST3 inserts; VST2, Audio Unit, and LV2 inserts use the plugin's
own units. A shared clip applies its instrument automation to all its
placements—make a placement independent first to change only that performance.
Replacing the plugin leaves the curve inactive until the original target
returns. Undo removes the placement and its definition together.

### Fractions and percentages

For compression and multiband, `mix=0.4` and `mix=40%` both mean 40% wet.
The same rule applies to automation points. Writing `0.4%` gives a fraction of
`0.004`. For controls scaled from 0 to 100, such as reverb mix, use `40%`.
The editor displays both kinds as percentages.

Use bare fractions for fractional OpenSynth controls. The synth patch reader
and the instrument automation editor have their own unit conventions.

### Which controls can be automated?

Set the following on the device itself. They change the processing path, so
the mixer prepares the new path and aligns it with the rest of the project.
Automation clips and control links cannot target these settings.

| Device | Static setting |
|---|---|
| Dynamic EQ | `oversample_fir` |
| De-esser | `band_processing` |
| Limiter | `true_peak` |
| Multiband | `phase_mode`, `band_count`, `slope` |
| Tuner | `mode` |

You can still automate lookahead. The mixer reserves 20 ms for an automated
compressor, limiter or multiband lookahead, and 15 ms for the de-esser. Turning
the knob moves the detector within this delay. A compressor's automated
`max_lookahead` also reserves 20 ms. These reservations keep parallel signals
aligned throughout a sweep.

Breath Split, Resonance and Tuner can bypass processing at certain settings.
When a lane or link can enter or leave bypass, the mixer keeps the processing
history and delays the dry signal to match.

## Which device to use

| Device | DSL keyword | What it is | Use it when |
|---|---|---|---|
| Gain | `gain` | Fixed linear gain (`factor`). | You need a level trim and nothing else. |
| Parametric EQ | `eq` | Three-band EQ: low shelf, mid bell, high shelf. | You want quick tone shaping with a fixed layout. |
| Passive EQ | `passive_eq` | Coupled bell and shelf low and high bands, with tilt and air shelves. | You want a program EQ with coupled controls. |
| Dynamic EQ | `dynamic_eq` | Twelve bands plus low and high cuts, each band optionally dynamic. | A frequency range only needs changing when it gets loud. |
| Compression | `compression` | General compressor with a sidechain input and a filtered detector. | You control dynamics, glue a bus or duck against a kick. |
| Multiband Compander | `multiband` | Two to four bands with per-band compression and crossover control. | A single compressor would pump or dull one band. |
| De-esser | `de_esser` | Band-split or wide-band sibilance control. | Vocals or cymbals have harsh `s` and `sh` sounds. |
| Leveler | `leveler` | Control-rate loudness riding with a gate. | You want an even performance without flattened transients. |
| Opto Compressor | `opto` | One-knob optical compressor. | You want smooth, program-dependent leveling on vocals or bass. |
| FET Compressor | `fet` | Field-effect feedback compressor whose `bias` sets the ratio. | A vocal or bass should take on more color as it compresses. |
| Limiter | `limiter` | Lookahead peak limiter with true-peak detection. | You catch peaks on the master or a bus. |
| Gate | `gate` | Downward expander with threshold, hold, and range. | You remove bleed or tighten a noisy source. |
| Saturator | `saturator` | Drive and mix. | You add weight or harmonics without changing the level much. |
| Iron | `iron` | Transformer-style asymmetric saturation with a band limit. | You thicken the lows and add harmonic density. |
| Distortion | `distortion` | Drive, tone, and output. | You want audible color and edge. |
| Transfer Shaper | `transfer_shaper` | Editable level-to-level transfer curve with dry/wet blend. | You want custom waveshaping or soft clipping curves. |
| Reverb | `reverb` | Algorithmic room with damping and filters. | You want a usable space from a short set of controls. |
| FDN Reverb | `reverb_fdn` | Long-form reverb with space, decay rate, brightness, character, and distance. | You want to shape the space as well as its length. |
| Delay | `delay` | Stereo delay with independent left and right times. | You want echoes and rhythmic space. |
| Chorus | `chorus` | Modulated doubling. | You add width and motion to pads, guitars, or vocals. |
| Flanger | `flanger` | Short modulated delay with feedback. | You want sweeping jet tones. |
| Phaser | `phaser` | Modulated allpass notches. | You want gentler motion than a flanger gives. |
| Frequency Shifter | `frequency_shift` | Linear Bode-style frequency shifting (Hz). | You want metallic detuning, harmonic shift, or subtle stereo motion. |
| All-pass Phase Section | `allpass` | First-order all-pass phase and group-delay stage. | You want to rotate phase without changing magnitude. |
| Vocoder | `vocoder` | Stereo filter bank driven by the envelopes of its input or a sidechain. | You shape a synth with speech, percussion, or its own spectrum. |
| Stereo Width | `stereo_width` | Mid/side width; 100 % leaves the signal unchanged. | You widen a stereo source or fold it to mono. |
| Stereo Matrix | `stereo_matrix` | Four signed channel gains and up to 500 ms of offset between channels. | You cross-mix, invert, swap, or offset the two channels. |
| Doubler | `doubler` | Short detuned delay voices with a focus high-pass. | You thicken a vocal or guitar and keep the low end mono. |
| Air Exciter | `exciter` | Synthesized air band from existing upper-mid content. | You add openness without an EQ shelf. |
| Ducked Send | `ducked_send` | Reverb return reduced by the dry signal. | You want a space that stays clear of the lyric. |
| Resonance Suppressor | `resonance` | Spectral dynamics that cut narrow resonances. | A ring, whistle or boxy tone follows the notes. |
| Tuner | `tuner` | Scale-snapped pitch correction with PSOLA resynthesis. | A vocal take needs tuning without a formant shift. |
| Breath Split | `breath_split` | Linear-phase split with a periodicity detector. | You reduce or lift breaths without gating the take. |
| Plosive | `plosive` | Low-band burst detector driving a dynamic low shelf. | You remove `p`, `b`, `t` and `k` thumps without thinning the vowel. |

`ocp devices list --json` prints the full parameter list of every device.
When a parameter has `"static_only": true`, set it on the insert. Exclude it
from automation and control-link pickers.

Place the vocoder on the carrier track or bus. Assign a sidechain to use
another track as the modulator. With no sidechain, the input supplies both
signals. Choose between 12 and 48 bands and use Attack and Release to control
how closely the envelopes follow the modulator. Mix blends in the dry
carrier. Output Gain trims the wet signal.

Stereo Matrix feeds each output from both inputs. The two direct gains default
to 100% and the two cross gains default to 0%. Negative gains invert the
contribution. A negative `offset` delays the left channel and a positive offset
delays the right. Use `delay_before_matrix=true` to delay the input before mixing.
The default delays the selected output. Offsets are rounded to the nearest
sample frame and do not add latency compensation to the other channel.

## Dynamics

Compression is the general-purpose compressor. Its controls are `threshold`,
`ratio`, `attack`, `release`, `knee`, `range`, `makeup`, `lookahead`,
`max_lookahead`, `detector`,
`detector_hpf`, `stereo_link`, `hold`, `auto_release`, `auto_makeup` and `mix`.
Write `ratio` as `3:1`.

Use `detector=peak` (default) to catch short transients or `detector=rms` to
respond to sustained energy. RMS averages squared levels with a 10 ms time
constant on each channel after detector filtering and before stereo linking.
Switching between the two blends the detector levels over 10 ms.

Six optional detector bands (`sidechain_eq1_on` to `sidechain_eq6_q`) filter
the signal the detector reads and leave the audio alone. For example, set
`sidechain_eq1_type` to `high_shelf` at 6 kHz with `sidechain_eq1_gain` at
12 dB and the compressor acts like a de-esser. A `low_cut` band keeps bass out
of the detector. The bands are off by default, so a project that does not set
them renders unchanged.

Multiband splits the signal into `band_count` bands (`two_bands`,
`three_bands`, `four_bands`) at `crossover_1..3`, with `slope` (`6db` to
`48db`) and `phase_mode` (`minimum`, `dynamic`, `linear`). Use an automation
clip to move an active crossover in Hz. Two bands use the first crossover,
three use the first two, and four use all three. Minimum and Dynamic smooth
the sweep. Linear checks the target every 512 input frames. It prepares the
filters for one interval and blends the change over the next. Each interval
lasts about 11 ms at 48 kHz. Very short changes between checks can be missed.
Moving a crossover keeps the device delay and any sound still passing through
the filters.

Each band has
`enabled`, `threshold`, `range`, `ratio`, `attack`, `release`, `knee`, `makeup`,
`lookahead`, `solo` and `mute`. To lift quiet sounds, set `threshold_below`
and `ratio_below` on the band and use a positive `range`. For example,
`band1_threshold_below=-40dB, band1_ratio_below=2, band1_range=6dB`
limits the lift to 6 dB. At partial `mix`, the dry and processed bands
share the same crossover phase. Zero mix returns the original input with
the device delay.

- A static `lookahead` of zero adds no delay beyond the crossover. All bands
  share the device delay. A band's own `lookahead` moves its detector tap
  within that delay.
- `solo` auditions one band by dropping the others from the sum. `mute` always
  wins over `solo`.

The band detectors and the external key are described in
[Multiband compander](../multiband.md).

De-esser uses `threshold`, `range`, `attack`, `release`, `high_frequency`,
`low_frequency`, `band_processing` (`wide_band` or `split_band`), `stereo_link`
and `lookahead`. It also has these analog modes:

- `threshold_mode` (`absolute` or `relative`) with `relative_threshold`.
  Relative reads the band against a slow program level.
- `detector` (`sidechain` or `in_band`). In-band moves the detector after the
  split.
- `sibilance_band` (`auto`, `5_khz` to `9_khz`). A fixed band moves the
  sidechain corners and the split together.
- `band_estimation` (`off` or `learn`) and `band_override` (Hz). `learn` finds
  the band from the take.
- `segment_detection` (`off` or `on`). `on` limits the reduction to sibilant
  segments.

The defaults match the shipped device. The modes are documented in
[De-esser modes](../deesser-modes.md).

Limiter has these controls:

- `ceiling`, from −12 to 0 dB.
- `release` and `release_mode` (`fast`, `auto`, `punch` or `sustain`).
- `lookahead`, from 0 to 20 ms.
- `true_peak`, on by default. This requires at least 94 frames of delay
  (about 1.96 ms at 48 kHz) even with lookahead set to zero. For zero delay,
  turn off true peak and leave lookahead at a static zero.
- `oversampling`: `4x`, `8x` or `16x`. 4x is the default and keeps the
  original detector.
- `link`, from 0 to 100 %. At the default of 100 % one detector drives both
  channels; at 0 % each channel is limited on its own level.

The delay alignment compensates the lookahead, so a limited master stays in
time. Release styles and measurements are in [Mastering limiter](../limiter.md).

Gate is a noise gate with `threshold`, `attack`, `hold`, `release` and `range`.

Leveler rides gain at control rate. Its controls are `target` (the loudness to
aim for), `speed` (dB/s), `range`, `window` (the loudness integration time),
`gate` and `gate_release`. It keeps the crest factor of the source.

Opto is the optical compressor. `peak_reduction` sets how hard it works, and
`release` and `makeup` complete it. See [Vocal compression](../vocal-comp.md).

FET takes `drive`, `attack`, `release`, `output` and `bias` (0 to 100 %). The
bias sets the ratio position; the law is in
[FET compressor](../vocal-fet.md).

## EQ

Parametric EQ (`eq`) has a fixed three-band layout: `low_freq`, `low_gain`,
`mid_freq`, `mid_gain`, `q`, `high_freq` and `high_gain`.

Passive EQ (`passive_eq`) has these sections:

- A low boost bell and a low cut shelf that share one corner (`low_freq`,
  `low_boost`, `low_cut`).
- A high bell (`high_freq`, `high_boost`, `high_q`).
- A high shelf cut (`high_cut_freq`, `high_cut`).
- A `tilt` around 1 kHz.
- An `air` shelf (`air_freq`, `air`).

Dynamic EQ (`dynamic_eq`) has twelve identical band slots plus dedicated cuts.

- Each band has `enabled`, `solo`, `channel` (`stereo`, `mid`, `side`, `left`,
  `right`), `type` (`bell`, `low_shelf`, `high_shelf`, `low_cut`, `high_cut`,
  `notch`, `band_pass`), `freq`, `q` and `gain`. It can also set `dynamic`,
  `threshold`, `range`, `attack`, `release` and `sidechain`.
- Bell, notch, and band-pass bands can use a bandwidth in octaves, for
  example `band1_width=1.25oct` or `band1_width=1.25`. Zero (the default) uses
  Q. A positive width up to 8 octaves derives Q at the actual processing
  rate, including oversampling, within the device's Q range of 0.1 to 20.
  Omit the same band's explicit Q when setting a positive width.
- One sidechain source feeds every band that turns on its `sidechain`
  switch. The band's `channel` picks the component it processes.
- The cuts have `low_cut_enabled`, `low_cut_freq` and `low_cut_q`, and the same
  three for `high_cut`.
- `auto_gain` compensates the level.

In the GUI this device opens as a full curve editor (see
[The window](gui.md)); **Add band** turns on another slot.

For a static band, turn it on with its `enabled` control and set frequency
and gain separately. Each band's dynamic section is off by default.

## Saturation

Saturator has two controls: `drive` and `mix`. Iron adds a transformer stage
with `drive`, `bias`, `ceiling`, `low_freq`, `high_freq` and `output`.
Distortion has `drive`, `tone`, `output` and `mix`.

## Reverb, delay and modulation

Reverb has `decay`, `predelay`, `damping`, `mix`, `modulation`, `early_late`,
`stereo_width`, `low_cut` and `high_cut`. `predelay` runs from 0 to 300 ms, so
the wet signal can enter up to 0.3 s after the dry one. Use `decay=2s` to
specify decay time. Use time units on automation points too. A bare static
value such as `decay=0.7` sets loop feedback.
Set the reverb's character with `damping`, `modulation` and `early_late`.

FDN Reverb (`reverb_fdn`) has six measured decay bands and a six-band output
EQ.

- `space` is the size control. `decay` reads it back in ms (200 ms to 10 s).
- `brightness` (0 to 100 %) tilts the six decay bands. At 0 % the top end is
  dark, at 50 % the bands match the measured reference, and at 100 % the tail is
  flat and fully open.
- `character` carries the modulation and `distance` the early-reflection
  balance.
- `damping` (100 − `brightness`), `modulation` (equal to `character`) and
  `early_late` (100 − `distance`) are compatibility readings of those controls.
  Set one control of each pair. The stored fields are `space`, `brightness`,
  `character` and `distance`; a preset that carries both sides of a pair keeps
  the stored field.
- The other controls are `decay_rate`, `predelay`, `stereo_width` and `mix`;
  the six `decay_band1…6` trims (dB, default 0) with their placement
  (`decay_bandN_freq`, `decay_bandN_q`, `decay_bandN_shape`: `none`,
  `low_shelf`, `bell` or `high_shelf`); and the six-band post EQ
  (`post_eqN_freq`, `post_eqN_gain`, `post_eqN_q`, `post_eqN_shape`: `bell`,
  `low_shelf`, `high_shelf`, `low_cut`, `high_cut` or `notch`).

Design and measurements are in [FDN reverb](../reverb-fdn.md).

Delay has `time_l`, `time_r`, `feedback` and `mix`. Chorus, Flanger and Phaser
each take `rate`, `depth` and `mix`; Flanger and Phaser add `feedback`.

Phaser bounds the frequency of each stage after applying the sweep and
stage spacing. At lower sample rates the highest stages stop at 45% of
the sample rate so the feedback remains stable.

Flanger can average up to eight modulated voices. `delay` sets the low end of
the sweep, and `spread` varies each voice's delay, depth and rate.
`stereo_cross` sends part of the wet signal to the other channel; a negative
value inverts that part. `dry_gain` and `wet_gain` are signed trims on the two
branches, applied after `mix` sets their levels.

Stereo Width takes `amount` as a percentage from 0 to 200 %. At `100 %` the
signal is unchanged, `0` is mono, and `200 %` doubles the side signal. The
device panel shows it like any other control. The curve views for `eq` and
`passive_eq` and the spectrum analyzer for `dynamic_eq` are described in
[Parametric EQ curve editor](../eq-editor.md).

## Voice and vocal

Doubler has `voices`, `delay`, `rate`, `depth`, `detune` (cents), `focus` (a
high-pass that keeps the low end mono), and `mix`.

Air Exciter produces only the new high-frequency band. To keep the dry
signal, send a copy to a parallel bus and blend the return. Set `low_freq`
from 9 to 12 kHz and `high_freq` from 14 to 20 kHz. Both ranges include
their endpoints. Use `amount` and `character` from 0% to 100%, `drive` from
0 to 24 dB and `output` from −12 to +12 dB. Setting `amount` or `drive`
to zero silences the return.

Ducked Send has `predelay`, `depth`, `attack`, `release`, `threshold`, and
`width`. Route the dry key to the detector input.

Resonance Suppressor has `threshold` (prominence in dB), `depth` (maximum
reduction), `selectivity` (12 to 52 bands), `attack`, `release`, `mix`, and
`enabled`. It reports 48 ms of latency when active and 0 when bypassed. See
[Resonance suppressor](../resonance.md) for algorithm details.

Tuner (`tuner`) is a scale-snapped pitch corrector:

- `amount` runs from 0 to 100 %; at 0 the device is a clean bypass.
- `retune` controls correction speed from 10 to 300 ms.
- `key` and `scale` pick the target notes across twelve scales, from Chromatic
  to Blues.
- `mode` trades pitch range for latency: **Full Range** tracks down to 80 Hz
  (40 ms latency), while **Low Latency** starts at 120 Hz (20 ms latency).
- `enabled` toggles the device.

Pitch correction preserves vocal formants and avoids unnecessary retuning during
sustain. See [Tuner](../tuner.md) for detector details and measurements.

Plosive (`plosive`) detects low-frequency bursts (`p`, `b`, `t`, `k`) and
attenuates them with a dynamic low shelf without thinning vowels, adding zero
latency:

- `amount`: 0 to 100 % (0 is bypass).
- `threshold`: 2 to 24 dB burst rise (default 6).
- `frequency`: low-shelf corner from 80 to 150 Hz (default 120).
- `release`: 10 to 300 ms (default 40).
- `monitor`: audition the detected plosive band.

See [Plosive](../plosive.md) for detector design and measurements.

Breath Split (`breath_split`) separates breath sounds from voiced audio with
`breath_level`, `voice_level`, `threshold`, `smoothing`, `monitor`, and
`split_frequency` (1.5 to 6 kHz, default 2 kHz). At default settings it is a
zero-latency bypass. See [Breath split](../breath-split.md) for details.

A recommended vocal chain order is: tuner, leveler, clean-up EQ, plosive, breath
split, opto, de-esser, passive EQ, iron, resonance suppressor, doubler, exciter,
and space. See [Vocal chain](../vocal-chain.md) for the rationale and latency
budget.

## The device rack

Effects run in the order they appear in the rack, top to bottom. A new device
goes to the end of the chain. To change the order, right-click a slot and
choose **Move up** or **Move down**. Remove a device with the `×` on its slot
or **Remove effect** in the context menu. On **Master** and buses, the **Mixer**
inspector embeds the full device rack directly.
