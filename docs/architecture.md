# The engine pipeline

This page follows one `.ocp` document from text to a WAV file and names the
stage that owns each decision. The types it mentions are documented in the
`oc-engine` and `oc-dsl` API pages.

```text
.ocp text
  │ parse                                oc-dsl::authored
  ▼
Authored project                         oc-dsl::authored::Project
  │ schedule and lower                   oc-dsl::authored
  ▼
Playback score                           oc-dsl::ast::Project
  │ interpret                            oc-engine::interpret
  ▼
timed channel events per track
  │ sources                              oc-engine::block_source, oc-synth, oc-host
  ▼
per-track stereo buffers
  │ graph                                oc-engine::graph
  ▼
track effects → sends → buses → master
  │ loudness                             oc-engine::render
  ▼
master limiter → 32-bit float mix
  │ WAV writer                           oc-engine::wav
  ▼
.wav file
```

## 1. Parse and validate

`oc_dsl::authored::parse_document` reads the clip document. Keep the authored project for editing and formatting. Scheduling resolves placement windows and event times. Playback preparation also checks whether the renderer can represent the project. An unsupported source transform or routing layout can fail here even when the file formats correctly. Loading media and devices can still fail later.

Desktop project installation transfers the file lock and keeps the read
handle until history is attached. Recheck the file stamp before reusing
the digest from that read. If the file changed, skip history attachment.
A fresh read of the replacement could associate the wrong journal.

