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
| [`PatchDocument`](../api/oc_synth_core/synth/document/struct.PatchDocument.html) | A portable voice state with metadata and optional sibling sample files. |
| [`SamplerPatch`](../api/oc_synth_core/sampler/struct.SamplerPatch.html) | Sample regions, loop modes, velocity curves and the amp envelope for `source: sample`. |
| `WaveformPreview`, `waveform_preview` | One-screen preview data for the patch editor. |

## Depends on

`oc-dsl` (parameter values), `oc-dsp` (filter kernels and the shared biquad
code), `oc-synth-fx` (the rack after the voice sum) and `oc-device-schema`
(parameter contracts).

For continuous wavetable reads between two frames, the oscillator computes
each interpolation coefficient once for both frames. It keeps independent
sums in the same order as the scalar read. Built-in tables receive a cyclic extension
after decimation so reads across a frame boundary stay contiguous. Imported
tables retain their original polyphase reader and delay compensation.

An oscillator resolves the combined sync factor and pulse-width correction
when it prepares the two warp slots. Unison members reuse those values and
retain separate phases. A voice without active modulation routes skips
matrix evaluation. Routes that change warp settings prepare the corresponding
values again. Fixed unison weights and channel gains are prepared when
their controls change. Width modulation still updates the active spread.
An immutable offline note program can omit unused LFOs after checking the
voice and rack routes. Live processing and parameter events keep the clocks
available for later edits.

The offline renderer can start a voice while the engine measures its level.
It holds at most three seconds of stereo samples after the FX rack in double
precision. Their storage and the corresponding output together fit within
the original output allocation. The same master gain and soft clip then
finish the prefix before the remaining frames render. Parameter changes
require the trim before processing starts.

## Rules

- Realtime: no allocation, no locks and no threads after construction. The
  renderer parallelises across tracks; it never parallelises a voice.
- The FX rack runs after the voice sum and before the output soft clip. A new
  effect belongs in `oc-synth-fx`, not here.
- Do not add hosting. Loading a plugin, scanning a bundle or drawing a plugin
  editor belongs in `oc-host`.
- Patch parameter names are an ABI. A rename needs a migration in
  `oc-synth-import` and a note in the DSL chapter.
- A patch never silently substitutes a factory wavetable for a missing custom
  one; the packaging step must say so.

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
The fractional step carries across block and tempo boundaries. Offline
rendering polls cancellation at least once per 16,384 skipped frames.

## API

[`api/oc_synth_core/`](../api/oc_synth_core/index.html).
