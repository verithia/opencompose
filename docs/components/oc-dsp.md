# oc-dsp

The built-in device implementations: EQ, dynamics, time, colour and the vocal
and mastering processors, plus the shared kernels they use.

## What it owns

One module per device family, each implementing `oc_audio::AudioEffect`, and a
small set of shared primitives: biquads, the crossover, the sinc and Kaiser
kernels, the envelope generators, the SIMD kernels and the pitch detector. A
device reads its parameters by key, so `oc-device-schema` stays the single
description of what a control is called.

Because the devices are pure functions of their state and input, they are
tested per device, bit-identity tested across SIMD backends, and measured for CPU
cost through the `perf-tests` feature.

The 4× oversampler keeps all four phases of a stereo frame together in a
mirrored history. Interpolation and decimation retain the same summation
order across wraparound. On AArch64 with NEON, each interpolation accumulator
pairs the left and right channels. Both lanes add taps in scalar order with
separate multiply and add operations. Stereo delay and compressor taps resolve
their offsets once per processing block. The compressor shares conversions only
when the computed channel levels agree and evaluates the full curve near
the knee.

## Mixer delay and modulation

Chorus sweeps a stereo pair of taps about a 7 ms centre at shallow depths.
At deeper settings the centre rises with depth, keeping the shortest tap at
least one sample behind the input. Flanger sweeps forward from its minimum
delay through the full Depth setting. With multiple voices, Spread scales
the delay and sweep for each voice.

FDN Reverb stores early reflections in a mirrored stereo ring. The longest
tap sets the history length. Distance changes update read offsets without
discarding the earlier signal. The delay tanks update their input gains
along with the feedback coefficients when the decay changes.

Legacy Reverb applies predelay before splitting the input into early
reflections and the late field. Both histories advance at zero predelay or
zero early level, so changes use the current timeline. Comb modulation
moves to either side of each nominal delay within reserved history.

Delay, Chorus, Flanger and Phaser declare their wet ring-out for full renders.
The delay budgets include the longest tap, the configured feedback and
feedback-filter settling where applicable. Phaser uses the slowest poles
across its sweep. A prepared automation lane reserves the parameter's
supported range where that range can extend the tail.

## Audition history

For a cold audition, the processor reports how many input frames to replay
before the requested latency-compensated output. Saturator reports the exact
FIR support. Chorus reports its longest interpolated tap. EQ, Delay, Reverb,
Phaser, Compressor and Limiter estimate settling from their prepared filter,
feedback or detector coefficients. The direct-state estimate generally
targets a residual amplitude of 0.001 (−60 dB) relative to the original state.
This is a settling estimate, and the difference from continuous playback
depends on the prior signal and device settings.

The delay keeps its first wet tap and bounds the remaining echoes by the
sum of a geometric series at the configured wet gain. Only later taps
traverse the feedback filter. Reverb separates comb repeats from predelay,
tone filters and diffusion so gain detectors can settle while the combs fill.

The compressor budgets for its slowest gain release and for the time needed
to reach the sustained end of its release table. The limiter warms its gain
using the slowest configured release and allows one time constant for the
auxiliary Auto or Sustain program memory. Long program-dependent dynamics
can still differ from continuous playback. The audition estimate covers
audio output. Historical gain-reduction statistics reflect the replayed
frames.

For the multiband compander, you can audition static minimum-phase and
linear-phase splits with bounded replay. The minimum-phase estimate follows
the split and allpass sections in each band's signal path. Linear phase uses
the FIR support beyond its compensated delay. Each audible band budgets for
its detector and gain stages in order, with credit for its prepared lookahead
tap. The two-band dynamic mode uses the same split as minimum phase.
With three or four dynamic bands, the fast-to-slow energy ratio controls
extra alignment stages. That state, an active bypass fade, and crossover
or dynamics automation require replay from the origin.

Chorus and Phaser initialize their oscillator phase at the first input frame
of the replay. Legacy Reverb also aligns the modulation update clock and the
delay-line cursors. The graph checks whether authored controls preserve the
assumptions about static parameters and clock continuity. A device without a
history estimate requires playback from its origin.

## Key types

