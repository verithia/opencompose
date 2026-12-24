# Mastering limiter

The stereo limiter in `crates/oc-dsp/src/limiter.rs` serves both the
`limiter` insert and loudness processing in `oc-engine`.

## Laws

### Detection

The program detector checks the original samples and interpolates between
them with a 32-tap Blackman-Harris windowed sinc at **4×**, **8×** or **16×**.
The phase count changes the time resolution. All three grids use the same
history. At full link the louder channel drives both gains.

A gain change can create a new peak between samples. In true-peak mode a
second stage checks the gain-shaped output using both 32- and 64-tap windows.
It skips windows whose maximum sample and coefficient bounds prove that
they are quiet enough. Otherwise it starts at 8× and refines to 16× when the
bound on intermediate phases reaches the guard threshold.

The file meter uses the 4× detector and flushes its interpolation history at
end of input. This captures peaks at the end of a file without appending
silence to the loudness measurement.

### Ceiling

The program detector uses 0.995 times the requested ceiling in true-peak
mode. The output guard can apply further reduction near the ceiling. The
result is an estimate for these interpolation filters. Other reconstruction
filters, resampling or a lossy codec can give a higher reading. Measure the
encoded file if a delivery specification sets a strict limit.

Sample-peak mode uses the requested ceiling directly and skips both
interpolation and the output guard. Select `true_peak` on the insert before
playback. Changing it requires a new delay compensation plan.

### Attack and lookahead

A static lookahead uses a monotonic deque to track the peak in the window.
At 48 kHz a 5 ms sample-peak lookahead gives 240 frames of early gain
reduction. In true-peak mode the two interpolation windows consume part of
the available time. The final 63 frames are reserved for checking the output.

Automating lookahead prepares a fixed delay and a tree of interval maxima.
Moving the detector reads a different interval of the existing history.
This preserves the release envelope and audio already in the line.

### Release

Four behaviours, all one-pole toward the lookahead peak (no hard clamp) and
all using the same `release` knob:

- **fast** — `τ = release_ms`. The gain returns toward unity at a fixed rate.
- **auto** (default) — `τ_eff = release_ms · (1 + 3 · program)` where
  `program = max(depth, memory, sustain)`:
  - `depth = clamp(GR / 12 dB, 0, 1)` — how far into limiting the current gain
    is,
  - `memory` — the peak depth, decaying with a 3 s time constant,
  - `sustain` — a 2 s rise / 3 s fall memory of the time spent over the
    ceiling.

  Deeper and longer limiting therefore lengthens the tail; a short transient
  releases quickly.
- **punch** — `τ_eff = release_ms · (1 + 1.2 · depth)`. Only the instantaneous
  gain reduction is used; programme duration is ignored, so a dense passage
  does not build a long tail. Isolated peaks still release fast.
- **sustain** — `τ_eff = release_ms · (1 + 5 · sustain)`. Only the duration
  memory is used; the current GR does not shorten the tail. A long loud
  passage stays slow after it ends, while a short transient never builds the
  memory in the first place.

The release remains monotonic in every style because the effective coefficient
stays in `(0, 1)`.

### Channel link

`link` (percent, 0…100, default 100) selects how the two channels share the
detector:

- **100 % (default)** — one detector chain runs on the linked peak
  `max(|L|, |R|, interpolated phases)` and both channels receive its gain.
- **0 %** — each channel runs its own detector chain (same lookahead window,
  same release programme) and its own gain, so a peak on one side never ducks
  the other.
- **Between** — the applied gains are blended in amplitude:
  `g_c = w · g_linked + (1 − w) · g_own,c` with `w = link / 100`. At 50 % a
  channel that is not limiting keeps half of the linked reduction.

The lookahead window, the attack and the release programme are per chain, so an
unlinked channel still opens early and releases with the selected style. The
oversampled interpolation is computed once per frame and shared by all three
chains.

The meter reports the greater reduction applied to the two channels and
includes the output guard. The input peak drives the ceiling margin.
`latency_samples` is independent of `link`.

Link controls both the transient and the release. The detector uses peak level.

### Latency

Static lookahead in the range 0 to 20 ms converts to whole frames by
rounding down, with at least one frame for a positive setting. Sample-peak
mode accepts a static zero. True-peak mode requires at least **94 frames**
(31 + 63, about 1.96 ms at 48 kHz) even at the zero setting. The default
5 ms already covers both windows at 48 kHz and still reports **240 frames**.
With lookahead automation, the delay stays at the 20 ms capacity.
`AudioEffect::latency_samples` reports the actual delay for compensation.

### Offline alignment (master PDC)

The limiter delays its output by `latency_samples`; the offline renderer does
not let that time-shift the file. `RenderCache` renders
`arrangement + pre-master PDC + master-chain latency + effect tail` frames,
then shifts the master buffer left by the master-chain latency and truncates
to `arrangement + pre-master PDC + effect tail`. The extra frames are what keep
the last `latency` frames of program from disappearing. The visible file
length therefore follows the existing arrangement + tail rule, and a note-on
that starts at frame `N` in the project starts at frame `N` in the render
whether the limiter is engaged or bypassed. The per-track offline path applies
the same shift. Test:
`render_cache::tests::master_chain_latency_is_compensated_without_losing_the_program_end`.

### Real-time constraints

