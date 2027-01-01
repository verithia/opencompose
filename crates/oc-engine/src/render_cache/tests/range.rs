//! Range/track-subset rendering tests.

use super::super::*;

mod stem_ranges;

#[test]
fn synchronized_range_tracks_use_the_compensated_master_clock() {
    let project = oc_dsl::parse(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s}
@track first | preset: tone, instrument: synth/lead_square
  effects:
    - limiter: lookahead=10ms
  performance: { @1 ch0 note_on 60 90; @2 ch0 note_off 60 0; }
@track second | preset: tone, instrument: synth/lead_square
  performance: { @1 ch0 note_on 60 90; @2 ch0 note_off 60 0; }
"#,
    )
    .unwrap();
    let sample_rate = 48_000;
    let request = RangeRenderRequest {
        start_sample: 0,
        end_sample: 32_768,
        tracks: None,
        stems: true,
    };
    let render = || {
        RenderCache::new()
            .render_synchronized_range(
                &project,
                Path::new("unused.sf2"),
                sample_rate,
                &mut HashMap::new(),
                request.clone(),
            )
            .unwrap()
    };
    let (range, timing, track_timing) = render();
    assert_eq!(timing.graph_start_frame, 0);
    assert_eq!(timing.master_insert_latency_frames, 0);
    assert!(timing.pre_master_alignment_frames > 0);
    assert_eq!(
        track_timing[0].tap_trim_frames,
        timing.pre_master_alignment_frames
    );
    assert_eq!(
        track_timing[1].max_outgoing_route_delay_frames,
        timing.pre_master_alignment_frames
    );
    assert_eq!(track_timing[1].tap_trim_frames, 0);
    assert_eq!(range.audio.len(), 32_768 * 2);
    assert!(range.audio.iter().any(|sample| sample.abs() > 0.01));
    for ((a, b), mix) in range.stems[0]
        .2
        .iter()
        .zip(&range.stems[1].2)
        .zip(&range.audio)
    {
        assert!((a + b - mix).abs() <= 1e-6);
    }
    let (rerender, again, tracks_again) = render();
    assert_eq!(again, timing);
    assert_eq!(tracks_again, track_timing);
    assert_eq!(rerender.audio, range.audio);
    assert_eq!(rerender.stems, range.stems);
}

fn bus_capture_project() -> Project {
    oc_dsl::parse(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2}
@track Lead | preset: tone, instrument: synth/lead_square
  mix: | output: room
  @phrase held [1:1 - 2:1]
    C4 w mf
@bus room
  routes: [return]
  effects:
    - limiter: lookahead=10ms
    - gain: factor=0.5
@bus return
  routes: [master]
  effects:
    - limiter: lookahead=20ms
    - gain: factor=0.5
@bus silent
  routes: [master]
"#,
    )
    .unwrap()
}

#[test]
fn synchronized_bus_subset_keeps_the_full_graph_and_compensates_each_return() {
    let project = bus_capture_project();
    let mut cache = RenderCache::new();
    let request = RangeRenderRequest {
        start_sample: 256,
        end_sample: 12_288,
        tracks: None,
        stems: true,
    };
    let font = Path::new("unused.sf2");
    let mut plugins = HashMap::new();
    let (legacy, legacy_clock, legacy_tracks) = RenderCache::new()
        .render_synchronized_range(&project, font, 8_000, &mut plugins, request.clone())
        .unwrap();
    let (range, clock, tracks, buses) = cache
        .render_synchronized_range_with_buses(
            &project,
            font,
            8_000,
            &mut plugins,
            request.clone(),
            &["return".into(), "room".into()],
        )
        .unwrap();
    assert_eq!(clock, legacy_clock);
    assert_eq!(tracks, legacy_tracks);
    assert_eq!(range.audio, legacy.audio);
    assert_eq!(range.stems, legacy.stems);
    assert_eq!(buses.len(), 2);
    let (return_name, return_pcm) = &buses[0];
    let (room_name, room_pcm) = &buses[1];
    assert_eq!(return_name, "return");
    assert_eq!(room_name, "room");
    assert!(clock.pre_master_alignment_frames > 100);
    assert!(room_pcm.iter().any(|sample| sample.abs() > 0.05));
    assert_eq!(return_pcm, &range.audio);
    for ((dry, room), returned) in range.stems[0].2.iter().zip(room_pcm).zip(return_pcm) {
        assert!((dry * 0.5 - room).abs() < 1e-6);
        assert!((room * 0.5 - returned).abs() < 1e-6);
    }

    let sources = cache.counters.source_renders;
    let start = clock.program_end_frame + clock.tail_frames;
    let (_, _, _, padded) = cache
        .render_synchronized_range_with_buses(
            &project,
            font,
            8_000,
            &mut plugins,
            RangeRenderRequest {
                start_sample: start,
                end_sample: start + 32,
                ..request
            },
            &["silent".into(), "room".into()],
        )
        .unwrap();
    assert_eq!(
        padded,
        [
            ("silent".to_owned(), vec![0.; 64]),
            ("room".to_owned(), vec![0.; 64])
        ]
    );
    assert_eq!(cache.counters.source_renders, sources);
    assert!(cache.stems().is_none());
}

#[test]
fn project_windows_trim_upstream_latency_without_changing_file_origin() {
    let project = bus_capture_project();
    let font = Path::new("unused.sf2");
    let mut plugins = HashMap::new();
    let mut cache = RenderCache::new();
    for start_sample in [0, 3157, 15_950] {
        let mut request = RangeRenderRequest {
            start_sample,
            end_sample: start_sample + 914,
            tracks: None,
            stems: true,
        };
        let (reference, clock, _) = RenderCache::new()
            .render_synchronized_range(&project, font, 8_000, &mut plugins, request.clone())
            .unwrap();
        assert!(clock.pre_master_alignment_frames > 0);
        request.stems = false;
        let file = cache
            .render_range(&project, font, 8_000, &mut plugins, request.clone())
            .unwrap();
        if start_sample == 0 {
            assert!(
                file.audio[..2 * clock.pre_master_alignment_frames as usize]
                    .iter()
                    .all(|s| *s == 0.)
            );
            assert_ne!(file.audio, reference.audio);
        }
        cache.set_range_origin(RangeOrigin::Project);
        for audition in [false, true, false] {
            let render = if audition {
                RenderCache::render_audition_range
            } else {
                RenderCache::render_range
            };
            let output = render(
                &mut cache,
                &project,
                font,
                8_000,
                &mut plugins,
                request.clone(),
            )
            .unwrap();
            let first = output
                .audio
                .iter()
                .zip(&reference.audio)
                .position(|(x, y)| x != y);
            assert_eq!(
                first, None,
                "project window starting at {start_sample}, audition {audition}"
            );
        }
        cache.set_range_origin(RangeOrigin::OfflineFile);
        let again = cache
            .render_range(&project, font, 8_000, &mut plugins, request)
            .unwrap();
        assert_eq!(again.audio, file.audio);
    }
}

#[test]
fn standalone_bus_taps_match_the_same_graph_with_tracks_and_do_not_pollute_the_next_mix() {
    let project = bus_capture_project();
    let font = Path::new("unused.sf2");
    let mut plugins = HashMap::new();
    let mut cache = RenderCache::new();
    let buses = ["room".to_owned(), "return".to_owned()];
    for start_sample in [0, 1_541, 15_950, 90_000] {
        let mut request = RangeRenderRequest {
            start_sample,
            end_sample: start_sample + 768,
            tracks: None,
            stems: true,
        };
        let (mix, clock, _, together) = cache
            .render_synchronized_range_with_buses(
                &project,
                font,
                8_000,
                &mut plugins,
                request.clone(),
                &buses,
            )
            .unwrap();
        assert_eq!(mix.stems.len(), 1);
        request.stems = false;
        for (name, expected) in &together {
            let (single, actual_clock, _, captured) = cache
                .render_synchronized_range_with_buses(
                    &project,
                    font,
                    8_000,
                    &mut plugins,
                    request.clone(),
                    std::slice::from_ref(name),
                )
                .unwrap();
            assert_eq!(actual_clock, clock);
            assert_eq!(single.audio, mix.audio);
            assert!(single.stems.is_empty());
            assert_eq!(captured.len(), 1);
            assert_eq!(&captured[0].0, name);
            assert_eq!(&captured[0].1, expected);
            assert!(cache.stems().is_none() && cache.range_clock.is_none());
        }
        let next = cache
            .render_range(&project, font, 8_000, &mut plugins, request.clone())
            .unwrap();
        let fresh = RenderCache::new()
            .render_range(&project, font, 8_000, &mut plugins, request)
            .unwrap();
        assert_eq!(next.audio, fresh.audio);
    }
}

#[test]
fn synchronized_bus_tap_preserves_creative_delay_and_history_before_the_window() {
    let project = oc_dsl::parse(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2}
@track Lead | preset: tone, instrument: synth/lead_square
  mix: | output: echo
  @phrase hit [1:1 - 2:1]
    C4 8th mf
@bus echo
  routes: [master]
  effects:
    - delay: time_l=120ms, time_r=120ms, feedback=0%, mix=100%
"#,
    )
    .unwrap();
    let mut cache = RenderCache::new();
    let mut plugins = HashMap::new();
    let rate = 8_000;
    let font = Path::new("unused.sf2");
    let request = RangeRenderRequest {
        start_sample: 0,
        end_sample: 2800,
        tracks: None,
        stems: true,
    };
    let buses = ["echo".to_owned()];
    let (wide, _, _, taps) = cache
        .render_synchronized_range_with_buses(
            &project,
            font,
            rate,
            &mut plugins,
            request.clone(),
            &buses,
        )
        .unwrap();
    let pcm = &taps[0].1;
    let lead = &wide.stems[0].2;
    assert!(lead[..600 * 2].iter().any(|sample| sample.abs() > 0.01));
    assert!(pcm[..600 * 2].iter().all(|sample| sample.abs() < 1e-6));
    assert!(pcm[1000 * 2..].iter().any(|sample| sample.abs() > 0.01));
    assert_eq!(&wide.audio, pcm);
    let (window, _, _, taps) = cache
        .render_synchronized_range_with_buses(
            &project,
            font,
            rate,
            &mut plugins,
            RangeRenderRequest {
                start_sample: 2100,
                ..request
            },
            &buses,
        )
        .unwrap();
    assert_eq!(taps[0].1, pcm[2100 * 2..]);
    assert_eq!(window.audio, taps[0].1);
}

#[test]
fn synchronized_bus_capture_refuses_invalid_requests_and_clears_failed_state() {
    let project = bus_capture_project();
    let mut cache = RenderCache::new();
    let mut plugins = HashMap::new();
    let font = Path::new("unused.sf2");
    let request = RangeRenderRequest {
        start_sample: 0,
        end_sample: 1024,
        tracks: None,
        stems: true,
    };
    for (buses, error) in [
        (vec!["missing".into()], "does not exist"),
        (vec!["room".into(); 2], "distinct"),
        (vec!["room".into(); 17], "at most 16"),
    ] {
        let result = cache.render_synchronized_range_with_buses(
            &project,
            font,
            8_000,
            &mut plugins,
            request.clone(),
            &buses,
        );
        assert!(matches!(result, Err(message) if message.contains(error)));
        assert!(cache.range_clock.is_none());
        assert!(cache.stem_capture.is_none());
    }
    let oversized = RangeRenderRequest {
        end_sample: 45_000_000,
        ..request.clone()
    };
    let result = cache.render_synchronized_range_with_buses(
        &project,
        font,
        8_000,
        &mut plugins,
        oversized,
        &["room".into(), "return".into(), "silent".into()],
    );
    assert!(matches!(result, Err(message) if message.contains("PCM buffer budget")));
    assert!(cache.range_clock.is_none());
    assert!(cache.stem_capture.is_none());
    let (_, _, _, buses) = cache
        .render_synchronized_range_with_buses(
            &project,
            font,
            8_000,
            &mut plugins,
            request,
            &["silent".into()],
        )
        .unwrap();
    assert_eq!(buses, [("silent".to_owned(), vec![0.; 2048])]);
}

fn range_project() -> Project {
    oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "range"
  tempo: 120

@preset lead
  source: builtin
  plugin: "builtin.open_synth"

@track low | preset: lead, instrument: synth/lead_square
  performance: { @2 ch0 note_on 48 90; @3 ch0 note_off 48 0; }

@track high | preset: lead, instrument: synth/lead_square
  performance: { @2 ch0 note_on 72 90; @3 ch0 note_off 72 0; }
"#,
    )
    .expect("range project parses")
}

fn sustained_project() -> Project {
    oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "sustained"
  tempo: 120

@preset lead
  source: builtin
  plugin: "builtin.open_synth"

@track low | preset: lead, instrument: synth/lead_square
  performance: { @1 ch0 note_on 48 90; @9 ch0 note_off 48 0; }

@track high | preset: lead, instrument: synth/lead_square
  performance: { @2 ch0 note_on 72 90; @3 ch0 note_off 72 0; }
"#,
    )
    .expect("sustained project parses")
}

fn render_full(project: &Project, rate: u32) -> Vec<f32> {
    RenderCache::new()
        .render_full(project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .expect("full render")
}

#[test]
fn mixing_progress_completes_only_after_a_successful_render() {
    use crate::render_cancel::RenderStage;
    use std::sync::{Arc, Mutex};
    let records = Arc::new(Mutex::new(Vec::new()));
    let captured = records.clone();
    let mut cache = RenderCache::new();
    cache.set_pattern_previews(false);
    cache.set_progress(Box::new(move |progress| {
        captured.lock().unwrap().push(progress);
    }));
    let audio = cache
        .render_full(
            &range_project(),
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
        )
        .unwrap();
    assert!(audio.iter().any(|sample| sample.abs() > 0.001));
    let records = records.lock().unwrap();
    let mixing: Vec<_> = records
        .iter()
        .filter(|p| p.stage == RenderStage::Mixing)
        .collect();
    assert!(
        mixing.len() >= 2,
        "mixing must report both in-progress and completed states"
    );
    assert_eq!(mixing.first().unwrap().fraction, 0.0);
    assert_eq!(mixing.last().unwrap().fraction, 1.0);
    assert!(mixing[..mixing.len() - 1].iter().all(|p| p.fraction < 1.0));
}

#[test]
fn cancelling_at_mix_start_never_reports_completion_or_publishes_pcm() {
    use crate::render_cancel::{CancelToken, RenderStage};
    use std::sync::{Arc, Mutex};
    let cancel = CancelToken::new();
    let request_cancel = cancel.clone();
    let records = Arc::new(Mutex::new(Vec::new()));
    let captured = records.clone();
    let mut cache = RenderCache::new();
    cache.set_pattern_previews(false);
    cache.set_cancel_token(cancel);
    cache.set_progress(Box::new(move |progress| {
        captured.lock().unwrap().push(progress);
        if progress.stage == RenderStage::Mixing {
            request_cancel.cancel();
        }
    }));
    let error = cache
        .render_full(
            &range_project(),
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
        )
        .unwrap_err();
    assert_eq!(error, crate::render_cancel::CANCELLED_MESSAGE);
    assert!(cache.master_buffer().is_none());
    assert!(cache.is_dirty());
    let records = records.lock().unwrap();
    assert!(records.iter().any(|p| p.stage == RenderStage::Mixing));
    assert!(
        records
            .iter()
            .filter(|p| p.stage == RenderStage::Mixing)
            .all(|p| p.fraction < 1.0)
    );
}

fn render_range(
    project: &Project,
    rate: u32,
    start_sample: u64,
    end_sample: u64,
    tracks: Option<Vec<usize>>,
    stems: bool,
) -> RangeRenderOutput {
    RenderCache::new()
        .render_range(
            project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample,
                end_sample,
                tracks,
                stems,
            },
        )
        .expect("range render")
}

#[test]
fn range_render_matches_the_full_render_slice() {
    let rate = 8_000;
    let project = range_project();
    let full = render_full(&project, rate);
    let output = render_range(&project, rate, 8_000, 16_000, None, false);
    assert_eq!(output.frames, 8_000);
    assert_eq!(output.audio.len(), 16_000);
    assert_eq!(output.audio, full[16_000..32_000]);
}

