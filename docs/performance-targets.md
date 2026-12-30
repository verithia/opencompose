# Performance targets

The product targets, the reference session they are measured on, and the protocol
that keeps the numbers comparable. A change that misses a target is a regression;
a change that moves a number without this protocol is not evidence.

## Targets

| # | Target | Value | Applies to |
|---|---|---|---|
| 1 | Offline render throughput | **≥ 10 s of audio per wall second** (render time ≤ 10 % of the rendered duration) | the reference session below, on 4 cores |
| 2 | First audio block | **< 50 ms** from the play request to the first block reaching the device | any project, cold or warm; lazy source building is allowed inside the budget |
| 3 | Automation | the reference session carries automation lanes on every synth and instrument track | target 1 is measured with them active |

"10 s per second" is throughput, not headroom on one stem: it includes every
effect on every bus and the master chain.

The 50 ms budget is the *first block*, not the whole mix being ready. A project
may build sources lazily, but the device must start producing audio inside the
budget; the rest of the graph may fill in behind the stream.

## Reference session

One project, checked into `benchmarks/session-20tracks.ocp`, so every
measurement uses the same material:

- **20 tracks**: 8 OpenSynth synth tracks, 8 instrument tracks (SoundFont
  programs), 4 sampler tracks (drum kits).
- **Automation** changes volume on all sixteen pitched parts. Pan stays fixed. Playback omits CC74 brightness curves and per-note vibrato.
- **4 buses**, each with a rich chain: compression, EQ, saturation and a
  time-based effect at minimum, plus a send from the tracks that feed it.
- **Master** with its own compression and limiting.
- Fixed length (32 bars at 120 BPM = 64 s of audio), fixed tempo, no plugins, no
  external sample libraries, so the render is deterministic across machines.

Plugins are deliberately excluded: their cost belongs to the plugin, varies per
install, and would make the gate machine-dependent. Plugin projects are measured
by the same script with `OCP_BENCH_PROJECT`, but they are not the gate.

### Cold ten-second window

The range gate requests the first ten seconds of the complete reference mix
with a fresh cache on every run. All runs must pass. The one-second budget includes project loading,
source and effect preparation, processing, encoding and file publication. It
checks the returned PCM against the same interval of a full render; returning
silence, bypassing effects or timing an already rendered slice cannot pass.

```sh
OCP_RENDER_THREADS=4 taskpolicy -t 0 cargo test --release -p oc-engine \
  --features perf-tests --test all \
  synth::range_window_perf::cold_full_mix_ten_second_budget -- --exact --nocapture
```

For a debug check, use the same cold path with one run and the full PCM
comparison. The debug check makes no speed assertion.

```sh
cargo test -p oc-engine --features perf-tests --test all \
  synth::range_window_perf::cold_full_mix_matches_the_reference -- --exact --nocapture
```

`OCP_RANGE_PROJECT` and `OCP_SF2` select another authored clip project and resource bank.
`OCP_RANGE_REPEAT` controls repetition. Report cold-window and warm-cache
measurements separately. External plugins may add loading or readiness delays;
those remain part of the measured cold duration and are not a passing result
when the one-second budget is exceeded.

Before counting a warm range as a hit, the render cache checks the sample
rate and the shared score clock as well as the individual sources. Changing
tempo, meter or swing invalidates the master and post-insert snapshots even
when the notes are unchanged. Check a warmed selection against a fresh
render of the same selection before comparing timings.

### Cold ten-second audition

The audition test requests ten seconds of the same native reference mix at
0, 9, 16, 27, 33, 40, 42, 54, 55, 64 and 65 seconds. Each render uses a fresh
render cache. The last three starts cross the end of the arrangement or begin
in the effect tails. Check that these still use a bounded mixer window.
Timing includes project loading, source and effect preparation, processing,
encoding and file publication. The test compares every offset with one full
render after timing. At zero it checks exact sample bits. Across the sweep
it reports the worst peak and RMS sample differences and enforces limits of
0.001 peak and 0.0001 RMS on the interleaved float PCM.
The timing summary reports the fastest, median and slowest run at each offset.

