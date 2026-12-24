//! Built-in synth and sampler track rendering.

use super::*;
use oc_synth::synth::SynthPatch;
use std::sync::Arc;

/// Bound the decoded assets kept between offline instruments. Each
/// prepared voice owns its samples and survives eviction of the lookup map.
pub(super) fn finish_sample_preparation(pool: &mut oc_synth::sampler::SamplePool) {
    if pool.resident_bytes() > super::window::sampler::MAX_ASSET_BYTES {
        *pool = Default::default();
    }
}

/// Validate referenced built-ins before reusing a cached source buffer.
/// Hosted built-ins use the host's factory as their authoritative registry.
pub(super) fn validate_builtin_plugin_id(plugin_id: &str) -> Result<(), String> {
    if matches!(
        plugin_id,
        oc_synth::synth::PLUGIN_ID
            | oc_synth::sampler::PLUGIN_ID
            | oc_synth::drumkit::PLUGIN_ID
            | oc_synth::audio_region::PLUGIN_ID
    ) || oc_host::builtin::create_builtin(plugin_id).is_some()
    {
        Ok(())
    } else {
        Err(format!("Unknown built-in instrument plugin '{plugin_id}'"))
    }
}

/// Render a track through a builtin plugin (test tone, etc.).
/// Owned data for one built-in track render job.
#[derive(Clone)]
pub(super) struct BuiltinTrackJob {
    pub(super) synth_base: Option<Arc<SynthPatch>>,
    pub(super) index: usize,
    pub(super) plugin_id: String,
    pub(super) preset_name: String,
    pub(super) params: Vec<(String, ParamValue)>,
    pub(super) trim_preset: Option<PresetDef>,
    pub(super) events: Vec<MidiEvent>,
    pub(super) full_program: Option<super::window::mono_proof::SourceProgram>,
    pub(super) performance: Option<Vec<oc_synth::performance::ScheduledCommand>>,
}

/// Slot for one built-in track's rendered buffer and latency.
#[derive(Debug)]
pub(super) struct BuiltinTrackOutput {
    pub(super) index: usize,
    pub(super) audio: Vec<f32>,
    pub(super) latency: u32,
    pub(super) symmetry: oc_audio::ChannelSymmetry,
}

type BuiltinRender = Mutex<Option<Result<BuiltinTrackOutput, String>>>;

/// Rank the source jobs by oscillator time within this render. A held note
/// at a range boundary still costs voice work. Count each note through the
/// end, then subtract the time beyond its release when a note-off arrives.
/// Equal-key overlaps need only a count, regardless of note pairing.
fn job_cost(job: &BuiltinTrackJob, frames: usize, sample_rate: u32) -> f64 {
    if job.performance.is_some() {
        return f64::MAX;
    }
    let (lanes, release) = if job.plugin_id == oc_synth::synth::PLUGIN_ID {
        SynthPatch::oscillator_work_shape(&job.params)
    } else {
        (1, 0.0)
    };
    let release = (release * f64::from(sample_rate)) as u64;
    let mut held = HashMap::new();
    let mut voice_samples = 0_u64;
    for event in &job.events {
        let remaining = (frames as u64).saturating_sub(event.time_samples);
        match event.event {
            MidiMessage::NoteOn { channel, note, .. } => {
                *held.entry((channel, note)).or_insert(0usize) += 1;
                voice_samples = voice_samples.saturating_add(remaining);
            }
            MidiMessage::NoteOff { channel, note } => {
                if let Some(count) = held.get_mut(&(channel, note))
                    && *count > 0
                {
                    *count -= 1;
                    voice_samples = voice_samples.saturating_sub(remaining.saturating_sub(release));
                }
            }
            _ => {}
        }
    }
    voice_samples as f64 * lanes as f64
}

