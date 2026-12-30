# oc-dsl

The crate owns the [clip language](../manual/dsl.md), editing operations and the projection to an engine score.

## What it owns

- **Documents.** `authored::parse_document` reads the source with diagnostics. Use `authored::parse` for the project alone and `authored::serialize` for canonical text.
- **Project versions.** Both grammars retain the written header, including
  its absence. `version::resolve` maps that header to an admitted target and
  musical rules. Use `check_edit` when replacing the source of the *same*
  document. Validate before lowering or persistence. Only a save may use
  `source_for_save` to supply an omitted declaration. See the
  [release policy](../versioning.md).
- **Editing.** Keep the authored project for placements, instrument definitions, source settings, names and undo history. Reconcile source edits against session identities before publication. Use `prepare_playback` on the staged candidate when you also need the identity watermark. The same session check protects scheduling and reserves IDs even when playback cannot represent the edit. Unchanged selectors must keep their receivers when inserts or outputs move.
  `Editor::with_preview_document` gives a source editor the staged project and
  the checked syntax of its canonical text. Take identities from the staged
  project. A syntax range applies only to the text that produced it.
  `Editor::with_deferred_preview` stages the same way but leaves semantic
  validation to the caller, who validates the reopened text once and calls
  `Deferred::validate` before reporting any failure so the editor's refusal
  keeps precedence. The indexed variant retains the canonical reader when
  its text matches the edit exactly. A track and placement ordinal select
  the reader's own header span, even when the live project uses different
  IDs. A placement header contains the definition reference and placement
  fields. Track metadata edits borrow the syntax of the selected row.
  For a known byte replacement, call `OwnedEditSession::refresh_splice` on
  the exact reader that supplied the span. The reader parses the containing
  declaration, preserves untouched syntax and updates byte offsets. Owned
  snapshots retain the clip-name map and store UTF-16 checkpoints and
  comments relative to each declaration. A complete source view binds those
  sections to absolute positions on demand.
  Use `open_shared` when the caller already owns the input. The reader's
  `shared_text()` and its borrowed `text()` view refer to one immutable
  allocation. A later edit builds its own text and keeps older readers valid.
  A clip can grow or shrink without renumbering its siblings. The reader
  recycles vacant parser slots separately from the session's live IDs.
  New live IDs must be above the allocation watermark. A transfer between
  two rows uses `refresh_track_move` to move the parser slots with the
  placement. Both edits address the original source. Only the checked pair
  can be published. A change to another binding requires a fresh read.
  The reader reserves enough space for both stages of a transfer. It
  validates the removal first, then inserts into the private intermediate
  buffer. A failed insertion leaves the published source untouched.
  A placement edit can reuse semantic diagnostics when the previous reader,
  edited header, pass timing and automation dependencies all permit it.
  For an edit to an existing clip, check the owned ID set against its
  previous set and retain the external name and ID. Independent note edits
  recheck local timing and transposed pitch bounds.
  Sample playback controls
  can reuse the report when routing, warp and gain points stay unchanged.
  A bus gain or existing send level can reuse the previous route checks
  when the receiver, tap, effects and other bindings are unchanged. Check
  the spelling of signed zeros in effects, since undo for a bus mix only
  stores the mix. Unproven dependencies or changed warnings require the
  normal validators. The edit probes count parser calls
  and parsed bytes separately. A single call can consume one declaration.
- **Shared declarations.** Clips, track rows, presets and buses
  are held in `authored::Shared`, a copy-on-write handle. Copying a project
  shares every declaration; `make_mut` copies only the one being written.
  Equality compares handles before values, and serialization is that of the
  inner value. `Project::placement_mut` and `Project::definition_mut` copy
  only the owning row or clip.
  A `DefinitionSlot` carries the live clip ID and checks it at the resolved
  slot before reading or writing. For a shared placement, indexed desktop
  edits reuse the retained lookup by clip name and verify the reference ID
  against the definition. A request for an unplaced definition resolves its
  ID among the top-level clips.
- **Source snapshots.** `OwnedEditSession` stores the exact editor text and
  syntax offsets. It can lend views only for identical text. A refresh
  reparses one eligible declaration or both rows of a placement transfer.
  An unsupported edit requires a full read.
  The fragment writers for tracks, placements and clips use the same
  formatting and source limits as the project writer. The desktop uses
  these fragments and the reader to write source-preserving splices.