```sh
OCP_RENDER_THREADS=4 OCP_RANGE_REPEAT=1 taskpolicy -t 0 \
  cargo test --release -p oc-engine --features perf-tests --test all \
  synth::range_window_perf::cold_full_mix_audition -- --exact --nocapture
```

The sweep shares preset calibration in memory, even across fresh render
caches. Use a separate process and a distinct empty trim directory at each
offset to measure cold calibration and enforce the 10× speed target. The gate
requires an optimized build, one `OCP_RANGE_AUDITION_START` in seconds and
`OCP_RANGE_REPEAT=1`. Use `--exact` to isolate the selected test in the new
process. The slowest individual repeat across all offsets decides the gate.
Every cold run must finish in one second or less. Report the fastest and
median durations for context. Use fresh directories and processes for each
repeat, as in the three-repeat sweep below.

```sh
(
  failed=0
  for run in 1 2 3; do
    for start in 0 9 16 27 33 40 42 54 55 64 65; do
      trim_cache=$(mktemp -d) || exit 1
      if ! OCP_PRESET_TRIM_CACHE_DIR="$trim_cache" OCP_RANGE_AUDITION_START="$start" \
        OCP_RANGE_AUDITION_SPEED_GATE=1 OCP_RANGE_REPEAT=1 OCP_RENDER_THREADS=4 \
        taskpolicy -t 0 cargo test --release -p oc-engine --features perf-tests \
        --test all synth::range_window_perf::cold_full_mix_audition -- --exact --nocapture; then
        failed=1
      fi
    done
  done
  exit "$failed"
)
```

For a short audition, set `OCP_RANGE_AUDITION_MS` to a whole number from 1
through 10000. Leave it unset for the ten-second default. The same harness
checks the requested PCM length, signal and residual limits at either duration.
The speed gate gives each run one tenth of the requested duration, so a
250 ms audition must finish within 25 ms.

For a 250 ms cold sample at 27 seconds, use a fresh process and an empty trim
directory as in the ten-second sweep.

```sh
(
  trim_cache=$(mktemp -d) || exit 1
  trap 'rm -rf "$trim_cache"' EXIT
  OCP_PRESET_TRIM_CACHE_DIR="$trim_cache" OCP_RANGE_AUDITION_START=27 \
    OCP_RANGE_AUDITION_MS=250 OCP_RANGE_AUDITION_SPEED_GATE=1 \
    OCP_RANGE_REPEAT=1 OCP_RENDER_THREADS=4 taskpolicy -t 0 \
    cargo test --release -p oc-engine --features perf-tests --test all \
    synth::range_window_perf::cold_full_mix_audition -- --exact --nocapture
)
```

### Prepared listening windows

Measure the idle worker separately from the cold sweep. Use the same score,
cursor, sample rate and render options for both measurements. Keep a continuous
render as the PCM reference. A foreground request on an empty cache still has
the cold target above.

1. In a fresh session, seek repeatedly, then stop at the test position. Record
   the time from the last seek through publication, including the idle delay.
   Sample `EagerAuditions::stats` to distinguish a published window, a cancelled
   job and an admission refusal. Report background CPU time and peak resident
   memory alongside wall time.
2. Request 250 ms of the master at that position. Verify that the eager hit
   count increases. Time both the engine read and the complete listening
   command, including encoding. Compare its PCM before encoding with the same
   range from the continuous render, using the cold sweep's error limits.
3. Change a note beyond a proven source deadline, then edit an audible input
   or a sidechain key. Verify reuse in the first case and a miss in the second.
   Repeat after replacing a referenced sample and after switching documents.
4. Seek while a job runs, then start playback or export. Verify that the
   foreground can proceed without joining the worker, stale work cannot
   publish, and the exact export matches a run with no preparation.

Report the slowest request in each group, the number of misses and the cost of
preparation. Count a fallback as a foreground render even if a different cache
serves it. The warm result cannot satisfy a cold performance gate.

The release probe exercises the desktop and agent listening command without
opening an audio device. It issues a first request to load the media, then
checks for a real hit at each subsequent position.