| Type | Role |
|---|---|
| [`Limiter`](../api/oc_dsp/limiter/struct.Limiter.html) | True-peak limiter; the master ceiling and the loudness passes use it. |
| [`BiquadFilter`](../api/oc_dsp/biquad/struct.BiquadFilter.html) | The shared filter primitive: `FilterType`, coefficients and state. |
| [`MultibandCrossover`](../api/oc_dsp/crossover/struct.MultibandCrossover.html) | Linkwitz-Riley split used by the multiband devices and the stem fallback. |
| [`ParametricEq`](../api/oc_dsp/eq/struct.ParametricEq.html) | The EQ behind `eq:` and the curve editor's bands. |
| `simd` | `SimdLevel`, `select`, and the vector kernels with a scalar fallback. |
| `kernel` | `sinc`, `kaiser`, `half_band_kernel`: the resampling and filter kernels shared with the synth. |

## Depends on

`oc-audio` (the effect contract), `oc-device-schema` (parameter names and
ranges), `serde` and `rustfft`. No engine, host or plugin crate.

## Rules

- No plugin hosting, no file I/O, no project parsing. A device receives
  parameters and buffers.
- Every device must be deterministic for the same input, state and parameters;
  the render gate depends on it.
- A parameter that is added to a device must be added to its schema in the same
  change, or validation and the fader both miss it.
- Allocate in the constructor only. A device's `process` runs in the realtime
  callback.
- Keep the scalar path working: the SIMD kernels must agree with it bit for bit,
  and the tests assert that.
- A new device family gets its own module, its schema entry and a test that
  fails if the device is absent.

## Crossover updates

`MultibandCrossover::configure` owns topology changes. The compressor and
Compander send frequency edits to `set_frequencies`. It stores the clamped,
ordered targets and leaves the filter histories intact. The Minimum and
Dynamic paths share the same frequency motion and section state conversion.
The Linear path owns its clock, preallocated responses and overlap buffers
in `crossover/linear.rs`. The compressor uses `linear_frames_until_update` to
consume sparse control events before splitting and preserves offsets into
the original block for the sidechain and all other lanes.

The host prepares the initial Linear response after setting the preset.
This pass uses the full transform to preserve the static reference samples.
During playback the splitter captures a target at each control boundary
and spreads the inverse transforms across four slots. The masks are real
and even. `Fft::inverse_even_prefix` folds the 16,384-point design grid into
a 4,096-point complex transform and recovers just the taps the window uses.
It shares the convolution plan and scratch. The grid and FIR length stay
fixed. Reset cancels unfinished work and invalidates any live response.
On Apple silicon the moving response can use an Accelerate double-precision
plan with private split-complex buffers. RustFFT supplies the portable plan
and the fallback if setup fails. Both inverse transforms include the same
scaling. The initial static coefficients still use the reference plan.

The processor reports its block-relative observation clock through
`AudioEffect::parameter_clock` for linear crossover frequencies. An
unsmoothed envelope writes at clock edges and at the boundaries of its
active span. Offline, successive clips on the same control can share
this clock when each starts at or after the preceding clip's exclusive
end. The engine checks this order once when it prepares the graph. This
includes the short interval that restores the authored value after a clip.
Overlapping writers, live touches on a shared control, control links,
LFOs, smoothers and hand-back fades keep their regular evaluation.
A new device has no clock by default. Clocked devices must give identical
output and final parameter values to dense writes even when a block
splits a sweep.

At the next boundary the splitter flushes pending input with the previous
response pair and installs the complete bank. Short blocks pack left and
right into the real and imaginary parts of one transform. A blend uses one
transform for each response. The convolution that fills a 256-frame head
returns only the outputs the caller has yet to receive. Earlier outputs
have already been evaluated directly. A caller without a preparation pass
or with a different first automation point pays for the initial design on
the first input block.

The initial design keeps the reference transform. Moving banks prepare
all but the highest band and recover that band from the delayed input
minus the others. They reuse the prepared SIMD transform scratch for
convolution. The output consumes only the prefix and overlap needed by
the current block.

