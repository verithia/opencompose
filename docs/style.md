# Documentation style

Every page on this site follows these rules. They exist so that a reader who
learns one chapter can predict the next one, and so that a contributor does not
have to guess.

## Voice

- Write in English, in the second person, present tense and active voice:
  "Press **Space** to play", not "the space bar can be pressed".
- Address the reader as "you". A page describes the system, not the history of
  building it: no "we added", no changelog tense. Design rationale goes in an
  explanation page under a stated reason.
- One idea per sentence. State the concrete case before the general rule.
- Do not use "simply", "just", "obviously", "seamless" or other filler that
  assumes the reader's experience.
- Headings are sentence case. Only product names and code identifiers keep
  their capitals.

## Terms

Use one word per concept, on every page:

| Term | Meaning |
|---|---|
| **track** | A timeline row holding placements. |
| **clip** | A named definition of instrument events, sample data or automation. |
| **placement** | A use of a clip on a row over a timeline range. |
| **preset** | A reusable sound source with settings and insert chains. |
| **instrument** | An event stream in a clip that references a preset. |
| **output** | A port on an instrument or sample with its own mix and routes. |
| **device** | One entry in an effect chain, or one mixer processor. |
| **project** | The `.ocp` document as a whole. |

Do not drift to "channel", "loop", "region" or "patch" for these concepts. A
patch is the OpenSynth parameter document (see [The patch system](patch-system.md)),
not a preset.

## Code and links

- Fence `.ocp` examples as ` ```ocp `. Every such block is parsed by
  `scripts/check-docs.sh`; a block that only illustrates a shape uses `text`.
- Paths are relative to the repository root unless the text says otherwise.
- Link to generated API pages as `api/<crate>/index.html`; link to another
  chapter by its file name, and the build rewrites it.
- Name a source file only when the reader needs it; the rustdoc page is the
  contract.

## What may not appear

- No reference-product names except a foreign preset format or a tested host
  named for compatibility, and no reverse-engineering traces anywhere: no
  addresses, offsets, decompiled names or comparison harnesses.
- Only the [localization guide](localization.md) may include translated
  terms and examples in the English book.
- No unlabelled machine-specific numbers. A timing table is an example: it
  names the machine, CPU tier and load that produced it, and says that the
  targets, not the example, are the contract.