```sh
OCP_RENDER_THREADS=4 cargo test --locked --release -p oc-gui --lib -- \
    prepared_master_listening_cost --ignored --nocapture
```

## Protocol

```sh
# macOS: QoS tier 0, 4 cores, warm release binary, no loudness normalisation
OCP_RENDER_THREADS=4 taskpolicy -t 0 scripts/perf/render_bench.sh

# the manual form of the same render
OCP_RENDER_THREADS=4 taskpolicy -t 0 ./target/release/ocp render \
    benchmarks/session-20tracks.ocp --output /tmp/perf.wav \
    --sample-rate 48000 --no-loudness-normalisation

# the harness does the arithmetic and fails under the target
scripts/perf/render_bench.sh
```

Rules:

- **`taskpolicy -t 0` on macOS, always.** A background-QoS process is scheduled
  onto the efficiency cores. The same binary on the same track read **17.0 s of
  user CPU at default QoS against 7.09 s at tier 0** (2.4x), and the same session
  read 2.58–3.01x against 9.06–9.26x. The tier, not the load average, is the
  largest source of spread between runs; a number taken without the tier is not
  comparable with one taken with it.
- **Warm binary.** Build first; the harness does not count compilation.
- **`OCP_RENDER_THREADS=4`** sets the worker budget for the CLI and engine
  benchmarks above. Keep the same budget when comparing their results.
- **Release build** for the published number. A debug number may be quoted only
  with the profile named, and never against these targets.
- **Throughput = rendered seconds ÷ wall seconds**, measured around the render
  call (process start and parse excluded where the tool reports them).
- **Whole-project export benchmark only.** The harness repeats the render
  (`OCP_BENCH_REPEAT`, default 3) and prints every run's ratio next to the load
  average it was taken at. For that benchmark the median decides. For cold
  windows, the slowest individual request decides.
- **Quote the tier and the load with every number** — `10.4x (tier 0, load 3.8)`
  is evidence; a bare ratio is not. Compare code against another binary in an
  interleaved A/B taken in the same window, never against a ratio recorded on a
  different day.
- **The first-block target** is measured by the playback harness in
  `crates/oc-gui` (`commands::tests::host::review_preview_latency` prints the stage
  table) and by the app's own log (`Play dispatched` → first callback), not by
  the offline renderer.

For a cold simulated-device sample, run the following command once per
process. Repeat it three times and report the median. Set `OCP_STREAM_PRELOAD=1`
to press Play immediately after queuing the open warm-up. Leave it unset to
start without preload. `OCP_PROFILE_PLAYBACK=1` includes preparation timings.
The desktop render thread takes its worker budget from `gui-settings.yaml`.
The GUI test commands use a fresh process-private configuration and follow
the machine's available parallelism by default. Report the worker budget with
the results. To pin the budget in a GUI test, have the harness save
`render_threads: 4` and `parallel_tracks: true` in its private settings before
preparing playback. GUI tests ignore `OPENCOMPOSE_CONFIG_DIR`, and
`OCP_RENDER_THREADS` affects only the CLI and engine defaults.

For a calibration-cache comparison, point `OCP_PRESET_TRIM_CACHE_DIR` at
an empty directory on the first run and reuse it for a fresh-process hit.
Release builds use the per-user cache automatically. The bounded cache holds
exact gains from the existing calibration probe for self-contained native
presets. It keeps up to 512 records and can retain four presets that map to
the same group of slots. Lookups verify the complete preset key. File-backed
presets and hosted effects still measure on the existing path.

```sh
OCP_STREAM_PROJECT="$PWD/examples/opensynth_showcase.ocp" \
  taskpolicy -t 0 cargo test -p oc-gui --profile perf --lib -- \
  first_block_tests::review_fresh_project_first_block --ignored --exact --nocapture
```

Set `OCP_STREAM_REQUIRE_AUDIBLE=1` for an audible project to additionally
require non-silent PCM from the fresh simulated output instance. The report
prints first-delivery latency separately from time to non-silent PCM; a silent
callback alone does not verify that the prepared sources can play.

