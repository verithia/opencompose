# oc-engine

Rendering: interpretation, sources, the mix graph, the render caches, media
handling and the WAV writer. This is the crate that turns a `Project` into
audio.

## What it owns

Audio clip probing, verified source duration and packet decoding share one format reader. For mode 1 Vorbis in RIFF/WAVE, a bounded seekable view exposes only the embedded Ogg data on the original file handle. The reader checks declared chunk sizes and padding before passing the view to the codec.

The pipeline described in [The engine pipeline](../architecture.md):
`interpret` builds the timeline, `block_source` and the soundfont, sampler and
plugin paths produce audio, `graph` sums it, `render` applies loudness and the
ceiling, `wav` writes the file. Around that spine sit the caches and the
analysis tools the GUI and the agent surface call.

| Group | Modules |
|---|---|
| Timeline | `interpret`, `performance_send`, `mpe`, `playability`, `note_analysis`, `align` |
| Sources | `block_source`, `soundfont`, `sf2`, `audio_clip`, `stretch`, `phase_vocoder` |
| Mixing | `graph`, `render_parallel`, `stems`, `touch` |
| Output | `render`, `wav`, `resample`, `analysis`, `spectrum` |
| Caches | `render_cache`, `media_cache`, `derived_cache` |
| Voice work | `vocal_analysis`, `vocal_tune`, `vocal_snap` |
| MIDI | `midi`, `midi_io` |

## MIDI document boundary

The engine owns [MIDI conversion](../midi-import-export.md). Its importer
builds independent channel parts at source resolution before the clip
adapter groups them into arrangement rows. The desktop can name each part
or explicitly skip it. A missing mapping keeps the part. Score appends
use the score importer and its destination clock.

For clip export, select timeline rows before lowering their performances.
Keep the source row mapping through channel assignment and the loss report.
The CLI, desktop and session handoff use this same path. Hosts own file
access, cancellation and publication. They do not reconstruct MIDI from a
live playback snapshot.

## Hosted VST3 instrument preparation

Streaming and offline preparation use the original preset layers and the
hosting track. They resolve the class, materialize the selected state, and
apply authored controls in order using the same native and external-claim
rules. Native streaming admits controls on the constructor's thread before
handing processing to the worker. The macOS desktop keeps native setup and
retirement on its application executor. Native offline preparation retains
its application-thread lifecycle and translated preparation sends the same
request to the Intel worker.

Retained VST3 instrument PCM carries the resolved class, bundle and executable
fingerprint alongside the state content identity. Warm output and stem reads
check the executable's file identity and change stamps. A new inventory
generation also rechecks load eligibility and the executable digest. A lost
or refused bundle invalidates retained PCM even when its executable bytes
still match.

## Hosted insert inspection

The insert inspector uses the render path's plug-in selection, state restoration,
and static control assignments. It exposes the restored editor or named
parameter surface and the routable sidechain input labels. VST2 and VST3
inspection can return the control owner without running a render probe in
that owner.

## Render and bounce tails

A full render follows effect tails along the project's signal routes. It adds
the durations of inserts in series and keeps the longest parallel path,
including the common master chain. The automatic tail allowance is capped
at 30 seconds. Delay with tempo sync reserves up to two seconds per tap.
The source horizon includes OpenSynth's release and the drain of its active
rack. Preset and placement overrides feed that calculation and the render
through the same resolved asset snapshot. Explicit windows keep their own
end frame.

The default two-second source release margin and the effect allowance are
separate. An insert reporting an infinite tail can therefore add 30 seconds
after the source margin. Export can set a single optional tail limit. The
source planner adds it to the latest event, audio end or arrangement floor,
then bounds the source horizon and passes that same absolute end to
`MixLayout::through` in both resident and spooled passes. Latency compensation
retains its own headroom. The cap expires with the export, before the cache
can be reused for playback.

When you bounce a track with release enabled, the allowance covers source
release, insert latency and the track chain's ring-out. Both reverbs report
their decay for this bounce, and their decay leaves the full mix length
unchanged. Prepared automation can extend the allowance even when the
authored mix is dry. The automatic bounce allowance is capped at four
seconds. An explicit frame or beat range returns the requested span.

## Offline PCM allocation