The [crossover timing contract](../multiband.md#moving-a-crossover) applies
to one-frame processing, normal host buffers and offline renders. Tests check
the IIR state conversion against an independent integrator, the moving FIR
against two static responses, and authored sweeps against actual band energy.
Retuning must preserve latency, flush no audible history and allocate nothing.

## True-peak measurements

The limiter, export checks and decoded audio analysis use the same
`TruePeakDetector`. The detector and the output guard traverse each stereo
tap once and accumulate the interpolation phases side by side. Each writes
its incoming frame into both halves of a fixed ring so the entire filter
window stays contiguous through wraparound. Independent
channel pairs start with empty history. Offline analysis drains the final
interpolation window with silence and keeps decoded samples at full precision.
The limiter detector and its output guard use separate preallocated rolling
maxima. The input meters store linear peaks and convert them to dB on read.

For silent blocks, Phaser and Saturator check the actual filter history
before skipping signal math. Phaser advances its oscillator with the same
per-frame additions. Saturator keeps the FIR and dry-delay cursors aligned.
Feedback and pending impulses continue through the regular signal path.

## Exact references and portable laws

The DeEsser defaults, multiband pre-lookahead defaults and FDN brightness tests
retain exact sample-bit hashes for all twelve cases. Their verified inputs also
have exact hash anchors, so input-generation drift is distinguished from device
output drift. The five differing output references are selected only for native
`x86_64-unknown-linux-gnu` and `x86_64-pc-windows-msvc` builds. The original
references remain unchanged for `aarch64-apple-darwin`; other targets keep those
original assertions until their own references are independently verified.
This fallback is not a claim that unverified targets produce identical samples.

The Linux GNU and Windows MSVC references were captured with Rust 1.95.0 in
the ordinary native unit-test/debug profile, without DSP math changes. Every
input and output hash was reproduced against an independently preserved
same-target reference build before adoption. These references are not release,
performance-profile or all-toolchain guarantees. A compiler, math library or
optimization change requires the same independent comparison and response-law
validation before changing a reference.

CI runs these tests in the release profile as well, so a reference must also
hold in the build that ships. Code that feeds a pinned reference therefore
avoids results that depend on how the optimizer lowers math calls: the FFT plan
takes `cos` and `sin` of each twiddle angle as two opaque calls, because an
optimised build would otherwise fuse them into the platform `sincos`, which
rounds some twiddles differently.

| Case | Original / macOS ARM64 | Linux GNU x86-64 | Windows MSVC x86-64 |
|---|---|---|---|
| DeEsser split | `495ef0f3cc1ad463` | `6a7e629a8d273eb9` | `630c6fd606f274fb` |
| DeEsser split 6 kHz | `4a5b8c667bd518fc` | `6000d3d58afbaa9b` | `c4d5a87a005ad6e0` |
| Multiband linear, wet | `15811173f78c3d7d` | `e21ba3b04eb4d085` | `887bc703c73fd09b` |
| FDN brightness 0 | `40df18b6149b9969` | `bd908f081b01afb4` | `bd908f081b01afb4` |
| FDN brightness 75 | `cb804cf603856284` | `4c2cc4621b0986d3` | `4c2cc4621b0986d3` |

Rust documents unspecified, platform- and compiler-dependent precision for
[`sin`](https://doc.rust-lang.org/std/primitive.f64.html#method.sin),
[`cos`](https://doc.rust-lang.org/std/primitive.f64.html#method.cos),
[`exp`](https://doc.rust-lang.org/std/primitive.f64.html#method.exp) and
[`powf`](https://doc.rust-lang.org/std/primitive.f64.html#method.powf).
The devices' filter and feedback designs use these operations. That contract
precludes assuming universal bit identity; it does not establish the cause of
any particular mismatch. A hash difference alone says nothing about its audible
size or physical correctness.

Exact references guard preservation on a verified target. Portable tests remain
separate requirements: neutral and bypass sample identity, declared latency,
reset and block-partition determinism, crossover summation/response and slopes,
DeEsser reduction/phase laws, and FDN per-band decay and brightness laws. Target
selection changes none of those assertions and introduces no tolerance or
alternative production math.

## API

[`api/oc_dsp/`](../api/oc_dsp/index.html).
