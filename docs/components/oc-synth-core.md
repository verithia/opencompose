# oc-synth-core

The OpenSynth voice engine: oscillators, warps, filters, envelopes, the mod
matrix, the arpeggiator, and the sampler that shares the same voice path.

## What it owns

The synthesis itself. A track with a `builtin` preset renders through
[`OpenSynth`](../api/oc_synth_core/synth/struct.OpenSynth.html), which owns the
patch, the voice pool and the block-level processing. The sampler, the granular
and spectral sources and the arpeggiator are modules of this crate because they
feed the same voice path and must obey the same realtime rules.

The [project version](../versioning.md) governs the meaning of `SynthPatch`
controls. A separate storage number identifies the patch encoding. It never
selects a synth algorithm.

`PatchDocument` reads and writes portable version 2. Wavetables are embedded.
Each referenced sample must be a regular file beside the document. The loader
checks the document and resolves those names from its own directory. External
preset import projects a typed `SynthPatch` directly into editable controls
and keeps the source for state those controls cannot express.

## Key types

| Type | Role |
|---|---|
| [`OpenSynth`](../api/oc_synth_core/synth/struct.OpenSynth.html) | The polyphonic instrument: note events in, stereo audio out. Single-threaded by contract. |
| [`SynthPatch`](../api/oc_synth_core/synth/struct.SynthPatch.html) | The full parameter set, including the FX chain tree and the mod matrix. |
| [`PreparedSynthPatch`](../api/oc_synth_core/synth/struct.PreparedSynthPatch.html) | A patch with loaded source assets that can be shared by independent instruments. |
| [`PatchDocument`](../api/oc_synth_core/synth/document/struct.PatchDocument.html) | A portable voice state with metadata and optional sibling sample files. |
| [`SamplerPatch`](../api/oc_synth_core/sampler/struct.SamplerPatch.html) | Sample regions, loop modes, velocity curves and the amp envelope for `source: sample`. |
| `WaveformPreview`, `waveform_preview` | One-screen preview data for the patch editor. |

## Depends on

`oc-dsl` (parameter values), `oc-dsp` (filter kernels and the shared biquad
code), `oc-synth-fx` (the rack after the voice sum) and `oc-device-schema`
(parameter contracts).

For continuous wavetable reads between two frames, the oscillator computes
each interpolation coefficient once for both frames. It keeps independent
sums in the same order as the scalar read. Built-in, imported and sub oscillator
tables receive a cyclic extension after decimation so reads across a frame
boundary stay contiguous. The 16-tap reader shares coefficient differences
across voices and preserves the imported table's delay compensation.
At a fixed position in the built-in bank, the synth prepares both frame windows
for each mip level. Warps and pitch-dependent fades reuse these windows.

The built-in shape bank shares one table of prefiltered responses for levels
with at most 128 samples per cycle. The same finite impulse response kernel
evaluates both ends of each fractional delay interval during preparation.
The oscillator then interpolates those values. This keeps the cutoff bins,
phase resolution and pitch fades intact. The table takes less than 5 MiB
across all instances. Larger levels and user tables run the filter directly.

An oscillator resolves the combined sync factor and pulse-width correction
when it prepares the two warp slots. Unison members reuse those values and
retain separate phases. A voice without active modulation routes skips
matrix evaluation and uses control values clamped when the patch changes.
Routes that change warp settings prepare the corresponding values again.
The dry oscillator reads its waveform directly. All three oscillators call
the same multi-stage kernel when a warp slot is active.
Fixed unison weights and channel gains are prepared when their controls
change. Width modulation still updates the active spread.
The oscillator pitch and fine-tune routes feed only the selected oscillator's
phase advance. The oscillator applies its output-band gain guard after
combining the note, oscillator and unison pitch. With zero pitch modulation,
it reuses the cached ratio. Pan routes enter the same per-oscillator balance
stage as the static pan controls. A unison detune route updates the selected
oscillator's tonal voice spacing, reusing the static ratios when the offset
is zero. Imported sample layers with an oscillator slot keep separate stereo
sums for each owning voice, so its oscillator level route can scale the
layer before the voice enters the filter. Untagged sampler audio keeps its
original gain path.
An immutable offline note program can omit unused LFOs after checking the
voice and rack routes. Live processing and parameter events keep the clocks
available for later edits.

Glide reuses its smoothing coefficient until the time or sample rate
changes. Filter setup computes cutoff and key tracking when refreshing
coefficients for the selected model. An immutable
offline program prepares only the enabled filters. Live playback keeps the
second filter's coefficients ready for an enable event.

The offline renderer can start a voice while the engine measures its level.
It holds at most three seconds of stereo samples after the FX rack in double
precision. Their storage and the corresponding output together fit within
the original output allocation. The same master gain and soft clip then
finish the prefix before the remaining frames render. Parameter changes
require the trim before processing starts.

## Rules