The whole-span renderer checks a 1 GiB PCM budget before allocating source
buffers and again before mixing and capturing stems. Placement performances
and auxiliary outputs count individually. The mix check also includes routing
scratch, delay compensation, effect tails and physical stem taps before
grouping. Range renders with a bounded execution path use their actual window
or prefix. One-shot stem export moves source PCM into the mixer and retains
only the mix and requested taps.

For a native track-stem range with independent sources, the source planner
batches dry audio and shares proven repeats. A later note can determine
the pan law, so a source may still need its full program. The block mixer
advances from the origin through the compensated end. Workers can process
the prefix without copying taps. Blocks that overlap the window supply the
master and track taps in the same pass, including bus sidechains. A
synchronized request uses the graph's pre-master alignment for the mix and
each track's own trim for its tap. When the caller requests dependency
evidence, the source batches share one observation budget. Each source
reports its own files, even for repeated performances. The final graph
determines which observations reach each tap. A file replaced after source
preparation disqualifies the affected proof while the recorded audio
remains available. The budget includes zero padding after
the tail. An ordinary range can retain its exact stereo interval in the
bounded cache. A synchronized capture has a distinct origin and cannot
answer ordinary mix requests. Neither publishes a full-length cache.
Hosted inserts, dependent track processing and explicit full diagnostics
retain their original capture path and allocation checks.

For a static clip-only window the decoder writes directly into the track
buffer. The graph takes that buffer after width classification. The request
reserves up to eight width probes of 8 MiB each against the source budget.
Block callers borrow the completed master until the next graph operation.

For an eligible cold mix from frame zero, the renderer builds the graph once
and adds only the master latency to the requested source span, within the
window guard. It updates input alignment when the sources report their delays.
Empty lanes can retain their routing slots without materializing silence.
An origin render may run automated bus and master inserts, including a
multiband crossover with a fixed latency. That pass processes every frame
from zero. Skipping silent spans requires a separate, stricter check.
The bus scheduler can skip a static chain that maps silence to silence only
on this disposable pass, after it gathers all sends. A later block with
silent input can still have a tail.

A SoundFont lane can establish channel equality from its complete output
before the prefix is cropped. The extra render must fit one more prefix,
the remaining source budget and the player's duration limit. Otherwise the
usual whole-program width check still applies. Gain envelopes multiply both
channels equally and preserve that proof.

A sampler-only audition can retain an exact prefix across forward and backward
requests. The admission check charges a 32,768-frame stereo block for each
placement source and the graph scratch against 64 MiB. The retained master
history and decoded assets have separate 64 MiB and 256 MiB limits. Each
performance keeps its own voice state, including through overlapping releases.

The fallback SoundFont renderer keeps its source buffers. If the sources and
returned mix fit but whole-song graph scratch would exceed the limit, it runs
the same prepared graph in blocks of up to 8,192 frames. The absolute project
clock advances with each block, delay state carries across blocks and offline
effects process silence. Track effects write back into source storage before
the mixer measures the post-insert width and routes the blocks. Projects
with external inserts or control followers require a whole-span mix on
this path. Bus routing scratch is charged once per destination
that receives another bus, including when multiple sends converge there.

When a full mix exceeds the source PCM budget, the engine renders independent
tracks in batches and stages their audio on disk. The outer pass validates
the project, interprets the score and prepares inserts once. Each batch
takes its own events, scheduled commands and inserts by lane index. Preset
changes, playback state and per-lane voice counters remain independent.
Explicit outputs of one instrument stay in one batch, including outputs
connected through a common track. A group that cannot fit on its own fails admission. If only the
whole-span mixer exceeds its budget, the engine stages the prepared tracks
directly. Both paths release the source buffers and retain the stereo result.

For a cold whole-mix range the scratch renderer borrows the resolved timeline.
It interprets the dry lanes with neutral volume and pan. The mixer applies
those controls once. A single SoundFont lane without source or track inserts
or other audio on the track can end early. The sparse reader supplies
silence for the rest of the block, including downstream send and key input.

Each batch inherits the guarded end of a prefix render. SoundFont lanes can
check the remaining events for stereo width without retaining their later
audio. A width check can finish on complete dual-mono player buffers
before padding them with silence when the prepared source and track chains
both preserve channel equality. Stereo balance, controls or unresolved
sources keep the post-insert check. Tap capture keeps its own scope.