To measure Play after replacing an authored clip preset, use the same test
binary for all samples and start a fresh process for each sample. Alternate
`OCP_PRESET_REPLACE_CONTROL=0` and `OCP_PRESET_REPLACE_CONTROL=1` to compare the
idle worker with the worker disabled. Keep `OCP_PRESET_TRIM_CACHE_DIR` unset
and use the same idle delay in each pair. Repeat with
`OCP_PRESET_REPLACE_IDLE_MS=0` for an immediate press.

```sh
OCP_PRESET_REPLACE_CONTROL=0 OCP_PRESET_REPLACE_IDLE_MS=1000 \
  taskpolicy -t 0 cargo test -p oc-gui --profile perf --lib -- \
  first_block_tests::review_first_block_after_clip_preset_replace --ignored --exact --nocapture
```

The report gives the edit time, trim readiness at Play, command dispatch time,
and first-block delivery time. The simulated device checks that it receives
audible PCM from the replacement.

## Perf test set and profile

The timing/throughput harnesses are behind the `perf-tests` feature, so a plain
`cargo test --workspace` neither compiles nor runs them; the default CI gate is
the non-perf suite. The set is the two vocal CPU-budget unit tests,
`range_window_perf`, `audio_clip_perf`, the six `synth_perf` harnesses and the
two `device_cpu` profiles, plus the DSL score-growth check. Run the whole set
explicitly through the `perf` profile, which inherits `dev` (line tables,
debug assertions) and sets
`opt-level = 2` for `oc-engine`, `oc-dsp`, `oc-host`, `oc-synth-core`,
`oc-synth-fx` and `oc-gui` (the crates the harnesses and the real-time path
measure):

```sh
cargo test --locked -p oc-dsl -p oc-dsp -p oc-engine -p oc-synth-core --features perf-tests --profile perf
```

Measure the 20-track clip project and the generated sessions in the same
process. Run the cases serially so the comparison uses the same machine load.

```sh
cargo test -p oc-dsl --features perf-tests --lib -- authored::perf --nocapture --test-threads=1
```

The harness reports warm medians of seven runs for parsing with source maps,
schedule resolution, session checks, semantic validation, formatting and
checked readback. The generated cases also compare local reparsing against
a fresh parse after edits near the beginning and end of a session. The
ordinary example tests check diagnostics and source ranges after breaking
and restoring a preset reference in every shipped project.

The separate internal score check parses 1,024 and 4,096 notes in both phrases and named patterns,
including source-map construction. Four times the notes must take at most ten
times the median parse time on the same machine. This catches repeated scans
from the document start for each note location without imposing a CPU-speed
requirement. Run it with
`cargo test -p oc-dsl --features perf-tests --test all -- growing_scores`.
The ordinary suite separately checks late Unicode/CRLF diagnostics and that
every note survives a large parse.

Build the GUI with `cargo build -p oc-gui --profile perf` to put it in
`target/perf/oc-gui`; `target/debug/` holds the default build and test
artifacts only. Plain `dev` optimises nothing, which is what keeps the default
build and test compile fast.

The `perf` profile also optimises the dependencies used for project integrity
checks and history checkpoints. It sets `opt-level = 3` for `sha2` 0.10,
`flate2` and `miniz_oxide`. Use this profile when measuring an edit or first
Undo that synchronises pending history.

The `device_cpu` reverb harness's full/legacy ceiling is 3.5: the reverb
measures 2.48 under release and 2.83–2.91 under `perf` (best of seven), so the
ceiling sits above both profiles with margin. The synth harnesses also require `oc-synth-core`/`oc-synth-fx` in the profile: at dev
speed the dense patch misses the 0.5x-realtime assertion by 4x.

A scoped harness run works the same way:

```sh
OCP_RENDER_THREADS=4 cargo test -p oc-engine --features perf-tests --profile perf \
    --test all synth::range_window_perf::range_window_cost -- --exact --nocapture
```

## Reference measurement (example)

The table below is one measurement on the reference machine, provided as an
example of what the protocol produces. It is not a contract: the targets and the
protocol above are. Raw per-session logs — every repeat, its load average, the
instrumented stage runs — stay outside the repository, so re-measure before
drawing a conclusion about a change.

