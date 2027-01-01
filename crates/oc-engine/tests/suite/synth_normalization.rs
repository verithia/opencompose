//! Normalized synth lanes preserve their numeric enum values.
//!
//! Render checks cover ordinary waveform edits and source-oscillator admission.

#[cfg(feature = "plugin-host")]
use std::path::Path;

#[cfg(feature = "plugin-host")]
use oc_engine::render::render_to_buffer_per_track;

#[cfg(feature = "plugin-host")]
const RATE: u32 = 48_000;
const PRESET: &str = r#"@preset Lead
  source: builtin
  plugin: "builtin.open_synth"
  params: {filter.cutoff: 8000, filter.resonance: 0.35, filter.model: MODEL, osc.a.waveform: WAVEFORM, amp.attack: 0.005, amp.release: 0.2, output.loudness_trim_db: 0}
"#;

fn lane_name(key: &str) -> String {
    let mut encoded = String::from("pluginparam_");
    for byte in key.as_bytes() {
        encoded.push_str(&format!("{byte:02x}"));
    }
    encoded
}

/// One 2-bar phrase with an optional lane point at bar 1, so the parameter is
/// installed before the note starts.
fn project(lane: Option<(&str, f64)>, model: u8, waveform: u8) -> oc_dsl::ast::Project {
    let automation = lane
        .map(|(key, value)| format!("  automation: {} {{ 1:1={value} }}\n", lane_name(key)))
        .unwrap_or_default();
    let preset = PRESET
        .replace("MODEL", &model.to_string())
        .replace("WAVEFORM", &waveform.to_string());
    let text = format!(
        r#"@ocp "0.1.0"
@project "Normalization"
  tempo: 120
  time_signature: 4/4

{preset}
@track Lead | instrument: synth/lead_saw, preset: Lead
{automation}  @phrase riff [2:1 - 3:1]
    C3 w mf
"#
    );
    oc_dsl::parse(&text).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

#[cfg(feature = "plugin-host")]
fn render(project: &oc_dsl::ast::Project) -> Vec<f32> {
    render_to_buffer_per_track(project, Path::new("unused.sf2"), RATE).expect("render")
}

#[cfg(feature = "plugin-host")]
fn max_difference(left: &[f32], right: &[f32]) -> f32 {
    assert_eq!(left.len(), right.len());
    left.iter()
        .zip(right)
        .map(|(left, right)| (left - right).abs())
        .fold(0.0, f32::max)
}

#[cfg(feature = "plugin-host")]
fn rms_difference(left: &[f32], right: &[f32]) -> f64 {
    assert_eq!(left.len(), right.len());
    let sum = left
        .iter()
        .zip(right)
        .map(|(left, right)| {
            let delta = f64::from(*left) - f64::from(*right);
            delta * delta
        })
        .sum::<f64>();
    (sum / left.len() as f64).sqrt()
}

#[test]
#[cfg(feature = "plugin-host")]
fn waveform_lane_renders_each_ordinary_waveform() {
    for waveform in 0..=4u8 {
        let physical = project(None, 0, waveform);
        let lane = project(Some(("osc.a.waveform", f64::from(waveform) / 6.0)), 0, 0);
        let expected = render(&physical);
        let actual = render(&lane);
        assert!(
            max_difference(&expected, &actual) < 1e-7,
            "waveform {waveform} through a lane does not match the physical preset"
        );
    }
}

#[test]
#[cfg(feature = "plugin-host")]
fn waveform_lanes_and_presets_refuse_unprepared_source_engines() {
    for (waveform, source_name) in [(5, "granular"), (6, "spectral")] {
        let missing = project(None, 0, waveform);
        let missing_error =
            render_to_buffer_per_track(&missing, Path::new("unused.sf2"), RATE).unwrap_err();
        assert!(
            missing_error.contains(&format!(
                "oscillator A: {source_name} oscillator has no source asset"
            )),
            "{missing_error}"
        );

        let lane = project(Some(("osc.a.waveform", f64::from(waveform) / 6.0)), 0, 0);
        let offline = render_to_buffer_per_track(&lane, Path::new("unused.sf2"), RATE).unwrap_err();
        assert!(
            offline.contains("oscillator A: waveform automation cannot switch source engines"),
            "{offline}"
        );
        let preset = &lane.presets[0];
        let mut streaming = oc_engine::block_source::BlockSource::new(
            Some(preset),
            &preset.params,
            Path::new("unused.sf2"),
            RATE,
            120.0,
            None,
        )
        .unwrap();
        let events = oc_engine::interpret::try_interpret(&lane, &Default::default()).unwrap();
        let parameter = events.iter().find(|event| matches!(&event.event, oc_engine::interpret::MidiMessage::PluginParam { name, .. } if name == "osc.a.waveform")).unwrap();
        let error = streaming.send(&parameter.event).unwrap_err();
        assert!(
            offline.contains(&error),
            "streaming: {error}, offline: {offline}"
        );
    }
}

#[test]
#[cfg(feature = "plugin-host")]
fn sourced_waveform_can_be_reaffirmed_by_automation_without_changing_its_audio() {
    use oc_dsl::ast::ParamValue;
    use oc_synth::synth::document::PatchDocument;
    use oc_synth::synth::{SynthPatch, Waveform, granular, spectral};

    let root = oc_test_support::temp_dir("oc-engine-synth-normalization", "sources");
    let mut wav = hound::WavWriter::create(
        root.join("source.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for frame in 0..24_000 {
        let phase = std::f64::consts::TAU * 437.23 * f64::from(frame) / f64::from(RATE);
        wav.write_sample((phase.sin() * 0.25) as f32).unwrap();
    }
    wav.finalize().unwrap();

    let grain = granular::GranularPatch {
        sample: "source.wav".into(),
        channel_mode: Default::default(),
        pitch_mode: Default::default(),
        read_mode: Default::default(),
        envelope: None,
        root_note: 48.0,
        density: 50.0,
        grain_length: 0.03,
        position: 0.1,
        loop_start: 0.0,
        loop_end: 0.0,
        ping_pong: false,
        loop_grains: false,
        scan_rate: 0.0,
        window: granular::GrainWindow::Hann,
        window_param: 0.5,
        window_skew: 0.0,
        random_offset: 0.0,
        random_length: 0.0,
        random_pitch: 0.0,
        random_direction: 0.0,
        random_pan: 0.0,
        random_gain: 0.0,
        reverse: false,
        pitch_track: true,
        gain: 1.0,
        seed: 1,
    };
    let spectrum = spectral::SpectralPatch {
        sample: "source.wav".into(),
        root_note: 48.0,
        position: 0.1,
        loop_start: 0.0,
        loop_end: 0.0,
        ping_pong: false,
        scan_rate: 0.0,
        pitch_track: true,
        warp: spectral::SpectralWarp::Off,
        morph: 0.0,
        warp2: spectral::SpectralWarp::Off,
        morph2: 0.0,
        bend: 0.0,
        phase_lock: 1.0,
        transients: false,
        low_hz: 0.0,
        high_hz: 0.0,
        band_smooth: false,
        gain: 1.0,
        seed: 1,
    };
    for waveform in [Waveform::Granular, Waveform::Spectral] {
        let patch = SynthPatch {
            oscillator_a_waveform: waveform,
            granular: [Some(grain.clone()), None, None],
            spectral: [Some(spectrum.clone()), None, None],
            ..Default::default()
        };
        let document = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "Source fixture".into(),
            author: "OpenCompose".into(),
            category: "Test".into(),
            use_policy: "Test fixture".into(),
            patch,
        };
        let path = root.join(format!("{waveform:?}.json"));
        std::fs::write(&path, document.to_json().unwrap()).unwrap();
        let source_project = |lane| {
            let mut project = project(lane, 0, waveform as u8);
            project.presets[0].params.push((
                "open_synth_state_file".into(),
                ParamValue::String(path.to_string_lossy().into_owned()),
            ));
            project
        };
        let expected = render(&source_project(None));
        assert!(
            expected.iter().any(|sample| sample.abs() > 1e-3),
            "{waveform:?} source rendered silence"
        );
        let actual = render(&source_project(Some((
            "osc.a.waveform",
            f64::from(waveform as u8) / 6.0,
        ))));
        assert!(
            max_difference(&expected, &actual) < 1e-7,
            "{waveform:?} same-source automation changed the render"
        );
    }
}

#[test]
#[cfg(feature = "plugin-host")]
fn declared_comb_lane_matches_static_filter_in_offline_and_block_rendering() {
    use oc_engine::block_source::{BlockSource, StreamingSourcePreparation};
    let path = Path::new("unused.sf2");
    let model = 21;
    let highest_model = (oc_engine::dsp::schema::synth::synth_catalog()
        .filter_models
        .options
        .len()
        - 1) as f64;
    let automated = project(
        Some(("filter.model", f64::from(model) / highest_model)),
        0,
        1,
    );
    let expected = render(&project(None, model, 1));
    assert!(max_difference(&expected, &render(&automated)) < 1e-7);

    let events = oc_engine::interpret::try_interpret(&automated, &Default::default()).unwrap();
    let parameter = events
        .iter()
        .find(|event| matches!(&event.event, oc_engine::interpret::MidiMessage::PluginParam { name, .. } if name == "filter.model"))
        .unwrap();
    let preset = &automated.presets[0];
    let mut unplanned =
        BlockSource::new(Some(preset), &preset.params, path, RATE, 120.0, None).unwrap();
    assert!(
        unplanned
            .send(&parameter.event)
            .unwrap_err()
            .contains("prepared delay history")
    );

    let mut assets = Default::default();
    let mut with_plan = BlockSource::new_streaming(
        Some(preset),
        &preset.params,
        path,
        RATE,
        120.0,
        None,
        StreamingSourcePreparation {
            assets: &mut assets,
            events: &[&parameter.event],
            workers: Default::default(),
        },
    )
    .unwrap();
    with_plan.send(&parameter.event).unwrap();

    let static_project = project(None, model, 1);
    let static_preset = &static_project.presets[0];
    let mut fixed = BlockSource::new(
        Some(static_preset),
        &static_preset.params,
        path,
        RATE,
        120.0,
        None,
    )
    .unwrap();
    let note = oc_engine::interpret::MidiMessage::NoteOn {
        channel: 0,
        note: 48,
        velocity: 90,
    };
    with_plan.send(&note).unwrap();
    fixed.send(&note).unwrap();
    let transport = oc_host::PluginTransport::new(0, RATE, 120.0);
    let pcm = with_plan.render(512, RATE, transport.clone());
    assert!(pcm.iter().any(|sample| sample.abs() > 1e-4));
    assert_eq!(pcm, fixed.render(512, RATE, transport));
}

#[test]
#[cfg(feature = "plugin-host")]
fn filter_models_3_and_11_are_reachable_and_render_differently() {
    let control_3 = render(&project(None, 3, 1));
    let control_11 = render(&project(None, 11, 1));
    let highest_model = (oc_engine::dsp::schema::synth::synth_catalog()
        .filter_models
        .options
        .len()
        - 1) as f64;
    let lane_3 = render(&project(Some(("filter.model", 3.0 / highest_model)), 0, 1));
    let lane_11 = render(&project(Some(("filter.model", 11.0 / highest_model)), 0, 1));

    assert!(
        max_difference(&control_3, &lane_3) < 1e-7,
        "normalized lane for model 3 does not select model 3"
    );
    assert!(
        max_difference(&control_11, &lane_11) < 1e-7,
        "normalized lane for model 11 does not select model 11"
    );
    let delta = rms_difference(&lane_3, &lane_11);
    assert!(
        delta > 1e-4,
        "models 3 and 11 render the same audio (RMS delta {delta})"
    );
    println!("model 3 vs model 11 RMS delta {delta:.6}");
}

#[test]
fn lanes_emit_every_normalized_enum_position() {
    let catalog = oc_engine::dsp::schema::synth::synth_catalog();
    for (key, max) in [
        ("osc.a.waveform", catalog.waveforms.options.len() - 1),
        ("filter.model", catalog.filter_models.options.len() - 1),
        ("mod.1.source", catalog.mod_sources.options.len() - 1),
        ("fxmod.1.source", catalog.mod_sources.options.len() - 1),
        ("mod.1.aux", catalog.mod_aux.options.len() - 1),
        (
            "mod.1.destination",
            catalog.mod_destinations.options.len() - 1,
        ),
    ] {
        for value in 0..=max {
            let normalized = value as f64 / max as f64;
            let project = project(Some((key, normalized)), 0, 1);
            let events = oc_engine::interpret::try_interpret(
                &project,
                &oc_engine::interpret::InterpretSettings::default(),
            )
            .expect("interpret");
            let emitted = events
                .iter()
                .find_map(|event| match &event.event {
                    oc_engine::interpret::MidiMessage::PluginParam { name, value }
                        if name == key =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{key} lane emitted no PluginParam"));
            assert!(
                (emitted - normalized).abs() < 1e-12,
                "{key}={value}: emitted {emitted}, expected {normalized}"
            );
            let physical = oc_synth::synth::normalized_param_to_physical(key, emitted);
            assert!(
                (physical - value as f64).abs() < 1e-12,
                "{key}={value}: decoded {physical}"
            );
        }
    }
}

/// Per-bar share of power above 2 kHz, in dB, from an interleaved stereo buffer.
#[cfg(feature = "plugin-host")]
fn high_band_per_bar(buffer: &[f32], sample_rate: u32, bars: usize) -> Vec<f64> {
    use rustfft::FftPlanner;
    use rustfft::num_complex::Complex;

    let frames = buffer.len() / 2;
    let bar_frames = frames / bars;
    let fft = FftPlanner::<f64>::new().plan_fft_forward(bar_frames);
    (0..bars)
        .map(|bar| {
            let start = bar * bar_frames;
            let mut spectrum: Vec<Complex<f64>> = (0..bar_frames)
                .map(|frame| {
                    let index = (start + frame) * 2;
                    let sample = 0.5 * (f64::from(buffer[index]) + f64::from(buffer[index + 1]));
                    let window = 0.5
                        - 0.5 * (std::f64::consts::TAU * frame as f64 / bar_frames as f64).cos();
                    Complex::new(sample * window, 0.0)
                })
                .collect();
            fft.process(&mut spectrum);
            let bin_hz = sample_rate as f64 / bar_frames as f64;
            let (mut high, mut total) = (0.0f64, 0.0f64);
            for (bin, value) in spectrum.iter().enumerate().take(bar_frames / 2 + 1) {
                let power = value.norm_sqr();
                total += power;
                if bin as f64 * bin_hz >= 2_000.0 {
                    high += power;
                }
            }
            10.0 * (high.max(1e-12) / total.max(1e-12)).log10()
        })
        .collect()
}

/// An eight-bar sustained chord with an optional cutoff lane written in Hz.
#[cfg(feature = "plugin-host")]
fn sweep_project(lane: bool) -> oc_dsl::ast::Project {
    let mut bars = String::new();
    for bar in 0..8 {
        bars.push_str(&format!(
            "    @{} G3 w mf, Bb3 w mf, D4 w mf, G4 w mf\n",
            bar * 4
        ));
    }
    let automation = if lane {
        "  automation: pluginparam_66696c7465722e6375746f6666 {1:1=200Hz, 9:1=8000Hz}\n"
    } else {
        ""
    };
    let text = format!(
        r#"@ocp "0.1.0"
@project "Sweep"
  tempo: 120
  time_signature: 4/4

@preset Lead
  source: builtin
  plugin: "builtin.open_synth"
  params: {{filter.cutoff: 6000, filter.resonance: 0.2, osc.a.waveform: 1, osc.a.level: 0.7, amp.attack: 0.01, amp.decay: 0.4, amp.sustain: 0.8, amp.release: 0.3, output.gain: 0.5}}

@track Lead | instrument: synth/lead_square, preset: Lead
{automation}  @phrase chord [1:1 - 9:1]
{bars}
@master
"#
    );
    oc_dsl::parse(&text).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

/// A cutoff lane written in hertz sweeps the built-in filter; the same project
/// without the lane holds one band share.
#[test]
#[cfg(feature = "plugin-host")]
fn unit_lane_sweeps_the_builtin_filter() {
    let control = high_band_per_bar(&render(&sweep_project(false)), RATE, 8);
    let swept = high_band_per_bar(&render(&sweep_project(true)), RATE, 8);

    let control_span = control.iter().cloned().fold(f64::MIN, f64::max)
        - control.iter().cloned().fold(f64::MAX, f64::min);
    assert!(
        control_span < 1.0,
        "the lane-free render must hold one band share: {control:?}"
    );

    let rise = swept[7] - swept[0];
    assert!(
        rise > 20.0,
        "a 200 Hz to 8 kHz lane must open the filter: {swept:?}"
    );
    assert!(
        swept[0] < control[0] - 10.0,
        "the first bar is darker than the preset cutoff: {swept:?} vs {control:?}"
    );
    for pair in swept.windows(2) {
        assert!(
            pair[1] >= pair[0] - 0.5,
            "the sweep must not close: {swept:?}"
        );
    }
    println!("control {control:?}");
    println!("swept {swept:?}");
}