pub(super) struct BuiltinRenderContext<'a> {
    pub sample_pool: Option<&'a Mutex<oc_synth::sampler::SamplePool>>,
    pub total_samples: usize,
    pub start_sample: u64,
    pub sample_rate: u32,
    pub tempo: f64,
    pub resource_root: Option<&'a Path>,
    pub clock: &'a oc_dsl::timing::ProjectClock,
    pub cancel: Option<&'a crate::render_cancel::CancelToken>,
    pub worker_options: crate::render_parallel::RenderWorkerOptions,
}

/// Render independent built-in tracks in parallel, preserving track order.
/// Each track also reports the algorithmic latency of its instrument rack so
/// the mixer can delay-compensate the other tracks.
pub(super) fn render_builtin_tracks_parallel(
    jobs: Vec<BuiltinTrackJob>,
    context: BuiltinRenderContext<'_>,
) -> Result<Vec<BuiltinTrackOutput>, String> {
    let BuiltinRenderContext {
        sample_pool,
        total_samples,
        start_sample,
        sample_rate,
        tempo,
        resource_root,
        clock,
        cancel,
        worker_options,
    } = context;
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    if crate::render_cancel::stopped(cancel) {
        return Err(crate::render_cancel::cancelled());
    }
    let workers = worker_options.workers().min(jobs.len()).max(1);
    let next = AtomicUsize::new(0);
    let results: Vec<BuiltinRender> = (0..jobs.len()).map(|_| Mutex::new(None)).collect();
    // Start the most expensive tracks first so the last wave is not one heavy
    // track; the queue is still shared, so workers stay busy.
    let mut order: Vec<usize> = (0..jobs.len()).collect();
    let costs: Vec<f64> = jobs
        .iter()
        .map(|job| job_cost(job, total_samples, sample_rate))
        .collect();
    order.sort_by(|a, b| {
        costs[*b]
            .partial_cmp(&costs[*a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // The largest jobs often share one patch. Schedule distinct cold probes
    // first on these same workers, so a repeated clip cannot park the entire
    // first wave on one OnceLock. Results still publish in lane order.
    let trims = if workers > 1 {
        crate::loudness::TrimQueue::new(order.iter().filter_map(|&i| jobs[i].trim_preset.as_ref()))
    } else {
        Default::default()
    };
    let probes = trims.concurrent_probes(workers);
    // Share decoded drum-kit WAV layers across placements in this pass so
    // repeated kits decode each sample once rather than per placement.
    let local_pool = Mutex::default();
    let pool = sample_pool.unwrap_or(&local_pool);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                if trims.can_overlap_repeats() {
                    trims.prepare(cancel);
                }
                loop {
                    if crate::render_cancel::stopped(cancel) {
                        break;
                    }
                    let slot = next.fetch_add(1, Ordering::Relaxed);
                    if let Some(probe) = probes.get(slot) {
                        crate::loudness::trim_db(probe);
                        continue;
                    }
                    let Some(&index) = order.get(slot - probes.len()) else {
                        break;
                    };
                    let job = &jobs[index];
                    let started = std::time::Instant::now();
                    let rendered = (|| -> Result<BuiltinTrackOutput, String> {
                        // These are the same preset references admitted by
                        // TrimQueue. The voice and probe meet in the shared
                        // calibration cache before the output soft clip.
                        let pending = job.trim_preset.as_ref().filter(|preset| {
                            probes.iter().any(|probe| std::ptr::eq(*probe, *preset))
                                && job.performance.is_none()
                                && job.plugin_id == oc_synth::synth::PLUGIN_ID
                                && !job.params.iter().any(|(k, _)| k == crate::loudness::TRIM_PARAM)
                                && crate::loudness::ready_native_trim(preset).is_none()
                        });
                        let params = match &job.trim_preset {
                            Some(_) if pending.is_some() => std::borrow::Cow::Borrowed(&job.params),
                            Some(preset) => {
                                if !crate::loudness::can_prepare_in_parallel(preset) {
                                    return Err("Preset normalization requires serial preparation".into());
                                }
                                let mut params = job.params.clone();
                                crate::loudness::append_trim(&mut params, preset, resource_root);
                                std::borrow::Cow::Owned(params)
                            }
                            None => std::borrow::Cow::Borrowed(&job.params),
                        };
                        let events: Vec<&MidiEvent> = job.events.iter().collect();
                        if let Some(commands) = &job.performance {
                            if job.plugin_id != oc_synth::synth::PLUGIN_ID {
                                return Err(format!("Built-in instrument '{}' cannot render native performance; expected builtin.open_synth", job.plugin_id));
                            }
                            let binding =
                                oc_synth::native_performance::program_binding(&params)?;
                            let patch = prepare_synth_patch(
                                &params,
                                resource_root,
                                job.synth_base.as_deref(),
                            )?;
                            let latency = patch.fx_latency_samples(sample_rate) as u32;
                            let buffer = oc_synth::native_performance::render(
                                commands,
                                total_samples,
                                sample_rate,
                                patch,
                                binding,
                                clock,
                            )?;
                            Ok(BuiltinTrackOutput { index: job.index, audio: buffer, latency, symmetry: oc_audio::ChannelSymmetry::Unknown })
                        } else {
                            render_builtin_project_with_symmetry(
                                &job.plugin_id,
                                Some(&params),
                                &events,
                                total_samples,
                                start_sample,
                                sample_rate,
                                tempo,
                                resource_root,
                                Some(clock),
                                cancel,
                                job.full_program.as_ref(),
                                Some(pool),
                                job.synth_base.as_deref(),
                                pending,
                            ).map(|mut result| { result.index = job.index; result })
                        }
                    })().map_err(|error| format!("Built-in plugin '{}' for preset '{}' on render lane {}: {error}", job.plugin_id, job.preset_name, job.index));
                    crate::stage_log::push_worker_track("builtin track", index, started);
                    *results[index].lock().unwrap() = Some(rendered);
                }
            });
        }
    });

    if crate::render_cancel::stopped(cancel) {
        return Err(crate::render_cancel::cancelled());
    }

    let mut output = Vec::with_capacity(jobs.len());
    for (job, slot) in jobs.iter().zip(results) {
        let rendered = slot
            .into_inner()
            .unwrap()
            .ok_or_else(|| format!("builtin track {} was not rendered", job.index))??;
        output.push(rendered);
    }
    Ok(output)
}

