//! Per-source release bounds and native declared-tail preparation.

use super::clock_dependencies::{CaptureDependencies, MAX_OBSERVED_MEDIA};
use super::*;
use crate::render_memory::PcmBudget;

use oc_synth::sampler::{DurationCapture, SampleDuration, SamplePool, sample_duration_for_capture};
use oc_synth::synth::{
    PROJECT_ASSET_KEYS, SynthPatch, apply_project_patch_params, document::LoadedPatchState,
    fx::MAX_SYNTH_FX, load_project_patch_assets, load_project_patch_assets_with_evidence,
    project_patch_assets,
};
use std::sync::Arc;

type AssetPaths = (
    [Option<String>; PROJECT_ASSET_KEYS.len()],
    [Option<String>; MAX_SYNTH_FX],
);

/// Resolved asset layers belong to the render request. Timing and the source
/// jobs use the same snapshot; each lane applies its own parameter overrides.
#[derive(Default)]
pub(super) struct SynthAssets {
    bases: HashMap<AssetPaths, SynthAsset>,
    samples: usize,
}

pub(super) struct SynthAsset {
    pub(super) patch: Arc<SynthPatch>,
    pub(super) state: Option<LoadedPatchState>,
}

impl SynthAssets {
    pub(super) fn cached(&self, params: &[(String, ParamValue)]) -> Option<&SynthAsset> {
        self.bases.get(&asset_paths(params)?)
    }

    pub(super) fn timing_patch(
        &mut self,
        params: &[(String, ParamValue)],
        timing_params: &[(String, ParamValue)],
        resource_root: Option<&Path>,
        prove_state: bool,
    ) -> Result<SynthPatch, String> {
        let key = asset_paths(params);
        if let Some(base) = key.as_ref().and_then(|key| self.bases.get(key)) {
            return apply_project_patch_params(base.patch.as_ref().clone(), timing_params);
        }
        let mut state = None;
        let base = if prove_state && self.bases.len() < MAX_OBSERVED_MEDIA {
            load_project_patch_assets_with_evidence(params, resource_root, &mut state)?
        } else {
            load_project_patch_assets(params, resource_root)?
        };
        if let Some(key) = key {
            let samples = self
                .samples
                .checked_add(base.embedded_asset_samples())
                .ok_or("Synth embedded asset storage length overflow")?;
            charge_synth_tables(&mut PcmBudget::default(), samples)?;
            self.samples = samples;
            self.bases.insert(
                key,
                SynthAsset {
                    patch: Arc::new(base.clone()),
                    state,
                },
            );
        }
        apply_project_patch_params(base, timing_params)
    }

    pub(super) fn admit(&self, memory: &mut PcmBudget) -> Result<(), String> {
        charge_synth_tables(memory, self.samples)
    }
}

fn asset_paths(params: &[(String, ParamValue)]) -> Option<AssetPaths> {
    let assets = project_patch_assets(params);
    let mut fixed = std::array::from_fn(|_| None);
    for (slot, value) in fixed.iter_mut().zip(assets.fixed) {
        if let Some(value) = value {
            let ParamValue::String(path) = value else {
                return None;
            };
            *slot = Some(path.clone());
        }
    }
    let mut fx_ir = std::array::from_fn(|_| None);
    for (slot, value) in fx_ir.iter_mut().zip(assets.fx_ir_files) {
        if let Some(value) = value {
            let ParamValue::String(path) = value else {
                return None;
            };
            *slot = Some(path.clone());
        }
    }
    (fixed.iter().any(Option::is_some) || fx_ir.iter().any(Option::is_some))
        .then_some((fixed, fx_ir))
}

fn charge_synth_tables(memory: &mut PcmBudget, samples: usize) -> Result<(), String> {
    // A table point and its derived mip levels occupy less than three f64s.
    memory.stereo(samples, 3)
}

