# Utility, split and frequency-shift effects

OpenSynth's rack supports utility processing, signal splits, and frequency
shifting. Use the rack's order controls to place these stages before or after
other effects.

- **Utility** adjusts gain, pan, stereo width, complementary 24 dB/oct
  Linkwitz-Riley LF mono summing (keeping mid unity and eliminating side
  crossover peaking), and the passband. Its filters let you limit what reaches
  the next stage.
- **Split** separates two frequency bands with a 24 dB/oct Linkwitz-Riley pair;
  **Split 3** cascades progressive Linkwitz-Riley splits with an exact
  complementary second-order all-pass phase-alignment section on the low band
  so all three bands sum magnitude-flat even when the two crossover frequencies
  sit close together. **Split MS** separates the mid and side signals. Each
  audible sibling waits for the longest sibling path before the rack recombines
  them.
- **Bode** shifts the spectrum by a fixed number of hertz. Unlike a pitch
  transpose, a fixed shift moves every partial by the same frequency interval.
  Use small shifts to add movement and wider shifts for inharmonic textures.
  An enabled Bode stage delays both sides of its Mix control by 31 frames
  and reports that delay to the mixer.

Parallel, Split, Split 3 and Split MS use the same timing rules. A muted
branch contributes no audio or latency. Bypassing a split branch skips its
child inserts and carries its unprocessed signal through the alignment
delay. Disabling a router passes the input directly and skips all its
children. A live routing change clears compensation history on the affected
branches.

The mixer also has a **Frequency Shifter** insert. Set the signed shift in
hertz and select each channel's sideband. A sideband of 100% selects the upper
sideband for a positive shift, -100% selects the lower sideband, and zero
combines them for ring modulation with the internal oscillator. Phase controls
use percentages of a cycle. The mixer compensates the insert's 31-sample
latency so the dry/wet blend and parallel tracks stay aligned.

```ocp
@bus texture
  effects:
    - frequency_shift: shift=180Hz, sideband_left=100%, sideband_right=-100%, mix=60%
```

The [dimension widener and convolution reverb](fx-hyperd-conv.md) cover
additional stereo and ambience processing. The [synth effect rack](fx-laws.md)
describes how module order affects the signal.