// Pipeline context passed straight through from the caller.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_builtin_project(
    plugin_id: &str,
    params: Option<&Vec<(String, oc_dsl::ast::ParamValue)>>,
    events: &[&MidiEvent],
    total_samples: usize,
    start_sample: u64,
    sample_rate: u32,
    tempo: f64,
    resource_root: Option<&Path>,
    clock: Option<&oc_dsl::timing::ProjectClock>,
    cancel: Option<&crate::render_cancel::CancelToken>,
) -> Result<Vec<f32>, String> {
    render_builtin_project_with_latency(
        plugin_id,
        params,
        events,
        total_samples,
        start_sample,
        sample_rate,
        tempo,
        resource_root,
        clock,
        cancel,
    )
    .map(|(buffer, _)| buffer)
}

/// Render one built-in track and report its instrument-rack latency.
// Pipeline context passed straight through from the caller.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_builtin_project_with_latency(
    plugin_id: &str,
    params: Option<&Vec<(String, oc_dsl::ast::ParamValue)>>,
    events: &[&MidiEvent],
    total_samples: usize,
    start_sample: u64,
    sample_rate: u32,
    tempo: f64,
    resource_root: Option<&Path>,
    clock: Option<&oc_dsl::timing::ProjectClock>,
    cancel: Option<&crate::render_cancel::CancelToken>,
) -> Result<(Vec<f32>, u32), String> {
    render_builtin_project_with_symmetry(
        plugin_id,
        params,
        events,
        total_samples,
        start_sample,
        sample_rate,
        tempo,
        resource_root,
        clock,
        cancel,
        None,
        None,
        None,
        None,
    )
    .map(|result| (result.audio, result.latency))
}