- **Proofs.** `lowering::Checked` carries identity checks, and optionally a
  clean validation, from staging into `prepare_playback`. A `SessionProof`
  keeps the checked declarations and ID watermark. `Editor::with_proof`
  binds an immutable editor snapshot to the proof after checking its
  declaration handles and metadata spelling. `defer_placement` checks
  the placement ID at the requested slot for a single move or trim. It
  reuses a matching exact base check and keeps the scope and transfer slots
  established by the mutation. Committing a changed project creates an
  unbound snapshot. Undo and redo can restore the binding with its original
  snapshot. An unbound gesture must check its exact base before it can
  carry scope evidence. Other candidates without scope evidence check
  retained declarations at publication.
  Use `Checked::from_subtree` for a typed replacement of one clip, track or
  bus, or a verified placement transfer between two tracks. Use
  `reconcile_local_checked` for refreshed text when live IDs must be paired
  with the reader's IDs. Both paths bind the resulting scope to the exact
  session proof and the same `EditOwner`. The scope checks retained
  declaration handles and metadata spelling, including signed zeros. The
  reader and the caller still verify that the text belongs to that edit and
  validate its meaning. An eligible clip or track replacement can take a
  full identity walk if its local check cannot establish the watermark.
  A verified clip refresh can compare the typed instrument headers and mix
  with its checked predecessor. After scoped validation confirms the events
  and clip extent, a caller with an indexed proof of zero placement uses
  can keep the successfully lowered score and its lowering cache. Dormant detector
  receivers keep the same instrument, preset and output identities.
  `probe` counts whole-document parses, validations, walks, copies, renders,
  lowerings, rebuilt performances and checked score tracks in debug builds
  so tests can bound an edit's work.
- **Clip renaming.** `Project::rename_clip` reads declaration and placement
  slots, sidechain routes, tuning references, automation targets and control
  links before changing the document. It rejects duplicate names, capture
  of unresolved uses and excessive name expansion. The apply pass changes
  only the recorded slots, so unrelated tracks, clips and buses retain
  their shared handles. Placement renaming uses the same route walker to
  locate sends scoped to that placement. Reference discovery still spans
  the document.
- **Automation curves.** Authored points hold Bézier coordinates separately
  from named shapes. `AutomationPoint::playback_curve` checks shape conflicts
  and turns the four unit coordinates into one score segment. The score wire
  uses `{"bezier":[x1,y1,x2,y2]}` alongside existing string shapes. Continuous
  lanes and fades share a bounded cubic evaluator. It inverts the time
  coordinate before evaluating the value coordinate, without adding anchors.
  `LaneCurve::linear_envelope_block` resolves a run within one unmapped
  straight segment. It evaluates absolute sample positions with the same
  arithmetic as individual reads, including after a seek.
  An authored seconds value uses an integer `mantissa` and a decimal `scale`.
  Above the safe JavaScript integer range the wire uses a decimal string
  `exact_mantissa` in place of the integer. This representation applies to
  values, independently of the timing limits on musical positions.
- **Reused lowering.** `Checked::reusing` hands `prepare` the instrument
  performances an earlier preparation built. A performance is reused only
  when its placement values and exact pass, clip and preset handles and
  the project clock match, and its budget charges are replayed in order.
  Each lowering compares the exact clock once for the reused performances.
  Export settings come from the current project and stay subject to score
  validation when the instrument fragments are reused.
  Score validation reuses preset inheritance checks for an unchanged,
  successfully validated catalogue. Flat catalogues have no parent edges to
  resolve.
  The scheduler reuses successful inferred-length checks by immutable
  definition handle. On an unchanged row it retains placement order and
  rechecks timing only for placements whose shared definition changed.
  A cached performance keeps ordered chord and hit
  spans and reuses the resulting phrase without reconstructing scheduled
  events or collecting its windows for score assembly. When every performance
  of a placement matches, the scheduler reuses their completed pass count,
  charges the retained work and keeps the placement in the arrangement
  horizon without reconstructing its windows. Only a
  successful check of the complete phrase, without a pitch lane or MPE,
  can skip note ownership checks on the next matching playback projection.
  Samples, automation, pedal conflicts and the mixer still run during score
  assembly. The mixer pairs the score's instrument tracks with their
  performances in the order the adapter emits them. Public schedule queries
  also build a name index. A pitch lane forces a fresh wheel check against
  the stored spans.
  Automation builds each scheduled receiver index at most once per lowering,
  when an address needs that clip or preset scope. Bus and master addresses
  use the mixer directly. Preset output addresses resolve selectors through
  the shared routing catalog.
  `validator::ScoreValidation` keeps successful per-track results. When
  track outlines are stable it checks for changes by slot. A mute can
  remove both a performance and its generated preset. In that case the
  validator matches remaining independent tracks by name and checks their
  complete value, shared context and direct preset. MIDI-only tracks,
  inserts and detector sends must recheck their dependencies when the
  layout changes. A failed pass discards the cache because
  one diagnostic can suppress the same error on a later track. The editor
  runs one lowering per prepared candidate. `ScoreDelta::between`
  lists the score tracks an edit added, removed or changed and whether
  only a mix, an insert chain, the buses or the master changed. It compares
  tracks by slot when names are unique and unchanged and every preset matches
  the track at its index. Other layouts use name lookup and check ordering
  and unassigned presets.
  `tests/suite/incremental_parity.rs` runs seeded random edits over the
  examples. It compares each result or error with a complete rebuild from
  an independent copy and counts the two passes separately.
