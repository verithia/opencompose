//! Qualified partial timelines, separate from the complete render cache.
use super::*;
use oc_dsl::ast::ProjectWire;
use std::fmt::Write;

const AUDIO_BUDGET: usize = 128 * 1024 * 1024;
const PROJECT_TEXT_BUDGET: usize = 1024 * 1024;
const MASTER_TEXT_BUDGET: usize = 4 * PROJECT_TEXT_BUDGET;
pub(super) const PREFIX_MASTER_BUDGET: usize = AUDIO_BUDGET - MASTER_TEXT_BUDGET;

/// A cache owns at most one partial timeline. Both forms share every
/// invalidation point, including capture changes and failed renders.
pub(in crate::render_cache) enum BoundedRange {
    Rendered(Box<BoundedPrefix>),
    Sampler(Box<sampler::SamplerPrefix>),
}

pub(in crate::render_cache) struct BoundedPrefix {
    project: Project,
    audio: PrefixAudio,
    rate: u32,
    start: u64,
    audition_start: Option<u64>,
    end: u64,
    terminal: bool,
    soundfont: PathBuf,
    soundfont_stamp: Option<(u64, std::time::SystemTime)>,
    resource_root: Option<PathBuf>,
    pre_roll: f64,
    minimum_duration: f64,
}

/// Only a full prefix owns the source history needed for a different mix.
/// An exact master can answer only its original selection. For an authored
/// row projection the whole lowered project is the selection.
enum PrefixAudio {
    Full(Box<RenderCache>),
    Master {
        tracks: Option<Vec<usize>>,
        master: Vec<f32>,
        stamps: NativeStateStamps,
        dependencies: Option<Box<master::SamplerFiles>>,
    },
}

impl PrefixAudio {
    fn current(&self, owner: &RenderCache, project: &Project, soundfont: &Path) -> bool {
        match self {
            Self::Full(source) => !source.is_dirty(),
            Self::Master {
                stamps,
                dependencies: None,
                ..
            } => native_states_current(stamps),
            Self::Master {
                stamps,
                dependencies: Some(saved),
                ..
            } => {
                let Ok(timeline) = render_timeline(project) else {
                    return false;
                };
                let Ok(plan) = crate::source_lanes::plan(&timeline) else {
                    return false;
                };
                matches!(
                    owner.native_resources(&timeline, plan.tracks(), &project.presets, soundfont, true),
                    Ok((fresh, Some(files))) if fresh == *stamps && files == **saved
                )
            }
        }
    }
}

/// Limit metadata before taking its typed, exact-equality snapshot. Debug text
/// only limits admission size; it never identifies a project or a cache hit.
pub(in crate::render_cache) struct MetadataBudget(pub(in crate::render_cache) usize);
impl std::fmt::Write for MetadataBudget {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0 = self.0.checked_sub(text.len()).ok_or(std::fmt::Error)?;
        Ok(())
    }
}

/// Position equality allows a canonical round trip in *default* meter.
/// The wire shape also retains the actual expressions and subdivisions,
/// which can resolve differently under another meter or lane PPQ. Keep the
/// typed check for fields omitted from the wire representation. Admitted
/// projects compare their resolved rules independently of the header spelling.
pub(in crate::render_cache) fn same_project(saved: &Project, requested: &Project) -> bool {
    let Project {
        name,
        ocp_version: _,
        properties,
        presets,
        tracks,
        patterns,
        buses,
        master,
        sections,
        markers,
        groups,
    } = saved;
    if !oc_dsl::version::same_rules(
        saved.ocp_version.as_deref(),
        requested.ocp_version.as_deref(),
    ) || name != &requested.name
        || properties != &requested.properties
        || presets != &requested.presets
        || tracks != &requested.tracks
        || patterns != &requested.patterns
        || buses != &requested.buses
        || master != &requested.master
        || sections != &requested.sections
        || markers != &requested.markers
        || groups != &requested.groups
    {
        return false;
    }

    fn witness(project: &Project) -> serde_json::Result<Vec<u8>> {
        let mut wire = ProjectWire::from(project);
        wire.ocp_version = None;
        serde_json::to_vec(&wire)
    }
    witness(saved).is_ok_and(|wire| witness(requested).is_ok_and(|other| wire == other))
}