#[allow(clippy::too_many_arguments)]
fn render_builtin_project_with_symmetry(
    plugin_id: &str,
    params: Option<&Vec<(String, oc_dsl::ast::ParamValue)>>,
    events: &[&MidiEvent],
    total_samples: usize,
    start_sample: u64,
    sample_rate: u32,
    tempo: f64,
    resource_root: Option<&Path>,
    clock: Option<&oc_dsl::timing::ProjectClock>,
    cancel: Option<&crate::render_cancel::CancelToken>,
    full_program: Option<&super::window::mono_proof::SourceProgram>,
    sample_pool: Option<&Mutex<oc_synth::sampler::SamplePool>>,
    synth_base: Option<&SynthPatch>,
    pending_trim: Option<&PresetDef>,
) -> Result<BuiltinTrackOutput, String> {
    let output = |audio, latency, symmetry| BuiltinTrackOutput {
        index: 0,
        audio,
        latency,
        symmetry,
    };
    use oc_audio::ChannelSymmetry::Unknown;
    if crate::render_cancel::stopped(cancel) {
        return Err(crate::render_cancel::cancelled());
    }
    if plugin_id == oc_synth::audio_region::PLUGIN_ID {
        let (document, path) = oc_synth::audio_region::load_document(
            params.map(Vec::as_slice).unwrap_or(&[]),
            resource_root,
        )?;
        let buffer = document.render_window(&path, start_sample, total_samples, sample_rate)?;
        if crate::render_cancel::stopped(cancel) {
            return Err(crate::render_cancel::cancelled());
        }
        return Ok(output(buffer, 0, Unknown));
    }
    if plugin_id == oc_synth::sampler::PLUGIN_ID {
        let params = params.map(Vec::as_slice).unwrap_or(&[]);
        let patch = oc_synth::sampler::patch_from_params(params, resource_root)?;
        let mut sampler = match sample_pool {
            Some(pool) => {
                let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
                let sampler = oc_synth::sampler::Sampler::from_patch_in(&patch, &mut pool)?;
                finish_sample_preparation(&mut pool);
                sampler
            }
            None => oc_synth::sampler::Sampler::from_patch(&patch)?,
        };
        let symmetry = sampler.channel_symmetry();
        let buffer = sampler.render_events_track(events, total_samples, sample_rate)?;
        if crate::render_cancel::stopped(cancel) {
            return Err(crate::render_cancel::cancelled());
        }
        return Ok(output(buffer, 0, symmetry));
    }
    if plugin_id == oc_synth::drumkit::PLUGIN_ID {
        let slice = params.map(Vec::as_slice).unwrap_or(&[]);
        let prepare = |context: &oc_audio::ChannelSymmetryContext<'_>| {
            let local = Mutex::default();
            let mut pool = sample_pool
                .unwrap_or(&local)
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let prepared = oc_synth::drumkit::DrumKit::prepare_events(
                slice,
                events,
                sample_rate,
                resource_root,
                context,
                &mut pool,
            );
            finish_sample_preparation(&mut pool);
            prepared
        };
        let (mut kit, symmetry) = match full_program {
            Some(program) => program.with_context(prepare),
            None => prepare(&oc_audio::ChannelSymmetryContext::default()),
        }?;
        let warnings = kit.warnings().to_vec();
        let buffer = kit.render_events_track(events, total_samples, sample_rate)?;
        for warning in warnings {
            crate::render_warnings::push(warning);
        }
        if crate::render_cancel::stopped(cancel) {
            return Err(crate::render_cancel::cancelled());
        }
        return Ok(output(buffer, 0, symmetry));
    }
    if plugin_id == oc_synth::synth::PLUGIN_ID {
        let patch = prepare_synth_patch(
            params.map(Vec::as_slice).unwrap_or(&[]),
            resource_root,
            synth_base,
        )?;
        let symmetry = full_program.map_or(Unknown, |program| {
            program.with_context(|context| patch.channel_symmetry(context))
        });
        let latency = patch.fx_latency_samples(sample_rate) as u32;
        let finish_trim = pending_trim.map(|preset| move || crate::loudness::trim_db(preset));
        let buffer = oc_synth::synth::try_render_track_with_pending_trim(
            events,
            total_samples,
            sample_rate,
            patch,
            tempo,
            clock,
            cancel.map(crate::render_cancel::CancelToken::atomic),
            finish_trim
                .as_ref()
                .map(|finish| finish as &dyn Fn() -> f64),
        )?;
        if crate::render_cancel::stopped(cancel) {
            return Err(crate::render_cancel::cancelled());
        }
        return Ok(output(buffer, latency, symmetry));
    }
    if events
        .iter()
        .any(|event| matches!(event.event, MidiMessage::NativeVoice(_)))
    {
        return Err("native voice events require builtin.open_synth".into());
    }
    Ok(output(
        try_render_track_via_builtin(
            plugin_id,
            params,
            events,
            total_samples,
            sample_rate,
            tempo,
            cancel,
        )?,
        0,
        Unknown,
    ))
}