| Target | Measured | Where |
|---|---|---|
| 1. Render ≥ 10 s/s on 4 cores | **10.07x** median of three runs (10.07 / 9.41 / 10.65), tier 0, load 9.0–9.8, 4 threads, GM font | `scripts/perf/render_bench.sh` |
| 2. First block < 50 ms | 25–37 ms for a builtin preset audition, 29–34 ms for a track preview (debug, production path) | `docs/playback-latency.md` |

The reference machine is a 12-core Apple M4 Pro. Quote its numbers with the
tier and the load, as the protocol requires, and remember that the values move
between runs.

The reference session renders 66.002 s of audio (32 bars at 120 BPM plus the
2 s instrument/effect tail) at 48 kHz. The SoundFont tracks use GM programs, so
the harness runs with a GM font through `OCP_SF2`; the harness default is the
checked-in test fixture, which measures within 4 % of the GM font at the same
load. `ocp render --report` prints peak, true peak, RMS, crest and integrated
loudness for the rendered WAV.

**Read a ratio only with its tier and its load.** The protocol above is the
only way these numbers compare: the same binary on the same session reads
2.58–3.01x at background QoS and 9.06–9.26x at tier 0, so a ratio that does not
name its tier is not evidence.

On the reference machine the source phase is the bound: the reference session's
texture track alone sets the phase end, and the pad track is within 7 % of it,
so a per-voice saving converts to wall 1:1 only until the pad becomes the bound.

### Where the four-thread wall time goes (example run)

One instrumented run with `OCP_RENDER_STAGES=1`, 4 threads, 66.002 s of audio
on the reference machine. Stage times move ±15 % between runs. `bus fan-in` sits inside `bus chains`; every other row
is a separate slice of the render.

| Stage | Time (ms) |
|---|---:|
| pattern previews | 0 (skipped) |
| soundfont source tracks | 1046.8 |
| builtin source tracks | 3892.9 |
| track FX chains (parallel) | 563.0 |
| track routing and sends | 415.6 |
| bus chains (incl. fan-in) | 795.3 |
| — bus fan-in | 11.4 |
| master chain | 514.8 |
| output gain + WAV write | 21.9 |
| **sum of the rows** | **7261** |

The rows are non-overlapping stage measurements, not the enclosing
`mix + buses + master` span; `interpret` (1.3–2.1 ms), `graph build` (0.4–0.5 ms)
and `output gain + loudness` (0.6–0.7 ms) fall below the millisecond scale of
this table. Stage runs and harness runs are separate executions, and the same
binary's wall varies between 6.15 s and 7.35 s across runs, so a stage sum and a
harness wall do not line up run for run.

What shapes the largest rows:

- **Pattern previews.** `render_patterns` renders every referenced pattern
  through the SoundFont player for the pattern browser, which a one-shot export
  never reads (about 0.87 s on the reference session).
  `RenderCache::set_pattern_previews(false)` skips it on the export path only;
  the GUI cache keeps it.
- **Bus chains.** The four reference buses each route straight to master, so
  nothing orders their chains. They run on the same four workers, and the
  returns are summed into master in declaration order afterwards, so the mix
  keeps the serial path's rounding. Nested buses or a bus used as another bus's
  sidechain keep the ordered serial path.
- **Builtin source tracks.** The 12 built-in jobs are ranked by voice-seconds
  times unison width, which starts the expensive tracks first. A queue in track
  order would leave the pad or the texture track in the last wave and end the
  phase at about 7.8 s; ranked, the phase ends at 3.9–4.9 s.

### Remaining serial time and the floor

The rows below come from the same example run as the stage table.

After the parallel source phase and the parallel buses, what is left in order is
deliberately ordered work:

| Serial item | Time (ms) | Why it cannot overlap |
|---|---:|---|
| track FX chains | 563 | one barrier, one chain per track |
| track routing and sends | 416 | each bus sums its tracks in track order |
| bus chains + fan-in | 795 | buses consume routed tracks; returns sum in declaration order |
| master chain | 515 | one stateful chain over the whole program |
| WAV write | 22 | after the master chain |
| **serial tail** | **2311** | |