Before assigning source batches, the engine can identify repeated runs of
an independent OpenSynth program. The instrument must certify that shifting
the first note preserves its state. The engine also checks the effective
patch, trim identity, MIDI setup and relative note schedule through the
requested end. Another run can then read the same immutable dry spans at
its own frame offset. A truncated copy uses its own first stereo frame for
panning. Each track still owns its mix, sends and effects. This sharing ends
with the request.

For independent native presets the first calibration jobs share the same
bounded worker pool as the instruments. At most half the workers can start
a probe ahead of its voice. The synth can defer applying that calibration
until the final gain stage. Both paths use the same preset cache.

Cloned presets share the same calibration by content, including effect
settings. A dry source with an empty interval still checks the patch and
reports its latency and channel layout without running a loudness probe.

The SoundFont player splits blocks at controller events. For an unfiltered
voice with no pitch or volume modulation, it advances both LFO clocks by the
block length and keeps the modulation envelope running until it reaches a
steady stage. A controller that opens a modulation route mid-note therefore
hears the same phase as continuous playback.

Track gain runs before the engine measures pan width over the complete signal.
A single linear gain lane can resolve both anchors once per block through
`LaneCurve::linear_envelope_block`. Blocks across jumps, clip boundaries,
or overlapping lanes use the sample evaluator. Live touch keeps its
arbitration and timing on both audible and silent blocks.
The same graph then replays the staged sources in order, including silent
blocks. Mixer automation, sidechains, delay compensation and tails advance
on the project clock. Hosted inserts stay on their processing thread through
teardown, including slots that automation can enable later. Cross-track
control feeds, auxiliary captures and track inserts requiring a shared pass
still use the resident renderer. Sparse selections and short windows keep
their stricter checks for static, silence-preserving inserts.

The spool omits runs of digital silence at least one block long and restores
their positions on read. A cold full-mix audition can use the same pass
through the requested end and the latency guard. The elapsed fraction of
the song alone never forces a full export. When the graph cannot bound a
processor’s history, it retains the input from frame zero. An audition
ending at the final authored event can stop after the latency guard if
the engine proves that the complete render would contain those frames.
The cache can retain that prefix for earlier requests. It cannot serve
as a finished master with tails. Unproved widths, external state or a
request into the tail can still require the complete render. CLI stem
exports can spool the grouped taps from that block pass.
The publisher reads one stem at a time and stages the complete set before
replacing any export files.

For a static full mix without stem capture, the prepared graph follows sends
from every track with PCM anywhere in the complete spool. It skips only
unreachable buses whose inserts preserve silence. A quiet block never removes
a reachable return, so delays and releases can ring out through downstream
buses. Master processing and delay compensation stay in place. In an
eligible automated prefix, automated and multiband buses also seed this
traversal. Automation on the master alone leaves unrelated branches asleep.

Temporary PCM shares a 16 GiB process budget and is removed when the render
ends, including on error or cancellation. Renders that require a whole-span
pass return an error if its PCM exceeds the budget.

## Key types