fn synth_tail(
    assets: &mut SynthAssets,
    project: &Project,
    track: &oc_dsl::ast::Track,
    preset: &PresetDef,
    sample_rate: u32,
    resource_root: Option<&Path>,
    prove_state: bool,
) -> Result<u32, String> {
    let params = crate::preset::builtin_track_params_untrimmed(project, Some(preset), track);
    let patch_assets = project_patch_assets(&params);
    let (native, foreign) = (patch_assets.fixed[0], patch_assets.fixed[1]);
    let has_matrix_layer =
        native.is_some() || foreign.is_some() || SynthPatch::params_target_amp_release(&params);
    let timing_params: Vec<_> = params
        .iter()
        .filter(|(key, _)| {
            matches!(key.as_str(), "amp.release" | "release" | "amp.damping")
                || key.starts_with("fx.")
                || key.starts_with("fxmod.")
                || (has_matrix_layer && key.starts_with("mod."))
        })
        .cloned()
        .collect();
    if timing_params.is_empty() && !patch_assets.any() {
        // The unmodified amplitude release fits inside the standard source margin.
        return Ok(0);
    }
    let patch = assets
        .timing_patch(&params, &timing_params, resource_root, prove_state)
        .map_err(|error| {
            format!(
                "Built-in synth preset '{}' on track '{}': {error}",
                preset.name, track.name
            )
        })?;
    let drain = patch.fx_drain_samples(sample_rate) as u64;
    let release = (patch.max_damped_amp_release_seconds() * f64::from(sample_rate)).ceil() as u64;
    Ok(drain.saturating_add(release).min(u64::from(u32::MAX)) as u32)
}

pub(super) struct SynthHorizonContext<'a> {
    pub(super) assets: &'a mut SynthAssets,
    pub(super) active_lanes: &'a [bool],
    pub(super) kit_pool: Option<&'a Mutex<oc_synth::sampler::SamplePool>>,
    pub(super) evidence: Option<SourceTimingEvidence<'a>>,
}

pub(super) struct SourceTimingEvidence<'a> {
    pub(super) dependencies: &'a mut CaptureDependencies,
    pub(super) targets: &'a [usize],
    pub(super) cancel: Option<&'a crate::render_cancel::CancelToken>,
}

enum KitDuration {
    Observed(SampleDuration),
    OverBudget(Option<f64>),
}

fn observed_kit_duration(
    pool: Option<&Mutex<SamplePool>>,
    path: &Path,
    reverse: bool,
    control: DurationCapture<'_>,
) -> Option<SampleDuration> {
    if let Some(pool) = pool {
        let mut pool = pool.lock().unwrap_or_else(|error| error.into_inner());
        let duration = pool.kit_sample_duration_for_capture(path, reverse, control);
        super::builtin::finish_sample_preparation(&mut pool);
        duration
    } else {
        sample_duration_for_capture(path, control)
    }
}

pub(super) struct InstrumentTailProbes<'a> {
    pub vst3: super::vst3_tail::Vst3TailProbe,
    pub vst2: super::vst2_prepare::Vst2TailProbe,
    pub(super) synth: Option<SynthHorizonContext<'a>>,
}