The source phase is the rest (about 4.9 s in the instrumented run, 55–65 % of
the wall) and is bounded by two numbers: total per-track voice work divided by
four, and the heaviest single track. In the reference session those are roughly
19–21 s ÷ 4 ≈ 4.8–5.3 s and 4.0–4.7 s (the pad and texture tracks), so the
source phase is already within about 10 % of its scheduling bound.

That puts the current floor at about 6.2–7.0 s of wall on four cores
(9.4–10.7x), which is the range the status table's runs land in. Going clearly past
10x needs less per-voice synth work (the pad and texture tracks pay for unison
and polyphony over the full 66 s), not more scheduling: with today's per-voice
cost the 2.3 s ordered tail is over a third of a 6.5 s render and stops
shrinking.


### Range-window cost

A `tracks` range request is not the render gate, but the agent loop makes it
often enough that it has its own harness and protocol:

```sh
OCP_RENDER_THREADS=4 cargo test -p oc-engine --features perf-tests --profile perf \
    --test all synth::range_window_perf::range_window_cost -- --exact --nocapture
```

The harness renders `benchmarks/session-20tracks.ocp` in one process and times,
three times each on a fresh cache, a cold `tracks=[0,1]` window at
`[10 s, 11 s)`, a full render, the first and repeat warm window on the same
span, a window at `[60 s, 61 s)`, a 4-track window at `[20 s, 22 s)`, and a full
window after the subsets (which must report a cache hit). It prints the stage
table, the window path the engine chose and the snapshot bytes; the medians are
what counts, and the load average is printed beside every run.