fn eligible(project: &Project, selected: Option<&[usize]>) -> bool {
    let Ok(expanded) = render_timeline(project) else {
        return false;
    };
    let project = expanded.as_ref();
    // A selected master cannot answer any other selection. On an isolated
    // mixer, excluded SF and kit lanes contribute neither audio nor control
    // signals. Never reuse their resource identity to qualify a full mix.
    let isolated = selected.filter(|_| {
        spill::eligible(project)
            && project
                .presets
                .iter()
                .flat_map(|p| &p.effects)
                .all(|effect| effect.sidechain_source.is_none())
    });
    let known = |preset: &PresetDef| {
        preset.source.as_deref() == Some("builtin")
            && matches!(
                preset.plugin.as_deref(),
                Some(oc_synth::synth::PLUGIN_ID | "builtin.test_tone")
            )
            && preset.file.is_none()
            && preset.patch.is_none()
            && !preset
                .params
                .iter()
                .any(|(_, value)| matches!(value, ParamValue::String(_)))
    };
    // Only the resolved lanes below can establish which preset is omitted.
    // Other source kinds and hosted effects remain ineligible everywhere.
    let allowed_owner = |preset: &PresetDef| {
        known(preset)
            || (isolated.is_some()
                && matches!(
                    (preset.source.as_deref(), preset.plugin.as_deref()),
                    (Some("soundfont"), None)
                        | (Some("builtin"), Some(oc_synth::drumkit::PLUGIN_ID))
                ))
    };
    if !project.presets.iter().all(allowed_owner)
        || !project.audio_clips().is_empty()
        || project.tracks.iter().any(|track| {
            !track.input_routes.is_empty()
                || track
                    .engine_params
                    .iter()
                    .flatten()
                    .any(|(_, value)| matches!(value, ParamValue::String(_)))
        })
        || oc_dsl::media::inserts(project).any(|effect| {
            effect.effect_type.device_id().is_none()
                || effect
                    .params
                    .iter()
                    .any(|(_, value)| matches!(value, ParamValue::String(_)))
        })
    {
        return false;
    }
    let Ok(lanes) = crate::source_lanes::plan(project) else {
        return false;
    };
    let presets: HashMap<_, _> = project
        .presets
        .iter()
        .map(|preset| (preset.name.as_str(), preset))
        .collect();
    if presets.len() != project.presets.len() {
        return false;
    }
    lanes
        .targets
        .iter()
        .zip(&lanes.tracks().tracks)
        .all(|(target, track)| {
            let Some(preset) = track
                .preset
                .as_deref()
                .and_then(|name| presets.get(name).copied())
            else {
                return false;
            };
            if isolated.is_some_and(|indices| indices.binary_search(target).is_err()) {
                return true;
            }
            if !known(preset) {
                return false;
            }
            let params =
                crate::preset::builtin_track_params_untrimmed(lanes.tracks(), Some(preset), track);
            oc_synth::native_performance::program_binding(&params).is_ok_and(|binding| {
                binding.program.is_none()
                    && binding.bank_msb.is_none()
                    && binding.bank_lsb.is_none()
            })
        })
}

/// Plugin-free mixed projects (including audio clips, SoundFonts, drum kits,
/// audio regions, and built-in sidechain/delay/tail effects) can safely retain
/// their exact stereo master prefix/slice because `PrefixAudio::Master` only
/// serves the identical selection and revalidates every media stamp on disk.
/// Mixed sampler projects need the complete native witness instead.
fn eligible_master(project: &Project) -> bool {
    let Ok(expanded) = render_timeline(project) else {
        return false;
    };
    crate::render_cache::master::native_master(&expanded, false)
}

fn audio_bytes(source: &RenderCache) -> Option<usize> {
    source
        .track_buffers
        .iter()
        .flatten()
        .chain(source.master_buffer.iter())
        .chain(source.aux_buffers.values())
        .chain(source.pattern_buffers.values())
        .chain(
            source
                .post_fx_snapshots
                .iter()
                .flatten()
                .map(|snapshot| &snapshot.samples),
        )
        .try_fold(0usize, |sum, buffer| {
            sum.checked_add(buffer.capacity().checked_mul(std::mem::size_of::<f32>())?)
        })
}