#[test]
fn range_render_reuses_a_clean_cache_without_rerendering() {
    let rate = 8_000;
    let project = range_project();
    let mut cache = RenderCache::new();
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    let cached_ptr = cache.master_buffer().unwrap().as_ptr();
    // The full file and the listening window share frame zero here.
    cache.set_range_origin(RangeOrigin::Project);
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 8_000,
                end_sample: 16_000,
                tracks: None,
                stems: false,
            },
        )
        .unwrap();
    assert!(output.cache_hit, "the warm cache must serve the window");
    assert_eq!(output.audio, full[16_000..32_000]);
    assert!(!cache.is_dirty());
    assert_eq!(
        cache.master_buffer().unwrap().as_ptr(),
        cached_ptr,
        "a range request must not replace the cached mix"
    );
}

#[test]
fn range_render_is_exact_with_stateful_master_effects() {
    let rate = 44_100;
    let project = oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "fx range"
  tempo: 120

@preset lead
  source: builtin
  plugin: "builtin.open_synth"

@track lead | preset: lead, instrument: synth/lead_square
  performance: { @2 ch0 note_on 60 90; @3 ch0 note_off 60 0; }

@master
  effects:
    - reverb: decay=0.8s, predelay=10ms, damping=0.5, mix=50%
"#,
    )
    .expect("effect project parses");
    let full = render_full(&project, rate);
    let frames = rate as usize;
    let output = render_range(
        &project,
        rate,
        frames as u64,
        2 * frames as u64,
        None,
        false,
    );
    assert_eq!(output.audio, full[frames * 2..4 * frames]);
}

fn repeated_audition_project(master_effect: &str) -> Project {
    oc_dsl::authored::parse(&format!(
        r#"@project "Repeated audition tails"
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.open_synth"
  params: {{osc.a.waveform: 0, osc.b.level: 0, noise.level: 0.03, amp.attack: 5ms, amp.release: 350ms}}
@clip hit
  - voice | preset: tone, routes: [master]
    @0q C4 1q
@track row
  clip: hit [0q - 2q]
  clip: hit [18q - 20q]
  clip: hit [36q - 38q]
@master
  effects:
    - {master_effect}
"#,
    ))
    .unwrap()
    .lower()
    .unwrap()
}

#[test]
fn late_audition_replays_repeated_source_tails_and_reuses_only_for_listening() {
    let rate = 8_000;
    let project =
        repeated_audition_project("delay: time_l=84ms, time_r=93ms, feedback=0%, mix=60%");
    let full = render_full(&project, rate);
    let request = window_request(76_837, 77_561, None);
    let reference = &full[request.start_sample as usize * 2..request.end_sample as usize * 2];
    assert!(reference.iter().any(|sample| sample.abs() > 0.001));
    let font = Path::new("unused.sf2");
    let mut plugins = HashMap::new();
    let mut cache = RenderCache::new();
    let cold = cache
        .render_audition_range(&project, font, rate, &mut plugins, request.clone())
        .unwrap();
    let start = cold.audition_start.expect("non-origin mixer warm-up");
    assert!(start > 72_000 && start < request.start_sample);
    assert!(!cold.cache_hit && cache.has_bounded_range());
    assert!(cache.is_dirty() && cache.master_buffer().is_none());
    assert_eq!(cold.audio.as_slice(), reference);

    let overlap = window_request(77_003, 77_512, None);
    let expected_overlap =
        &full[overlap.start_sample as usize * 2..overlap.end_sample as usize * 2];
    let warm = cache
        .render_audition_range(&project, font, rate, &mut plugins, overlap)
        .unwrap();
    assert!(warm.cache_hit);
    assert_eq!(warm.audition_start, Some(start));
    assert_eq!(warm.audio.as_slice(), expected_overlap);

    let exact = cache
        .render_range(&project, font, rate, &mut plugins, request)
        .unwrap();
    assert!(!exact.cache_hit);
    assert_eq!(exact.audition_start, None);
    assert_eq!(exact.audio.as_slice(), reference);
    assert_eq!(
        cache
            .render_full(&project, font, rate, &mut plugins)
            .unwrap(),
        full
    );
}

#[test]
fn master_pipeline_drains_the_discarded_prefix_before_retaining_a_partial_block() {
    let rate = 8_000;
    let project = repeated_audition_project(
        "delay: time_l=750ms, time_r=750ms, feedback=0%, mix=100%\n    - delay: time_l=750ms, time_r=750ms, feedback=0%, mix=100%",
    );
    let full = render_full(&project, rate);
    // The dry attack at 9 s reaches the master at 10.5 s. Both delays
    // together need more than one block of discarded source history.
    let start = 84_073;
    for len in [507, 25_431] {
        let expected = &full[start * 2..(start + len) * 2];
        assert!(expected.iter().any(|s| s.abs() > 0.001));
        for workers in [1usize, 2, 4] {
            let mut cache = RenderCache::new();
            cache.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
                workers.try_into().unwrap(),
            ));
            let output = cache
                .render_audition_range(
                    &project,
                    Path::new("unused.sf2"),
                    rate,
                    &mut HashMap::new(),
                    window_request(start as u64, (start + len) as u64, None),
                )
                .unwrap();
            assert!(
                output.audition_start.unwrap() + (crate::render_memory::BLOCK_FRAMES as u64)
                    < start as u64
            );
            assert!(output.audio == expected);
        }
    }
}

#[test]
fn audition_across_the_last_placement_drains_the_delay_and_pads_only_after_the_mix() {
    let rate = 8_000;
    let project =
        repeated_audition_project("delay: time_l=700ms, time_r=800ms, feedback=0%, mix=100%");
    let full = render_full(&project, rate);
    let boundary = 19 * u64::from(rate);
    let end = full.len() as u64 / 2 + 900;
    let font = Path::new("unused.sf2");
    for start in [boundary - 800, boundary + 160] {
        let mut cache = RenderCache::new();
        let request = window_request(start, end, None);
        let mut expected = full[start as usize * 2..].to_vec();
        assert!(expected[1600..].iter().any(|v| v.abs() > 0.001));
        expected.resize((end - start) as usize * 2, 0.0);
        for hit in [false, true] {
            let output = cache
                .render_audition_range(&project, font, rate, &mut HashMap::new(), request.clone())
                .unwrap();
            assert!(output.audition_start.is_some_and(|s| s > 0 && s < start));
            assert_eq!(output.cache_hit, hit);
            assert_eq!(output.audio.len(), expected.len());
            assert!(output.audio == expected);
            assert!(cache.master_buffer().is_none());
        }
        let exact = cache
            .render_range(&project, font, rate, &mut HashMap::new(), request)
            .unwrap();
        assert!(!exact.cache_hit);
        assert_eq!(exact.audition_start, None);
        assert!(exact.audio == expected);
    }
}

#[test]
fn audition_aligns_a_held_note_track_automation_and_bus_modulation() {
    let rate = 8_000;
    let project = oc_dsl::authored::parse(
        r#"@project "Held audition clock"
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.b.level: 0, lfo.rate: 0.37, lfo.pitch: 18ct}
@clip line
  - held | preset: tone, routes: [color]
    @0q C4 22q
@clip fade | automation: clip(line).held.mix.vol
  @0q 90%
  @22q 25%
@track row
  clip: line [0q - 24q]
  clip: fade [0q - 24q]
@bus color
  routes: [master]
  effects:
    - chorus: rate=0.73, depth=4.2, mix=76%
"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    assert!(
        project
            .tracks
            .iter()
            .any(|track| !track.gain_automation.is_empty())
    );
    let full = render_full(&project, rate);
    let request = window_request(45_137, 45_797, None);
    let output = RenderCache::new()
        .render_audition_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            request.clone(),
        )
        .unwrap();
    let start = output.audition_start.expect("bounded bus warm-up");
    assert!(start > 44_000 && start < request.start_sample);
    let reference = &full[request.start_sample as usize * 2..request.end_sample as usize * 2];
    assert!(reference.iter().any(|sample| sample.abs() > 0.001));
    assert_eq!(output.audio.len(), reference.len());
    let error = output
        .audio
        .iter()
        .zip(reference)
        .map(|(actual, expected)| (actual - expected).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        error < 1e-6,
        "misaligned audition sample, peak error {error}"
    );
}

#[test]
fn audition_falls_back_to_exact_audio_for_an_unbounded_effect() {
    let rate = 8_000;
    let project = repeated_audition_project("allpass: coefficient=0.8");
    let full = render_full(&project, rate);
    let mut cache = RenderCache::new();
    let request = window_request(76_837, 77_561, None);
    let reference = &full[request.start_sample as usize * 2..request.end_sample as usize * 2];
    let output = cache
        .render_audition_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            request,
        )
        .unwrap();
    assert!(!output.cache_hit);
    assert_eq!(output.audition_start, None);
    assert!(output.audio.iter().any(|sample| sample.abs() > 0.001));
    assert_eq!(output.audio.as_slice(), reference);
}

#[test]
fn range_render_is_deterministic() {
    let rate = 8_000;
    let project = range_project();
    let first = render_range(&project, rate, 8_000, 16_000, None, false);
    let second = render_range(&project, rate, 8_000, 16_000, None, false);
    assert_eq!(first.audio, second.audio);
}

#[test]
fn range_render_pads_beyond_the_rendered_length() {
    let rate = 8_000;
    let project = range_project();
    let full = render_full(&project, rate);
    let start = full.len() as u64 / 2 + 1_000;
    let output = render_range(&project, rate, start, start + 1_000, None, false);
    assert_eq!(output.audio.len(), 2_000);
    assert!(output.audio.iter().all(|sample| *sample == 0.0));
}

#[test]
fn range_render_can_select_a_track_subset_with_stems() {
    let rate = 8_000;
    let project = range_project();
    let output = render_range(&project, rate, 8_000, 16_000, Some(vec![0]), true);
    assert_eq!(output.stems.len(), 2);
    let (index, name, stem) = &output.stems[0];
    assert_eq!(*index, 0);
    assert_eq!(name, "low");
    assert_eq!(stem.len(), 16_000);
    assert_eq!(output.tracks, vec![0]);
    let (_, _, unselected) = &output.stems[1];
    assert!(unselected.iter().all(|sample| *sample == 0.0));
    let difference = output
        .audio
        .iter()
        .zip(stem)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(difference < 1e-6, "subset/stem difference {difference}");
    assert!(stem.iter().any(|sample| sample.abs() > 0.001));
}

#[test]
fn subset_range_is_a_slice_of_the_selected_tracks_timeline() {
    let rate = 8_000;
    let project = sustained_project();
    let mut cache = RenderCache::new();
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 8_000,
                end_sample: 12_000,
                tracks: Some(vec![0]),
                stems: false,
            },
        )
        .unwrap();
    assert_eq!(output.tracks, vec![0]);
    assert!(
        output.audio.iter().any(|sample| sample.abs() > 1e-4),
        "a note that started before the window must ring through the slice"
    );
    // The same selection as a project of its own is the reference timeline.
    let mut solo = project.clone();
    solo.tracks.truncate(1);
    let solo_full = render_full(&solo, rate);
    assert_eq!(output.audio, solo_full[16_000..24_000]);
}

#[test]
fn subset_range_request_keeps_the_cached_full_mix_valid() {
    let rate = 8_000;
    let project = range_project();
    let mut cache = RenderCache::new();
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    let pointer = cache.master_buffer().unwrap().as_ptr();
    let subset = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 8_000,
                end_sample: 16_000,
                tracks: Some(vec![0]),
                stems: false,
            },
        )
        .unwrap();
    assert!(subset.audio.iter().any(|sample| sample.abs() > 1e-4));
    assert!(
        !cache.is_dirty(),
        "a subset request must leave the cached full mix valid"
    );
    assert_eq!(
        cache.master_buffer().unwrap().as_ptr(),
        pointer,
        "a subset request must not replace the cached mix"
    );
    assert_eq!(cache.master_buffer().unwrap(), &full[..]);
    let after = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 8_000,
                end_sample: 16_000,
                tracks: None,
                stems: false,
            },
        )
        .unwrap();
    assert!(
        after.cache_hit,
        "the full mix must not be re-rendered after a subset request"
    );
    assert_eq!(after.audio, full[16_000..32_000]);
}

#[test]
fn solo_window_starts_from_silence_at_the_window_start() {
    let rate = 8_000;
    let project = sustained_project();
    let mut cache = RenderCache::new();
    let output = cache
        .render_solo_window(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 8_000,
                end_sample: 12_000,
                tracks: Some(vec![0]),
                stems: false,
            },
        )
        .unwrap();
    assert!(
        output.audio.iter().all(|sample| *sample == 0.0),
        "a solo window renders from reset, so the earlier note is not resumed"
    );
    assert!(cache.is_dirty(), "a solo window invalidates the cache");
}

#[test]
fn range_stems_are_slices_of_the_stem_capture() {
    let rate = 8_000;
    let project = range_project();
    let mut cache = RenderCache::new();
    cache.capture_stems(true);
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    let stems: Vec<Vec<f32>> = cache
        .stems()
        .unwrap()
        .tracks
        .iter()
        .map(|(_, buffer)| buffer.clone())
        .collect();
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 8_000,
                end_sample: 16_000,
                tracks: None,
                stems: true,
            },
        )
        .unwrap();
    assert!(output.cache_hit);
    assert_eq!(output.audio, full[16_000..32_000]);
    assert_eq!(output.stems.len(), stems.len());
    for (index, _, buffer) in &output.stems {
        assert_eq!(buffer, &stems[*index][16_000..32_000]);
    }
}

#[test]
fn range_render_outside_every_event_is_silent() {
    let rate = 8_000;
    let project = range_project();
    let output = render_range(&project, rate, 20_000, 24_000, None, false);
    assert_eq!(output.frames, 4_000);
    assert!(output.audio.iter().all(|sample| sample.abs() < 1e-6));
}

#[test]
fn range_render_rejects_invalid_bounds_and_tracks() {
    let project = range_project();
    let mut cache = RenderCache::new();
    let error = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 100,
                end_sample: 100,
                tracks: None,
                stems: false,
            },
        )
        .unwrap_err();
    assert!(error.contains("range end"), "{error}");
    let error = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 0,
                end_sample: 100,
                tracks: Some(vec![9]),
                stems: false,
            },
        )
        .unwrap_err();
    assert!(error.contains("out of range"), "{error}");
    let error = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 0,
                end_sample: 100,
                tracks: Some(Vec::new()),
                stems: false,
            },
        )
        .unwrap_err();
    assert!(error.contains("must not be empty"), "{error}");
}

