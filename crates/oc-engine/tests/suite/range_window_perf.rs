//! Timing harness for exact and audition range windows.
//!
//! Part of the `perf-tests` set: a plain `cargo test` neither compiles nor runs
//! it. Run it with the optimised `perf` profile:
//!
//! ```sh
//! OCP_RENDER_THREADS=4 cargo test -p oc-engine --features perf-tests --profile perf \
//!     --test all range_window_perf::range_window_cost -- --nocapture
//! ```
//!
//! `OCP_RANGE_PROJECT` overrides the project, `OCP_SF2` the SoundFont and
//! `OCP_RANGE_REPEAT` the number of timed runs (default 3). Every scenario uses
//! a fresh render cache, and the load average is printed beside each run.
//! `OCP_RANGE_AUDITION_START` selects one audition offset in seconds and
//! `OCP_RANGE_AUDITION_MS` sets the audition duration. See
//! `docs/performance-targets.md` for the cold calibration protocol and gate.
#![cfg(feature = "perf-tests")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use oc_engine::render_cache::{RangeRenderOutput, RangeRenderRequest, RenderCache};

fn project_path() -> PathBuf {
    if let Some(path) = std::env::var_os("OCP_RANGE_PROJECT") {
        return PathBuf::from(path);
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../benchmarks/session-20tracks.ocp")
        .canonicalize()
        .expect("benchmark project")
}

fn soundfont_path() -> PathBuf {
    if let Some(path) = std::env::var_os("OCP_SF2") {
        return PathBuf::from(path);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal-test.sf2")
}

fn repeat() -> usize {
    std::env::var("OCP_RANGE_REPEAT")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|count| *count > 0)
        .unwrap_or(3)
}

fn load_average() -> String {
    let output = std::process::Command::new("uptime").output().ok();
    let text = output
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .unwrap_or_default();
    text.split("load averages:")
        .nth(1)
        .map(|value| value.trim().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn gui_cache() -> RenderCache {
    // Match the GUI range cache: relative drum-kit samples resolve from the
    // project directory, and pattern previews stay enabled.
    let mut cache = RenderCache::new();
    cache.set_resource_root(project_path().parent().map(Path::to_path_buf));
    cache
}

fn render_full(cache: &mut RenderCache, project: &oc_dsl::ast::Project, ratio: u32) -> Vec<f32> {
    cache
        .render_full(project, &soundfont_path(), ratio, &mut HashMap::new())
        .expect("full render")
}

fn range(
    cache: &mut RenderCache,
    project: &oc_dsl::ast::Project,
    rate: u32,
    start: f64,
    end: f64,
    tracks: Option<Vec<usize>>,
    stems: bool,
) -> RangeRenderOutput {
    cache
        .render_range(
            project,
            &soundfont_path(),
            rate,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: (start * f64::from(rate)).round() as u64,
                end_sample: (end * f64::from(rate)).round() as u64,
                tracks,
                stems,
            },
        )
        .expect("range render")
}

fn timed<T>(label: &str, run: impl FnOnce() -> T) -> (T, Duration) {
    oc_engine::stage_log::begin();
    let started = Instant::now();
    let value = run();
    let elapsed = started.elapsed();
    let stages = oc_engine::stage_log::take();
    println!(
        "  {label:<28} {:>8.1} ms   load {}",
        elapsed.as_secs_f64() * 1000.0,
        load_average()
    );
    for stage in &stages {
        let track = stage
            .track
            .map(|track| format!(" #{track}"))
            .unwrap_or_default();
        println!(
            "      stage {:<22} {:>8.1} ms",
            format!("{}{track}", stage.label),
            stage.elapsed.as_secs_f64() * 1000.0
        );
    }
    (value, elapsed)
}

fn median(mut values: Vec<Duration>) -> Duration {
    values.sort_unstable();
    values[values.len() / 2]
}

fn benchmark_score(path: &Path) -> oc_dsl::ast::Project {
    let source = std::fs::read_to_string(path).expect("benchmark project file");
    oc_dsl::authored::parse(&source)
        .expect("benchmark project parses")
        .lower()
        .expect("benchmark is playable")
}

const MIX_RATE: u32 = 48_000;
const DEFAULT_MIX_DURATION: Duration = Duration::from_secs(10);
const MIN_AUDITION_MS: u64 = 1;
const COLD_SPEED_TARGET: u32 = 10;
const AUDITION_PEAK_LIMIT: f64 = 1e-3;
const AUDITION_RMS_LIMIT: f64 = 1e-4;

fn audition_duration() -> Duration {
    const OPTION: &str = "OCP_RANGE_AUDITION_MS";
    let value = match std::env::var(OPTION) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return DEFAULT_MIX_DURATION,
        Err(error) => panic!("read {OPTION}: {error}"),
    };
    let max = DEFAULT_MIX_DURATION.as_millis() as u64;
    let millis = value
        .parse::<u64>()
        .ok()
        .filter(|millis| (MIN_AUDITION_MS..=max).contains(millis))
        .unwrap_or_else(|| {
            panic!("{OPTION} must be a whole number of milliseconds in {MIN_AUDITION_MS}..={max}")
        });
    Duration::from_millis(millis)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MixWindow {
    Exact,
    Audition,
}

struct MeasuredWindow {
    start: u32,
    elapsed_runs: Vec<Duration>,
    audio: Vec<f32>,
}

/// Includes project loading, fresh-cache preparation, the complete mix graph
/// and file publication. The shared reference is rendered after the timings.
fn cold_mix_windows(
    mode: MixWindow,
    duration: Duration,
    starts: &[u32],
    runs: usize,
) -> Vec<MeasuredWindow> {
    let duration_ms = duration.as_millis() as u64;
    let frames = u64::from(MIX_RATE) * duration_ms / 1_000;
    let path = project_path();
    let font = soundfont_path();
    let directory = tempfile::tempdir().expect("guarded range benchmark outputs");
    let mut reference_project = None;
    let mut windows = Vec::with_capacity(starts.len());

    for &start in starts {
        let mut elapsed_runs = Vec::with_capacity(runs);
        let mut first_audio: Option<Vec<f32>> = None;
        for run in 0..runs {
            let output_path = directory.path().join(format!("range-{start}-{run}.wav"));
            let kind = match mode {
                MixWindow::Exact => "exact full mix",
                MixWindow::Audition => "full-mix audition",
            };
            let label = format!("{kind} {duration_ms}ms at {start}s run {}", run + 1);
            let ((project, output, _cache), elapsed) = timed(&label, || {
                let project = benchmark_score(&path);
                let mut cache = RenderCache::new();
                cache.set_resource_root(path.parent().map(Path::to_path_buf));
                let start_sample = u64::from(start) * u64::from(MIX_RATE);
                let request = RangeRenderRequest {
                    start_sample,
                    end_sample: start_sample + frames,
                    tracks: None,
                    stems: false,
                };
                let output = match mode {
                    MixWindow::Exact => {
                        cache.render_range(&project, &font, MIX_RATE, &mut HashMap::new(), request)
                    }
                    MixWindow::Audition => cache.render_audition_range(
                        &project,
                        &font,
                        MIX_RATE,
                        &mut HashMap::new(),
                        request,
                    ),
                }
                .expect("cold full-mix window");
                let mut spec = oc_engine::encode::EncodeSpec::for_project(&project, MIX_RATE);
                spec.container = oc_dsl::ast::ExportContainer::Wav;
                spec.wav.depth = oc_dsl::ast::SampleFormat::F32;
                spec.wav.dither = false;
                oc_engine::encode::encode_to_file(&output_path, &spec, &output.audio)
                    .expect("publish benchmark audio");
                // The timing ends at publication. Drop the cache afterward.
                (project, output, cache)
            });
            elapsed_runs.push(elapsed);
            println!(
                "      {:.2}x; bounded mixer start {:?} frames",
                duration.as_secs_f64() / elapsed.as_secs_f64(),
                output.audition_start,
            );
            assert!(!output.cache_hit, "every sample starts with a fresh cache");
            assert_eq!(output.frames, frames as usize);
            assert_eq!(output.audio.len(), output.frames * 2);
            assert!(output.audio.iter().all(|value| value.is_finite()));
            assert!(output.audio.iter().any(|value| value.abs() > 1e-5));
            if start == 0 || mode == MixWindow::Exact {
                assert_eq!(output.audition_start, None);
            } else if start >= 9 {
                assert!(
                    output
                        .audition_start
                        .is_some_and(|s| s > 0 && s <= u64::from(start) * u64::from(MIX_RATE)),
                    "reference audition at {start}s replayed the origin"
                );
            }
            if let Some(first) = &first_audio {
                if mode == MixWindow::Audition {
                    assert_same_pcm(&output.audio, first, start);
                }
            } else {
                first_audio = Some(output.audio);
                if reference_project.is_none() {
                    reference_project = Some(project);
                }
            }
        }
        windows.push(MeasuredWindow {
            start,
            elapsed_runs,
            audio: first_audio.expect("at least one render per window"),
        });
    }

    let mut reference_cache = RenderCache::new();
    reference_cache.set_resource_root(path.parent().map(Path::to_path_buf));
    let reference = render_full(
        &mut reference_cache,
        &reference_project.expect("a measured project"),
        MIX_RATE,
    );
    check_mix_windows(mode, duration, &windows, &reference);
    windows
}

fn assert_same_pcm(window: &[f32], full: &[f32], start: u32) {
    assert_eq!(window.len(), full.len());
    let mismatch = window
        .iter()
        .zip(full)
        .position(|(window, full)| window.to_bits() != full.to_bits());
    assert_eq!(
        mismatch, None,
        "window at {start}s differs at this sample index"
    );
}

fn check_mix_windows(
    mode: MixWindow,
    duration: Duration,
    windows: &[MeasuredWindow],
    full: &[f32],
) {
    let mut worst_peak = (0.0_f64, 0_u32);
    let mut worst_rms = (0.0_f64, 0_u32);
    for window in windows {
        let first = usize::try_from(u64::from(window.start) * u64::from(MIX_RATE) * 2)
            .expect("window offset fits this platform");
        let end = first
            .checked_add(window.audio.len())
            .expect("window end fits this platform");
        let reference = full
            .get(first..end)
            .expect("full render covers the measured window");
        if mode == MixWindow::Exact || window.start == 0 {
            assert_same_pcm(&window.audio, reference, window.start);
        }
        if mode == MixWindow::Audition {
            let (mut peak, mut squared) = (0.0_f64, 0.0);
            for (&value, &expected) in window.audio.iter().zip(reference) {
                assert!(expected.is_finite());
                let difference = f64::from(value) - f64::from(expected);
                peak = peak.max(difference.abs());
                squared += difference * difference;
            }
            let rms = (squared / window.audio.len() as f64).sqrt();
            let fastest = window.elapsed_runs.iter().min().expect("at least one run");
            let median = median(window.elapsed_runs.clone());
            let slowest = slowest_run(&window.elapsed_runs);
            println!(
                "{}ms audition at {}s: peak {peak:.3e}, RMS {rms:.3e}, fastest {:.3}ms, median {:.3}ms, slowest {:.3}ms ({:.2}x)",
                duration.as_millis(),
                window.start,
                fastest.as_secs_f64() * 1_000.0,
                median.as_secs_f64() * 1_000.0,
                slowest.as_secs_f64() * 1_000.0,
                duration.as_secs_f64() / slowest.as_secs_f64(),
            );
            if peak > worst_peak.0 {
                worst_peak = (peak, window.start);
            }
            if rms > worst_rms.0 {
                worst_rms = (rms, window.start);
            }
        }
    }
    if mode == MixWindow::Audition {
        println!(
            "worst audition residual: peak {:.3e} at {}s, RMS {:.3e} at {}s",
            worst_peak.0, worst_peak.1, worst_rms.0, worst_rms.1
        );
        assert!(
            worst_peak.0 <= AUDITION_PEAK_LIMIT && worst_rms.0 <= AUDITION_RMS_LIMIT,
            "audition residual exceeds peak {AUDITION_PEAK_LIMIT:.0e} or RMS {AUDITION_RMS_LIMIT:.0e}"
        );
    }
}

fn slowest_run(elapsed_runs: &[Duration]) -> Duration {
    elapsed_runs
        .iter()
        .copied()
        .max()
        .expect("at least one run")
}

fn check_cold_budget(duration: Duration, start: u32, elapsed_runs: &[Duration]) {
    let elapsed = slowest_run(elapsed_runs);
    let budget = duration / COLD_SPEED_TARGET;
    assert!(
        elapsed <= budget,
        "cold {}ms window at {start}s takes {:.3} ms; the {:.3} ms budget is missed",
        duration.as_millis(),
        elapsed.as_secs_f64() * 1_000.0,
        budget.as_secs_f64() * 1_000.0,
    );
}

#[test]
#[should_panic(expected = "the 1000.000 ms budget is missed")]
fn cold_audition_budget_rejects_one_slow_run() {
    let elapsed_runs = [800, 1_100, 900].map(Duration::from_millis);
    check_cold_budget(DEFAULT_MIX_DURATION, 27, &elapsed_runs);
}

#[test]
#[should_panic(expected = "the 25.000 ms budget is missed")]
fn cold_short_audition_budget_rejects_one_slow_run() {
    let elapsed_runs = [20, 26, 25].map(Duration::from_millis);
    check_cold_budget(Duration::from_millis(250), 27, &elapsed_runs);
}

#[test]
fn cold_full_mix_ten_second_budget() {
    let windows = cold_mix_windows(MixWindow::Exact, DEFAULT_MIX_DURATION, &[0], repeat());
    let window = &windows[0];
    check_cold_budget(DEFAULT_MIX_DURATION, window.start, &window.elapsed_runs);
}

/// Exercise the complete cold path and PCM comparison without interpreting
/// debug timings as the optimized budget.
#[cfg(debug_assertions)]
#[test]
fn cold_full_mix_matches_the_reference() {
    cold_mix_windows(MixWindow::Exact, DEFAULT_MIX_DURATION, &[0], 1);
}

#[test]
fn cold_full_mix_audition() {
    let duration = audition_duration();
    let start = std::env::var("OCP_RANGE_AUDITION_START").ok().map(|value| {
        value
            .parse::<u32>()
            .expect("OCP_RANGE_AUDITION_START must be a nonnegative integer in seconds")
    });
    let runs = repeat();
    let gate = std::env::var("OCP_RANGE_AUDITION_SPEED_GATE").as_deref() == Ok("1");
    if gate {
        assert!(
            !cfg!(debug_assertions) && start.is_some() && runs == 1,
            "use a release process, OCP_RANGE_AUDITION_START and OCP_RANGE_REPEAT=1 for the cold speed gate"
        );
        let trim_dir = std::env::var_os("OCP_PRESET_TRIM_CACHE_DIR")
            .expect("set OCP_PRESET_TRIM_CACHE_DIR to a fresh empty directory");
        assert!(
            std::fs::read_dir(trim_dir)
                .expect("open OCP_PRESET_TRIM_CACHE_DIR")
                .next()
                .is_none(),
            "OCP_PRESET_TRIM_CACHE_DIR must be empty for the cold speed gate"
        );
    } else {
        println!("Audition renders share preset calibration within this process.");
    }
    let starts = start.map_or_else(
        || vec![0, 9, 16, 27, 33, 40, 42, 54, 55, 64, 65],
        |start| vec![start],
    );
    let windows = cold_mix_windows(MixWindow::Audition, duration, &starts, runs);
    if gate {
        let window = &windows[0];
        check_cold_budget(duration, window.start, &window.elapsed_runs);
    }
}

#[test]
fn range_window_cost() {
    let project = benchmark_score(&project_path());
    let rate = 48_000;
    let runs = repeat();
    println!(
        "project {} ({} tracks), soundfont {}, threads {}, {} runs",
        project_path().display(),
        project.tracks.len(),
        soundfont_path().display(),
        oc_engine::render_parallel::render_workers(),
        runs,
    );

    let mut cold = Vec::new();
    let mut full = Vec::new();
    let mut warm_first = Vec::new();
    let mut warm_second = Vec::new();
    let mut warm_late = Vec::new();
    let mut four_tracks = Vec::new();
    let mut full_after = Vec::new();

    for run in 0..runs {
        println!("run {} / {runs}", run + 1);

        // A cold subset request: no cached mix at all.
        let mut cache = gui_cache();
        let (output, elapsed) = timed("cold subset [0,1] 10-11s", || {
            range(
                &mut cache,
                &project,
                rate,
                10.0,
                11.0,
                Some(vec![0, 1]),
                false,
            )
        });
        cold.push(elapsed);
        println!("      window path {:?}", output.window);
        assert_eq!(output.frames, rate as usize);

        // The reference: one full render of the whole project.
        let mut cache = gui_cache();
        let (_, elapsed) = timed("full render", || render_full(&mut cache, &project, rate));
        full.push(elapsed);

        // Warm subset windows against the cached full mix.
        let mut cache = gui_cache();
        render_full(&mut cache, &project, rate);
        let (first_window, elapsed) = timed("warm subset [0,1] 10-11s", || {
            range(
                &mut cache,
                &project,
                rate,
                10.0,
                11.0,
                Some(vec![0, 1]),
                false,
            )
        });
        warm_first.push(elapsed);
        println!(
            "      window path {:?}, snapshot {} bytes",
            first_window.window,
            cache.post_fx_snapshot_bytes()
        );
        let (again, elapsed) = timed("warm subset [0,1] 10-11s again", || {
            range(
                &mut cache,
                &project,
                rate,
                10.0,
                11.0,
                Some(vec![0, 1]),
                false,
            )
        });
        warm_second.push(elapsed);
        if std::env::var_os("OCP_RANGE_PROJECT").is_none() {
            assert!(again.cache_hit, "repeat lost the selected mix");
            for served in [&first_window, &again] {
                assert!(
                    served
                        .audio
                        .iter()
                        .map(|s| s.to_bits())
                        .eq(output.audio.iter().map(|s| s.to_bits())),
                    "warm selection differs from its cold reference"
                );
            }
        }
        println!(
            "      window path {:?}, snapshot {} bytes",
            again.window,
            cache.post_fx_snapshot_bytes()
        );
        let (late, elapsed) = timed("warm subset [0,1] 60-61s", || {
            range(
                &mut cache,
                &project,
                rate,
                60.0,
                61.0,
                Some(vec![0, 1]),
                false,
            )
        });
        warm_late.push(elapsed);
        println!(
            "      window path {:?}, snapshot {} bytes",
            late.window,
            cache.post_fx_snapshot_bytes()
        );
        let (four, elapsed) = timed("warm subset [0..3] 20-22s", || {
            range(
                &mut cache,
                &project,
                rate,
                20.0,
                22.0,
                Some(vec![0, 1, 2, 3]),
                false,
            )
        });
        four_tracks.push(elapsed);
        println!(
            "      window path {:?}, snapshot {} bytes",
            four.window,
            cache.post_fx_snapshot_bytes()
        );

        // A full window after the subset requests must still be a cache hit.
        let (output, elapsed) = timed("full window 10-11s after", || {
            range(&mut cache, &project, rate, 10.0, 11.0, None, false)
        });
        full_after.push(elapsed);
        assert!(output.cache_hit, "the full mix must still serve the window");
    }

    println!("medians:");
    for (label, values) in [
        ("cold subset [0,1] 10-11s", cold),
        ("full render", full),
        ("warm subset [0,1] 10-11s", warm_first),
        ("warm subset [0,1] 10-11s again", warm_second),
        ("warm subset [0,1] 60-61s", warm_late),
        ("warm subset [0..3] 20-22s", four_tracks),
        ("full window 10-11s after", full_after),
    ] {
        println!(
            "  {label:<28} {:>8.1} ms",
            median(values).as_secs_f64() * 1000.0
        );
    }
}