Compare the same selection against a fresh render before interpreting the
timings. For the stock project the harness checks sample bits and requires
the repeat to hit the cache. For full-mix seeks use the
[cold ten-second audition](#cold-ten-second-audition) protocol. Record the
requested duration, start time, wall time, whether preset calibration was cached, and whether
the range was reused. For a late request, divide the requested seconds by
wall time when reporting audition speed. History-dependent processing may
run from the origin even when the caller asks for a short slice. Compare
that slice with a complete render including delay compensation. Check an
earlier slice, a repeat and an export with tails after the seek.

A numbered selection identifies rendered
sources. Several placements on one visible track can occupy separate
source slots.

A resident mix can serve a selection from post-insert snapshots or recompute
the selected chains from cached source audio. Snapshots cost 8 bytes per
frame, or 384 KB per track-second at 48 kHz. The default limit is 64 MiB.
The cache evicts the least recently used snapshot first.

When the offline mix exceeds its memory budget, the engine writes source
audio to temporary storage. Source batches account for the lane and track
buffers that coexist during summing. The mixer reads at most 8,192 frames
per track per block. The 1 GiB PCM limit covers the buffers admitted for
each stage. Separate costs include the temporary files, plug-in instances
and their private sample libraries. The full stereo master cannot isolate a track.
A fresh selection processes the graph from frame zero to preserve effect
history. The mixer records measured channel widths and whether each stored
span was empty. A silent span can avoid a second pass under the same insert
and input checks as resident audio. Missing data alone never proves silence.
An ambiguous mono source still needs a whole-program width check for panning.

One bounded prefix can hold either a remixable full prefix or a completed
selection. In an isolated graph, a selection of self-contained instruments
can reuse its stereo output even when other tracks use a SoundFont or kit.
A hit requires the same source set, project, sample rate, resource context
and file stamps. Stems and windows beyond that prefix require fresh work.
Authored rows are lowered into a project containing the selected material.
When its source history exceeds the 128 MiB allowance or its description
exceeds 1 MiB, the cache can still retain the exact stereo mix. This form
reserves 4 MiB of the same allowance for the description and keeps no track
buffers. A different projection or source set requires a fresh render.
The complete song master stays available separately.

After an edit in the same document, the foreground range cache can retain
one candidate stereo master. It discards the old stem buffers and graph.
The engine checks the current routing, clock, instruments, media and source
demand before returning audio. Exact prefixes include master lookahead.
Listening windows use the graph's per-source deadlines. A later plain synth
note may change if the earlier events, their order and the channel gain law
remain stable. A changed detector, an uncertain dependency or a new document
requires fresh work. Synchronized evidence capture still renders its own
signals and publication still checks the live document generation.

## Streaming chunks

Playback renders the project in chunks ahead of the device. A chunk of duration
`T` must render in at most `0.1 T` at the 99th percentile, so a stream keeps
headroom for the interface, other applications and plugin spikes, and the first
chunk after Play is ready within 100 ms.

A chunk runs on persistent block workers, one per core, that live as long as
the render thread and park when the transport stops. Source lanes, tracks and
buses are the nodes of one dependency graph:

- every source lane renders into buffers it owns;
- a track starts once its lanes have rendered: it mixes them with its clips,
  then runs its chain, gate, polarity and fader;
- a bus starts as soon as the tracks that send to it, the buses that route
  into it, and the tracks or buses whose key it reads have finished.

Among the ready nodes a worker takes the one that heads the costliest
remaining path to the master, ranked by a running average of each node's
measured time. A routing graph is often one long chain of heavy buses beside
many light ones; starting that chain first keeps it from waiting behind work
that has slack, and a bus no longer waits for lanes it does not hear.

A project whose tracks read keys or control signals, or a block with the
spectrum analyser open, renders every lane first and then runs the track
chains that read no key or control signal side by side before the buses.

Each destination sums its sources in a fixed order, so a chunk is bit-identical
to rendering it on one thread. The longest chain of dependent buses still sets
a floor: a chunk cannot finish before the plugins on that chain have run in
sequence.

Effects are called once per 1024-frame span of the timeline while a tempo map
is active, rather than once per source quantum, so a plugin that crosses a
process boundary on every call pays that round trip a few times per chunk.

Measure a project with the opt-in harness:

```sh
OCP_STREAM_PROJECT=/path/to/project.ocp OCP_STREAM_SECONDS=60 \
  OCP_STREAM_SEEK_SECONDS=30 cargo test -p oc-gui --profile perf --lib \
  render_thread::stream_budget_tests::review_stream_chunk_budget \
  -- --exact --ignored --nocapture
```

It reports the first chunk, the p50, p90 and p99 chunk ratios and real-time
speed, from the start and after a seek, and fails when a budget is missed.

## Why these two targets and not a single number

They fail differently. Target 1 is throughput on a saturated offline renderer:
it degrades when per-sample work or per-block allocation grows, and it is the
number that decides whether a 30-track song renders in a coffee break or in four
minutes. Target 2 is a deadline on the realtime path: it degrades when the play
path does work inline, and it is what makes the instrument feel immediate. A
change can easily improve one and break the other — moving work from the render
thread into the play path, or pre-rendering to hit the deadline — so both are
gated.

## CPU-budget tests are expressed in timing units, not seconds

A test that asserts "analysis must cost less than 0.5 s per audio second" is a statement about the machine at
that moment, so it fails on a loaded laptop and passes on an idle one — the worst outcome being that a real
regression is dismissed as a flake. The two vocal CPU-budget tests therefore measure a fixed reference
workload in the same process (`oc-dsp`'s `test_support::reference_seconds`, four million square roots plus
multiply-adds, best of three) and assert a **ratio** to it. They are part of the `perf-tests` set and are
only meaningful under the `perf` profile, where `oc-dsp` is `opt-level = 2`; a plain `dev` build runs them
unoptimised and the numbers are not comparable.

Measured under `--profile perf`: the analysis sits at 4.0 units and the
pitch shift at 4.6 (44.1 kHz), 5.5 (48 kHz) and 6.0–6.2 (96 kHz) units across repeated runs. The budgets
are twice the observed values — 8 for the analysis and 12 for the shift — so a doubling of the work fails
while load, which scales both sides of the ratio, cancels.

The budgets are tight enough to catch a change in work: lowered to 3 and 4, the
tests fail with
`analysis used 0.010 s per audio second, 4.0x the timing unit (budget 3)` and
`44100 Hz used 0.011 s per second, 4.6x the timing unit (budget 4)`.
