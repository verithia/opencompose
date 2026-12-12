# Ornaments

Write ornaments as timed notes. To make a trill, divide one quarter between the principal note and its upper neighbour. To make a mordent, return to the principal note after a brief lower neighbour. To hold a fermata, lengthen the note and check that its placement reaches the new end.

```ocp
@project "Ornaments"
  tempo: 120
  key: C major
@preset piano | source: soundfont, program: 0
@track "Keys"
  @clip line [1:1 - 3:1]
    - keys | preset: piano
      C4 16th mf
      D4 16th mp
      C4 16th mf
      D4 16th mp
      E4 16th mf
      D4 16th mp
      E4 8th mf
      G4 h. mf
```

## Rolling a chord

Give the notes separate start positions. The three notes below end together at 1q. Change the offsets to change the speed of the roll. Use `[C4 E4 G4] q mf` to strike all three together.

```ocp
@clip roll
  - keys | preset: piano
    @0 C4 q mf
    @16th E4 8th. mf
    @8th G4 8th mf
```

Use [musical units](manual/units.md) to keep the figure in time across tempo changes. For fixed human timing use elapsed terms such as `@20ms` instead.

## Pick a neighbour

In C major, the next diatonic pitch above B4 is C5 and the next above E4 is F4. For a chromatic figure use the adjacent semitone. Check the key active at every placement. Explicit pitches stay fixed when the project key changes.

For a trill that returns to the starting pitch, choose an odd number of equal notes. Three `12th` notes fill 1q. If the figure is too fast for a clean attack, reduce the number of notes or leave the principal note whole. To extend a final note without shifting later attacks, set their starts explicitly.

```ocp
@clip turn
  - keys | preset: piano
    B4 12th mf
    C5 12th mp
    B4 12th mf
    @1 A4 h mf
```