| Type | Role |
|---|---|
| [`RenderCache`](../api/oc_engine/render_cache/struct.RenderCache.html) | The authoritative render path: shared instruments, output fan-out, effects, buses and delay compensation, with per-track products the GUI can reuse. |
| [`AudioGraph`](../api/oc_engine/graph/struct.AudioGraph.html) | Channel and bus routing, sidechain dependencies, prepared block scheduling and master processing. |
| [`BlockSource`](../api/oc_engine/block_source/enum.BlockSource.html) | A stateful instrument that produces audio in blocks for the length of one render. |
| [`MediaCache`](../api/oc_engine/media_cache/struct.MediaCache.html) | Decoded media, waveform peaks and resampled products with memory and disk budgets. |
| [`RenderPool`](../api/oc_engine/render_parallel/struct.RenderPool.html) | Parallel offline track rendering. See the [prepared graph](../architecture.md#execution-order) for scheduling across sources, tracks and buses. |
| `PresetRegistry`, `Sf2Renderer`, `VocalAnalysis` | Preset resolution, the in-crate SoundFont player and the cached vocal analysis. |

## Saving a portable OpenSynth preset

Library save and bundle export use the same staged capture. Resolve the
source voice while its project directory is available. Preserve the typed
overrides separately so a partial LFO shape is applied only once. Store the
resolved rack order and module settings. Read omitted insert controls from
the checked built-in processor and verify that playback can bind the stored
values. This work happens on capture, outside library scans and playback.

The library keeps the record and its collected assets together. A failed
capture leaves the previous entry intact. Portable voice documents use
sibling sample names. Hosted inserts keep their plugin identity and inline
state, with availability checked by the receiving host. External sidechain
routes and local insert state files cannot travel in a standalone copy.

## Cold mix auditions

An implicit listening request can use `RenderCache::render_audition_range`.
The request still names absolute output frames. The renderer prepares the
same source lanes, routing plan and mixer as an offline export. A full mix
without a reusable result can then ask the prepared graph for input windows.

1. Convert the requested output to the graph clock using master latency.
   Walk the prepared bus and key orders backwards. Each output collects the
   union of its downstream demands, including sends and enabled key inputs.
   Alignment delays shift both ends of a window. A lookahead processor can
   consume input through the last requested output frame.
2. Keep separate deadlines for the first tap, the complete echo train and
   detector warm-up. Compensated delays and finite taps shift all deadlines.
   Feedback repeats add along the signal path. Gain detectors can settle as
   upstream or downstream feedback loops fill. Each prepared processor
   supplies its own estimate.
   A decaying state can leave a small residual relative to playing from zero.
3. Intersect the source windows with the placement lifetimes. Repeated dry
   instruments can share overlapping regions on the owner's clock, including
   a trailing release after the last note-off. Independent note programs can
   split at note boundaries on the existing worker queue. The work estimate
   includes attacks for voices sounding across the start of a window and
   excludes notes whose releases ended before it. The scheduler compares
   the larger partition workload with the cost of leaving the job intact.
   It counts the attacks that would run twice. The source planner carries
   the synth’s release bound into job ranking and every split. A cut on
   the nominal release time can still catch the final envelope tick and
   force the next job to reconstruct a whole chord. The scheduler limits
   planning scratch to one lane of up to 8,192 messages. Larger lanes stay intact.
   For a dry mono synth the scheduler keeps a connected phrase together.
   A glide can cross a note boundary, so the polyphonic split estimate does
   not apply. Disjoint requests at the end and start of repeated phrases
   stay separate. Each advances pitch and gate state up to the attack that
   can restart the oscillators.
   Both admission and execution charge recoverable dry windows by their
   retained length. A sequential source reserves its prefix through the
   input deadline. An auxiliary output keeps its full reservation.
   The renderer restores the voices crossing each boundary and joins the
   samples in chronological order. SoundFont playback keeps its original
   controller clock and width witness when retaining a shorter buffer.
   Gain automation runs at the absolute source position after the crop.
   Automated placements do not borrow another placement’s post-gain audio.
   Their pan width comes from the retained post-gain samples.
   The player checks any required suffix in its fixed scratch block.
   It records the first unequal stereo frame without allocating an output
   buffer for the suffix or charging it against the retained PCM budget.
4. Feed the existing block scheduler at the earliest required input. Delay
   lines continue through silence, and each insert runs only over its own
   execution interval. A bounded spool charges its resident reservation to
   every source batch and the mixer.
5. If a listening window crosses the last placement, compute the ordinary
   offline source horizon including instrument releases. Intersect the dry
   input windows with it. Keep the downstream bus and master windows so
   delays, reverb and lookahead can finish. Pad past the actual mix end with
   silence. This scratch result remains eligible only for listening. Larger inputs spill to scratch storage.

`audition_start_s` reports the first mixer frame in seconds when this plan
runs. Individual sources can still need earlier note history. Only retained
output is reusable, and an exact request cannot read a bounded audition.
Explicit exports, isolated returns, stems and unproved graphs use the exact
path. A hosted source, a source insert outside the mixer, unsupported
automation or a processor without a history estimate can require origin
replay. The offline planner leaves real-time playback unchanged.

## Offline graph execution

Playback and cached rendering pass a borrowed project view to the mixer.
Source lanes own preset inserts, and the mixer owns track, bus and master
inserts. Full graph builds and hot chain patches use the same ownership rule.
Ordinary offline graphs that receive dry track sources also process the preset
inserts in the mixer.

The cache resolves presets through the DSL's shared resolver before expanding
score sections. Concrete presets on a project without sections let the cache
borrow the original timeline. Inheritance or repeated sections can require an
owned projection. Control links still read the same preset parameters and
address slots in the track's own insert chain.

The render cache prepares source audio before dispatch. A full mix can give
its working track buffers to the same graph scheduler used for playback.
Those buffers already contain the audio, so the scheduler adds no source
jobs and makes no second copy of the tracks. The track chains, sends, buses
and master follow the graph's dependency order. Both paths share failure
checks, width publication and latency trimming. A one-shot schedule transfers
the master buffer directly. Before preparation the renderer budgets one extra
stereo buffer per pre-fader source and per bus. When that scratch exceeds
128 MiB or the remaining whole-span PCM budget, the renderer separates
the insert and routing passes. An eligible prefix starting at frame zero
can still run the routing DAG one block at a time. It borrows the resident
post-insert buffers and feeds them to the same block mixer used for a
source spool. The renderer checks the cache, working PCM, master, block
buffers and graph scratch before handing over the graph. If those buffers
would exceed the budget, it keeps the admitted serial routing pass.

When a scheduled offline pass keeps its output, consecutive master inserts
may share the existing workers across up to 64 blocks. Each job waits for
the preceding insert on its block and for its own preceding block. Jobs on
the same diagonal have disjoint state and samples. Each new track and
bus block runs alongside one ready diagonal from the preceding blocks on
the same pool. The batch stores transport snapshots and offsets into the
output. Cancellation is checked at every block and every remaining diagonal.

When you audition a range, the renderer keeps at most one batch of discarded
history in scratch space. It charges this against the PCM budget and uses a
single synchronous block if the extra space is unavailable. It drains the
pipeline before a synchronous fallback and at the boundary between scratch
and retained output. The first partial block contributes only its requested
suffix. The drain timer covers the remaining diagonals and master fader.
Overlapped inserts are included in the block mix time. Live controls, side inputs, metering and hosted
processors keep their immediate processing order.

A selection, width proof, stem capture or auxiliary-output pass can require
pre-routing buffers. Hosted inserts can require thread-owned teardown and
main-loop service. These requests keep the separate insert and routing
passes. Independent insert work is grouped within the requested worker count.
Key and control dependencies follow the graph's track order. Direct static
clip seeks validate earlier media, share transformed blocks within a pass and
prove the full track's pan law before mixing an ambiguous mono passage.

### Synchronized source and insert taps

The document resolves an authored output or bus to one physical track or
bus stage. The offline graph observes a track before its fader and pan, or
a bus after a specified count of inserts. Zero selects the input sum.
The capture reads the live processing buffer at that boundary so shared
returns, detectors and control signals all use the same pass. The stored
window starts after the upstream latency and the selected prefix's delay.
The other taps keep their own compensation. Bus-stage requests use the
serial offline mixer. Dependency checks conservatively include the complete
bus chain. A muted source that did not
run cannot provide stage evidence.

### Synchronized dependency evidence

Each tap follows the prepared graph to its source tracks and upstream
detector and control feeds. The capture fingerprints the file versions read by
clip playback, direct samplers and drum kits. The kit's duration probe records
its version independently of the voice decoder. A shared sample's cached
duration contributes its identity to every lane that uses it. The comparison
also supports a self-contained portable OpenSynth patch with an explicit
loudness trim. Its timing and voice preparation share one decoded patch.

A dependency proof admits up to 128 file facts for one tap, 1,024 observed
files per capture and a total of 1 GiB of encoded-file hashing. If a file is
missing, its observed version changes or a proof budget runs out, the capture
keeps its available audio and records the reason. Opaque hosted devices,
unverified imports and separately calibrated external patch state leave their
dependent taps unverified. The proof work runs in the offline capture.

## Detector timing and compensation

A parameter change may split a device block. Each slice borrows the matching
audio, key and control span and advances its transport by the same offset.
The automation reader reuses the envelope cursor and checks the active span
before skipping work. A repeated value alone cannot skip a moving smoother
or touch hand-back. A live key keeps the hosted effect awake even when its
main input is silent.

The graph and desktop audio lanes share `StereoDelayCompensator`. Its delay
is in stereo frames. Pass interleaved data to `mix_into` and an equal-sized
destination. Call `mix_silence_into` to drain a tail when the source ends.
A stable latency plan retains the delay history. Rewind clears it. In the
serial bus pass, a route can sum directly into a complete destination.
Capturing the delayed signal separately still needs scratch. A missing or
short destination must advance the same number of frames.

## Reusing an audition

A complete stereo master can survive a source spill. The session asks the
engine whether it retained usable range audio before publishing a cache under
the current content epoch and sample rate. Dirty source flags stay set when
a spill released the individual buffers. A subset, stem request or changed
routing still needs its own inputs. A cache hit reports actual reuse of the
previous audio after validation.

For a native full mix, check the played timeline, source fingerprints, project
settings, resolved files and cancellation before preparing instruments. The
exact project witness has a 24 MiB debug-text admission limit. SFZ resolution
tracks region paths and patch text as well as the files themselves. Hosted
processors and imports with unresolved dependencies use normal preparation.
A verified master can answer overlapping windows without interpreting notes
or decoding kit samples. For a mixed native prefix the same dependency
check covers SFZ edits and resolved region paths. The cache charges the
project description and sampler metadata against the 128 MiB retention
limit. Only requests within the retained interval can hit that prefix.

### Idle audition windows

Each session keeps its latest pending intent and one prepared master. The
worker waits 350 ms for edits or cursor changes to settle. A cursor asks for
up to 250 ms of audio before it and 750 ms after it. A selected interval
requests its actual frames up to four seconds. The mixer derives any extra
source history and lookahead from the graph. Playback, a foreground render,
a newer intent or document close cancels speculative work.

Only one speculative job can run across sessions, with at most two render
workers. The job checks a 96 MiB PCM budget and a separate 64 MiB estimate
for processor state and latency. The process can retain eight windows of up
to 8 MiB each, including the score description, and four snapshots of
foreground media. Each snapshot can pin up to 8 MiB of kit PCM and 8 MiB
of clip PCM. These limits apply to the named allocations. To assess overall
memory usage, measure peak RSS as described in
[Performance targets](../performance-targets.md#prepared-listening-windows).

A ready bank, kit sample or clip is borrowed from existing media. Missing
media, a transform that needs new processing, third-party plug-ins and
unproven state or width all leave the normal foreground renderer in charge.
The worker never opens a plug-in editor or creates a user-visible artifact.

A focused clip in the desktop editor shares this idle queue. It can park
one private streaming producer across the process, without an audio device.
The stream accepts up to eight native source lanes, eight presets and eight
buses. OpenSynth must have an explicit trim or a completed calibration.
The normal opening ramp fills at least 4,096 frames or reaches the clip end.
A foreground preview consumes that ring and continues from the same DSP
state. Changing the definition, document or output retires the producer.
Stopping or draining the preview can queue one more preparation.

A sample definition may supply one local WAV or FLAC from the project's
pinned directory. The idle worker limits the file to 4 MiB, 384,000 native
frames and 240,000 project-rate frames. It reuses the resident media cache
by file identity and version. A cold read uses the authorized file handle
and the same packet decoder, slice, resampler and playback plan as playback.
A prepared producer receives those lanes directly. A changed source, a
link outside the project, an unsupported transform or a budget miss leaves
preparation to the foreground path. Editor focus never requests a new grant.

For an absolute source outside the project, a foreground render of this
document must already have captured the decoded audio. The idle worker
borrows a resident, unprocessed slice only when its project root, source
version, sample rate and any resampling quality match. A process-wide
cache hit alone cannot authorize a new file.

Master preparation keeps a bounded stereo window. You can check readiness
with `RenderCache::has_cached_audition_range` or read the samples with
`RenderCache::probe_audition_range`. A miss leaves the resident window
available. These operations run outside the real-time audio path.

A prepared window retains the source deadlines from the same graph demand
that renders its mix. It can survive plain note edits after a contributing
source's deadline when the source's channel law is proven stable. This
includes absolute notes in the playback score produced by authored clip
lowering. The mixer configuration and clock qualify the deadlines, which
include history and latency for sends, returns and key inputs. Terminal
windows require the same project witness for the source horizon and tails.
Resolved media stamps include file identity and change time.

Background rendering admits the graph span, source replay and PCM before
allocating render buffers. It uses a separate scratch cache and stops when
the window would require a full render or a full-program width pass. Exact
range rendering qualifies its own inputs and rejects audition-only PCM.
When a dry native source requires continuous history, it advances the
original instrument and stores only the needed frames. A ready SoundFont
lane can observe a bounded suffix to establish its channel width without
retaining audio from that suffix.

Each offline batch shares the pass's immutable sample pool. The renderer
drops the pool map between instruments if its decoded storage exceeds
256 MiB. Active voices hold their own references. A kit loads all velocity
layers of the pads its lane can strike. A sounding prefix includes later
strikes in the channel symmetry check. Two lanes using the same kit may
share this proof only if they use the same pad keys. Each pad keeps its
own release, choke, round-robin and fallback behavior.

WAV tail sizing checks the declared geometry, the first sample's container
width and the end of its payload. The reader distinguishes packed and padded
24-bit PCM. Compressed samples still use the validating decoder.

## Direct clip windows

A direct range render is eligible only when source clips can be summed
without graph history. The pass shares converted blocks between placements,
uses one checked header reader for cached PCM and shape validation, and checks
earlier media even for a late seek. Plain future placements need only the
same checked source length and crop until they overlap a mix or width probe.
The length check can use a qualified PCM header or inspect packets without
preparing playback PCM. Cache entries include the opened file’s
identity and change time so replacing a file with the same length and
modification time cannot reuse stale samples.

During one refresh, placements that reference the same authored file path
share its version digest. Each placement still contributes its own timing,
crop and processing settings. The direct pass checks the file versions again
before publishing a reusable width result. A later refresh starts with an
empty lookup table, including after a workspace move.

For a cold packed 16-bit or 24-bit PCM WAV, the pass can seek directly to the
native frames it needs after verifying the full data extent. The ordinary
decoder handles other layouts and WAV files with a stale average byte rate.

Pan law depends on the width of the summed track. A silent window cannot
establish mono. When an audible dual-mono window needs evidence from outside
its bounds, the worker checks the remaining occupied spans in bounded,
cancellable blocks. Only a successful pass publishes the proof. Reuse requires
the same track fingerprint, sample rate and balance mode.

## Bouncing an arrangement row

The CLI passes the physical source indices from the document's contribution
map. Sample placements share a playback source within an arrangement row
when they have the same preview routing and role. Other rows get independent
taps while decoded media stays shared. A detector-only use stays connected
to its receiver even on the selected row. It contributes no dry signal to
the row stem. The source plan expands shared plug-in outputs. Only requested
outputs enter the sum, once each, in score order.

The offline graph stops after track inserts. The tap precedes polarity,
pan, faders and sends, so it needs no pan-law witness or bus and master
stems. Processing from the origin keeps notes and effect state across the
left edge. The last active sample can precede the requested end. The output
then contains silence for the remaining frames.

When resident sources exceed the PCM budget, independent sources can
use the mixer's batch plan. Each batch uses the prepared performance,
applies its track gain envelopes and adds its slice to one reserved stereo
buffer before releasing the source PCM. Coupled track processors still require
a resident pass and can refuse an oversized bounce.

## Export and WAV analysis

The export report decodes the published stereo file in packets. It keeps the
true-peak detector, the interpolation window and K-weighting filters alive
across packet boundaries. File analysis and the report share the same
48 kHz weighting and loudness gates. Both retain one cumulative energy value
per 100 ms. The encoder supplies the separate pre-quantisation peak.

The WAV reader visits normalized interleaved samples from the selected frame
range on the same open file. Note analysis folds these samples directly to a
mono detector buffer. Comparison keeps separate channels and requires a
complete passage. Each caller chooses its own rounding and end-of-file rules.

For an A/B comparison, the engine checks both WAV headers before reading
either payload. For compressed media, the first decoded packet supplies the
actual rate. A passage reserves only its selected frames. A full stream
charges each packet against the space left by the other input.

The pair can retain up to 192 MiB of decoded samples. A rate conversion can
add up to 96 MiB. The planner also checks a 512 MiB working estimate for
PCM, the aligned crop and scratch space, including the whole-overlap FFT.
Alignment can change the transform length, so the estimate allows for an
awkward length even when the requested length is a power of two. These are
per-comparison limits. They do not bound the entire process.

The planner limits loudness resampling, alignment work and the DTW grid
separately. A refusal leaves the requested files intact. Ask for a shorter
passage with [audio comparison](../agent-loop.md) to reduce the work.
Listening alone skips alignment and scoring.

### Offline measurement support

File analysis, level-window analysis, mono fold and A/B comparison expose
`measurement_validity` with schema `oc.audio_measurement_validity.v1`.
Use each reading's `valid`, nullable `value` and `reason` to distinguish a
measured zero from missing frames, a disabled scan, a floor, or unavailable
channel and frequency support. A bounded dB reading has a lower or upper
bound. A comparison delta is candidate minus reference. Mono-fold loss is
stereo minus folded mono.

Source geometry records decoded frames and sample rate. Comparison geometry
records the rate and frame count used for level measurement before alignment,
then the actual half-open overlap on each comparison-rate stream. Read
`nyquist_ceiling_hz` as the lower of the input and comparison Nyquist limits.
The original source bandwidth stays unknown without provenance.

FFT records give the actual size, hop, frequency resolution and count of
complete, unpadded windows. Octave and third-octave analysis use 16,384 frames
and an 8,192-frame hop. Log-mel, LSD and MFCC use 2,048 frames and a 512-frame
hop. MFCC needs at least two windows and a supported cosine denominator.
Loudness uses 400 ms and 3 s windows on the 48 kHz meter clock. The 100 ms hop
counts complete windows independently of loudness gating. Body peak uses the
exact-length overlap FFT, and body RMS uses the 16,384-frame windows.

A single requested frequency interval uses the same channel and spectrum
readers as stereo evidence. It averages power in full Hann windows with a
half-window hop. An off-grid tail adds one full window ending at the last
frame. Its starting frame is reported separately. A mono recording supports
a power reading while stereo-only readings report missing channel support.

Band coverage records nominal and observed Hz edges and the supported fraction
of the nominal width. A band that selects zero FFT bins has zero coverage.
The upper bin edge is exclusive. Partial bands and floor-limited bands can
have usable geometry while their exact values or deltas are null.

The coverage score uses the historical scales and weights over eligible terms.
`eligible_weight / total_weight` gives the fraction of weight represented.
Body needs both exact low and mid RMS deltas. Tilt needs at least one supported,
above-gate octave in each of its low and high groups. Third-octave shape needs
at least two comparable bands within 60 dB of the loudest eligible band and
centers the deltas on their median. Density can score a pair with at least
five events per input. Two observed zero-event streams have a zero density
score term and a null density ratio. Reported onset lag
continues to use the 200 Hz legacy lattice. The coverage score is null with no
eligible terms. The recorded near-silence rule pins an otherwise eligible
aggregate to zero when either input's peak or RMS falls below −60 dBFS.

## Depends on

`oc-audio`, `oc-diag`, `oc-dsl`, `oc-dsp`, `oc-synth` and optionally `oc-host`.
It does not depend on the GUI, the CLI or the LSP.

## Rules

- One graph, one truth. Do not add a second mixing path or a second WAV writer;
  stems and the full mix come from the same graph so they line up.
- Prepare buffers and worker resources before processing blocks. Keep the
  device callback independent of the producer and its workers.
- Plugin instances come from `oc-host` and are used here; scanning policy is not
  this crate's business.
- Determinism is a feature: the same project, sample rate and options produce
  the same bytes. Anything random (dither) is seeded from the options.
- A new render-time decision that changes output needs a gate render to stay
  byte-identical, or a note that says why it cannot.
- Do not add DSL grammar here. If the engine needs a new field, add it to
  `oc-dsl` and read it from the AST.

## API

[`api/oc_engine/`](../api/oc_engine/index.html).


## Effect admission and offline leveler inspection

The checked mixer factory rejects nonfinite settings before numeric conversion
can turn them into valid enum indices. Live writes of nonfinite numbers leave
the processor and its delay unchanged. The preset importer checks binary
floating-point fields before JSON conversion can erase an invalid value.

The leveler inspector can reproduce a static, audible, fully wet final insert.
It resolves automation and controller targets against the original effect list.
A lane or link controlling the leveler, an existing gain lane, bypass or a
partial wet mix prevents a bake. The dry pass removes the leveler from a copy
and reads the selected pre-fader tap. Other tracks keep their mix settings so
an earlier compressor still receives the correct sidechain.