- **Playback.** `authored::Project::schedule` computes occurrence windows and identifies each instrument performance by placement and instrument IDs. Output resolution uses a shared port catalog for named and numbered selectors, selected outputs, insert chains, and detector receivers. Native inventory can bind names while the authored document remains independent of local plugin availability. `lower` produces the score or an explicit error if a feature cannot be represented. Never serialize that projection to save the authored document.
- **Score internals.** `ast`, `ops`, `diff` and `arrangement` operate on the
  engine representation. Lowered score snapshots share phrase notes and
  controller events through copy-on-write `ast::EventList` storage. Mutable
  access copies a list when another snapshot holds it.
  Element equality stays the same, and the score JSON and its schema still
  use arrays. The score omits empty controller lists on the wire. Score
  fixtures exercise this representation independently of the project reader.
- **Timing and automation** (`timing`, `automation`, `formula`, `performance`):
  the tempo map as a clock, lane validation, the control formula, and raw
  channel events.
- **Instrument and media resolution** (`instruments`, `preset`, `media`): which
  preset a track ends up with, and which files a project needs.
  `preset::resolve_cow` borrows a project with unique, inheritance-free
  presets. It preserves root parameter order and duplicates within that
  parameter list. Inheritance or repeated preset names produce an owned
  projection using the first declaration for each name. Both resolution
  APIs share the same overlay and report errors at the failing parent edge.

### Channel state at placement entry

The lowering pass owns the ordered stream of held controls. `ControlReceiver`
selects supported messages for each instrument. `HeldControl` identifies a
state slot together with the public MIDI channel. For each pass the last
write before the local entry supplies its initial value. An exact-entry
write takes precedence. Only the pedal receives a forced lift at placement
end. Other values continue through release. The interpreter and SMF writer
consume these discrete events, including channel overrides. The CLI keeps
them intact when it converts unrelated controls to automation lanes.
The bipolar CC74 mapping uses the MIDI domain's exact center so restoring a
neutral value cannot detune a held patch.

## Key types

| Type | Role |
|---|---|
| `authored::Project` | Project properties, presets, clips, placement rows, groups, buses and master. |
| [`ast::Project`](../api/oc_dsl/ast/struct.Project.html) | Name, properties, presets, tracks, patterns, buses, master, sections. |
| [`ProjectProperties`](../api/oc_dsl/ast/struct.ProjectProperties.html) | Tempo, meter, key, swing, solo mode, MPE, export settings and the tempo, meter and key maps. |
| [`ProjectClock`](../api/oc_dsl/timing/struct.ProjectClock.html) | Converts between bars, quarter notes and samples through the tempo and meter maps. |
| [`Arrangement`](../api/oc_dsl/arrangement/struct.Arrangement.html) | An internal timeline for the engine score. |
| `ProjectPatch`, `ProjectHash` | The reversible edit unit used for undo and for agent transactions. |
| [`ParseError`](../api/oc_dsl/error/enum.ParseError.html), `ValidationError` | Line, column and message for the two failure kinds. |

## Depends on

`oc-device-schema` only, plus `pest`, `serde` and `serde_json`. It does not
depend on audio, the engine or a plugin host.

## Rules

- This crate is the language, so it must not learn to render. No `oc-audio`,
  `oc-dsp`, `oc-engine` or `oc-host` dependency: the moment the AST knows about
  a device, the format stops being engine-agnostic.
- Adding syntax means touching five places in this crate: the grammar rule, the
  AST type, the parser, the serialiser and the validator. A construct that parses
  but does not serialise loses data on save.
- The serialiser's canonical form is part of the format. Changing it changes
  every stored project and every GUI key binding for whole-project operations.
- A construct that the engine ignores is a bug, not a convenience. The parser
  refuses unknown fields on a row and clip rather than storing them.
- Refusals carry a message that names the fix, because the message is what a user
  and an agent both read.

## Examples

The crate-level example parses a project and reads the AST. Every
hand-written `.ocp` block on this site is parsed by
`scripts/check-docs.sh`, so the documented syntax and the grammar cannot drift
apart silently.

## API

[`api/oc_dsl/`](../api/oc_dsl/index.html).