The desktop keeps the source text, authored project and playback score tied
to the same document revision. The native command validates each edit and
records the history change. The frontend reconciles published subtrees before
updating the timeline and editor. See [Desktop edit publications](components/oc-gui.md#desktop-edit-publications).

For a structural edit, resolve every source selector on the checked base.
Use the existing declaration index for a local replacement or a supported
single-block insertion or removal. If the index cannot establish a safe
boundary, validate the candidate with the full reader. Keep the exact
source ranges with the candidate only while the reader still matches the
installed snapshot. A changed byte offset alone does not identify an owner.

On turn Rewind, match the recorded owner identity and content before
applying the inverse. To restore a deleted declaration, check its surviving
neighbors and the insertion gap. Replay the selected edits in reverse on a
private candidate, then check its references and playback before publishing.
If another edit now depends on a removed owner, leave both the project and
the conversation intact.

Use the placement clock for range edits. Split at pass boundaries when a
single offset would shift a later repeat. A whole-bar clock change maps
meter by bar and tempo by musical position. Check the downstream join on
the resulting clock. Ordinary transfers leave the destination clock in place.

Native close and quit handlers try the document lock without waiting.
A busy document goes through the same panel decision as unsaved edits.
Preparation, discard and exit approval can wait on the blocking pool.
The desktop requests an explicit process exit only after approval.

## 2. Interpret the arrangement

`Project::lower` builds the playback score. Each pass contributes events within its own time window. Sections and markers annotate the timeline. Each placement owns an independent performance for each instrument it uses. Passes of that placement share one note history, controller state, and insert chain. Reusing the clip creates separate performances while keeping the same authored preset. A single playlist row can feed several score tracks. In the remaining stages, a track means one of those channels.

For ordinary playback, the lowering cache can reuse placement timing when the clock and every referenced definition still match. An edit to a shared definition invalidates the rows that use it. The scheduler still assembles active performances and charges expansion limits in document order, since earlier rows may have changed the remaining budget. Preview and contribution mapping build their own schedules.

Timeline previews project the selected placement or track and its detector
dependencies onto the original clock before lowering. They keep a detector's
feed while removing its unrelated audible outputs. A shared definition that
needs incompatible masks is rejected. A clip preview lowers one pass at
quarter zero, with the project's clock and the routes that the clip can feed.
The desktop publishes a prepared stream only while the document, request and
output device still match. For a sample definition the producer receives
the prepared clip lanes and keeps the file identity and version with the
parked stream. The desktop checks the pinned folder and source again on
a preview request, before attaching the stream to the device.

Offline range preparation captures the authored project, its edit index and
the media root together. A placement lookup uses the index when present.
For a wider selection, match each definition once and collect its placements
on the requested rows. Resolve the selection once before lowering. Reuse
the retained main and detector edges for native port probes and SFZ
diagnostics. Run file checks outside the document lock and validate the
snapshot again before publishing. A prepared score does not guarantee
that external files are unchanged.

Sample edits keep two clocks. A crop, warp anchor or gain point refers to the original recording. Validate anchors against the original frame count before projecting them onto a cropped or reversed slice. Placement time controls which part of that result plays. Use the shared media preparation path for live and offline audio. A vocal bake also depends on the resolved harmony plan and the tuned lead samples.

`oc_engine::interpret` turns the score into a flat timeline. The tempo and meter maps convert musical positions to sample times. The output is a per-track event list at sample-accurate positions. Interpretation schedules events without producing audio. Its cost still depends on the event count and the placement windows.

## 3. Render the sources

`oc_engine::block_source` asks each track's instrument for audio in blocks:
OpenSynth and the drum-kit engine render natively, the SoundFont player renders
`source: soundfont` presets, and `oc_host` drives a hosted plugin in its own
format. A source owns its performance state across blocks. A single
instrument can feed several output channels. Keep its source job separate
from the work on each output so that advancing the instrument once produces
all the outputs for that block.

Numbered hosted outputs map to the source's flat stereo pairs. Offline render
checks the requested pairs against the loaded instrument. Streaming playback
warns when a requested pair is outside the loaded source's capacity. Named
ports use display names from prepared CLAP and direct VST3 sources in desktop
playback and export and in CLI rendering. Preparation binds a name only when
its bus occupies one aligned stereo pair. Translated instruments and other
formats can use numbered outputs where their renderer supports them. Named
routes require the preparation path to verify the preset state and bus layout.
Editing can defer a route or automation binding that depends on a native port
name. Preparation checks the binding against the loaded layout before rendering.
A detector send keeps its port identity even when its receiving clip has no
active placement. Its tap can appear in a stem export without an audible return.
Hosted parameter lanes require receiver identity and value-domain facts,
including the value to restore when a lane ends.

## 4. Mix through the graph

### Native plugin lifetime

A VST2 load carries the installation, optional shell child and rendering
mode into the entry callback. Offline graphs and source lanes set the mode
before activation so processors can apply controls synchronously. It
survives worker changes, stopped probes and resets. Streaming instances
continue to distinguish UI calls from realtime processing.

A VST3 instance retains the factory until its component has terminated.
On Windows the factory and derived interfaces share a lifetime for the
successful `InitDll` call. After the final healthy interface release, the
host calls the matching `ExitDll` when exported and keeps the library
mapped. A native fault quarantines the session, including its exit call.

### Insert control order

The [VST2 host](vst2.md) resolves explicit insert controls against the
loaded parameter inventory. It restores the bank first, applies the
controls, probes latency with the transport stopped, then rebinds them
after reactivation. The mixer can update that baseline. A rewind restores
it through prepared handles, without looking up names or allocating in the
audio callback. Loading a bank or program invalidates the old handles.

For an effect without queued parameter events, the automation scheduler
splits processing at its existing event boundaries. It supplies the
segment clock before writing controls. The MIDI adapter and Intel bridge
forward that clock, including an absent clock. A scheduled value never
replaces the stored mixer value.

### Inspecting a signal

The clip compiler records the insert stage and authored effect count for
each output and bus before it folds balance into an insert chain. The
contribution map resolves a single listening target in a disposable score.
Detector-only sources are never candidates. The selected stage keeps the
requested insert prefix and its parameter lanes. Its output is captured at
unity ahead of pan and sends. A direct main output without an insert bus
uses the engine's physical track tap. Neither result can populate the
ordinary mix cache. The original document and its mix graph stay intact.

Bounce uses the same insert boundary and compensates the common graph
latency before placing the printed samples at their project time. It also
checks whether a single replacement preserves routing. An earlier print
keeps the remaining insert chain and output mix on a generated bus. The
replacement clip feeds the bus at unity. A source cut keeps dry routes
available at the input of the surviving chain. An insert cut that needs the
dry input is refused. The publication owns the rendered file evidence and
the structural changes together so Undo and Redo use the same source bytes.

An A/B trial lowers both candidates through the same range path. Each runs
with a fresh offline render cache, a common frame origin and synchronized
tap dependency evidence. Linked WAV reads use the project's pinned media
directory. The render reads private copies of verified bytes so both
candidates see the same inputs. The verified native PCM feeds the
project-clock comparator. Listening copies can use a separate delivery
rate. The live graph and its render cache are outside the trial. The
comparison releases the private copies when it completes.

### Signal order

`AudioGraph` prepares a directed acyclic graph of channel and bus dependencies.
One channel can feed several buses, and several sends can meet at one bus.
A sidechain supplies a processor input without adding that signal to the
destination's audible mix.

1. Process the channel inserts. A pre-fader send takes its signal before the
   fader. The default post-fader send follows the channel level.
2. Sum the routed inputs to each bus, process its inserts, then apply its
   return level. A bus can feed another bus. Delay compensation aligns
   paths that meet at a mix point.
3. Collect the master input. The pre-master stem taps this sum. Process the
   master inserts, then apply the master gain ramp. Lowering the master fader
   therefore leaves the level driving a master compressor unchanged.

### Window timing

`RangeOrigin` distinguishes an offline file from an authored project window.
`MixLayout` budgets the same total graph run for both. The project window
discards the common path latency as well as master insert latency. Offline
files keep the common lead-in. A change of origin invalidates the retained
mix and its window cache. The eager worker and its foreground replacement
both request project time. The reverse graph walk includes the lead-in when
planning the raw frames needed for such a window.

The synchronized clock reads each individual path's latency from that graph.
A named bus request and a simultaneous capture use the same bus clock.
Requesting the bus alone keeps the other paths running for sidechains
without retaining a track stem per source. Effect delays that create an
echo stay audible.

### Execution order

The streaming producer and offline renderer can schedule sources, track
processing and buses together. The prepared graph in `graph/parallel.rs`
owns the eligibility decision. A bus becomes runnable when the jobs supplying
its inputs finish. The routing plan fixes the order of summation even when
workers finish in a different order. Before dispatch, the graph removes
proven empty post-insert inputs and unfed buses from the jobs for this block
and resolves their outgoing dependencies. Other jobs are ranked by remaining
path cost. A preallocated hierarchy of ready bits lets workers claim the
highest priority available job without walking past all completed jobs.
Only the leaf bit grants ownership. The last dependency publishes its writes
before another worker reads them.

When a spectrum analyser or control source needs a different read order,
or the prepared plan does not match the source layout, the caller renders
sources first and then runs the graph in stages. Use this same decision for
new consumers. A second eligibility check in a caller can accidentally
disable parallel work or advance a source twice.

When the full source buffers exceed the offline memory budget, the renderer
can spool source audio and feed the same graph in blocks. For a static mix
that preserves silence, the spool records the first and last stored frames
of each source. A delayed route receives every block from the first frame
through the last frame plus its longest active compensation delay. This
keeps gaps and delayed tails intact. The prepared graph plans those reads
from the stored spans and its routes. The requested output length advances
the clock even when every input buffer is empty.
Key taps and stem capture still receive explicit silence. Downstream effects
on reached buses and the master continue processing through the end.

Resident and spooled inputs use the same offline schedule. A resident track
enters before its inserts. A spooled track enters after them because the
first pass already applied its gain to measure stereo width. Both still
publish key taps and run the fader and sends. Reserve the extra memory for
pre-fader copies and bus scratch before enabling scheduled blocks. Capture
and hosted inserts keep their ordered processing and teardown.

### Built-in controls and delay compensation

`oc-device-schema` owns each control's unit and its `DspBinding`. Static
values and lane points use the same catalog units. Links, smoothing and
touch operate in that space. Bind the setter when compiling the lane and
convert only the final write. A reset restores the original setter and its
saved DSP value directly. This matters for time-based reverb decay.

`oc_device_schema::automation` classifies timing changes. Configuration
switches require a graph rebuild. A movable detector tap or an automated
bypass reserves its signal path in `prepare_parameter` before the graph
computes compensation. Static edits that can change an unreserved delay
rebuild the affected chain. The dry path, wet path and parallel returns
must deliver the same input frame together after a seek or reset.

Preserve the distinction between a disconnected key and a connected key
that ends inside a block. Each processing segment keeps the available key
frames. The routing wrapper supplies silence for the remainder using
prepared storage, including across tempo and parameter boundaries.

## 5. Loudness, limiting and the sample rate

The mix stays 32-bit float until the WAV writer. If the project declares
`loudness:`, `oc_engine::render` measures the finished mix and applies the gain
in up to two deterministic passes, each starting from the unmodified mix and
each followed by the master limiter at a −1 dBTP ceiling. The correction
passes reuse one scratch buffer. `normalise_loudness` reports achieved LUFS,
residual and gain reduction per pass. A peak between samples can engage
the limiter even if the largest individual sample is below the ceiling.

Integrated loudness uses the stricter of the absolute −70 LUFS gate and
the relative gate on the final pass. At end of input the peak interpolator
alone receives 31 zero frames to finish its filter history. Duration,
sample peaks, RMS and loudness count only original frames.

Sample rate is a property of the render, not of the project: `ocp render`
defaults to 44.1 kHz and accepts 8 kHz to 192 kHz, the range the sampler runs.
Media that was decoded at another rate is converted with a Kaiser-windowed sinc
converter whose tap count comes from the quality rung; `export: { resample: N }`
selects the render rung and `live_resample: N` selects the cheaper rung used for
streaming preview. Sample-rate conversion runs on the offline and media-loading
paths only, never in the audio callback.

## 6. Write the file

`oc_engine::encode` is the only module that decides how float precision reaches
the file: it measures the mix before quantisation, then a container encoder
writes it. The container (`wav`, `flac`, `mp3`) and its options — depth (`i16`,
`i24`, `f32`) and TPDF dither for WAV, a compression level for FLAC, a CBR
bitrate or VBR quality for MP3 — come from the project's `export:` block or from
the command line, and the same seed and length always produce the same bytes.

The desktop audio dialog records the format in a clip project through a
revision-checked edit of the project header. The edit uses the source index and
preserves comments and unrelated fields. MP3 requests omit PCM depth and dither.
The MIDI report and writer both read the committed playback projection and
refuse an export if the current clip document has no playable score.

### Playthrough capture

[Recording a playthrough](manual/gui.md) uses one offline mix. Its sample count
sets the frame clock, including the release tail. A private instance of the
editor advances to each timestamp and waits for fonts and waveform peaks.
The encoder takes a frame before the clock advances again.

The playthrough command reports the available encoder, pixel bounds, rate
options and defaults to the dialog. It checks the requested size and rates
again before opening a capture surface or rendering the mix. The video
setting selects one rate policy per export. Only x264 accepts the quality
presets. A target video bitrate excludes a quality setting, and the AAC target
is independent. The result reports those settings alongside the byte count
of the published file. Neither the settings nor the size estimate change the
project or its audio export preferences.

For an unscaled clip timeline on macOS, the webview reports the visible bounds,
scroll position and playhead location. The recorder keeps one native frame.
It shifts the scrolling rows by whole pixels and requests fresh WebKit pixels
for the header, the old and new cursor bounds, and the exposed edge. Track
headers and the footer stay fixed. A changed layout or asset revision,
fractional motion, or a backwards jump requires a full snapshot. Score views
and other platforms use full snapshots. New time-dependent visuals must be
covered by the refreshed regions or invalidate reuse.

## Where the caches sit

- `media_cache` holds decoded audio, resampled buffers and waveform peaks.
  File identity includes the path, modification time and size. Resampled
  products also depend on the requested rate and quality. A short output
  window alone tells you nothing about how much input a decoder reads.
- `render_cache` can retain per-track products for reuse across renders.
  A range borrows a validated master and copies only the requested frames.
  The desktop retains one full mix and one selection under the document
  revision and sample rate. A different selection replaces the previous
  entry only after successful publication and budget admission.
  An offline render may hold the entire mix. Streaming playback instead
  prepares blocks ahead of the device. When you change a cache key, check
  both reuse and invalidation against the inputs that change the audio.
- `loudness` identifies a self-contained OpenSynth patch by its content,
  including effects. Streaming and offline preparation share the trim queue.
  When several lanes repeat a patch, offline workers can claim independent
  measurements before rendering those lanes. The worker count and the order
  in which the mixer receives the results stay fixed. Patches that need
  external files or hosted effects keep their separate preparation path.

A volume envelope can span long gaps between placements. For plain positive
gain, a silent block advances the envelope clock without evaluating each
sample. The next block looks up its segment at the new sample position. Live
touch still advances its handoff during silence. Effects, delay lines and
sidechain detectors still process their inputs and tails.

For a full cache render, each instrument's declared release extends from that
source lane's last event. A later note or audio clip on another lane does not
restart that release. The render also preserves the normal fallback tail,
the arrangement end and any requested minimum duration. Graph effect tails
extend the resulting source horizon.

The full renderer and streaming playback use the written end of a timed
phrase when there is no section schedule. Lowering records the end of an
instrument placement there, including its final rest. Convert it on the
project clock at the render rate. This lower bound never restarts a
release or extends an explicitly requested window.

If the sources cannot all fit in memory, the offline renderer can stage eligible tracks in bounded batches and run the same bus graph with one worker pool for the whole pass. Empty inputs may be omitted only when no delayed route, tap or control feed needs their history. Bus tails continue through silent blocks. A retained stereo master can serve a subsequent full-mix window. Its missing track buffers stay dirty and cannot answer a subset request. A sparse subset keeps the original track indices and latency graph.

An exact range with track stems uses the same block graph when its sources
can be staged independently. A scratch render owns the window. It keeps
the prefix needed for routing and processor state out of the returned PCM.
Only a complete capture can populate the reusable full-length stem cache.

## Realtime rules

The desktop render thread produces blocks and puts them in a ring buffer.
The device callback consumes queued frames. It cannot wait for a graph job
or a cache miss. Keep allocation, locks, logging, file access and worker
creation out of the callback, including during seeks and resets.

A deferred instrument or a newly audible source joins the existing mixer.
The producer prepares its source effects before reading their latency. A
source that fits the reserved delay only updates its own lines. Otherwise
the producer updates the graph's input latencies and block schedule in place.
Main and auxiliary outputs use the same track reference. Unchanged delay
lines retain queued audio, while changed lengths start with empty lines.
Mixer inserts retain their state. Structural project edits still rebuild
the graph.

For a live OpenSynth audition, the producer checks a parameter against the
voice and rack layout prepared for that stream. The audio callback applies
compatible values to existing slots. The host prepares bypassed time effects
and reserves modulation slots before the first callback. An edit that changes
the required storage or filter design retires the matching audition after
the document edit succeeds. The next note prepares the edited instrument.

Trace a playback change through `render_thread/lane_render.rs` for source
submission, `graph/parallel.rs` for dependency scheduling and the desktop
`audio.rs` for device consumption. Measure time to the first correct block
separately from sustained throughput.

See [Playback latency](playback-latency.md) for the measurements behind these
rules, and [oc-engine](components/oc-engine.md) for the modules that implement
each stage.
