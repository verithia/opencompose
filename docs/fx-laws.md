# OpenSynth effect rack

OpenSynth sums its voices into a stereo signal and processes it through the
patch's effect rack. Module order changes the result: distortion before delay
feeds harmonics into the echoes, while distortion after delay also shapes
overlapping repeats.

| Module | Signal path |
|---|---|
| Distortion | Drive and tone feed an oversampled cascade of nonlinear stages. The mix aligns the dry path to the shaper's group delay. |
| Chorus | Modulated taps move in opposite directions. Summing taps at different delays spreads the comb response and adds movement. |
| Compressor | The detector tracks the input envelope. Threshold and ratio set the target gain, attack and release smooth its motion, and the module applies output gain after the dynamics stage. |
| EQ | Imported routes use the EQ's full control ranges for each band's frequency (logarithmic, 20 Hz to 20 kHz) and gain (linear in dB, −24 to +24 dB). Offsets add before the resulting control value is clamped. |
| Delay | Fractional delay taps follow the delay time. Feedback filters shape successive repeats, and the mix controls the direct and delayed signals. |

Imported EQ gain and multiband makeup routes retain the same depth across a
unipolar source's full travel when you center the modulation at mid-travel.

The rack adds the algorithmic delays of inserts in series. At a split or
parallel node, it aligns the audible siblings and reports their longest
latency. After the voices end, the rack keeps processing queued dry
samples and effect tails. A zero Mix preserves an enabled module's dry
alignment. Convolution includes its predelay and impulse response in the
wet tail.

See [Delay and distortion](fx-delay-distortion.md),
[Synth compressor](fx-compressor.md), and [Synth FDN reverb](fx-reverb-fdn.md)
for the individual designs. See [OpenSynth](manual/synth.md) to edit and
automate the rack in the GUI.