#[test]
fn range_render_windows_audio_region_tracks() {
    let rate = 8_000;
    let root = std::env::temp_dir().join(format!(
        "oc-range-region-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let mut wav = hound::WavWriter::create(
        root.join("source.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for index in 0..rate {
        let value = 0.1 + (index as f32 / rate as f32) * 0.2;
        wav.write_sample(value).unwrap();
    }
    wav.finalize().unwrap();
    std::fs::write(
        root.join("regions.json"),
        serde_json::json!({"sample_rate":rate,"regions":[{"file":"source.wav",
            "region":{"timeline_start":0,"source_start":0,"length":rate,"gain":1.0,"envelope":[]}}]})
        .to_string(),
    )
    .unwrap();
    let project = oc_dsl::parse(
        r#"@project "Regions"
  tempo: 120
@preset audio
  source: builtin
  plugin: "builtin.audio_regions"
  params: {audio_region_state_file: "regions.json"}
@track audio | preset: audio
"#,
    )
    .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.clone()));
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    for (start_sample, end_sample) in [(0, 2000), (1, 2001), (4000, 8000)] {
        let mut range_cache = RenderCache::new();
        range_cache.set_resource_root(Some(root.clone()));
        let output = range_cache
            .render_range(
                &project,
                Path::new("unused.sf2"),
                rate,
                &mut HashMap::new(),
                RangeRenderRequest {
                    start_sample,
                    end_sample,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert_eq!(
            output.audio,
            full[2 * start_sample as usize..2 * end_sample as usize]
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// Track-subset windows: snapshots, bounded passes, fallbacks
// ---------------------------------------------------------------------------

/// Two stereo tracks with a reverb send and a lookahead master limiter, so the
/// pan-law class, the send return and the master latency all matter.
fn window_project() -> Project {
    oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "window"
  tempo: 120

@preset lead
  source: builtin
  plugin: "builtin.open_synth"

@bus space
  vol: -3dB
  routes: [master]
  effects:
    - reverb: decay=0.6s, predelay=5ms, damping=0.5, mix=40%

@master
  effects:
    - limiter: ceiling=-1dB, release=80ms, lookahead=6ms, true_peak=true

@track low | preset: lead, instrument: synth/lead_square
  effects:
    - chorus: rate=0.3, depth=3, mix=50%
  mix: | send(space: -6dB)
  performance: { @1 ch0 note_on 48 90; @9 ch0 note_off 48 0; }

@track high | preset: lead, instrument: synth/lead_square
  effects:
    - chorus: rate=0.4, depth=2, mix=40%
  performance: { @2 ch0 note_on 72 90; @3 ch0 note_off 72 0; }
"#,
    )
    .expect("window project parses")
}

/// The same selection as a project of its own, rendered in full and sliced:
/// the reference every subset window has to reproduce.
fn selected_timeline(
    project: &Project,
    rate: u32,
    tracks: &[usize],
    start: u64,
    frames: usize,
) -> Vec<f32> {
    let mut solo = project.clone();
    solo.tracks = project
        .tracks
        .iter()
        .enumerate()
        .filter(|(index, _)| tracks.contains(index))
        .map(|(_, track)| track.clone())
        .collect();
    let full = render_full(&solo, rate);
    let start = start as usize;
    full[start * 2..(start + frames) * 2].to_vec()
}

fn window_request(start: u64, end: u64, tracks: Option<Vec<usize>>) -> RangeRenderRequest {
    RangeRenderRequest {
        start_sample: start,
        end_sample: end,
        tracks,
        stems: false,
    }
}

#[test]
fn subset_window_does_not_re_mix_the_full_timeline() {
    let rate = 8_000;
    let project = window_project();
    let mut cache = RenderCache::new();
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    let reference = selected_timeline(&project, rate, &[0], 16_000, 8_000);
    let before = cache.render_counters();

    // The first window has no snapshot yet: it runs one bounded chain pass.
    let first = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(first.audio, reference);
    assert_eq!(first.window, Some(RangeWindowPath::Recomputed));
    let after_first = cache.render_counters();
    assert_eq!(after_first.full_render_calls, before.full_render_calls);
    assert_eq!(after_first.source_renders, before.source_renders);
    assert_eq!(
        after_first.full_timeline_mix_passes, before.full_timeline_mix_passes,
        "a window inside the timeline must not re-mix all of it"
    );
    assert!(cache.post_fx_snapshot_bytes() > 0);

    // The repeat window is served from the snapshot: no chain pass at all.
    let second = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(second.audio, reference);
    assert_eq!(second.window, Some(RangeWindowPath::Snapshot));
    let after_second = cache.render_counters();
    assert_eq!(after_second.full_render_calls, before.full_render_calls);
    assert_eq!(after_second.source_renders, before.source_renders);
    assert_eq!(
        after_second.full_timeline_mix_passes,
        before.full_timeline_mix_passes
    );

    // The cached full mix and a full window are untouched by all of this.
    assert_eq!(cache.master_buffer().unwrap(), &full[..]);
    assert!(!cache.is_dirty());
}

#[test]
fn cold_and_warm_subset_windows_match_the_selected_timeline() {
    let rate = 8_000;
    let project = window_project();
    let reference = selected_timeline(&project, rate, &[0], 16_000, 8_000);

    let cold = RenderCache::new()
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(cold.window, Some(RangeWindowPath::Cold));
    assert_eq!(cold.audio, reference);

    let mut cache = RenderCache::new();
    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    let recomputed = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(recomputed.window, Some(RangeWindowPath::Recomputed));
    assert_eq!(recomputed.audio, reference);
    let snapshot = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(snapshot.window, Some(RangeWindowPath::Snapshot));
    assert_eq!(snapshot.audio, reference);
}

fn compare_after_window_edit(rate: u32, edit: impl FnOnce(&mut Project, &mut RenderCache)) {
    let mut project = window_project();
    let mut cache = RenderCache::new();
    let font = Path::new("unused.sf2");
    let mut plugins = HashMap::new();
    let window = || window_request(0, 12000, Some(vec![0]));
    cache
        .render_full(&project, font, 8000, &mut plugins)
        .unwrap();
    cache
        .render_range(&project, font, 8000, &mut plugins, window())
        .unwrap();
    assert!(cache.post_fx_snapshot_bytes() > 0);
    edit(&mut project, &mut cache);
    let actual = cache
        .render_range(&project, font, rate, &mut plugins, window())
        .unwrap();
    let reference = selected_timeline(&project, rate, &[0], 0, 12000);
    assert!(
        actual.audio == reference,
        "stale subset from {:?}",
        actual.window
    );
    let full = cache
        .render_full(&project, font, rate, &mut plugins)
        .unwrap();
    assert!(
        full == render_full(&project, rate),
        "stale master after subset"
    );
}

#[test]
fn invalid_range_timeline_retires_previous_master_and_stems() {
    let mut project = window_project();
    let mut cache = RenderCache::new();
    let font = Path::new("unused.sf2");
    let mut plugins = HashMap::new();
    cache.capture_stems(true);
    cache
        .render_full(&project, font, 8000, &mut plugins)
        .unwrap();
    assert!(cache.stems().is_some());
    project.presets[0].extends = Some("missing".into());
    let result = cache.render_range(
        &project,
        font,
        8000,
        &mut plugins,
        window_request(0, 12000, None),
    );
    assert!(result.is_err());
    assert!(cache.is_dirty());
    assert!(cache.master_buffer().is_none());
    assert!(cache.stems().is_none());
}

#[test]
fn warm_master_window_rechecks_timing_before_reporting_a_hit() {
    let mut project = window_project();
    let mut cache = RenderCache::new();
    let font = Path::new("unused.sf2");
    let mut plugins = HashMap::new();
    cache
        .render_full(&project, font, 8000, &mut plugins)
        .unwrap();
    project.properties.tempo = 75.0;
    let expected = render_full(&project, 8000);
    let actual = cache
        .render_range(
            &project,
            font,
            8000,
            &mut plugins,
            window_request(0, 12000, None),
        )
        .unwrap();
    assert!(!actual.cache_hit);
    assert!(actual.audio == expected[..24000]);
    assert!(
        cache
            .render_full(&project, font, 8000, &mut plugins)
            .unwrap()
            == expected
    );
    let hit = cache
        .render_range(
            &project,
            font,
            8000,
            &mut plugins,
            window_request(0, 12000, None),
        )
        .unwrap();
    assert!(hit.cache_hit);
    assert!(hit.audio == actual.audio);
}

#[test]
fn warm_subset_after_rate_change() {
    compare_after_window_edit(12000, |_, _| {});
}

#[test]
fn warm_subset_after_clock_change() {
    compare_after_window_edit(8000, |project, _| project.properties.tempo = 75.0);
}

#[test]
fn warm_subset_after_tempo_map_change() {
    compare_after_window_edit(8000, |project, _| {
        project.properties.tempo_map.push(oc_dsl::ast::TempoPoint {
            position: oc_dsl::ast::BarBeat::new(1, 2, 0),
            offset_quarters: 0.0,
            bpm: 60.0,
        });
    });
}

#[test]
fn warm_subset_after_insert_change() {
    compare_after_window_edit(8000, |project, cache| {
        project.tracks[0].effects.clear();
        cache.mark_mix_dirty();
        cache
            .render_full(project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
    });
}

#[test]
fn cold_subset_window_sources_only_the_selected_tracks() {
    let rate = 8_000;
    let project = window_project();
    let mut cache = RenderCache::new();
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(output.window, Some(RangeWindowPath::Cold));
    assert_eq!(
        output.audio,
        selected_timeline(&project, rate, &[0], 16_000, 8_000)
    );
    let counters = cache.render_counters();
    assert_eq!(counters.full_render_calls, 0, "{counters:?}");
    assert!(
        counters.source_renders <= 1,
        "a cold subset must source only the selection: {counters:?}"
    );
    assert!(
        cache.is_dirty(),
        "a cold subset must not claim a clean cache"
    );
    assert!(cache.master_buffer().is_none());
}

#[test]
fn post_fx_snapshot_memory_is_accounted_and_evicted() {
    let rate = 8_000;
    let project = window_project();
    let mut cache = RenderCache::new();
    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    let frames = cache.post_fx_snapshot_frames(0).expect("snapshot");
    assert!(frames >= 24_000, "the snapshot must cover the window end");
    // One stereo f32 frame is 8 bytes; nothing else is stored.
    assert_eq!(cache.post_fx_snapshot_bytes(), frames * 8);
    assert_eq!(cache.post_fx_snapshot_frames(1), None);

    // A second track adds exactly its own buffer.
    cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![1])),
        )
        .unwrap();
    let both = cache.post_fx_snapshot_bytes();
    assert_eq!(both, frames * 8 * 2);

    // A budget that cannot hold one buffer stores nothing.
    cache.set_post_fx_snapshot_budget(frames * 8 - 1);
    assert_eq!(cache.post_fx_snapshot_bytes(), 0);
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(output.window, Some(RangeWindowPath::Recomputed));
    assert_eq!(cache.post_fx_snapshot_bytes(), 0);

    // A budget that holds one keeps one and evicts the other.
    cache.set_post_fx_snapshot_budget(frames * 8);
    cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![1])),
        )
        .unwrap();
    assert_eq!(cache.post_fx_snapshot_bytes(), frames * 8);

    // Disabling drops everything and stays empty.
    cache.set_post_fx_snapshot_budget(0);
    assert_eq!(cache.post_fx_snapshot_bytes(), 0);
}

#[test]
fn subset_window_recomputes_when_no_snapshot_covers_it() {
    let rate = 8_000;
    let project = window_project();
    let mut cache = RenderCache::new();
    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    let early = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(early.window, Some(RangeWindowPath::Recomputed));

    // Past the captured horizon the window has to recompute, and it captures
    // at its own horizon.
    let late = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(40_000, 48_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(late.window, Some(RangeWindowPath::Recomputed));
    assert_eq!(
        late.audio,
        selected_timeline(&project, rate, &[0], 40_000, 8_000)
    );
    assert!(cache.post_fx_snapshot_frames(0).unwrap() >= 48_000);

    // The earlier window now lies inside the snapshot again.
    let again = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(again.window, Some(RangeWindowPath::Snapshot));
    assert_eq!(
        again.audio,
        selected_timeline(&project, rate, &[0], 16_000, 8_000)
    );
}

fn sidechain_project() -> Project {
    oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "ducked"
  tempo: 120

@preset lead
  source: builtin
  plugin: "builtin.open_synth"

@track high | preset: lead, instrument: synth/lead_square
  performance: { @1 ch0 note_on 72 90; @2 ch0 note_off 72 0; }

@track low | preset: lead, instrument: synth/lead_square
  effects:
    - compression: threshold=-24dB, ratio=4:1, attack=2ms, release=80ms, sidechain=high
  performance: { @1 ch0 note_on 48 90; @9 ch0 note_off 48 0; }

@track pad | preset: lead, instrument: synth/lead_square
  performance: { @1 ch0 note_on 60 90; @2 ch0 note_off 60 0; }
"#,
    )
    .expect("sidechain project parses")
}

#[test]
fn track_taps_use_the_full_mix_detector_without_summing_it_or_duplicating_outputs() {
    let project = sidechain_project();
    let font = Path::new("unused.sf2");
    let mut cache = RenderCache::new();
    cache.capture_track_pre_fader();
    cache
        .render_full(&project, font, 8000, &mut HashMap::new())
        .unwrap();
    let first = 4500;
    let last = 7100;
    let captured = &cache.stem_capture.as_ref().unwrap().tracks;
    let low = &captured[1].1[first * 2..last * 2];
    let pad = &captured[2].1[first * 2..last * 2];
    assert!(
        captured[0].1[first * 2..last * 2]
            .iter()
            .any(|x| x.abs() > 0.01)
    );
    let taps = RenderCache::new()
        .render_track_taps(
            &project,
            font,
            8000,
            &mut HashMap::new(),
            &[2, 1, 2],
            first as u64..last as u64,
        )
        .unwrap();
    assert_eq!(taps.len(), low.len());
    for ((a, b), c) in low.iter().zip(pad).zip(taps) {
        assert!((a + b - c).abs() < 1e-6, "{a} + {b} != {c}");
    }
}

#[test]
fn selected_taps_budget_one_output_even_with_many_unselected_tracks() {
    let mut project = range_project();
    for i in 0..280 {
        let mut extra = project.tracks[1].clone();
        extra.name = format!("other{i}");
        project.tracks.push(extra);
    }
    // A full stem for every row would reserve more than 1 GiB.
    let taps = RenderCache::new()
        .render_track_taps(
            &project,
            Path::new("unused.sf2"),
            8000,
            &mut HashMap::new(),
            &[0, 1],
            0..480_000,
        )
        .unwrap();
    assert_eq!(taps.len(), 960_000);
    assert!(taps.iter().any(|x| x.abs() > 0.01));
    assert_eq!(*taps.last().unwrap(), 0.0);
}

#[test]
fn a_sidechain_source_outside_the_selection_blocks_the_snapshot() {
    let rate = 8_000;
    let project = sidechain_project();
    let mut cache = RenderCache::new();
    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    // `low` reads `high` as its key, so its chain cannot be replayed from a
    // snapshot taken while `high` was audible unless `high` is selected too.
    let first = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![1])),
        )
        .unwrap();
    assert_eq!(first.window, Some(RangeWindowPath::Recomputed));
    let second = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![1])),
        )
        .unwrap();
    assert_eq!(
        second.window,
        Some(RangeWindowPath::Recomputed),
        "an unsafe snapshot must not be reused"
    );
    assert_eq!(second.audio, first.audio);

    // Selecting both tracks makes the snapshot safe again.
    let mut cache = RenderCache::new();
    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0, 1])),
        )
        .unwrap();
    let paired = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0, 1])),
        )
        .unwrap();
    assert_eq!(paired.window, Some(RangeWindowPath::Snapshot));
}

#[test]
fn dirty_tracks_drop_their_post_fx_snapshots() {
    let rate = 8_000;
    let project = window_project();
    let mut cache = RenderCache::new();
    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert!(cache.post_fx_snapshot_bytes() > 0);
    cache.mark_track_dirty(0);
    assert_eq!(cache.post_fx_snapshot_frames(0), None);
    assert_eq!(cache.post_fx_snapshot_bytes(), 0);

    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![1])),
        )
        .unwrap();
    assert!(cache.post_fx_snapshot_bytes() > 0);
    cache.mark_all_dirty();
    assert_eq!(cache.post_fx_snapshot_bytes(), 0);
}

#[test]
fn a_selection_covering_every_track_is_a_full_window() {
    let rate = 8_000;
    let project = range_project();
    let full = render_full(&project, rate);
    let mut cache = RenderCache::new();
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(8_000, 16_000, Some(vec![1, 0])),
        )
        .unwrap();
    assert_eq!(output.window, None, "every track is the full-mix path");
    assert_eq!(output.tracks, vec![0, 1]);
    assert_eq!(
        output.audio,
        full[16_000..32_000],
        "selecting every track is the full render's slice"
    );
    assert!(!cache.is_dirty(), "a full selection may fill the cache");
    let again = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(8_000, 16_000, Some(vec![0, 1])),
        )
        .unwrap();
    assert!(again.cache_hit);
    assert_eq!(again.audio, output.audio);
}