- Realtime: no allocation, no locks and no threads after construction. The
  renderer parallelises across tracks; it never parallelises a voice.
- The FX rack runs after the voice sums and before the output soft clip.
  A patch with per-source sends accumulates each rack bus independently.
  A new
  effect belongs in `oc-synth-fx`, not here.
- Do not add hosting. Loading a plugin, scanning a bundle or drawing a plugin
  editor belongs in `oc-host`.
- Patch parameter names are an ABI. A rename needs a migration in
  `oc-synth-import` and a note in the DSL chapter.
- A patch never silently substitutes a factory wavetable for a missing custom
  one; the packaging step must say so.

For polyphonic OpenSynth patches without an arpeggiator or MPE remapping,
two notes can overlap on the same channel and key. The clip adapter marks
only the overlapping notes during its existing ownership check. The interpreter pairs their
attacks and releases using the same voice tokens as per-note pitch curves.
The sample layer releases only regions owned by that voice. Sustain and
one-shot rules still apply. MIDI receivers that release by channel and key
need separate channels for independent releases.

Preparing an OpenSynth sample layer loads its region table and audio before
instrument creation. Cloning a prepared patch shares those immutable assets.
Each instrument starts with its own voices, controllers and round-robin state.
The streaming graph also reuses decoded PCM across lanes through its build's
sample pool. Strict preparation reports an unusable sample bank as an error.

A mono legato voice preserves its envelope while its gate is open, including
under the sustain pedal. A note arriving during release starts a new attack.
If you release the top note while holding another, the voice returns to the
held note's expression and gate timing.

Changing either filter model clears that filter's topology state and uses its
new coefficients on the next frame. Continuous cutoff and resonance
modulation refreshes both filters every 32 frames.

Every note channel uses the patch's [bend range](../mpe.md) when decoding
pitch events. Only MPE members add the zone master's two-semitone bend.
Both bends track during release.

## Idle modulation

Rendering a silent span advances the same fixed-point LFO clock used for
active samples. Each cycle of a Chaos LFO advances its map by 32 steps.
The fractional step carries across block and tempo boundaries. An LFO rate
route changes each clock increment without resetting the accumulated phase.
Routes with steady inputs and immediate response keep the clock eligible for
bulk advancement. Time-varying routes replay their LFO source and slew history
through silence and when seeking from an earlier state. Offline rendering
polls cancellation at least once per 16,384 skipped frames.

The global matrix resolves macro dependencies in source-to-target order,
then supplies the effective macro values to the LFO clocks, voices and rack.
Time-varying or slewed macro routes run during silent history replay. A
row that closes a macro cycle is skipped before route evaluation.

An offline patch with fixed controls advances auxiliary envelopes only
when a voice or rack route reads them. A static rack still processes the
voice sum. Live controls and parameter events keep the full modulation
state. Each oscillator prepares its phase map when the warp settings
change and shares that map across the unison voices.

When an envelope destination is active, the synth evaluates its routes before
the voice's envelope tick. Envelope sources in these routes read the previous
sample, which gives feedback a defined delay. Other routes read the current
envelope output. The synth caches each envelope's normalized base controls
and converts the modulated controls for the current stage to phase advances.
Routes and their slew state use fixed-size storage.

## Dry note windows

For a fixed-tempo polyphonic program with a dry patch, you can use
[`try_render_note_window`](../api/oc_synth_core/synth/fn.try_render_note_window.html)
to request an exact source window by sample position. The synth follows the
original note order and advances the amplitude envelopes to determine which
voices reach the window. Those voices replay from their note-on positions
with their original identities, preserving the noise sequence, oscillator
phases and filter history. Free-running triangle LFOs without smoothing,
rise, delay or phase shaping use their absolute fixed-point clocks, even
through idle gaps. This lets a voice resume at the correct phase without
copying its audio to a later placement. Retriggered or stateful LFOs and
insert racks still require the ordinary renderer. So do routes that change
the amplitude envelope, because their modulation can change which released
voices survive into the window. Full render preparation sizes a modulated
amplitude release from the base release, the sum of possible route excursions
and the damping bound, subject to the render's tail budget.

For a fixed mono patch without clock modulation, a new attack after all
keys lift resets the oscillators and filters. With legato disabled every
attack resets them. The lifetime pass preserves the pitch of a releasing
voice by advancing the same glide calculation as ordinary playback.
The synth runs the connected phrase from the last reset in MIDI order,
including key returns, releases and events at the same sample.

You can use `SynthPatch::note_program_span` to rule out a dry source once all its
paired notes and releases have ended. For parallel rendering,
`SynthPatch::note_program_bounds` supplies the same span and the maximum
release length in frames. That bound includes key damping and the rounding
of each envelope tick. This check also applies when pitch depends
on an LFO and the source requires ordinary rendering inside its active span.

## API

[`api/oc_synth_core/`](../api/oc_synth_core/index.html).