impl RenderCache {
    /// The UI can retain one alternate projection alongside a master. Do not
    /// keep another whole-song allocation beyond the window PCM budget.
    pub fn fits_selection_cache(&self) -> bool {
        self.stem_capture.is_none()
            && audio_bytes(self).is_some_and(|bytes| {
                if self.bounded_range.is_some() {
                    // The nested range already owns its own allowance.
                    bytes == 0
                } else {
                    bytes <= AUDIO_BUDGET
                }
            })
    }

    /// A bounded result can survive an application cache handoff while the
    /// complete project remains dirty. It cannot answer a full-render request.
    pub fn has_bounded_range(&self) -> bool {
        match self.bounded_range.as_ref() {
            Some(BoundedRange::Rendered(entry)) => match &entry.audio {
                PrefixAudio::Full(source) => !source.is_dirty(),
                PrefixAudio::Master { stamps, .. } => native_states_current(stamps),
            },
            Some(BoundedRange::Sampler(_)) => true,
            None => false,
        }
    }

    pub(in crate::render_cache) fn remember_bounded_prefix(
        &mut self,
        project: &Project,
        soundfont: &Path,
        range: std::ops::Range<u64>,
        terminal: bool,
        selected: Option<Vec<usize>>,
        mut source: RenderCache,
    ) {
        let std::ops::Range { start, end } = range;
        if source.stem_capture.is_some() || source.master_buffer.is_none() || end < start {
            return;
        }
        let rate = source.sample_rate;
        // A lowered row selection can have many source tracks even when
        // the requested output is short. Charge its description once and
        // keep only the stereo result if the sources would exceed the cap.
        let (snapshot, dependencies, description) =
            if let Some(saved) = source.master_identity.take() {
                let bytes = saved.description_bytes + saved.sampler.metadata_bytes();
                (saved.project, Some(Box::new(saved.sampler)), bytes)
            } else {
                let mut remaining = MetadataBudget(MASTER_TEXT_BUDGET);
                if write!(&mut remaining, "{project:?}").is_err() {
                    return;
                }
                (project.clone(), None, MASTER_TEXT_BUDGET - remaining.0)
            };
        let audition_start = source.audition_plan.as_ref().map(|plan| plan.start);
        let full_eligible = audition_start.is_none()
            && start == 0
            && description <= PROJECT_TEXT_BUDGET
            && eligible(project, selected.as_deref());
        if dependencies.is_none() && !full_eligible && !eligible_master(project) {
            return;
        }
        let audio = if full_eligible
            && selected.is_none()
            && !source.is_dirty()
            && audio_bytes(&source).is_some_and(|bytes| bytes <= AUDIO_BUDGET - description)
        {
            source.bounded_range = None;
            PrefixAudio::Full(Box::new(source))
        } else {
            let master = source.master_buffer.take().expect("checked master");
            // Large descriptions and sampler dependencies share the same
            // retention limit with the PCM.
            let budget = PREFIX_MASTER_BUDGET.min(AUDIO_BUDGET.saturating_sub(description));
            if master.is_empty()
                || !native_states_current(&source.native_state_stamps)
                || master.capacity() > budget / size_of::<f32>()
            {
                return;
            }
            PrefixAudio::Master {
                tracks: selected,
                master,
                stamps: source.native_state_stamps,
                dependencies,
            }
        };
        self.bounded_range = Some(BoundedRange::Rendered(Box::new(BoundedPrefix {
            project: snapshot,
            audition_start,
            audio,
            rate,
            start,
            end,
            terminal,
            soundfont: soundfont.to_path_buf(),
            soundfont_stamp: native_state_stamp(soundfont).ok(),
            resource_root: self.resource_root.clone(),
            pre_roll: self.pre_roll_seconds,
            minimum_duration: self.minimum_duration_seconds,
        })));
    }