#[test]
fn subset_window_stems_are_slices_of_the_selected_timeline() {
    let rate = 8_000;
    let project = window_project();
    // The reference stems come from the same selection rendered as its own
    // project, captured after its track chains.
    let mut solo = project.clone();
    solo.tracks.truncate(1);
    let mut reference_cache = RenderCache::new();
    reference_cache.capture_stems(true);
    reference_cache
        .render_full(&solo, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    let reference = reference_cache.stems().unwrap().tracks[0].1[16_000 * 2..24_000 * 2].to_vec();

    let mut cache = RenderCache::new();
    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    for attempt in 0..2 {
        let mut request = window_request(16_000, 24_000, Some(vec![0]));
        request.stems = true;
        let output = cache
            .render_range(
                &project,
                Path::new("unused.sf2"),
                rate,
                &mut HashMap::new(),
                request,
            )
            .unwrap();
        let expected = if attempt == 0 {
            RangeWindowPath::Recomputed
        } else {
            RangeWindowPath::Snapshot
        };
        assert_eq!(output.window, Some(expected));
        assert_eq!(output.stems.len(), 2);
        assert_eq!(output.stems[0].1, "low");
        assert_eq!(output.stems[0].2, reference);
        assert!(output.stems[1].2.iter().all(|sample| *sample == 0.0));
    }
}

#[test]
fn a_window_served_from_the_cached_timeline_reports_a_cache_hit() {
    let rate = 8_000;
    let project = window_project();
    let mut cache = RenderCache::new();

    // Cold: no clean full render exists, so the sources were synthesised.
    let cold = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(cold.window, Some(RangeWindowPath::Cold));
    assert!(
        !cold.cache_hit,
        "a cold subset did re-synthesise its sources"
    );

    // Warm: the cached full render answers, so every window is a hit.
    cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    for attempt in 0..2 {
        let output = cache
            .render_range(
                &project,
                Path::new("unused.sf2"),
                rate,
                &mut HashMap::new(),
                window_request(16_000, 24_000, Some(vec![0])),
            )
            .unwrap();
        let expected = if attempt == 0 {
            RangeWindowPath::Recomputed
        } else {
            RangeWindowPath::Snapshot
        };
        assert_eq!(output.window, Some(expected));
        assert!(
            output.cache_hit,
            "a {:?} window was cut from the clean cached timeline",
            output.window
        );
    }

    // A window past the rendered timeline is answered by the cached horizon.
    let horizon = cache.render_horizon_samples as u64;
    let silent = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(horizon + 1_000, horizon + 2_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(silent.window, Some(RangeWindowPath::Silent));
    assert!(silent.cache_hit, "silence from the cached horizon is a hit");
    assert!(silent.audio.iter().all(|sample| *sample == 0.0));

    // The full-mix slice keeps reporting its own hit.
    let full = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, None),
        )
        .unwrap();
    assert_eq!(full.window, None);
    assert!(full.cache_hit);
}

#[test]
fn a_solo_window_reads_automation_at_the_window_position() {
    let rate = 8_000;
    // The gain lane steps to 1 at bar 5 (8 s). A block preview of [8.5 s, 9 s)
    // must hear the lane at 8.5 s, not at the window-relative 0 s.
    let project = oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "solo automation"
  tempo: 120

@preset lead
  source: builtin
  plugin: "builtin.open_synth"

@track lead | preset: lead, instrument: synth/lead_square
  effects:
    - gain: factor=1
  automation: gain.factor {1:1=0 curve=stairs, 5:1=1}
  @phrase later [5:2 - 6:1]
    C4 q mf
"#,
    )
    .expect("automation project parses");
    let full = render_full(&project, rate);
    let start = 68_000u64; // 8.5 s
    let frames = 4_000usize; // 0.5 s
    let expected = full[start as usize * 2..(start as usize + frames) * 2].to_vec();
    assert!(
        expected.iter().any(|sample| sample.abs() > 1e-3),
        "the full render must hear the stepped gain in this window"
    );

    let mut cache = RenderCache::new();
    let output = cache
        .render_solo_window(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(start, start + frames as u64, Some(vec![0])),
        )
        .unwrap();
    let level = output
        .audio
        .iter()
        .map(|sample| sample.abs())
        .fold(0.0f32, f32::max);
    assert!(
        level > 1e-3,
        "the solo window applied the automation of the project start (peak {level})"
    );
    assert_eq!(
        output.audio, expected,
        "the solo window does not match the timeline at its own position"
    );
}

/// A builtin-source track whose insert chain holds the 0-in/2-out fake.
fn instrument_insert_project() -> Project {
    oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "instrument insert"
  tempo: 120
  time_signature: 4/4

@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}

@track Lead | preset: tone, instrument: synth/lead_square
  effects:
    - plugin("test.fake.two_bus")
  @phrase held [1:1 - 2:1]
    C4 w mf
"#,
    )
    .expect("instrument insert project parses")
}

const INSTRUMENT_INSERT_REFUSAL: &str = "VST3 Plugin: an instrument plugin (0 audio inputs, 2 stereo outputs) cannot be used as \
     an effect on track 'Lead'; put it on an instrument track, or wrap it in a bus";

#[test]
fn a_range_render_refuses_an_instrument_insert_before_rendering() {
    let rate = 8_000;
    let project = instrument_insert_project();
    let mut cache = RenderCache::new();
    let error = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(0, 8_000, None),
        )
        .expect_err("an instrument insert must not render");
    assert_eq!(error, INSTRUMENT_INSERT_REFUSAL);
    assert!(
        cache.master_buffer().is_none(),
        "the refused range render left a mix behind"
    );
}

#[test]
fn a_solo_window_refuses_an_instrument_insert_before_rendering() {
    let rate = 8_000;
    let project = instrument_insert_project();
    let mut cache = RenderCache::new();
    let error = cache
        .render_solo_window(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(0, 8_000, Some(vec![0])),
        )
        .expect_err("a clip preview must refuse an instrument insert");
    assert_eq!(error, INSTRUMENT_INSERT_REFUSAL);
}

// ---------------------------------------------------------------------------
// Media identity: a file replaced in place must invalidate the cached audio
// ---------------------------------------------------------------------------

fn media_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("oc-range-media-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write_tone(path: &Path, rate: u32, seconds: f32, frequency: f32) {
    let mut writer = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for frame in 0..(rate as f32 * seconds) as usize {
        let phase = 2.0 * std::f32::consts::PI * frequency * frame as f32 / rate as f32;
        writer.write_sample(phase.sin() * 0.5).unwrap();
    }
    writer.finalize().unwrap();
}

/// A 4 s media clip on a track of its own, so a replaced file is the only
/// difference between two renders.
fn media_project() -> Project {
    oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "media identity"
  tempo: 120

@audio_clip hit [1:1 - 3:1] | track: tape
  file: "hit.wav"

@track tape | instrument: audio/clip
"#,
    )
    .expect("media project parses")
}

/// The same clip beside a synth track, so a track-subset window has a source
/// that is not the replaced one.
fn media_window_project() -> Project {
    oc_dsl::parse(
        r#"@ocp "0.1.0"

@project "media window identity"
  tempo: 120

@preset lead
  source: builtin
  plugin: "builtin.open_synth"

@audio_clip hit [1:1 - 3:1] | track: tape
  file: "hit.wav"

@track tape | instrument: audio/clip

@track lead | preset: lead, instrument: synth/lead_square
  performance: { @2 ch0 note_on 72 90; @3 ch0 note_off 72 0; }
"#,
    )
    .expect("media window project parses")
}

fn render_media_range(
    cache: &mut RenderCache,
    project: &Project,
    rate: u32,
    tracks: Option<Vec<usize>>,
) -> Result<RangeRenderOutput, String> {
    cache.render_range(
        project,
        Path::new("unused.sf2"),
        rate,
        &mut HashMap::new(),
        RangeRenderRequest {
            start_sample: 0,
            end_sample: u64::from(rate) * 4,
            tracks,
            stems: false,
        },
    )
}

fn cold_media_render(
    project: &Project,
    root: &Path,
    rate: u32,
    tracks: Option<Vec<usize>>,
) -> Vec<f32> {
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.to_path_buf()));
    render_media_range(&mut cache, project, rate, tracks)
        .expect("cold render")
        .audio
}

#[test]
fn a_solo_window_preserves_the_late_audio_clips_loop_and_fade_phase() {
    let rate = 8_000;
    let root = tempfile::tempdir().unwrap();
    write_tone(&root.path().join("hit.wav"), rate, 1.0, 173.0);
    let project = oc_dsl::parse(
        r#"@project "Late media"
  tempo: 120
@audio_clip take [2:1 - 3:1] | track: tape
  file: "hit.wav"
  offset: 35ms
  loop: 90ms
  fade_in: 50ms
  fade_out: 70ms
  gain: -6dB
@track tape | instrument: audio/clip
"#,
    )
    .unwrap();
    let soundfont = Path::new("unused.sf2");
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().to_path_buf()));
    let full = cache
        .render_full(&project, soundfont, rate, &mut HashMap::new())
        .unwrap();

    // Cross the clip start, skip into a loop iteration, then cross the clip end.
    for (start, end) in [(15_980, 16_444), (16_871, 18_001), (31_880, 32_200)] {
        let expected = &full[start * 2..end * 2];
        assert!(expected.iter().any(|sample| sample.abs() > 0.01));
        let window = cache
            .render_solo_window(
                &project,
                soundfont,
                rate,
                &mut HashMap::new(),
                window_request(start as u64, end as u64, Some(vec![0])),
            )
            .unwrap();
        assert_eq!(window.audio, expected, "window {start}..{end}");
    }

    let mut one_shot = RenderCache::new();
    one_shot.set_resource_root(Some(root.path().to_path_buf()));
    one_shot.consume_source_buffers = true;
    let window = one_shot
        .render_solo_window(
            &project,
            soundfont,
            rate,
            &mut HashMap::new(),
            window_request(16_871, 18_001, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(window.audio, full[16_871 * 2..18_001 * 2]);

    // A window strictly before the clip does not even need its media.
    std::fs::remove_file(root.path().join("hit.wav")).unwrap();
    let window = cache
        .render_solo_window(
            &project,
            soundfont,
            rate,
            &mut HashMap::new(),
            window_request(15_900, 16_000, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(window.audio, vec![0.0; 200]);
}

#[test]
fn a_failed_solo_window_does_not_poison_the_next_incremental_render() {
    let rate = 8_000;
    let root = tempfile::tempdir().unwrap();
    write_tone(&root.path().join("first.wav"), rate, 1.0, 173.0);
    let project = oc_dsl::parse(
        r#"@project "Window failure"
  tempo: 120
@audio_clip first [2:1 - 3:1] | track: first
  file: "first.wav"
@audio_clip second [2:1 - 3:1] | track: second
  file: "second.wav"
@track first | instrument: audio/clip
@track second | instrument: audio/clip
"#,
    )
    .unwrap();
    let soundfont = Path::new("unused.sf2");
    let mut warm = RenderCache::new();
    warm.set_resource_root(Some(root.path().to_path_buf()));
    let error = warm
        .render_solo_window(
            &project,
            soundfont,
            rate,
            &mut HashMap::new(),
            window_request(16_000, 20_000, None),
        )
        .unwrap_err();
    assert!(error.contains("second"), "{error}");
    write_tone(&root.path().join("second.wav"), rate, 1.0, 379.0);

    let recovered = warm
        .render_incremental(&project, soundfont, rate, &mut HashMap::new())
        .unwrap();
    let mut cold = RenderCache::new();
    cold.set_resource_root(Some(root.path().to_path_buf()));
    let expected = cold
        .render_full(&project, soundfont, rate, &mut HashMap::new())
        .unwrap();
    assert_eq!(recovered, expected);
}

#[test]
fn replacing_a_media_file_invalidates_the_cached_range() {
    let rate = 8_000;
    let root = media_root("replace");
    let media = root.join("hit.wav");
    write_tone(&media, rate, 4.0, 220.0);
    let project = media_project();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.clone()));

    let first = render_media_range(&mut cache, &project, rate, None).unwrap();
    assert!(
        first.audio.iter().any(|sample| *sample != 0.0),
        "the clip must be audible"
    );

    // An unchanged file reuses the rendered source instead of decoding it again.
    let before = cache.render_counters();
    let unchanged = render_media_range(&mut cache, &project, rate, None).unwrap();
    let hit = cache.render_counters();
    assert_eq!(
        hit.source_renders, before.source_renders,
        "an unchanged file must reuse the rendered source"
    );
    assert!(
        unchanged.audio == first.audio,
        "an unchanged file must reuse the rendered audio"
    );

    // Same path and length, new content: the modification time is what moves.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    write_tone(&media, rate, 4.0, 440.0);
    let before = cache.render_counters();
    let replaced = render_media_range(&mut cache, &project, rate, None).unwrap();
    let after = cache.render_counters();
    assert_eq!(
        after.source_renders - before.source_renders,
        1,
        "a replaced media file must re-render its track"
    );
    assert!(
        replaced.audio != unchanged.audio,
        "the range render served the audio the file used to hold"
    );
    assert!(
        replaced.audio == cold_media_render(&project, &root, rate, None),
        "a warm re-render must match a cold render"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn deleting_a_media_file_invalidates_and_reports_the_missing_media() {
    let rate = 8_000;
    let root = media_root("delete");
    let media = root.join("hit.wav");
    write_tone(&media, rate, 4.0, 220.0);
    let project = media_project();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.clone()));
    render_media_range(&mut cache, &project, rate, None).unwrap();
    let before = cache.render_counters();
    render_media_range(&mut cache, &project, rate, None).unwrap();
    assert_eq!(
        cache.render_counters().source_renders,
        before.source_renders,
        "the entry must be a hit while the file is there"
    );

    std::fs::remove_file(&media).unwrap();
    let before = cache.render_counters();
    let error = render_media_range(&mut cache, &project, rate, None).unwrap_err();
    assert!(
        cache.render_counters().source_renders > before.source_renders,
        "a missing file must invalidate the entry instead of serving stale audio"
    );
    assert!(error.contains("audio clip 'hit'"), "{error}");
    assert!(error.contains("file not found"), "{error}");

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn replacing_a_media_file_invalidates_a_subset_window() {
    let rate = 8_000;
    let root = media_root("subset");
    let media = root.join("hit.wav");
    write_tone(&media, rate, 4.0, 220.0);
    let project = media_window_project();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.clone()));
    render_media_range(&mut cache, &project, rate, None).unwrap();

    // The first window processes the selected chain and keeps its snapshot;
    // the second one answers from that snapshot.
    let processed = render_media_range(&mut cache, &project, rate, Some(vec![0])).unwrap();
    assert_eq!(processed.window, Some(RangeWindowPath::Recomputed));
    let snapshot = render_media_range(&mut cache, &project, rate, Some(vec![0])).unwrap();
    assert!(snapshot.cache_hit);
    assert_eq!(
        snapshot.window,
        Some(RangeWindowPath::Snapshot),
        "the window must reuse its post-FX snapshot"
    );

    std::thread::sleep(std::time::Duration::from_millis(1_100));
    write_tone(&media, rate, 4.0, 440.0);
    let replaced = render_media_range(&mut cache, &project, rate, Some(vec![0])).unwrap();
    assert!(
        replaced.audio != snapshot.audio,
        "the subset window served the audio the file used to hold"
    );
    assert_eq!(
        replaced.window,
        Some(RangeWindowPath::Cold),
        "a replaced media file must drop the snapshot"
    );
    assert!(
        replaced.audio == cold_media_render(&project, &root, rate, Some(vec![0])),
        "the re-render must match a cold subset window"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn lowered_absolute_notes_admit_an_exact_cold_prefix() {
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset voice | source: builtin, plugin: "builtin.test_tone"
@clip line
  - part | preset: voice
    @0 C4 1q
    @4q E4 1q
    @10q G4 1q
@track row
  clip: line [0 - 12q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let rate = 8_000;
    let reference = render_full(&project, rate);
    let mut cache = RenderCache::new();
    for (start, end, hit) in [(0, 2000, false), (16000, 18000, false), (0, 2000, true)] {
        let window = cache
            .render_range(
                &project,
                Path::new("unused.sf2"),
                rate,
                &mut HashMap::new(),
                window_request(start, end, None),
            )
            .unwrap();
        assert_eq!(window.cache_hit, hit);
        assert!(window.audio.iter().any(|v| v.abs() > 0.0001));
        assert_eq!(
            window.audio,
            reference[start as usize * 2..end as usize * 2]
        );
        assert!(cache.is_dirty());
        assert!(cache.master_buffer().is_none());
        assert_eq!(cache.counters.full_render_calls, 0);
    }
}

#[test]
fn absolute_onset_keeps_quiet_notes_and_pads_the_final_rest_like_a_full_mix() {
    use oc_dsl::ast::{BarBeat, TimeRange};
    let mut project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset voice | source: builtin, plugin: "builtin.test_tone"
@clip line
  - part | preset: voice
    @0 C4 1q
    @4q E4 1q
    @10q G4 1q
@track row
  clip: line [0 - 12q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let phrase = &mut project.tracks[0].phrases[0];
    phrase.time_range = Some(TimeRange {
        start: BarBeat::new(1, 1, 0),
        end: BarBeat::new(4, 1, 0),
    });
    phrase.events[1].velocity = Some(1);
    phrase.events[2].muted = true;
    let full = render_full(&project, 8000);
    let mut cache = RenderCache::new();
    let first = sample_window(&mut cache, &project, 0, 2000).unwrap();
    assert_eq!(first.audio, full[..4000]);
    assert!(cache.master_buffer().is_none());
    let quiet = sample_window(&mut cache, &project, 16_000, 17_000).unwrap();
    assert_eq!(quiet.audio, full[32_000..34_000]);
    assert!(quiet.audio.iter().any(|sample| *sample != 0.0));
    assert_eq!(cache.counters.full_render_calls, 0);
    let rest = sample_window(&mut RenderCache::new(), &project, 38_000, 39_000).unwrap();
    assert_eq!(rest.audio, slice_stereo_range(&full, 38_000, 1000));
    assert!(rest.audio.iter().all(|sample| *sample == 0.0));
}

#[test]
fn cold_full_window_bounds_the_prefix_without_publishing_a_full_cache() {
    use std::sync::{Arc, Mutex};
    let rate = 8_000;
    let project = window_project();
    let full = render_full(&project, rate);
    let records = Arc::new(Mutex::new(Vec::new()));
    let sink = records.clone();
    let mut cache = RenderCache::new();
    cache.set_pattern_previews(false);
    cache.set_progress(Box::new(move |progress| {
        sink.lock().unwrap().push(progress)
    }));
    let request = window_request(16_000, 24_000, None);
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            request.clone(),
        )
        .unwrap();
    assert_eq!(
        output.audio,
        full[32_000..48_000],
        "stateful bus/master history must match from frame0"
    );
    assert!(!output.cache_hit);
    assert_eq!(output.window, None);
    assert!(
        cache.master_buffer().is_none(),
        "a prefix cannot become a complete cached mix"
    );
    assert!(cache.is_dirty());
    assert!(
        cache.progress.is_some(),
        "scratch returns the owned callback"
    );
    assert!(
        records
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.stage == crate::render_cancel::RenderStage::Mixing)
    );
    let next = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(24_000, 32_000, None),
        )
        .unwrap();
    assert_eq!(next.audio, full[48_000..64_000]);
    assert!(
        !next.cache_hit,
        "a different range cannot hit a partial full cache"
    );
    let complete = cache
        .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
        .unwrap();
    assert_eq!(complete, full);
    assert!(!cache.is_dirty());
}

#[test]
fn cold_full_window_keeps_export_bus_captures_on_the_complete_path() {
    let project = window_project();
    let rate = 8_000;
    let mut cache = RenderCache::new();
    cache.capture_export_stems();
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(16_000, 24_000, None),
        )
        .unwrap();
    assert!(!output.cache_hit);
    let master = cache
        .master_buffer()
        .expect("capture requests retain the full cache");
    assert!(master.len() > 48_000);
    assert_eq!(output.audio, master[32_000..48_000]);
    let capture = cache.stem_capture.as_ref().unwrap();
    assert!(!capture.buses.is_empty());
    assert!(
        capture
            .buses
            .iter()
            .all(|(_, buffer)| buffer.len() >= master.len())
    );
}