pub(super) fn instrument_tails_by_lane(
    state_files: &mut VstStateFiles,
    project: &Project,
    authored_presets: &[PresetDef],
    plugin_instances: &mut HashMap<String, ClapInstance>,
    sample_rate: u32,
    resource_root: Option<&Path>,
    mut probes: InstrumentTailProbes<'_>,
) -> Result<Vec<u64>, String> {
    let mut tails = vec![0; project.tracks.len()];
    let mut shared_tails = HashMap::new();
    let mut kit_durations = oc_synth::drumkit::SampleDurations::default();
    let mut observed_durations = oc_synth::drumkit::SampleDurations::default();
    let mut remaining_duration_observations = MAX_OBSERVED_MEDIA;
    let mut presets = HashMap::with_capacity(project.presets.len());
    for preset in &project.presets {
        presets.entry(preset.name.as_str()).or_insert(preset);
    }
    for (index, track) in project.tracks.iter().enumerate() {
        // MIDI-only lanes never create an audio source in the render plan;
        // their preset state therefore cannot contribute an instrument tail.
        if track.instrument.is_midi_only() {
            continue;
        }
        let Some(preset_name) = track.preset.as_deref() else {
            continue;
        };
        let Some(&preset) = presets.get(preset_name) else {
            continue;
        };
        let vst3 = preset.source.as_deref() == Some("vst3") || is_sfizz_sample_preset(preset);
        // Parameter overrides belong to each source lane. A preset name alone
        // cannot identify the state whose reported tail determines its horizon.
        let sampled_builtin = preset.source.as_deref() == Some("builtin")
            && matches!(
                preset.plugin.as_deref(),
                Some(oc_synth::sampler::PLUGIN_ID | oc_synth::drumkit::PLUGIN_ID)
            );
        let synth_builtin = preset.source.as_deref() == Some("builtin")
            && preset.plugin.as_deref() == Some(oc_synth::synth::PLUGIN_ID);
        let per_lane =
            vst3 || preset.source.as_deref() == Some("vst2") || sampled_builtin || synth_builtin;
        if !per_lane && let Some(&tail) = shared_tails.get(preset_name) {
            tails[index] = tail;
            continue;
        }
        let reported = match preset.source.as_deref() {
            Some("clap") => {
                if let Some(instance) = plugin_instances.get_mut(preset_name) {
                    instance.tail_samples()
                } else {
                    0
                }
            }
            Some("vst3") | Some("sample")
                if preset.source.as_deref() == Some("vst3") || is_sfizz_sample_preset(preset) =>
            {
                super::vst3_tail::instrument_tail(
                    state_files,
                    authored_presets,
                    preset,
                    track,
                    sample_rate,
                    resource_root,
                    probes.vst3,
                )?
            }
            Some("vst2") => super::vst2_prepare::instrument_tail(
                state_files,
                authored_presets,
                preset,
                track,
                sample_rate,
                resource_root,
                probes.vst2,
            )?,
            Some("au") => {
                #[cfg(target_os = "macos")]
                {
                    // The probe owns its unit only for the tail query; dropping
                    // it here is the sole teardown of this instance.
                    (|| {
                        let plugin = preset.plugin.as_deref()?;
                        let mut instance = AuInstance::load(plugin, sample_rate, 512).ok()?;
                        let context =
                            PluginStateContext::new(PluginFormat::Au, Some(plugin), &preset.name);
                        let _ = apply_au_preset_state_at(
                            &mut instance,
                            &preset.params,
                            &context,
                            resource_root,
                        );
                        if let Err(error) = apply_au_preset_params(&mut instance, &preset.params) {
                            crate::render_warnings::push(format!(
                                "AU preset '{}' parameter setup failed: {error}",
                                preset.name
                            ));
                        }
                        Some(instance.tail_samples())
                    })()
                    .unwrap_or(0)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    0
                }
            }
            Some("builtin") if synth_builtin => match probes.synth.as_mut() {
                Some(context) if context.active_lanes[index] => synth_tail(
                    context.assets,
                    project,
                    track,
                    preset,
                    sample_rate,
                    resource_root,
                    context.evidence.is_some(),
                )?,
                _ => 0,
            },
            Some("builtin") if sampled_builtin => {
                let params =
                    crate::preset::builtin_track_params_untrimmed(project, Some(preset), track);
                let seconds = if preset.plugin.as_deref() == Some(oc_synth::drumkit::PLUGIN_ID) {
                    let pool = probes.synth.as_ref().and_then(|ctx| ctx.kit_pool);
                    if let Some(evidence) =
                        probes.synth.as_mut().and_then(|ctx| ctx.evidence.as_mut())
                    {
                        let target = evidence.targets[index];
                        let cancel = evidence.cancel;
                        let stopped = || crate::render_cancel::stopped(cancel);
                        observed_durations.tail_seconds_observed(
                            &params,
                            resource_root,
                            |path, reverse| {
                                let record_file = if let Some(remaining) =
                                    remaining_duration_observations.checked_sub(1)
                                {
                                    remaining_duration_observations = remaining;
                                    true
                                } else {
                                    false
                                };
                                let duration = observed_kit_duration(
                                    pool,
                                    path,
                                    reverse,
                                    DurationCapture {
                                        record_file,
                                        stopped: &stopped,
                                    },
                                );
                                if record_file {
                                    duration.map(KitDuration::Observed)
                                } else {
                                    Some(KitDuration::OverBudget(
                                        duration.map(|duration| duration.seconds),
                                    ))
                                }
                            },
                            |duration| match duration {
                                Some(KitDuration::Observed(duration)) => {
                                    evidence
                                        .dependencies
                                        .observe_kit_timing(target, duration.file.as_ref());
                                    Some(duration.seconds)
                                }
                                Some(KitDuration::OverBudget(seconds)) => {
                                    evidence.dependencies.timing_budget_exceeded(target);
                                    *seconds
                                }
                                None => {
                                    evidence.dependencies.observe_kit_timing(target, None);
                                    None
                                }
                            },
                        )
                    } else if let Some(pool) = pool {
                        let mut pool = pool.lock().unwrap_or_else(|error| error.into_inner());
                        kit_durations.tail_seconds_with(&params, resource_root, |path, reverse| {
                            let duration = pool.kit_sample_duration(path, reverse);
                            super::builtin::finish_sample_preparation(&mut pool);
                            duration
                        })
                    } else {
                        kit_durations.tail_seconds(&params, resource_root)
                    }
                } else {
                    oc_synth::sampler::params_tail_seconds(&params, resource_root)
                };
                seconds
                    .map(|seconds| {
                        (seconds * f64::from(sample_rate))
                            .ceil()
                            .min(f64::from(u32::MAX)) as u32
                    })
                    .unwrap_or(0)
            }
            _ => 0,
        };
        if probes
            .synth
            .as_ref()
            .and_then(|ctx| ctx.evidence.as_ref())
            .is_some_and(|evidence| crate::render_cancel::stopped(evidence.cancel))
        {
            return Err(crate::render_cancel::cancelled());
        }
        let tail = bounded_tail_samples(reported, sample_rate);
        tails[index] = tail;
        if !per_lane {
            shared_tails.insert(preset_name, tail);
        }
    }
    Ok(tails)
}