    pub(in crate::render_cache) fn try_bounded_range(
        &mut self,
        project: &Project,
        soundfont: &Path,
        rate: u32,
        instances: &HashMap<String, ClapInstance>,
        pass: RangeRenderPass<'_>,
    ) -> Result<Option<RangeRenderOutput>, String> {
        // Sampler continuations need the full-window guards before advancing.
        let mut entry = match self.bounded_range.take() {
            Some(BoundedRange::Rendered(entry)) => entry,
            other => {
                self.bounded_range = other;
                return Ok(None);
            }
        };
        if crate::render_cancel::stopped(self.cancel.as_ref()) {
            return Err(crate::render_cancel::cancelled());
        }
        for instance in instances.values() {
            crate::processing_failure::effect(instance, self.cancel.as_ref())
                .map_err(|error| error.to_string())?;
        }
        let mut selected = pass.request.tracks.clone();
        if let Some(selected) = &mut selected {
            selected.sort_unstable();
            selected.dedup();
            expand_shared_output_groups(project, selected);
        }
        if selected
            .as_ref()
            .is_some_and(|tracks| tracks.len() == project.tracks.len())
        {
            selected = None;
        }
        if entry.audition_start.is_some() && !pass.audition
            || entry.rate != rate
            || matches!(&entry.audio, PrefixAudio::Master { tracks, .. }
                if tracks != &selected)
            || entry.soundfont != soundfont
            || entry.soundfont_stamp != native_state_stamp(soundfont).ok()
            || entry.resource_root != self.resource_root
            || entry.pre_roll != self.pre_roll_seconds
            || entry.minimum_duration != self.minimum_duration_seconds
            || pass.request.start_sample < entry.start
            || pass.request.end_sample > entry.end
            // A complete request must still publish a master with its tails.
            || (entry.terminal && selected.is_none() && pass.request.start_sample == 0 && pass.request.end_sample == entry.end)
            || pass.request.stems
            || self.stem_capture.is_some()
            || !same_project(&entry.project, project)
            || !entry.audio.current(self, project, soundfont)
        {
            return Ok(None);
        }
        let output = match (&mut entry.audio, selected.as_ref()) {
            (PrefixAudio::Full(source), Some(tracks)) => {
                let timeline = render_timeline(project)?;
                source.cancel = self.cancel.clone();
                source.progress = self.progress.take();
                let result = source.render_subset_window(&timeline, rate, tracks, pass);
                self.progress = source.progress.take();
                result?
            }
            (audio, _) => {
                let master = match audio {
                    PrefixAudio::Full(source) => {
                        source.master_buffer.as_deref().expect("admitted master")
                    }
                    PrefixAudio::Master { master, .. } => master,
                };
                RangeRenderOutput {
                    audio: slice_stereo_range(
                        master,
                        pass.request.start_sample.saturating_sub(entry.start),
                        pass.frames,
                    ),
                    stems: Vec::new(),
                    sample_rate: rate,
                    frames: pass.frames,
                    audition_start: entry.audition_start,
                    window: selected.as_ref().map(|_| RangeWindowPath::Snapshot),
                    tracks: selected.unwrap_or_else(|| (0..project.tracks.len()).collect()),
                    cache_hit: true,
                }
            }
        };
        if crate::render_cancel::stopped(self.cancel.as_ref()) {
            return Err(crate::render_cancel::cancelled());
        }
        self.bounded_range = Some(BoundedRange::Rendered(entry));
        Ok(Some(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn project() -> Project {
        oc_dsl::parse(
            r#"@ocp "0.1.0"
@project "Bounded cache"
  tempo: 120
@preset a
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.05}
@preset b
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 330, amplitude: 0.05}
@track a | preset: a, instrument: synth/keys
  @phrase early [1:1 - 2:1]
    C4 w mf
  @phrase late [4:1 - 5:1]
    C4 q mf
@track b | preset: b, instrument: synth/keys
  @phrase early [1:1 - 2:1]
    E4 w mf
  @phrase late [4:1 - 5:1]
    E4 q mf
"#,
        )
        .unwrap()
    }
    fn request(tracks: Option<Vec<usize>>) -> RangeRenderRequest {
        RangeRenderRequest {
            start_sample: 1000,
            end_sample: 3000,
            tracks,
            stems: false,
        }
    }
    fn range(
        cache: &mut RenderCache,
        project: &Project,
        request: RangeRenderRequest,
    ) -> RangeRenderOutput {
        cache
            .render_range(
                project,
                Path::new("unused.sf2"),
                8000,
                &mut HashMap::new(),
                request,
            )
            .unwrap()
    }

    #[test]
    fn bounded_cache_reuses_resolved_rules_and_refuses_unsupported_headers() {
        let mut project = project();
        let assumed = oc_dsl::version::resolve(None).unwrap().number();
        project.ocp_version = Some(assumed.into());
        let mut cache = RenderCache::new();
        let first = range(&mut cache, &project, request(None));
        assert!(!first.cache_hit);
        assert!(cache.has_bounded_range());
        let before = cache.render_counters();
        for header in [Some(assumed), None] {
            project.ocp_version = header.map(str::to_owned);
            let next = range(&mut cache, &project, request(None));
            assert!(next.cache_hit, "version declaration {header:?}");
            assert_eq!(next.audio, first.audio);
        }
        assert_eq!(
            cache.render_counters().source_renders,
            before.source_renders
        );

        project.ocp_version = Some("999.0.0".into());
        let error = cache
            .render_range(
                &project,
                Path::new("unused.sf2"),
                8000,
                &mut HashMap::new(),
                request(None),
            )
            .unwrap_err();
        assert!(error.contains("@ocp"), "{error}");
        assert!(!cache.retains_range_audio());
    }

    #[test]
    fn bounded_repeat_and_subset_reuse_sources_without_a_full_timeline() {
        let project = project();
        let mut cache = RenderCache::new();
        let first = range(&mut cache, &project, request(None));
        assert!(!first.cache_hit);
        assert!(cache.has_bounded_range());
        let count = cache.render_counters().source_renders;
        let repeat = range(&mut cache, &project, request(None));
        assert!(repeat.cache_hit);
        assert_eq!(repeat.audio, first.audio);
        assert_eq!(cache.render_counters().source_renders, count);
        assert!(cache.is_dirty());
        assert!(cache.master_buffer().is_none());
        let subset = range(&mut cache, &project, request(Some(vec![1])));
        assert!(subset.cache_hit);
        assert_eq!(cache.render_counters().source_renders, count);
        let mut muted = project.clone();
        muted.tracks[0].mix.mute = true;
        let mut reference = RenderCache::new();
        reference.set_pattern_previews(false);
        let full = reference
            .render_full(&muted, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        assert_eq!(subset.audio, slice_stereo_range(&full, 1000, 2000));
        assert_eq!(
            range(&mut cache, &project, request(None)).audio,
            first.audio,
            "a subset remix cannot replace the qualified full-mix prefix"
        );
    }

    #[test]
    fn cold_subset_keeps_its_master_for_the_same_selection_only() {
        let project = project();
        let mut cache = RenderCache::new();
        let first = range(&mut cache, &project, request(Some(vec![0])));
        assert!(!first.cache_hit);
        assert!(first.audio.iter().any(|sample| *sample != 0.0));
        assert!(cache.has_bounded_range());
        assert!(cache.master_buffer().is_none());
        let repeat = range(&mut cache, &project, request(Some(vec![0])));
        assert!(repeat.cache_hit);
        assert_eq!(repeat.audio, first.audio);
        let both = range(&mut cache, &project, request(None));
        assert!(!both.cache_hit);
        assert_ne!(both.audio, first.audio);
    }

    #[test]
    fn isolated_native_selection_can_repeat_beside_a_soundfont() {
        let mut song = project();
        let external = &mut song.presets[1];
        external.source = Some("soundfont".into());
        external.plugin = None;
        external.params.clear();
        assert!(!eligible(&song, None));
        assert!(!eligible(&song, Some(&[1])));
        let mut cache = RenderCache::new();
        let sf = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal-test.sf2");
        cache.set_pattern_previews(false);
        cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(1024 * 1024);
        let full = cache
            .render_full(&song, &sf, 8000, &mut HashMap::new())
            .unwrap();
        assert!(!cache.spilled_silence.is_empty());
        // Match a source spill, which retains the completed master but
        // deliberately has no clean per-track buffers for a remix.
        cache.mix_pcm_budget = crate::render_memory::PcmBudget::default();
        cache.retain_spilled_master(full.clone(), RenderTarget::Cache);
        assert!(cache.master_only());
        let subset = |cache: &mut RenderCache, project: &Project, slice| {
            cache
                .render_range(project, &sf, 8000, &mut HashMap::new(), slice)
                .unwrap()
        };
        let first = subset(&mut cache, &song, request(Some(vec![0])));
        assert!(!first.cache_hit);
        assert!(first.audio.iter().any(|sample| *sample != 0.0));
        let mut inner = request(Some(vec![0, 0]));
        inner.start_sample += 100;
        let count = cache.render_counters().source_renders;
        let second = subset(&mut cache, &song, inner);
        assert!(second.cache_hit);
        assert_eq!(second.window, Some(RangeWindowPath::Snapshot));
        assert_eq!(second.audio, first.audio[200..]);
        assert_eq!(cache.render_counters().source_renders, count);
        assert_eq!(cache.master_buffer(), Some(full.as_slice()));
        cache.set_resource_root(Some(sf.parent().unwrap().to_owned()));
        assert!(!subset(&mut cache, &song, request(Some(vec![0]))).cache_hit);
        song.tracks[0].mix.mute = true;
        let muted = subset(&mut cache, &song, request(Some(vec![0])));
        assert!(!muted.cache_hit);
        assert!(muted.audio.iter().all(|sample| *sample == 0.0));
        song.presets[0].effects.push(oc_dsl::ast::Effect {
            label: None,
            effect_type: oc_dsl::ast::EffectType::Compression,
            params: Vec::new(),
            bypass: false,
            sidechain_source: Some(song.tracks[1].name.clone()),
        });
        assert!(
            !eligible(&song, Some(&[0])),
            "external detector is a dependency"
        );
    }

    #[test]
    fn scratch_vst2_repeats_render_a_fresh_shared_group() {
        use crate::render_cache::vst2_group::{Vst2GroupOutput, Vst2GroupRequest};
        use std::sync::atomic::{AtomicUsize, Ordering};

        static RENDERS: AtomicUsize = AtomicUsize::new(0);
        fn source(request: Vst2GroupRequest<'_>) -> Result<Vst2GroupOutput, String> {
            assert_eq!(request.tracks, &[0, 1]);
            assert_eq!(request.plugin.state.as_deref(), Some(b"voice".as_slice()));
            assert_eq!(request.total_frames, 88_000);
            let level = (RENDERS.fetch_add(1, Ordering::Relaxed) + 1) as f32 * 0.01;
            Ok(Vst2GroupOutput {
                buffers: vec![[level, level * 0.5].repeat(request.total_frames); 2],
                aux: Default::default(),
                latency: 0,
            })
        }

        let project = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset shared
  source: vst2
  plugin: "test.fixture.vst2.tone"
  params: {vst2_state_file: "voice.bin"}
@track a | preset: shared, instrument: synth/lead
  engine_params: {plugin_output_pair: 1}
  @phrase a [1:1 - 2:1]
    C4 q
  @phrase late [8:1 - 9:1]
    D4 q
@track b | preset: shared, instrument: synth/lead
  engine_params: {plugin_output_pair: 1}
  @phrase b [1:1 - 2:1]
    E4 q
"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("voice.bin"), b"voice").unwrap();
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(dir.path().to_owned()));
        cache.set_vst2_tail_probe(|_| panic!("a bounded window must skip the tail probe"));
        cache.set_vst2_group_renderer(source);
        let render = |cache: &mut RenderCache| {
            cache.render_range(
                &project,
                Path::new("unused.sf2"),
                8_000,
                &mut HashMap::new(),
                RangeRenderRequest {
                    start_sample: 0,
                    end_sample: 80_000,
                    tracks: None,
                    stems: false,
                },
            )
        };
        let first = render(&mut cache).unwrap();
        let second = render(&mut cache).unwrap();
        for output in [&first, &second] {
            assert!(!output.cache_hit);
            assert_eq!(output.audio.len(), 160_000);
        }
        assert!(first.audio.iter().zip(&second.audio).any(|(a, b)| a != b));
        assert!(!cache.has_bounded_range());
        assert!(cache.master_buffer().is_none());
        std::fs::remove_file(dir.path().join("voice.bin")).unwrap();
        assert!(render(&mut cache).is_err());
        assert_eq!(RENDERS.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn bounded_identity_covers_project_settings_selection_and_missing_resources() {
        let mut project = project();
        let mut cache = RenderCache::new();
        range(&mut cache, &project, request(None));
        project.tracks[0].mix.volume_db = -9.0;
        let changed = range(&mut cache, &project, request(None));
        assert!(!changed.cache_hit);
        cache.set_pre_roll_seconds(0.001).unwrap();
        assert!(!cache.has_bounded_range());
        range(&mut cache, &project, request(None));
        cache.set_minimum_duration(0.01).unwrap();
        assert!(!cache.has_bounded_range());
        range(&mut cache, &project, request(None));
        cache.set_resource_root(Some(PathBuf::from("a-different-root")));
        assert!(!cache.has_bounded_range());
        range(&mut cache, &project, request(None));
        let wider = RangeRenderRequest {
            end_sample: 4000,
            ..request(None)
        };
        assert!(!range(&mut cache, &project, wider).cache_hit);
        let mut selected = RenderCache::new();
        range(&mut selected, &project, request(Some(vec![0])));
        assert!(!range(&mut selected, &project, request(Some(vec![1]))).cache_hit);

        let dir = tempfile::tempdir().unwrap();
        let font = dir.path().join("unused.sf2");
        let mut cache = RenderCache::new();
        cache
            .render_range(&project, &font, 8000, &mut HashMap::new(), request(None))
            .unwrap();
        std::fs::write(&font, b"newly present resource").unwrap();
        let changed = cache
            .render_range(&project, &font, 8000, &mut HashMap::new(), request(None))
            .unwrap();
        assert!(!changed.cache_hit);
        std::fs::remove_file(&font).unwrap();
        let missing = cache
            .render_range(&project, &font, 8000, &mut HashMap::new(), request(None))
            .unwrap();
        assert!(!missing.cache_hit);
    }

    #[test]
    fn bounded_cache_refuses_unknown_resources_and_keeps_capture_requests_separate() {
        let mut project = project();
        assert!(eligible(&project, None));
        project.presets[0].params.push((
            "wavetable.file".into(),
            ParamValue::String("missing.wav".into()),
        ));
        assert!(!eligible(&project, None));
        project.presets[0].params.pop();
        project.presets[0].source = Some("vst3".into());
        assert!(!eligible(&project, None));
        let project = self::project();
        let mut cache = RenderCache::new();
        range(&mut cache, &project, request(None));
        cache.capture_export_stems();
        assert!(!cache.has_bounded_range());
        let mut cache = RenderCache::new();
        range(&mut cache, &project, request(None));
        let stopped = crate::render_cancel::CancelToken::default();
        stopped.cancel();
        cache.set_cancel_token(stopped);
        assert!(
            cache
                .render_range(
                    &project,
                    Path::new("unused.sf2"),
                    8000,
                    &mut HashMap::new(),
                    request(None)
                )
                .is_err()
        );
        assert!(!cache.has_bounded_range());
    }

    #[test]
    fn a_stereo_only_prefix_cannot_answer_a_different_mix() {
        let mut project = project();
        project.name = Some("x".repeat(PROJECT_TEXT_BUDGET + 1));
        let mut cache = RenderCache::new();
        let first = range(&mut cache, &project, request(None));
        assert!(!first.cache_hit);
        let repeat = range(&mut cache, &project, request(None));
        assert!(repeat.cache_hit);
        assert_eq!(first.audio, repeat.audio);
        let selected = range(&mut cache, &project, request(Some(vec![0])));
        assert!(!selected.cache_hit);
        assert_ne!(first.audio, selected.audio);
        let all = range(&mut cache, &project, request(None));
        assert!(!all.cache_hit);
        assert_eq!(all.audio, first.audio);
    }

    #[test]
    fn bounded_admission_rejects_capacity_and_metadata_budget_without_changing_output() {
        let project = project();
        let mut owner = RenderCache::new();
        let mut source = RenderCache::new();
        source.mix_dirty = false;
        let mut oversized = Vec::with_capacity(AUDIO_BUDGET / size_of::<f32>() + 1);
        oversized.push(0.0);
        source.master_buffer = Some(oversized);
        assert!(!source.fits_selection_cache());
        owner.remember_bounded_prefix(
            &project,
            Path::new("unused.sf2"),
            0..3000,
            false,
            None,
            source,
        );
        assert!(!owner.has_bounded_range());
        let mut source = RenderCache::new();
        source.mix_dirty = false;
        source.master_buffer = Some(vec![0.0; 2]);
        assert!(source.fits_selection_cache());
        // An oversized source history still permits reuse of a small master.
        source
            .track_buffers
            .push(Some(Vec::with_capacity(AUDIO_BUDGET / size_of::<f32>())));
        assert!(!source.fits_selection_cache());
        owner.remember_bounded_prefix(
            &project,
            Path::new("unused.sf2"),
            0..3000,
            false,
            None,
            source,
        );
        assert!(
            matches!(owner.bounded_range.take(), Some(BoundedRange::Rendered(entry))
            if matches!(entry.audio, PrefixAudio::Master { tracks: None, .. }))
        );

        let mut source = RenderCache::new();
        source.mix_dirty = false;
        source.master_buffer = Some(vec![0.0; 2]);
        let mut huge = project.clone();
        huge.name = Some("x".repeat(MASTER_TEXT_BUDGET + 1));
        owner.remember_bounded_prefix(&huge, Path::new("unused.sf2"), 0..3000, false, None, source);
        assert!(!owner.has_bounded_range());
    }

    #[test]
    fn mixed_audio_clip_and_synth_reuses_master_prefix_and_invalidates_on_media_edit() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("bed.wav");
        let write_wav = |amp: f32| {
            let samples: Vec<f32> = (0..16_000)
                .flat_map(|i| {
                    let s = amp * (i as f32 * 0.05).sin();
                    [s, s]
                })
                .collect();
            crate::wav::write_stereo_f32_wav(&wav, &samples, 8000).unwrap();
        };
        write_wav(0.25);
        let dsl = r#"@project "Mixed reuse"
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.08}
@track synth
  @clip lead [0 - 8]
    - v | preset: tone
      C4 w
      E4 w
@track bed
  @clip take [0 - 4] | sample: "bed.wav"
@master
  effects:
    - reverb: decay=0.4s, mix=20%
"#;
        let song = oc_dsl::authored::parse(dsl).unwrap().lower().unwrap();
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(dir.path().to_path_buf()));
        reference.set_pattern_previews(false);
        let full = reference
            .render_full(&song, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();

        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(dir.path().to_path_buf()));
        let first = range(
            &mut cache,
            &song,
            RangeRenderRequest {
                start_sample: 2000,
                end_sample: 6000,
                tracks: None,
                stems: false,
            },
        );
        assert!(!first.cache_hit);
        assert_eq!(first.audio, slice_stereo_range(&full, 2000, 4000));
        assert!(cache.has_bounded_range());

        // Exact repeat and overlapping sub-range both hit the cached master prefix.
        let repeat = range(
            &mut cache,
            &song,
            RangeRenderRequest {
                start_sample: 2000,
                end_sample: 6000,
                tracks: None,
                stems: false,
            },
        );
        assert!(repeat.cache_hit);
        assert_eq!(repeat.audio, first.audio);

        let overlap = range(
            &mut cache,
            &song,
            RangeRenderRequest {
                start_sample: 1000,
                end_sample: 4000,
                tracks: None,
                stems: false,
            },
        );
        assert!(overlap.cache_hit);
        assert_eq!(overlap.audio, slice_stereo_range(&full, 1000, 3000));

        // Modifying the on-disk audio clip invalidates the cached master prefix.
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_wav(0.6);
        let after_edit = range(
            &mut cache,
            &song,
            RangeRenderRequest {
                start_sample: 2000,
                end_sample: 6000,
                tracks: None,
                stems: false,
            },
        );
        assert!(!after_edit.cache_hit);
        assert_ne!(after_edit.audio, first.audio);
    }