#[test]
fn cold_full_window_cancellation_restores_progress_and_publishes_nothing() {
    let project = window_project();
    let token = crate::render_cancel::CancelToken::new();
    let signal = token.clone();
    let mut cache = RenderCache::new();
    cache
        .render_full(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
        )
        .unwrap();
    cache.mark_all_dirty();
    cache.set_cancel_token(token);
    cache.set_progress(Box::new(move |_| signal.cancel()));
    let error = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
            window_request(16_000, 24_000, None),
        )
        .unwrap_err();
    assert_eq!(error, crate::render_cancel::CANCELLED_MESSAGE);
    assert!(cache.master_buffer().is_none());
    assert!(cache.is_dirty());
    assert!(
        cache.progress.is_some(),
        "cancelled scratch must return its callback"
    );
}

#[test]
fn cold_full_window_falls_back_when_future_stereo_changes_earlier_pan_gains() {
    let rate = 8_000;
    let root = oc_test_support::temp_dir("oc-range", "future-width");
    let mut writer = hound::WavWriter::create(
        root.join("hit.wav"),
        hound::WavSpec {
            channels: 2,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for frame in 0..rate * 4 {
        let value = (frame as f32 * 0.1).sin() * 0.25;
        writer.write_sample(value).unwrap();
        writer
            .write_sample(if frame < rate * 3 { value } else { -value })
            .unwrap();
    }
    writer.finalize().unwrap();
    for direct in [true, false] {
        let mut project = media_project();
        if !direct {
            // An identity insert still requires a post-effect width witness.
            project.tracks[0].effects = oc_dsl::parse("@project\n@track tape | instrument: audio/clip\n  effects:\n    - gain: factor=1\n").unwrap().tracks.remove(0).effects;
        }
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.to_path_buf()));
        let full = reference
            .render_full(&project, Path::new("unused.sf2"), rate, &mut HashMap::new())
            .unwrap();
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.to_path_buf()));
        let output = cache
            .render_range(
                &project,
                Path::new("unused.sf2"),
                rate,
                &mut HashMap::new(),
                window_request(0, 1_000, None),
            )
            .unwrap();
        assert_eq!(
            output.audio,
            full[..2_000],
            "late stereo must use balance gain even in the mono prefix"
        );
        if direct {
            assert!(cache.master_buffer().is_none());
            assert_eq!(cache.render_counters().direct_clip_mix_frames, 9000);
            assert_eq!(cache.counters.full_render_calls, 0);
        } else {
            assert!(
                cache.master_buffer().is_some(),
                "ambiguous mono prefix requires the complete fallback"
            );
            assert!(!cache.is_dirty());
        }
    }
}

#[test]
fn a_terminal_mixed_window_covers_master_lookahead_without_finishing_the_mix() {
    let dir = tempfile::tempdir().unwrap();
    window_sample(dir.path(), 32_000, 0.25, 18_000);
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
@clip part
  - v | preset: tone
    @0 C4 w
    @4 C4 w

@clip bed | sample: "voice.wav"

@track instrument
  clip: part [0 - 8]
@track media
  clip: bed [0 - 8]
@master
  effects:
    - reverb: decay=0.8s, mix=30%
    - limiter: ceiling=-9dB, lookahead=8ms
"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(dir.path().into()));
    let full = reference
        .render_full(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
        )
        .unwrap();
    assert!(reference.master_latency_samples > 0);
    let end = 32_000;
    let start = 27_123;
    assert!(full[end as usize * 2..].iter().any(|&sample| sample != 0.0));

    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(dir.path().into()));
    let terminal = sample_window(&mut cache, &project, start, end).unwrap();
    assert!(!terminal.cache_hit);
    let expected = &full[start as usize * 2..end as usize * 2];
    assert_eq!(terminal.audio.len(), expected.len());
    assert!(
        terminal
            .audio
            .iter()
            .zip(expected)
            .all(|(a, b)| a.to_bits() == b.to_bits())
    );
    assert_eq!(cache.render_counters().full_render_calls, 0);
    assert!(cache.has_bounded_range());
    assert!(cache.master_buffer().is_none());

    let contained = sample_window(&mut cache, &project, start + 512, end).unwrap();
    assert!(contained.cache_hit);
    assert_eq!(contained.audio, terminal.audio[1024..]);
    // Priming a late request already paid for the prefix. Scrubbing back
    // must not restart its voices and graph when that prefix fits.
    let earlier = sample_window(&mut cache, &project, 512, start + 256).unwrap();
    assert!(earlier.cache_hit);
    assert_eq!(earlier.audio, full[1024..(start as usize + 256) * 2]);

    let complete = sample_window(&mut cache, &project, 0, end).unwrap();
    assert!(!complete.cache_hit);
    assert_eq!(complete.audio, full[..end as usize * 2]);
    assert_eq!(cache.render_counters().full_render_calls, 1);
    assert_eq!(cache.master_buffer().unwrap(), full);
}

#[test]
fn a_terminal_window_does_not_treat_muted_clip_length_as_source_history() {
    let mut project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
@clip part
  - v | preset: tone
    @0 C4 w

@clip bed | sample: "absent.wav"

@track instrument
  clip: part [0 - 4]
@track muted
  clip: bed [0 - 20]
@master
  effects:
    - reverb: decay=0.8s, mix=30%
    - limiter: ceiling=-1dB, lookahead=8ms
"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    project.tracks[1].clips[0].as_audio_mut().unwrap().muted = true;
    let full = render_full(&project, 8_000);
    let mut cache = RenderCache::new();
    let output = sample_window(&mut cache, &project, 72_000, 80_000).unwrap();
    assert_eq!(output.audio, slice_stereo_range(&full, 72_000, 8_000));
    assert_eq!(cache.render_counters().full_render_calls, 1);
    assert!(cache.master_buffer().is_some());
}

#[test]
fn a_cold_far_past_end_window_does_not_allocate_its_offset_as_a_prefix() {
    let project = window_project();
    let mut cache = RenderCache::new();
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
            window_request(1_000_000_000_000, 1_000_000_000_001, None),
        )
        .unwrap();
    assert_eq!(output.audio, [0.0, 0.0]);
    assert!(cache.master_buffer().unwrap().len() < 1_000_000);
}

#[test]
fn a_cold_far_past_end_subset_renders_real_tails_without_allocating_its_offset() {
    let project = window_project();
    let mut cache = RenderCache::new();
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
            window_request(1_000_000_000_000, 1_000_000_000_001, Some(vec![0])),
        )
        .unwrap();
    assert_eq!(output.audio, [0.0, 0.0]);
    assert_eq!(output.tracks, [0]);
    assert_eq!(output.window, Some(RangeWindowPath::Cold));
    assert!(!output.cache_hit);
    assert!(cache.master_buffer().is_none());
    assert!(cache.is_dirty());
}

#[test]
fn cold_full_window_resolves_only_mono_widths_and_their_sidechain_feeds() {
    let project = oc_dsl::parse(
        r#"@project "Mono width witness"
  tempo: 120
@preset mono
  source: builtin
  plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.b.level: 0, sub.level: 0, noise.level: 0, unison.voices: 1}
@track feed | preset: mono, instrument: synth/lead_square
  performance: { @0 ch0 note_on 60 100; @12 ch0 note_off 60 0; }
@track target | preset: mono, instrument: synth/lead_square
  effects:
    - compression: threshold=-24dB, ratio=4:1, attack=2ms, release=80ms, sidechain=feed
  performance: { @0 ch0 note_on 48 100; @12 ch0 note_off 48 0; }
@track stable | preset: mono, instrument: synth/lead_square
  mix: | pan_law: balance
  performance: { @0 ch0 note_on 72 100; @12 ch0 note_off 72 0; }
"#,
    )
    .unwrap();
    let rate = 8_000;
    let full = render_full(&project, rate);
    let mut cache = RenderCache::new();
    let output = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            rate,
            &mut HashMap::new(),
            window_request(1_000, 8_000, None),
        )
        .unwrap();
    assert_eq!(output.audio, full[2_000..16_000]);
    assert!(
        cache.master_buffer().is_none(),
        "resolved mono must keep the prefix path instead of rerendering the complete mix"
    );
    assert!(cache.is_dirty());
    assert!(!output.cache_hit);
    let counters = cache.render_counters();
    assert_eq!(
        counters.source_renders, 5,
        "3prefix sources plus2mono/dependency witnesses, no second stable source: {counters:?}"
    );
    assert_eq!(counters.full_render_calls, 0);
}

#[test]
fn captured_bus_range_has_exact_length_padding_and_atomic_refusal() {
    let mut cache = RenderCache::new();
    assert!(cache.captured_bus_range("room", 0, 1).is_err());
    cache.capture_export_stems();
    cache
        .stem_capture
        .as_mut()
        .unwrap()
        .buses
        .push(("room".into(), vec![1.0, -1.0, 2.0, -2.0, 3.0, -3.0]));
    assert!(
        cache.captured_bus_range("room", 0, 1).is_err(),
        "a dirty capture cannot be read"
    );
    cache.mix_dirty = false;
    let before = cache.stems().unwrap().buses.clone();
    assert_eq!(
        cache.captured_bus_range("room", 1, 4).unwrap(),
        [2.0, -2.0, 3.0, -3.0, 0.0, 0.0, 0.0, 0.0]
    );
    assert_eq!(
        cache.captured_bus_range("room", u64::MAX, 2).unwrap(),
        [0.0; 4]
    );
    assert!(cache.captured_bus_range("missing", 0, 1).is_err());
    assert!(cache.captured_bus_range("room", 0, usize::MAX).is_err());
    assert!(cache.captured_bus_range("room", 0, usize::MAX / 2).is_err());
    assert_eq!(cache.stems().unwrap().buses, before);
}

fn window_sample(root: &Path, frames: usize, gain: f32, mono_frames: usize) {
    let mut wav = hound::WavWriter::create(
        root.join("voice.wav"),
        hound::WavSpec {
            channels: 2,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for i in 0..frames {
        let wave = gain * (i as f32 * 0.02).sin();
        wav.write_sample(wave).unwrap();
        wav.write_sample(if i < mono_frames { wave } else { wave * 0.7 })
            .unwrap();
    }
    wav.finalize().unwrap();
}

fn direct_clip_project(early: bool) -> Project {
    // The first 18,000 frames have identical channels. Only the long
    // placement determines whether the shorter one needs stereo balance.
    let (first, last) = if early { (8, 24) } else { (4, 28) };
    let mut project = oc_dsl::authored::parse(&format!(
        r#"@project "Direct clips"
  tempo: 120
@clip voice | sample: "voice.wav"
@track tape
  clip: voice [0q - {first}q]
  clip: voice [12q - 16q]
  clip: voice [20q - {last}q]
@master | vol: -3dB"#
    ))
    .unwrap()
    .lower()
    .unwrap();
    project.tracks[0].mix.pan = 0.35;
    project
}

#[test]
fn direct_clip_windows_keep_early_stereo_proof_and_mix_only_the_suffix() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    for (start, end) in [(50_123, 53_456), (50_123, 53_456), (1_000, 11_100)] {
        let before = cache.render_counters();
        let result = sample_window(&mut cache, &project, start, end).unwrap();
        let after = cache.render_counters();
        assert!(result.audio.iter().any(|s| s.abs() > 0.01));
        assert_eq!(result.audio, full[start as usize * 2..end as usize * 2]);
        assert_eq!(after.full_render_calls, 0);
        assert_eq!(
            after.direct_clip_mix_frames - before.direct_clip_mix_frames,
            (end - start) as usize + 8_000
        );
        assert!(!cache.has_bounded_range());
    }
    // The earlier clip is part of the width proof even though none of its
    // frames reach this window.
    project.tracks[0].audio_clips_mut().next().unwrap().file = "missing.wav".into();
    assert!(sample_window(&mut cache, &project, 50_123, 53_456).is_err());
}

#[test]
fn direct_clip_windows_move_the_source_into_the_mix_within_budget() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32000, 0.25, 18000);
    let project = direct_clip_project(true);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    // A 1,000-frame range plus guard fits one stereo track and the master.
    // Retaining a second copy of the track would force a whole-song spill.
    cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(9000 * 8 * 2);
    let output = sample_window(&mut cache, &project, 50123, 51123).unwrap();
    assert!(output.audio.iter().any(|sample| sample.abs() > 0.01));
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 9000);
    assert_eq!(cache.render_counters().full_render_calls, 0);
}