Construction allocates the delay buffers and prepares the interpolation
tables. Graph preparation allocates the interval history only for a moving
lookahead. Processing uses this storage without allocation or locking.

## Parameters

| id | unit | range | default |
|---|---|---|---|
| `ceiling` | dBTP (`true_peak=1`) | -12..0 | -0.3 |
| `release` | ms | 5..500 | 50 |
| `release_mode` | enum | Fast / Auto / Punch / Sustain | Auto |
| `lookahead` | ms | 0..20 | 5 |
| `true_peak` | bool | 0/1 | 1 |
| `oversampling` | enum | 4x / 8x / 16x | 4x |
| `link` | % | 0..100 | 100 |

For sample-peak detection with a fixed release time and 1 ms of lookahead,
set `true_peak=0`, `release_mode=fast` and `lookahead=1`.

## Metering

`AudioEffect` exposes `gain_reduction_db`, `max_gain_reduction_db` and
`ceiling_margin_db` (positive below the ceiling). `meter_snapshot` publishes
them per effect row as `effects`, `effects_max_gain_reduction_db` and
`effects_ceiling_margin_db`; the limiter panel shows current GR, max GR and the
ceiling margin. The loudness report carries the same numbers plus the GR
percentiles (`p50/p95/p99`), the limited fraction, the pre-limiter true peak
and the short-term maximum.

### Gain-reduction history strip

The limiter panel draws a six-second GR history below the live meter. It is fed
by the same shared 10 Hz `meter_snapshot` poll: each poll that reports an
available, playing meter appends `gainReductionDb / 12 dB` to a fixed
60-sample ring, so the newest sample is at the right and old samples scroll
off. The 12 dB full scale is the limiter's own depth reference
(`depth = GR / 12 dB` in the auto release); the bars use the panel accent and
reuse the 8 px `.device-meter-track` chrome.

- **Fresh open**: the ring is empty and the strip shows "No gain reduction
  yet" until the first playing poll.
- **Silence**: zero-GR polls keep the window advancing but draw no bars; the
  peak readout stays at 0.0 dB.
- **Stopped transport**: polls are ignored, so the last window freezes instead
  of draining; the idle note from the live meter still explains the state.
- **Bounded**: the ring is allocated once per open panel and never grows, so a
  panel left open for hours holds 60 floats.
- **Reduced motion**: the strip is data, not animation; the media query
  disables the meter transitions.

The strip adds no audio-thread work: it reads the existing meter path on the
UI side only.

## Verification

The limiter tests use impulses, sustained tones and short peaks to measure
ceiling accuracy, channel linking and release. Offline alignment is verified
against a delayed pass-through. Device meter tests cover gain reduction and
ceiling margin separately from the transport's level meters.

## Tests

`crates/oc-dsp/src/limiter.rs`:

- `limiter::tests::sample_peak_attack_and_fast_release_match_direct_window_maxima`
- `defaults_are_a_mastering_limiter`
- `delayed_impulse_never_exceeds_declared_ceiling`
- `true_peak_ceiling_holds_on_an_intersample_peak_signal`
- `true_peak_detection_limits_intersample_overshoot_that_sample_peak_ignores`
- `ceiling_accuracy_is_within_a_tenth_of_a_db`
- `gain_reduction_readout_matches_applied_attenuation`
- `gain_reduction_metering_reports_current_max_margin_and_distribution`
- `lookahead_opens_the_attack_before_the_peak_reaches_the_output`
- `signal_below_the_ceiling_passes_unchanged`
- `release_is_monotonic_after_the_peak_ends`
- `auto_release_tail_depends_on_the_program_but_fast_does_not`
- `steady_tone_limit_does_not_pump`
- `partition_and_reset_are_exact`
- `two_instances_are_bit_identical`
- `default_lookahead_holds_output_ceiling_during_gain_changes`
- `short_lookahead_true_peak_protects_both_stream_edges_and_split_blocks`
- `reserved_lookahead_moves_the_attack_without_moving_audio`
- `reserved_lookahead_automation_keeps_the_true_peak_ceiling_at_eof`
- `link_is_a_parameter_clamped_to_its_range`
- `full_link_ducks_both_channels_equally`
- `zero_link_limits_each_channel_on_its_own_level`
- `partial_link_blends_the_two_detectors`
- `oversampling_is_a_parameter`
- `oversampling_improves_the_intersample_peak_estimate`
- `oversampling_cost_report` (ignored harness, release build)
- `release_styles_measure_distinctly`

`crates/oc-engine/src/analysis.rs`:

- `true_peak_estimate_agrees_with_the_limiter_detector` — the analysis
  estimator and the limiter detector agree to better than 1e-9 dB on three
  test signals, and a below-ceiling signal passes unchanged.

`oc-gui`:

- `meters::tests::limiter_effect_rows_report_current_max_and_ceiling_margin`
- `meters::tests::non_finite_and_extreme_values_are_clamped`
- `frontend/src/__tests__/stores/meters.test.ts` (max GR and margin
  normalisation, fallbacks and clamping).
- `frontend/src/__tests__/grHistory.test.ts` (the history ring wraps, keeps
  the newest samples, stays bounded and clamps input).
- `frontend/src/__tests__/components/Devices.test.tsx` (the limiter strip
  appears, starts empty, follows meter values and has no strip on other
  dynamics devices).