    #[test]
    fn cropped_exact_range_master_answers_contained_requests_only() {
        let song = project();
        let mut owner = RenderCache::new();
        let mut source = RenderCache::new();
        source.sample_rate = 8000;
        source.mix_dirty = false;
        // 1000 stereo frames covering [4000, 5000).
        let mut master = Vec::with_capacity(2000);
        for i in 0..1000 {
            let v = i as f32 * 0.001;
            master.push(v);
            master.push(-v);
        }
        source.master_buffer = Some(master.clone());
        owner.remember_bounded_prefix(
            &song,
            Path::new("unused.sf2"),
            4000..5000,
            false,
            None,
            source,
        );
        assert!(owner.has_bounded_range());

        let hit = range(
            &mut owner,
            &song,
            RangeRenderRequest {
                start_sample: 4200,
                end_sample: 4600,
                tracks: None,
                stems: false,
            },
        );
        assert!(hit.cache_hit);
        assert_eq!(hit.audio, slice_stereo_range(&master, 200, 400));

        // A request starting before the cropped origin misses and re-renders cleanly.
        let before = range(
            &mut owner,
            &song,
            RangeRenderRequest {
                start_sample: 1000,
                end_sample: 3000,
                tracks: None,
                stems: false,
            },
        );
        assert!(!before.cache_hit);
    }
}