#[test]
fn direct_clip_terminal_windows_keep_width_gain_and_full_horizon() {
    for mono_frames in [18_000, usize::MAX] {
        let root = tempfile::tempdir().unwrap();
        window_sample(root.path(), 32_000, 0.25, mono_frames);
        let mut project = direct_clip_project(true);
        project.tracks[0].mix.volume_db = -6.0;
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.path().into()));
        let full = reference
            .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        // The final 4q clip ends at 12 s. The normal horizon includes 2 s
        // of silence. Only the first placement can prove stereo balance.
        assert_eq!(full.len(), 112_000 * 2);
        assert!(full[95_999 * 2].abs() > 0.001);
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        for end in [96_000, 96_017, 112_057] {
            let before = cache.render_counters();
            let output = sample_window(&mut cache, &project, 95_873, end).unwrap();
            let mut expected = full[95_873 * 2..].to_vec();
            expected.resize((end as usize - 95_873) * 2, 0.0);
            assert_eq!(output.audio, expected);
            let after = cache.render_counters();
            assert_eq!(
                after.direct_clip_mix_frames - before.direct_clip_mix_frames,
                127 + 8_000
            );
            assert_eq!(after.source_renders - before.source_renders, 1);
            assert_eq!(after.full_render_calls, 0);
            assert!(cache.master_buffer().is_none() && !cache.has_bounded_range());
        }
        // A terminal slice is not a complete master cache.
        assert_eq!(
            cache
                .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
                .unwrap(),
            full
        );
    }
}

#[test]
fn direct_clip_terminal_padding_never_sizes_the_mix_from_the_offset() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    let last = project.tracks[0].audio_clips_mut().nth(2).unwrap();
    last.muted = true;
    last.file = "muted.wav".into();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let output = sample_window(&mut cache, &project, u64::MAX - 3, u64::MAX).unwrap();
    assert_eq!(output.audio, [0.0; 6]);
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 8_000);
    assert_eq!(cache.render_counters().full_render_calls, 0);
    // Even a wholly padded request must report unavailable earlier media.
    project.tracks[0].audio_clips_mut().next().unwrap().file = "missing.wav".into();
    assert!(sample_window(&mut cache, &project, 96_000, 96_001).is_err());
}

#[test]
fn direct_clip_terminal_impossible_output_fails_before_rendering() {
    let project = direct_clip_project(true);
    let mut cache = RenderCache::new();
    assert!(
        matches!(sample_window(&mut cache, &project, 0, u64::MAX), Err(error) if error.contains("range length exceeds platform size"))
    );
    assert_eq!(cache.render_counters().source_renders, 0);
}

#[test]
fn direct_clip_terminal_master_tail_stays_on_the_full_graph() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    project.master.as_mut().unwrap().effects = window_project().buses[0].effects.clone();
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let output = sample_window(&mut cache, &project, 96_000, 98_000).unwrap();
    assert!(output.audio.iter().any(|s| s.abs() > 1e-5));
    assert_eq!(output.audio, full[96_000 * 2..98_000 * 2]);
    assert_eq!(cache.render_counters().full_render_calls, 1);
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 0);
}

#[test]
fn direct_clip_windows_keep_late_stereo_witness_and_latency_fallback() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    for (early, latency) in [(false, 0), (true, 64)] {
        let mut project = direct_clip_project(early);
        project.tracks[0].mix.latency_offset = latency;
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.path().into()));
        let full = reference
            .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        let result = sample_window(&mut cache, &project, 50_123, 53_456).unwrap();
        assert_eq!(result.audio, full[50_123 * 2..53_456 * 2]);
        assert_eq!(
            cache.render_counters().direct_clip_mix_frames,
            if latency == 0 { 11_333 } else { 0 }
        );
    }
}

#[test]
fn direct_clip_future_tape_width_uses_the_final_sum_without_a_full_bake() {
    for mono_frames in [18_000, 32_000] {
        let root = tempfile::tempdir().unwrap();
        window_sample(root.path(), 32_000, 0.25, mono_frames);
        let mut project = direct_clip_project(false);
        let last = project.tracks[0].audio_clips_mut().last().unwrap();
        last.stretch_mode = oc_dsl::ast::StretchMode::Varispeed;
        last.stretch = 1.1;
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        let result = sample_window(&mut cache, &project, 50_123, 53_456).unwrap();
        assert_eq!(cache.render_counters().direct_clip_mix_frames, 11_333);
        assert_eq!(cache.counters.full_render_calls, 0);
        assert_eq!(cache.counters.source_renders, 1);
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.path().into()));
        let full = reference
            .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        assert_eq!(result.audio, full[50_123 * 2..53_456 * 2]);
    }
}

fn window_sampler_project(root: &Path) -> Project {
    use std::fmt::Write;
    window_sample(root, 8000, 0.2, 0);
    std::fs::write(
        root.join("voice.sfz"),
        "<region> sample=voice.wav pitch_keycenter=60",
    )
    .unwrap();
    let mut source = String::from(
        r#"@project
  tempo: 120
@preset sampler | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "voice.sfz"}
@bus room
  effects:
    - reverb: decay=0.6s, mix=35%
@master
  effects:
    - limiter: lookahead=2ms
@clip line
  - first | preset: sampler, routes: [room]
"#,
    );
    for index in 0..320 {
        writeln!(source, "    @{index}/16q C4 1/16q").unwrap();
    }
    source.push_str(
        r#"  - second | preset: sampler, routes: [room]
    @9q E4 1q
    @19q G4 1q
@clip fade | automation: bus(room).vol
"#,
    );
    for index in 0..1280 {
        writeln!(source, "  @{index}/64q {}%", 50 + index % 20).unwrap();
    }
    source.push_str(
        r#"@track row
  clip: line [0 - 20q]
@track control
  clip: fade [0 - 20q]"#,
    );
    oc_dsl::authored::parse(&source).unwrap().lower().unwrap()
}

fn sample_window(
    cache: &mut RenderCache,
    project: &Project,
    start: u64,
    end: u64,
) -> Result<RangeRenderOutput, String> {
    cache.render_range(
        project,
        Path::new("unused.sf2"),
        8000,
        &mut HashMap::new(),
        window_request(start, end, None),
    )
}

#[test]
fn sampler_windows_budget_independent_placements_by_block_and_keep_seek_history() {
    use std::fmt::Write;
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 8000, 0.2, 0);
    let mut source = String::from(
        r#"@project
  tempo: 120
@preset sampler | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "voice.wav"}
@bus room
  effects:
    - reverb: decay=0.6s, mix=35%
@clip hit
  - drum | preset: sampler, routes: [room]
    @0 C4 1/8q
@track row
"#,
    );
    for index in 0..72 {
        writeln!(source, "  clip: hit [{index}/4q - {}/4q]", index + 1).unwrap();
    }
    let mut project = oc_dsl::authored::parse(&source).unwrap().lower().unwrap();
    assert_eq!(project.tracks.len(), 72);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    for (start, end, hit) in [(0, 3701, false), (32000, 54000, false), (560, 4167, true)] {
        let result = sample_window(&mut cache, &project, start, end).unwrap();
        assert_eq!(result.cache_hit, hit);
        assert!(matches!(
            cache.bounded_range,
            Some(window::bounded::BoundedRange::Sampler(_))
        ));
        assert_eq!(cache.counters.full_render_calls, 0);
        assert!(result.audio.iter().any(|x| x.abs() > 0.0001));
        assert!(
            result
                .audio
                .iter()
                .zip(&full[start as usize * 2..end as usize * 2])
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
    project.tracks.resize(257, project.tracks[0].clone());
    assert!(!window::sampler::eligible(&project, 8000));
}

#[test]
fn sampler_prefix_covers_both_bus_and_master_lookahead_on_the_project_clock() {
    let root = tempfile::tempdir().unwrap();
    let mut project = window_sampler_project(root.path());
    let limiter = project.master.as_ref().unwrap().effects[0].clone();
    project.buses[0].effects.insert(0, limiter);
    let fresh = || {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        cache
    };
    let mut reference = fresh();
    let offline = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    // The stereo fixture starts with one zero frame. The file compensates
    // the master but retains the actual latency of the whole bus chain.
    let first = |samples: &[f32]| samples.iter().position(|v| *v != 0.0).unwrap();
    let lead = first(&offline) - 2;
    assert!(lead > 0 && lead.is_multiple_of(2));
    let mut cache = fresh();
    cache.set_range_origin(RangeOrigin::Project);
    for (start, end, hit) in [(0, 2003, false), (2003, 9101, false), (59, 7201, true)] {
        let rendered = sample_window(&mut cache, &project, start, end).unwrap();
        assert!(matches!(
            cache.bounded_range,
            Some(window::bounded::BoundedRange::Sampler(_))
        ));
        assert_eq!(rendered.cache_hit, hit);
        let from = start as usize * 2;
        let to = end as usize * 2;
        assert!(rendered.audio == offline[from + lead..to + lead]);
        assert!(rendered.audio != offline[from..to]);
    }
    cache.set_range_origin(RangeOrigin::OfflineFile);
    let file = sample_window(&mut cache, &project, 0, 2003).unwrap();
    assert!(!file.cache_hit);
    assert!(file.audio == offline[..4006]);
}

#[test]
fn sampler_windows_pipeline_master_keeps_the_same_bits_before_and_after_handoff() {
    let root = tempfile::tempdir().unwrap();
    let mut project = window_sampler_project(root.path());
    let master = project.master.as_mut().unwrap();
    master.volume_db = -3.5;
    master.gain_automation = project.buses[0].gain_automation.clone();
    assert!(!master.gain_automation.is_empty());
    let workers =
        |n: usize| crate::render_parallel::RenderWorkerOptions::new(n.try_into().unwrap());
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    reference.set_worker_options(workers(1));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    for (count, start, end, hit) in [
        (1, 0, 2003, false),
        (3, 2003, 74617, false),
        (1, 74617, 80000, false),
        (3, 0, 79000, true),
    ] {
        cache.set_worker_options(workers(count));
        let result = sample_window(&mut cache, &project, start, end).unwrap();
        assert_eq!(result.cache_hit, hit);
        assert!(cache.has_bounded_range());
        assert_eq!(cache.counters.full_render_calls, 0);
        let expected = &full[start as usize * 2..end as usize * 2];
        assert_eq!(result.audio.len(), expected.len());
        assert_eq!(
            result
                .audio
                .iter()
                .zip(expected)
                .position(|(a, b)| a.to_bits() != b.to_bits()),
            None
        );
    }
}

#[test]
fn sampler_windows_pipeline_master_cancellation_drops_unfinished_history() {
    struct Stop(crate::render_cancel::CancelToken);
    impl AudioEffect for Stop {
        fn process(&mut self, _: &mut [f32], _: u32) {
            assert_eq!(std::thread::current().name(), Some("range-master"));
            self.0.cancel();
        }
        fn set_param(&mut self, _: &str, _: f64) {}
        fn get_param(&self, _: &str) -> Option<f64> {
            None
        }
        fn reset(&mut self) {}
        fn name(&self) -> &str {
            "cancel on master"
        }
    }
    let root = tempfile::tempdir().unwrap();
    let project = window_sampler_project(root.path());
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    cache.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
        3usize.try_into().unwrap(),
    ));
    sample_window(&mut cache, &project, 0, 2003).unwrap();
    let token = crate::render_cancel::CancelToken::new();
    cache.set_cancel_token(token.clone());
    let Some(window::bounded::BoundedRange::Sampler(prefix)) = &mut cache.bounded_range else {
        panic!("missing sampler history")
    };
    prefix.append_master_probe(Box::new(Stop(token.clone())));
    assert_eq!(
        sample_window(&mut cache, &project, 60000, 74617)
            .err()
            .as_deref(),
        Some(crate::render_cancel::CANCELLED_MESSAGE)
    );
    assert!(token.is_cancelled());
    assert!(!cache.has_bounded_range());
    cache.clear_render_controls();
    let retry = sample_window(&mut cache, &project, 60000, 74617).unwrap();
    assert!(!retry.cache_hit && cache.has_bounded_range());
    let mut serial = RenderCache::new();
    serial.set_resource_root(Some(root.path().into()));
    serial.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
        1usize.try_into().unwrap(),
    ));
    let expected = sample_window(&mut serial, &project, 60000, 74617).unwrap();
    assert_eq!(retry.audio, expected.audio);
}

#[test]
fn sampler_windows_continue_dense_notes_gain_and_latency_exactly() {
    let root = tempfile::tempdir().unwrap();
    let project = window_sampler_project(root.path());
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    for (start, end, hit) in [
        (0, 3501, false),
        (3501, 9003, false),
        (9003, 68905, false),
        (27101, 42591, true),
        (0, 3501, true),
    ] {
        let result = sample_window(&mut cache, &project, start, end).unwrap();
        assert_eq!(result.cache_hit, hit);
        assert!(cache.has_bounded_range() && cache.is_dirty() && cache.master_buffer().is_none());
        assert!(result.audio.iter().any(|v| v.abs() > 0.0001));
        let expected = &full[start as usize * 2..end as usize * 2];
        assert_eq!(result.audio.len(), expected.len());
        assert_eq!(
            result
                .audio
                .iter()
                .zip(expected)
                .position(|(a, b)| a.to_bits() != b.to_bits()),
            None,
            "first differing sample for {start}..{end}"
        );
        assert_eq!(cache.counters.full_render_calls, 0);
    }
    let tail = sample_window(&mut cache, &project, 79_990, 82_001).unwrap();
    assert_eq!(tail.audio, full[159_980..164_002]);
    assert!(tail.audio[20..].iter().any(|v| v.abs() > 0.0001));
    assert!(cache.has_bounded_range() && cache.master_buffer().is_none());
    assert_eq!(cache.counters.full_render_calls, 0);
}

#[test]
fn sampler_windows_terminal_cold_and_continued_seek_keep_the_full_mix_dirty() {
    let root = tempfile::tempdir().unwrap();
    let project = window_sampler_project(root.path());
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    for warm in [false, true] {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        if warm {
            sample_window(&mut cache, &project, 0, 51_233).unwrap();
        }
        // 20 quarters at 120 bpm. A limiter must still see its lookahead.
        for (start, end, hit) in [
            (70_000, 80_000, false),
            (79_677, 82_001, false),
            (60_001, 80_000, true),
        ] {
            let got = sample_window(&mut cache, &project, start, end).unwrap();
            assert_eq!(got.cache_hit, hit);
            assert!(cache.has_bounded_range() && cache.is_dirty());
            assert!(cache.master_buffer().is_none());
            assert_eq!(cache.counters.full_render_calls, 0);
            let expected = &full[start as usize * 2..end as usize * 2];
            assert_eq!(got.audio.len(), expected.len());
            assert!(
                got.audio
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
        let complete = sample_window(&mut cache, &project, 0, 80_000).unwrap();
        assert!(!complete.cache_hit);
        assert_eq!(complete.audio, full[..160_000]);
        assert_eq!(cache.master_buffer().unwrap(), full.as_slice());
        assert_eq!(cache.counters.full_render_calls, 1);
    }
}

#[test]
fn synchronized_dependencies_verify_sampler_media_and_kit_timing() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 8_000, 0.2, 0);
    let render = |source: &str, end| {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        synchronized_sample_proof(&mut cache, source, end)
    };
    let sampler = r#"@project
  tempo: 120
@preset sampler | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "voice.wav"}
@clip line
  - voice | preset: sampler
    @0 C4 1q
@track row
  clip: line [0 - 1q]
"#;
    let ((first, ..), proof) = render(sampler, 2_000);
    assert!(first.audio.iter().any(|value| value.abs() > 0.01));
    assert!(proof.master.deterministic, "{:?}", proof.master.issues);
    assert_eq!(proof.master.media.len(), 1);
    let original = &proof.master.media.first().unwrap().sha256;
    window_sample(root.path(), 8_000, 0.05, 0);
    let ((changed, ..), proof) = render(sampler, 2_000);
    assert_ne!(first.audio, changed.audio);
    assert_ne!(proof.master.media.first().unwrap().sha256, *original);
    let kit = r#"@project
  tempo: 120