pub struct SourceHorizon<'a> {
    pub ends: &'a [u64],
    pub tails: &'a [u64],
    pub audio_end: u64,
    pub fallback_tail: u64,
    pub minimum_end: u64,
}

impl SourceHorizon<'_> {
    pub(super) fn program_end(&self) -> u64 {
        self.ends
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .max(self.audio_end)
            .max(self.minimum_end)
    }
}

/// A release belongs to its own source's last command, independently of later
/// notes or audio on another lane. Mixing adds graph tails to this horizon.
pub fn render_horizon(request: SourceHorizon<'_>) -> Result<u64, String> {
    if request.ends.len() != request.tails.len() {
        return Err("instrument horizon lane count mismatch".into());
    }
    let last_event = request.ends.iter().copied().max().unwrap_or(0);
    let mut end = last_event
        .max(request.audio_end)
        .checked_add(request.fallback_tail)
        .ok_or_else(|| "instrument tail render length overflow".to_owned())?;
    for (&source_end, &tail) in request.ends.iter().zip(request.tails) {
        end = end.max(
            source_end
                .checked_add(tail)
                .ok_or_else(|| "instrument tail render length overflow".to_owned())?,
        );
    }
    Ok(end.max(request.minimum_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_synth_horizon_reuses_asset_state_and_measures_each_lane_override() {
        use oc_synth::synth::document::PatchDocument;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("rack.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&PatchDocument {
                version: PatchDocument::PORTABLE_VERSION,
                name: "tail".into(),
                author: "OpenCompose test".into(),
                category: "Test".into(),
                use_policy: "Synthetic test fixture".into(),
                patch: SynthPatch::default(),
            })
            .unwrap(),
        )
        .unwrap();
        let project = oc_dsl::parse(r#"@project
@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {open_synth_state_file: "rack.json", amp.release: 0.005s, amp.damping: 0, fx.1.type: "delay", fx.1.time: 1.2, fx.1.feedback: 0, fx.1.mix: 1}
@track wet | preset: p, instrument: synth/virtual_analog
@track dry | preset: p, instrument: synth/virtual_analog
  engine_params: {fx.1.enabled: 0}
"#).unwrap();
        let mut assets = SynthAssets::default();
        let wet = synth_tail(
            &mut assets,
            &project,
            &project.tracks[0],
            &project.presets[0],
            48_000,
            Some(root.path()),
            false,
        )
        .unwrap();
        assert_eq!(wet, 57_600 + 240);
        std::fs::remove_file(path).unwrap();
        let dry = synth_tail(
            &mut assets,
            &project,
            &project.tracks[1],
            &project.presets[0],
            48_000,
            Some(root.path()),
            false,
        )
        .unwrap();
        assert_eq!(dry, 240);
        assert_eq!(assets.bases.len(), 1);
    }

    #[test]
    fn synth_horizon_keeps_reverb_size_route_in_timing_params() {
        let project = oc_dsl::parse(r#"@project
@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {fx.1.type: "reverb", fx.1.size: 0.25, fx.1.mix: 1}
@track short | preset: p, instrument: synth/virtual_analog
@track routed | preset: p, instrument: synth/virtual_analog
  engine_params: {fxmod.1.source: 3, fxmod.1.fx_index: 0, fxmod.1.parameter: 27, fxmod.1.amount: 0.5}
@track maximum | preset: p, instrument: synth/virtual_analog
  engine_params: {fx.1.size: 1}
"#).unwrap();
        let mut assets = SynthAssets::default();
        let mut tail = |index| {
            synth_tail(
                &mut assets,
                &project,
                &project.tracks[index],
                &project.presets[0],
                48_000,
                None,
                false,
            )
            .unwrap()
        };
        let short = tail(0);
        let routed = tail(1);
        assert!(routed > short);
        assert_eq!(routed, tail(2));
    }

    #[test]
    fn horizon_midi_only_sources_never_prepare_native_state() {
        for format in ["vst2", "vst3", "au"] {
            let project = oc_dsl::parse(&format!(
                "@project\n@preset missing\n  source: {format}\n  plugin: \"unavailable.plugin\"\n  params: {{state_file: \"unavailable-state.bin\"}}\n@track commands | preset: missing, instrument: midi/out\n"
            )).unwrap();
            let tails = instrument_tails_by_lane(
                &mut Default::default(),
                &project,
                &project.presets,
                &mut HashMap::new(),
                48_000,
                None,
                InstrumentTailProbes {
                    synth: None,
                    vst3: |_| panic!("a MIDI-only lane must not prepare a native tail"),
                    vst2: |_| panic!("a MIDI-only lane must not prepare a native tail"),
                },
            )
            .unwrap();
            assert_eq!(tails, [0]);
        }
    }

    #[test]
    fn horizon_keeps_unscored_native_and_additional_output_sources() {
        let mut project = oc_dsl::parse(
            "@project\n@preset source\n  source: vst3\n  plugin: \"test.fake.two_bus\"\n  params: {Gain: 0.1}\n@track empty | preset: source, instrument: synth/lead\n@track output | preset: source, instrument: synth/lead\n",
        ).unwrap();
        project.tracks[1].output_pair = Some(1);
        project.tracks[1].engine_params = Some(vec![("Gain".into(), ParamValue::Number(0.2))]);
        let tails = instrument_tails_by_lane(
            &mut Default::default(),
            &project,
            &project.presets,
            &mut HashMap::new(),
            48_000,
            None,
            InstrumentTailProbes {
                synth: None,
                vst3: |plan| {
                    Ok(
                        (plan.parameters.last().unwrap().native_value.unwrap() * 1000.0).round()
                            as u32,
                    )
                },
                vst2: |_| panic!("fixture uses VST3 only"),
            },
        )
        .unwrap();
        // An empty score is not proof of silence: a source may self-generate,
        // expose another owner's output, or receive later control input.
        assert_eq!(tails, [100, 200]);
    }

    #[test]
    fn horizon_unscored_native_failure_is_not_hidden_as_zero_tail() {
        let project = oc_dsl::parse(
            "@project\n@preset missing\n  source: vst2\n  plugin: \"unavailable.plugin\"\n@track empty | preset: missing, instrument: synth/lead\n",
        ).unwrap();
        assert!(
            instrument_tails_by_lane(
                &mut Default::default(),
                &project,
                &project.presets,
                &mut HashMap::new(),
                48_000,
                None,
                InstrumentTailProbes {
                    synth: None,
                    vst3: |_| panic!("fixture uses VST2 only"),
                    vst2: |_| panic!("unresolved plugin must fail before probe dispatch"),
                },
            )
            .is_err()
        );
    }

    #[test]
    fn horizon_preserves_release_arrangement_and_minimum_boundaries() {
        let horizon = |minimum_end| {
            render_horizon(SourceHorizon {
                ends: &[10, 30],
                tails: &[40, 0],
                audio_end: 35,
                fallback_tail: 2,
                minimum_end,
            })
            .unwrap()
        };
        assert_eq!(horizon(0), 50);
        assert_eq!(horizon(70), 70);
    }

    #[test]
    fn horizon_refuses_mismatched_lanes_and_overflow() {
        assert!(
            render_horizon(SourceHorizon {
                ends: &[1],
                tails: &[],
                audio_end: 0,
                fallback_tail: 2,
                minimum_end: 0,
            })
            .is_err()
        );
        for (end, tail, fallback) in [(u64::MAX, 1, 0), (u64::MAX, 0, 2)] {
            assert!(
                render_horizon(SourceHorizon {
                    ends: &[end],
                    tails: &[tail],
                    audio_end: 0,
                    fallback_tail: fallback,
                    minimum_end: 0,
                })
                .is_err()
            );
        }
    }
}