fn prepare_synth_patch(
    params: &[(String, ParamValue)],
    resource_root: Option<&Path>,
    base: Option<&SynthPatch>,
) -> Result<SynthPatch, String> {
    match base {
        Some(base) => oc_synth::synth::apply_project_patch_params(base.clone(), params),
        None => oc_synth::synth::load_project_patch(params, resource_root),
    }
}

/// Render a track through a builtin plugin (test tone, etc.).
/// Builtins are continuous generators — they produce audio when `process()` is called,
/// gated by MIDI note-on/note-off events.
pub(super) fn render_track_via_builtin(
    plugin_id: &str,
    preset_params: Option<&Vec<(String, oc_dsl::ast::ParamValue)>>,
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    tempo: f64,
    cancel: Option<&crate::render_cancel::CancelToken>,
) -> Result<Vec<f32>, String> {
    try_render_track_via_builtin(
        plugin_id,
        preset_params,
        events,
        total_samples,
        sample_rate,
        tempo,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn try_render_track_via_builtin(
    plugin_id: &str,
    preset_params: Option<&Vec<(String, oc_dsl::ast::ParamValue)>>,
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    tempo: f64,
    cancel: Option<&crate::render_cancel::CancelToken>,
) -> Result<Vec<f32>, String> {
    if crate::render_cancel::stopped(cancel) {
        return Err(crate::render_cancel::cancelled());
    }
    if plugin_id == oc_synth::sampler::PLUGIN_ID {
        return oc_synth::sampler::try_render_track(
            preset_params.map(Vec::as_slice).unwrap_or(&[]),
            events,
            total_samples,
            sample_rate,
            None,
        );
    }
    if plugin_id == oc_synth::drumkit::PLUGIN_ID {
        let (buffer, warnings) = oc_synth::drumkit::try_render_track_with_warnings(
            preset_params.map(Vec::as_slice).unwrap_or(&[]),
            events,
            total_samples,
            sample_rate,
            None,
        )?;
        for warning in warnings {
            crate::render_warnings::push(warning);
        }
        return Ok(buffer);
    }
    if plugin_id == oc_synth::synth::PLUGIN_ID {
        let patch = oc_synth::synth::load_project_patch(
            preset_params.map(Vec::as_slice).unwrap_or(&[]),
            None,
        )?;
        return oc_synth::synth::try_render_track_with_patch_and_clock_cancellable(
            events,
            total_samples,
            sample_rate,
            patch,
            tempo,
            None,
            cancel.map(crate::render_cancel::CancelToken::atomic),
        );
    }
    use oc_host::builtin::create_builtin;

    let mut plugin = match create_builtin(plugin_id) {
        Some(p) => p,
        None => return Err(format!("Unknown built-in instrument plugin '{plugin_id}'")),
    };

    // Apply preset params
    if let Some(params) = preset_params {
        for (name, value) in params {
            let v = match param_value_as_f64(value) {
                Some(value) => value,
                None => continue,
            };
            plugin.set_param(name, v);
        }
    }

    let mut buffer = vec![0.0f32; total_samples * 2];
    let mut active = false;
    let mut event_idx = 0;
    let chunk_size = 256;
    let mut pos = 0usize;

    while pos < total_samples {
        // A block is 256 frames, so a cancelled render stops in a few
        // milliseconds at 48 kHz.
        if crate::render_cancel::stopped(cancel) {
            return Err(crate::render_cancel::cancelled());
        }
        // Process events at this position
        while event_idx < events.len() && (events[event_idx].time_samples as usize) <= pos {
            match &events[event_idx].event {
                MidiMessage::NoteOn { .. } => active = true,
                MidiMessage::NoteOff { .. } => active = false,
                _ => {}
            }
            event_idx += 1;
        }

        // Do not quantize note boundaries to the 256-frame processing block.
        let next_event = events
            .get(event_idx)
            .map(|event| event.time_samples as usize)
            .unwrap_or(total_samples);
        let end = (pos + chunk_size).min(total_samples).min(next_event);
        let stereo_start = pos * 2;
        let stereo_end = end * 2;

        if active {
            plugin.process(&mut buffer[stereo_start..stereo_end], sample_rate);
        }

        pos = end;
    }

    Ok(buffer)
}

/// Render a track through a built-in plugin.
pub fn render_track_via_builtin_pub(
    plugin_id: &str,
    preset_params: Option<&Vec<(String, oc_dsl::ast::ParamValue)>>,
    events: &[&crate::interpret::MidiEvent],
    total_samples: usize,
    sample_rate: u32,
) -> Result<Vec<f32>, String> {
    render_track_via_builtin(
        plugin_id,
        preset_params,
        events,
        total_samples,
        sample_rate,
        120.0,
        None,
    )
}

/// Project-aware entry point. The legacy wrapper uses 120 BPM for compatibility.
pub fn render_track_via_builtin_with_tempo(
    plugin_id: &str,
    preset_params: Option<&Vec<(String, oc_dsl::ast::ParamValue)>>,
    events: &[&crate::interpret::MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    tempo: f64,
) -> Result<Vec<f32>, String> {
    render_track_via_builtin(
        plugin_id,
        preset_params,
        events,
        total_samples,
        sample_rate,
        tempo,
        None,
    )
}

#[test]
fn job_cost_counts_held_voices_and_clips_release_to_the_requested_end() {
    let on = MidiEvent {
        track_index: 0,
        time_samples: 0,
        event: MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 100,
        },
    };
    let off = MidiEvent {
        track_index: 0,
        time_samples: 1000,
        event: MidiMessage::NoteOff {
            channel: 0,
            note: 60,
        },
    };
    let mut job = BuiltinTrackJob {
        synth_base: None,
        index: 0,
        plugin_id: oc_synth::synth::PLUGIN_ID.into(),
        preset_name: String::new(),
        params: vec![("amp.release".into(), ParamValue::Number(0.125))],
        trim_preset: None,
        events: vec![on.clone(), on],
        full_program: None,
        performance: None,
    };
    let (lanes, _) = SynthPatch::oscillator_work_shape(&job.params);
    let cost = |job: &BuiltinTrackJob, frames| job_cost(job, frames, 8000) / lanes as f64;
    assert_eq!(cost(&job, 3000), 6000.0);
    job.events.push(off.clone());
    assert_eq!(cost(&job, 3000), 5000.0);
    assert_eq!(cost(&job, 1600), 3200.0);
    job.events.extend([off.clone(), off]);
    assert_eq!(cost(&job, 3000), 4000.0);
}