@kit kit
  pad kick | note: C2, one_shot: true
  layer kick | low: 1, high: 127, sample: "voice.wav"
@clip line
  - voice | preset: kit, ch: 10
    @0 kick 16th
@track row
  clip: line [0 - 1q]
"#;
    let ((output, short_timing, ..), kit_proof) = render(kit, 25_000);
    assert!(output.audio.iter().any(|value| value.abs() > 0.01));
    assert!(output.audio[44_000..].iter().all(|&value| value == 0.0));
    assert!(
        kit_proof.master.deterministic,
        "{:?}",
        kit_proof.master.issues
    );
    assert_eq!(kit_proof.master.media, proof.master.media);

    window_sample(root.path(), 28_000, 0.2, 0);
    let ((held, long_timing, ..), long_proof) = render(kit, 25_000);
    assert!(
        long_proof.master.deterministic,
        "{:?}",
        long_proof.master.issues
    );
    assert!(long_timing.program_end_frame > short_timing.program_end_frame);
    assert!(held.audio[44_000..].iter().any(|value| value.abs() > 0.01));
    assert_ne!(long_proof.master.media, kit_proof.master.media);

    let missing = kit.replace(
        "  layer kick",
        "  layer kick | low: 127, high: 127, sample: \"missing.wav\"\n  layer kick",
    );
    let ((missing, ..), missing_proof) = render(&missing, 2_000);
    assert!(missing.audio.iter().any(|value| value.abs() > 0.01));
    assert!(!missing_proof.master.deterministic);
    assert!(
        missing_proof
            .master
            .issues
            .contains(&DependencyIssue::InstrumentTimingUnverified)
    );
}

fn synchronized_sample_proof(
    cache: &mut RenderCache,
    source: &str,
    end: u64,
) -> (SynchronizedRangeWithBuses, RangeDependencies) {
    let project = oc_dsl::authored::parse(source).unwrap().lower().unwrap();
    cache
        .render_synchronized_range_with_dependencies(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 0,
                end_sample: end,
                tracks: None,
                stems: true,
            },
            &[],
        )
        .unwrap()
}

#[test]
fn synchronized_dependencies_bind_portable_open_synth_state() {
    use oc_synth::synth::{SynthPatch, document::PatchDocument};
    let root = tempfile::tempdir().unwrap();
    let write_state = |gain| {
        let patch = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "State proof".into(),
            author: "OpenCompose test".into(),
            category: "Test".into(),
            use_policy: "Synthetic test fixture".into(),
            patch: SynthPatch {
                gain,
                ..SynthPatch::default()
            },
        };
        std::fs::write(root.path().join("voice.json"), patch.to_json().unwrap()).unwrap();
    };
    let source = r#"@project
  tempo: 120
@preset synth | source: builtin, plugin: "builtin.open_synth"
  params: {open_synth_state_file: "voice.json", output.loudness_trim_db: 0}
@clip line
  - voice | preset: synth
    @0 C4 1q
@track row
  clip: line [0 - 1q]
"#;
    let render = |source| {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        synchronized_sample_proof(&mut cache, source, 2_000)
    };
    write_state(0.1);
    let ((quiet, ..), quiet_proof) = render(source);
    assert!(quiet.audio.iter().any(|value| value.abs() > 0.001));
    assert!(
        quiet_proof.master.deterministic,
        "{:?}",
        quiet_proof.master.issues
    );
    assert_eq!(quiet_proof.master.media.len(), 1);
    let ((repeat, ..), repeat_proof) = render(source);
    assert_eq!(quiet.audio, repeat.audio);
    assert_eq!(quiet_proof.master, repeat_proof.master);

    write_state(0.4);
    let ((loud, ..), loud_proof) = render(source);
    assert_ne!(quiet.audio, loud.audio);
    assert!(
        loud_proof.master.deterministic,
        "{:?}",
        loud_proof.master.issues
    );
    let quiet_state = quiet_proof.master.media.first().unwrap();
    let loud_state = loud_proof.master.media.first().unwrap();
    assert_eq!(quiet_state.reference_id, loud_state.reference_id);
    assert_eq!(quiet_state.location_id, loud_state.location_id);
    assert_ne!(quiet_state.sha256, loud_state.sha256);

    let calibrated = source.replace(", output.loudness_trim_db: 0", "");
    let (_, calibrated_proof) = render(&calibrated);
    assert!(!calibrated_proof.master.deterministic);
    assert!(
        calibrated_proof
            .master
            .issues
            .contains(&DependencyIssue::InstrumentStateUnverified)
    );
}

#[test]
fn synchronized_dependencies_refuse_media_replaced_after_source_preparation() {
    use crate::render_cancel::RenderStage;
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 8_000, 0.2, 0);
    let source = r#"@project
  tempo: 120
@kit kit
  pad kick | note: C2, one_shot: true
  layer kick | low: 1, high: 127, sample: "voice.wav"
@clip line
  - voice | preset: kit, ch: 10
    @0 kick 16th
@track row
  clip: line [0 - 1q]
"#;
    let fresh = || {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        cache
    };
    let ((reference, ..), _) = synchronized_sample_proof(&mut fresh(), source, 2_000);
    let changed = std::sync::Arc::new(AtomicBool::new(false));
    let once = changed.clone();
    let path = root.path().to_owned();
    let mut cache = fresh();
    cache.set_progress(Box::new(move |progress| {
        if progress.stage == RenderStage::Mixing && !once.swap(true, Ordering::SeqCst) {
            window_sample(&path, 9_000, 0.05, 0);
        }
    }));
    let ((output, ..), proof) = synchronized_sample_proof(&mut cache, source, 2_000);
    assert!(changed.load(Ordering::SeqCst));
    assert_eq!(reference.audio, output.audio);
    assert!(!proof.master.deterministic);
    assert!(
        proof
            .master
            .issues
            .contains(&DependencyIssue::MediaIdentityChanged)
    );
    assert!(proof.master.media.is_empty());
}

#[test]
fn synchronized_dependencies_limit_facts_per_tap_without_discarding_pcm() {
    use std::fmt::Write;
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32, 0.002, 32);
    let mut source = String::from("@project\n  tempo: 120\n");
    for index in 0..=MAX_TAP_MEDIA_FACTS {
        let path = format!("voice_{index}.wav");
        std::fs::copy(root.path().join("voice.wav"), root.path().join(&path)).unwrap();
        writeln!(source, "@clip clip_{index} | sample: \"{path}\"\n@track track_{index}\n  clip: clip_{index} [0 - 1q]").unwrap();
    }
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let ((range, ..), proof) = synchronized_sample_proof(&mut cache, &source, 2_000);
    assert!(range.audio.iter().any(|sample| sample.abs() > 0.01));
    assert!(!proof.master.deterministic);
    assert!(
        proof
            .master
            .issues
            .contains(&DependencyIssue::EvidenceBudget)
    );
    assert_eq!(proof.master.media.len(), MAX_TAP_MEDIA_FACTS);
    assert_eq!(proof.tracks.len(), MAX_TAP_MEDIA_FACTS + 1);
    assert!(
        proof
            .tracks
            .iter()
            .all(|track| track.deterministic && track.media.len() == 1)
    );
}

#[test]
fn synchronized_dependencies_follow_muted_bus_stage_inputs() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 8_000, 0.2, 0);
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@bus room | mute
@clip take | sample: "voice.wav", routes: [room]
@track row
  clip: take [0 - 1q]
"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let ((master, ..), proof, stages) = cache
        .render_synchronized_range_with_stages(
            &project,
            Path::new("unused.sf2"),
            8_000,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 0,
                end_sample: 2_000,
                tracks: None,
                stems: true,
            },
            &[],
            &[StageTap::Bus {
                name: "room".into(),
                effects: 0,
            }],
        )
        .unwrap();
    assert!(master.audio.iter().all(|&value| value == 0.0));
    assert_eq!(master.stems.len(), 1);
    assert!(master.stems[0].2.iter().any(|value| value.abs() > 0.01));
    assert!(proof.tracks[0].deterministic);
    assert_eq!(proof.tracks[0].media.len(), 1);
    assert!(proof.master.media.is_empty());
    assert!(stages[0].samples.iter().any(|value| value.abs() > 0.01));
    assert!(proof.stages[0].deterministic);
    assert_eq!(proof.stages[0].media.len(), 1);
}

#[test]
fn sampler_windows_terminal_recheck_assets_and_decline_unproven_tails() {
    let root = tempfile::tempdir().unwrap();
    let project = window_sampler_project(root.path());
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let old = sample_window(&mut cache, &project, 70_000, 80_000).unwrap();
    assert!(cache.has_bounded_range());
    window_sample(root.path(), 8001, 0.05, 0);
    let changed = sample_window(&mut cache, &project, 70_000, 80_000).unwrap();
    assert!(!changed.cache_hit);
    assert!(old.audio != changed.audio);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert_eq!(changed.audio, full[140_000..160_000]);
    // Flush the master with silence and pad after the full render end.
    let ending = sample_window(&mut cache, &project, 80_000, 97_000).unwrap();
    assert_eq!(ending.audio, slice_stereo_range(&full, 80_000, 17_000));
    assert!(cache.master_buffer().is_none());
    // A longer declared release requires the ordinary source horizon.
    std::fs::write(
        root.path().join("voice.sfz"),
        "<region> sample=voice.wav pitch_keycenter=60 ampeg_release=3.0",
    )
    .unwrap();
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    for cold in [false, true] {
        if cold {
            cache = RenderCache::new();
            cache.set_resource_root(Some(root.path().into()));
        }
        let late = sample_window(&mut cache, &project, 80_000, 96_000).unwrap();
        assert_eq!(late.audio, full[160_000..192_000]);
        assert_eq!(cache.counters.full_render_calls, 1);
        assert_eq!(cache.master_buffer().unwrap(), full.as_slice());
    }
}

// A one-shot continues past the nominal release. Its audible last frame
// distinguishes a true master flush from early truncation or a longer mix.
fn delayed_tail_sampler(root: &Path) -> Project {
    window_sample(root, 40_000, 0.2, 0);
    std::fs::write(
        root.join("voice.sfz"),
        "<region> sample=voice.wav pitch_keycenter=60 loop_mode=one_shot ampeg_release=2.0",
    )
    .unwrap();
    oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset sampler | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "voice.sfz"}
@master
  effects:
    - limiter: lookahead=2ms
@clip line
  - voice | preset: sampler
    @9q C4 1q
@track row
  clip: line [0 - 10q]"#,
    )
    .unwrap()
    .lower()
    .unwrap()
}

fn lengthen_release(path: &Path) {
    let old = path.metadata().unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    std::fs::write(path, text.replace("release=2.0", "release=3.0")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(old.modified().unwrap())
        .unwrap();
    let new = path.metadata().unwrap();
    assert_eq!(new.len(), old.len());
    assert_eq!(new.modified().unwrap(), old.modified().unwrap());
}

#[test]
fn sampler_windows_tail_uses_the_patch_loaded_after_leading_silence() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = tempfile::tempdir().unwrap();
    let project = delayed_tail_sampler(root.path());
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let path = root.path().join("voice.sfz");
    let changed = std::sync::Arc::new(AtomicBool::new(false));
    let once = changed.clone();
    // The first 32768-frame block ends before the first event at 36000.
    // An eager, separate tail probe would have read the old patch already.
    cache.set_progress(Box::new(move |progress| {
        if progress.stage == crate::render_cancel::RenderStage::Mixing
            && progress.fraction > 0.0
            && progress.fraction < 1.0
            && !once.swap(true, Ordering::SeqCst)
        {
            lengthen_release(&path);
        }
    }));
    let ending = sample_window(&mut cache, &project, 55_000, 61_000).unwrap();
    assert!(changed.load(Ordering::SeqCst));
    assert_eq!(cache.counters.full_render_calls, 1);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert_eq!(ending.audio, full[110_000..122_000]);
    assert!(ending.audio[4000..].iter().any(|s| s.abs() > 0.001));
}

#[test]
fn sampler_windows_tail_flushes_exact_release_and_rechecks_warm_patch() {
    let root = tempfile::tempdir().unwrap();
    let project = delayed_tail_sampler(root.path());
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let horizon = (full.len() / 2) as u64;
    assert!(full[full.len() - 32..].iter().any(|s| s.abs() > 0.001));
    for warm in [false, true] {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        if warm {
            sample_window(&mut cache, &project, 40_000, horizon - 5).unwrap();
        }
        let ending = sample_window(&mut cache, &project, horizon - 21, horizon + 1).unwrap();
        assert_eq!(cache.counters.full_render_calls, 0);
        assert!(cache.has_bounded_range());
        assert_eq!(ending.audio, slice_stereo_range(&full, horizon - 21, 22));
    }
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    sample_window(&mut cache, &project, 40_000, horizon + 10).unwrap();
    assert!(cache.has_bounded_range());
    lengthen_release(&root.path().join("voice.sfz"));
    let ending = sample_window(&mut cache, &project, horizon, horizon + 10).unwrap();
    assert_eq!(cache.counters.full_render_calls, 1);
    assert!(ending.audio.iter().any(|s| s.abs() > 0.001));
}

#[test]
fn sampler_windows_tail_declines_unloaded_lanes_and_longer_minimum() {
    for silent_release in [None, Some("0.1"), Some("8.0")] {
        let root = tempfile::tempdir().unwrap();
        let mut project = delayed_tail_sampler(root.path());
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        if let Some(release) = silent_release {
            let mut track = project.tracks[0].clone();
            track.name = "unplayed".into();
            track.phrases.clear();
            // A silent source's declared release can extend the horizon
            // enough to expose more of the other lane's one-shot.
            track.engine_params = Some(vec![(
                "sampler.sfz_text".into(),
                oc_dsl::ast::ParamValue::String(format!(
                    "<region> sample=voice.wav ampeg_release={release}"
                )),
            )]);
            project.tracks.push(track);
        } else {
            cache.set_minimum_duration(8.0).unwrap();
        }
        sample_window(&mut cache, &project, 36_000, 39_000).unwrap();
        assert!(cache.has_bounded_range());
        let ending = sample_window(&mut cache, &project, 55_000, 61_000).unwrap();
        assert_eq!(cache.counters.full_render_calls, 1);
        let full = cache.master_buffer().unwrap();
        assert_eq!(ending.audio, slice_stereo_range(full, 55_000, 6000));
        assert_eq!(
            ending.audio[4000..].iter().any(|s| s.abs() > 0.001),
            silent_release != Some("0.1")
        );
    }
}

#[test]
fn sampler_windows_invalidate_nested_media_project_edits_and_cancellation() {
    let root = tempfile::tempdir().unwrap();
    let mut project = window_sampler_project(root.path());
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let initial = sample_window(&mut cache, &project, 0, 2000).unwrap();
    assert!(
        sample_window(&mut cache, &project, 0, 2000)
            .unwrap()
            .cache_hit
    );
    window_sample(root.path(), 8001, 0.05, 0);
    let replaced = sample_window(&mut cache, &project, 0, 2000).unwrap();
    assert!(!replaced.cache_hit);
    assert!(initial.audio != replaced.audio);
    project.tracks[0].mix.volume_db = -18.0;
    let changed = sample_window(&mut cache, &project, 0, 2000).unwrap();
    assert!(!changed.cache_hit);
    assert!(changed.audio != replaced.audio);
    cache.mark_all_dirty();
    assert!(!cache.has_bounded_range());
    assert!(
        !sample_window(&mut cache, &project, 0, 2000)
            .unwrap()
            .cache_hit
    );
    let token = crate::render_cancel::CancelToken::new();
    token.cancel();
    cache.set_cancel_token(token);
    assert_eq!(
        sample_window(&mut cache, &project, 0, 2000)
            .err()
            .as_deref(),
        Some(crate::render_cancel::CANCELLED_MESSAGE)
    );
    assert!(!cache.has_bounded_range());
}

#[test]
fn sampler_windows_require_lifetime_symmetry_before_using_mono_pan() {
    let root = tempfile::tempdir().unwrap();
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset sampler | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "voice.wav"}
@clip line
  - voice | preset: sampler
    @0 C4 4q
    @8q D4 1q
@track row
  clip: line [0 - 10q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    for (mono_frames, reusable) in [(8000, true), (5000, false)] {
        window_sample(root.path(), 8000, 0.2, mono_frames);
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.path().into()));
        let full = reference
            .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        let window = sample_window(&mut cache, &project, 0, 1000).unwrap();
        assert_eq!(window.audio, full[..2000]);
        assert_eq!(cache.has_bounded_range(), reusable);
    }
}

#[test]
fn sampler_windows_regenerate_cancelled_seek_without_reusing_partial_worker_state() {
    let root = tempfile::tempdir().unwrap();
    let project = window_sampler_project(root.path());
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    reference.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
        1usize.try_into().unwrap(),
    ));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    cache.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
        2usize.try_into().unwrap(),
    ));
    let token = crate::render_cancel::CancelToken::new();
    let stop = token.clone();
    cache.set_cancel_token(token);
    cache.set_progress(Box::new(move |progress| {
        if progress.stage == crate::render_cancel::RenderStage::Mixing && progress.fraction > 0.5 {
            stop.cancel();
        }
    }));
    assert_eq!(
        sample_window(&mut cache, &project, 60_000, 70_000)
            .err()
            .as_deref(),
        Some(crate::render_cancel::CANCELLED_MESSAGE)
    );
    assert!(!cache.has_bounded_range());
    cache.clear_render_controls();
    for (start, end, hit) in [
        (60_000, 70_000, false),
        (100, 500, true),
        (69_999, 77_000, false),
    ] {
        let result = sample_window(&mut cache, &project, start, end).unwrap();
        assert_eq!(result.cache_hit, hit);
        let expected = &full[start as usize * 2..end as usize * 2];
        assert_eq!(result.audio.len(), expected.len());
        assert!(
            result
                .audio
                .iter()
                .zip(expected)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
}

#[test]
fn sampler_windows_keep_a_held_final_note_on_the_bounded_path() {
    use oc_dsl::ast::{BarBeat, TimeRange};
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 8000, 0.2, 0);
    let mut project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset sampler | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "voice.wav"}
@clip line
  - voice | preset: sampler
    @0 C4 256q
@track row
  clip: line [0 - 256q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    project.tracks[0].phrases[0].time_range = Some(TimeRange {
        start: BarBeat::new(1, 1, 0),
        end: BarBeat::new(65, 1, 0),
    });
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 0, 1000).unwrap();
    assert!(cache.has_bounded_range());
    assert_eq!(cache.counters.full_render_calls, 0);
    assert!(result.audio.iter().any(|v| v.abs() > 0.001));
    assert!(
        sample_window(&mut cache, &project, 0, 1000)
            .unwrap()
            .cache_hit
    );
}

#[test]
fn sampler_windows_recheck_replaced_and_overwritten_pcm_with_restored_mtime() {
    let root = tempfile::tempdir().unwrap();
    let project = window_sampler_project(root.path());
    let path = root.path().join("voice.wav");
    let old = std::fs::metadata(&path).unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let initial = sample_window(&mut cache, &project, 0, 2000).unwrap();
    let mut previous = initial.audio;
    for (rename, gain) in [(true, 0.05), (false, 0.3)] {
        assert!(
            sample_window(&mut cache, &project, 0, 2000)
                .unwrap()
                .cache_hit
        );
        if rename {
            std::fs::rename(&path, root.path().join("old.wav")).unwrap();
        }
        window_sample(root.path(), 8000, gain, 0);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old.modified().unwrap())
            .unwrap();
        let new = std::fs::metadata(&path).unwrap();
        assert_eq!(old.len(), new.len());
        assert_eq!(old.modified().unwrap(), new.modified().unwrap());
        let changed = sample_window(&mut cache, &project, 0, 2000).unwrap();
        assert!(!changed.cache_hit);
        assert!(previous != changed.audio);
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.path().into()));
        let full = reference
            .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        assert_eq!(changed.audio, full[..4000]);
        previous = changed.audio;
    }
}

#[test]
fn sampler_windows_recheck_sfz_opcodes_even_with_identical_file_stamps() {
    let root = tempfile::tempdir().unwrap();
    let project = window_sampler_project(root.path());
    let path = root.path().join("voice.sfz");
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let initial = sample_window(&mut cache, &project, 0, 2000).unwrap();
    assert!(
        sample_window(&mut cache, &project, 0, 2000)
            .unwrap()
            .cache_hit
    );
    let old = std::fs::metadata(&path).unwrap();
    std::fs::write(&path, "<region> sample=voice.wav pitch_keycenter=72").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old.modified().unwrap())
        .unwrap();
    let new = std::fs::metadata(&path).unwrap();
    assert_eq!(old.len(), new.len());
    assert_eq!(old.modified().unwrap(), new.modified().unwrap());
    let changed = sample_window(&mut cache, &project, 0, 2000).unwrap();
    assert!(!changed.cache_hit);
    assert!(initial.audio != changed.audio);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert_eq!(changed.audio, full[..4000]);
}

#[test]
fn sampler_windows_require_exact_positions_in_project_meter_and_lane_ppq() {
    use oc_dsl::ast::{BarBeat, GainInterpolation, ParamValue};
    use oc_dsl::position::{PositionContext, parse_position};
    let root = tempfile::tempdir().unwrap();
    let mut project = window_sampler_project(root.path());
    project.properties.time_signature.numerator = 3;
    let gain = &mut project.buses[0].gain_automation[0];
    gain.ppq = 48;
    gain.interpolation = GainInterpolation::Linear;
    gain.points.truncate(2);
    gain.points[0].value = ParamValue::Number(0.1);
    gain.points[1].value = ParamValue::Number(1.0);
    for (legacy, expression) in [
        (BarBeat::new(2, 1, 0), "4q"),
        (BarBeat::new(1, 1, 1), "1/4q"),
    ] {
        project.buses[0].gain_automation[0].points[1].position = legacy;
        let mut edited = project.clone();
        edited.buses[0].gain_automation[0].points[1].position = parse_position(
            expression,
            PositionContext::Project,
            Some(&project.properties),
        )
        .unwrap();
        assert!(
            project == edited,
            "default meter equality must exercise the collision"
        );
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        let initial = sample_window(&mut cache, &project, 0, 15000).unwrap();
        assert!(
            sample_window(&mut cache, &project, 0, 15000)
                .unwrap()
                .cache_hit
        );
        let result = sample_window(&mut cache, &edited, 0, 15000).unwrap();
        assert!(!result.cache_hit);
        assert!(initial.audio != result.audio, "{expression}");
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.path().into()));
        let full = reference
            .render_full(&edited, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        assert_eq!(result.audio, full[..30000]);
    }
}

#[test]
fn sampler_windows_share_request_workers_with_independent_buses() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 8000, 0.2, 0);
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset sampler | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "voice.wav"}
@bus room
  effects:
    - reverb: decay=0.6s, mix=35%
@bus hall
  effects:
    - reverb: decay=0.8s, mix=40%
@clip line
  - first | preset: sampler, routes: [room]
    @0 C4 4q
    @9q D4 1q
    @18q F4 1q
    @39/2q A4 1/2q
  - second | preset: sampler, routes: [hall]
    @0 E4 4q
    @10q G4 1q
    @19q B4 1q
@track row
  clip: line [0 - 20q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let workers =
        |count: usize| crate::render_parallel::RenderWorkerOptions::new(count.try_into().unwrap());
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    reference.set_worker_options(workers(1));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    cache.set_worker_options(workers(2));
    // The final onset at 78,000 keeps all windows inside the source horizon,
    // including the extension through the second instrument at 76,000.
    for (start, end, hit) in [
        (0, 68_159, false),
        (35_001, 46_501, true),
        (68_159, 77_000, false),
    ] {
        let result = sample_window(&mut cache, &project, start, end).unwrap();
        assert_eq!(result.cache_hit, hit);
        assert!(cache.has_bounded_range(), "window {start}..{end}");
        assert_eq!(cache.counters.full_render_calls, 0);
        let expected = &full[start as usize * 2..end as usize * 2];
        assert!(
            result
                .audio
                .iter()
                .zip(expected)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
}

#[test]
fn direct_clip_parallel_seeks_match_serial_and_report_the_first_track_error() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@clip first | sample: "voice.wav", vol: -6dB
@clip second | sample: "voice.wav", vol: -12dB, reverse: true
@track a
  clip: first [0q - 6q]
  clip: first [12q - 16q]
@track b
  clip: second [1q - 5q]
  clip: second [12q - 17q]
  clip: first [20q - 26q]
@track c
  clip: first [10q - 14q]
"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    for count in [1usize, 2, 8] {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        cache.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
            count.try_into().unwrap(),
        ));
        let result = sample_window(&mut cache, &project, 50123, 53456).unwrap();
        assert_eq!(result.audio, full[50123 * 2..53456 * 2]);
        assert!(cache.render_counters().direct_clip_mix_frames > 0);
    }
    for (i, track) in project.tracks.iter_mut().enumerate() {
        track.audio_clips_mut().next().unwrap().file = format!("absent-{i}.wav");
    }
    for count in [1usize, 2, 8] {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        cache.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
            count.try_into().unwrap(),
        ));
        let error = sample_window(&mut cache, &project, 50123, 53456)
            .err()
            .unwrap();
        assert!(error.contains("absent-0.wav"), "{error}");
    }
}

#[test]
fn direct_clip_silent_seek_validates_earlier_processing_even_without_a_width_probe() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 33_000, 34_000).unwrap();
    assert!(result.audio.iter().all(|&v| v == 0.0));
    let first = project.tracks[0].audio_clips_mut().next().unwrap();
    first.stretch = 100.0;
    let err = sample_window(&mut cache, &project, 33_000, 34_000)
        .err()
        .unwrap();
    assert!(err.contains("stretch ratio"), "{err}");
    let first = project.tracks[0].audio_clips_mut().next().unwrap();
    first.stretch = 1.0;
    first.file = "broken.wav".into();
    std::fs::write(root.path().join("broken.wav"), b"not a wave file").unwrap();
    assert!(sample_window(&mut cache, &project, 33_000, 34_000).is_err());
}

#[test]
fn direct_clip_first_window_uses_the_same_preparation_as_a_seek() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let project = direct_clip_project(true);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 0, 23_456).unwrap();
    assert_eq!(result.audio, full[..46_912]);
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 31_456);
}

#[test]
fn direct_clip_width_witness_survives_a_second_prefix_block() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@clip voice | sample: "voice.wav"
@track tape
  clip: voice [264q - 272q]
  clip: voice [280q - 284q]
  clip: voice [292q - 296q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    project.tracks[0].mix.pan = 0.35;
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 1120010, 1122010).unwrap();
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 10000);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert_eq!(result.audio, full[2240020..2244020]);
}

#[test]
fn direct_clip_tape_seek_keeps_stereo_evidence_across_long_silent_gaps() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    // At 8 kHz the first clip lands in the second width block, while the
    // requested mono suffix is in the third. Only the first clip reaches
    // the unequal channels near the end of the tape.
    let mut project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@clip voice | sample: "voice.wav"
@track tape
  clip: voice [264q - 272q]
  clip: voice [560q - 564q]
  clip: voice [572q - 576q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    project.tracks[0].mix.pan = 0.4;
    for clip in project.tracks[0].audio_clips_mut() {
        clip.stretch_mode = oc_dsl::ast::StretchMode::Varispeed;
        clip.stretch = 1.125;
        clip.preserve_formants = false;
        clip.offset_seconds = 0.013;
    }
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 2_240_010, 2_242_010).unwrap();
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 10_000);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert!(result.audio.iter().any(|&sample| sample != 0.0));
    assert_eq!(result.audio, full[4_480_020..4_484_020]);
}

#[test]
fn native_master_follows_the_sample_inside_an_unchanged_sfz() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let project = window_sampler_project(root);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.into()));
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let before = sample_window(&mut cache, &project, 0, 2048).unwrap();
    assert!(before.cache_hit);
    assert_eq!(before.audio, full[..4096]);
    window_sample(root, 8200, 0.5, 0);
    let changed = sample_window(&mut cache, &project, 0, 2048).unwrap();
    assert!(!changed.cache_hit);
    assert_ne!(before.audio, changed.audio);
}

#[test]
fn mixed_prefix_rechecks_sfz_resolution_and_sample_contents_before_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut project = window_sampler_project(root);
    let tone = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.03}
@clip pulse
  - low | preset: tone
    @0 C3 4q

@track extra
  clip: pulse [0 - 4q]
"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    project.presets.extend(tone.presets);
    project.tracks.extend(tone.tracks);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.into()));
    let before = sample_window(&mut cache, &project, 0, 4000).unwrap();
    assert!(!before.cache_hit);
    assert!(cache.master_buffer().is_none());
    assert!(cache.has_bounded_range());
    let repeat = sample_window(&mut cache, &project, 500, 2000).unwrap();
    assert!(repeat.cache_hit);
    assert_eq!(repeat.audio, before.audio[1000..4000]);
    window_sample(root, 8100, 0.5, 0);
    let changed = sample_window(&mut cache, &project, 0, 4000).unwrap();
    assert!(!changed.cache_hit);
    assert_ne!(before.audio, changed.audio);
    let file = root.join("voice.sfz");
    let previous = std::fs::metadata(&file).unwrap().modified().unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("keycenter=60", "keycenter=62")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(previous)
        .unwrap();
    let rerouted = sample_window(&mut cache, &project, 0, 4000).unwrap();
    assert!(!rerouted.cache_hit);
    assert_ne!(rerouted.audio, changed.audio);
}

#[cfg(feature = "perf-log")]
#[test]
fn source_diagnostics_count_only_work_in_this_pass() {
    // The diagnostics registry is process-wide. Isolate it from parallel renders.
    const CHILD: &str = "OC_TEST_SOURCE_DIAGNOSTICS";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let root = oc_test_support::temp_dir("cache", "diagnostics");
    oc_diag::init_with_options(oc_diag::InitOptions {
        program: "source-work",
        perf: true,
        debug: false,
        directory: Some(&root),
    })
    .unwrap();
    let counter = oc_diag::counter_in("render.cache.source_renders", "sources");
    let instruments = oc_diag::counter_in("render.cache.instrument_lanes", "lanes");
    let inputs = oc_diag::counter_in("render.cache.mix_inputs", "tracks");
    let frames = oc_diag::counter_in("render.cache.mix_frames", "frames");
    let mut cache = RenderCache::new();
    let project = window_project();
    let render = |cache: &mut RenderCache| {
        cache
            .render_incremental(&project, Path::new(""), 8000, &mut HashMap::new())
            .unwrap()
    };
    let initial = render(&mut cache);
    assert_eq!(counter.read(), (1, 2, 2));
    cache.mark_track_dirty(0);
    assert!(render(&mut cache) == initial);
    assert_eq!(counter.read(), (2, 3, 2));
    cache.mark_mix_dirty();
    assert!(render(&mut cache) == initial);
    assert_eq!(counter.read().1, 3);
    assert_eq!(instruments.read().1, 3);
    assert_eq!(inputs.read(), (3, 6, 2));
    assert!(frames.read().1 >= 3 * initial.len() as u64 / 2);

    // The sparse mixer drains only the requested interval and its history.
    let mut sparse = RenderCache::new();
    let tail = repeated_audition_project("delay: time_l=84ms, time_r=93ms, feedback=0%, mix=60%");
    let request = window_request(76_837, 77_561, None);
    let previous = frames.read().1;
    let mut listen = || {
        sparse
            .render_audition_range(
                &tail,
                Path::new(""),
                8000,
                &mut HashMap::new(),
                request.clone(),
            )
            .unwrap()
    };
    let cold = listen();
    assert!(!cold.cache_hit);
    assert!(cold.audio.iter().any(|v| v.abs() > 0.001));
    assert_eq!(
        frames.read().1 - previous,
        request.end_sample - cold.audition_start.unwrap()
    );
    assert!(inputs.read().1 > 6);
    let before = [counter, instruments, inputs, frames].map(|c| c.read());
    let repeat = listen();
    assert!(repeat.cache_hit && repeat.audio == cold.audio);
    assert_eq!(
        [counter, instruments, inputs, frames].map(|c| c.read()),
        before
    );
}
