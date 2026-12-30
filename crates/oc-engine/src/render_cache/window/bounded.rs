//! Qualified partial timelines, separate from the complete render cache.
use super::dependencies::WindowDependencies;
use super::*;
use oc_dsl::ast::ProjectWire;
use std::fmt::Write;

const AUDIO_BUDGET: usize = 128 * 1024 * 1024;
const PROJECT_TEXT_BUDGET: usize = 1024 * 1024;
const MASTER_TEXT_BUDGET: usize = 4 * PROJECT_TEXT_BUDGET;
pub(in crate::render_cache) const PREFIX_MASTER_BUDGET: usize = AUDIO_BUDGET - MASTER_TEXT_BUDGET;

/// A cache owns at most one partial timeline. Both forms share every
/// invalidation point, including capture changes and failed renders.
pub(in crate::render_cache) enum BoundedRange {
    Rendered(Box<BoundedPrefix>),
    Sampler(Box<sampler::SamplerPrefix>),
}

pub(in crate::render_cache) struct BoundedPrefix {
    pub(in crate::render_cache) origins_match: bool,
    project: Arc<Project>,
    audio: PrefixAudio,
    rate: u32,
    start: u64,
    audition_start: Option<u64>,
    end: u64,
    terminal: bool,
    description_bytes: usize,
    local: Option<WindowDependencies>,
    recheck: bool,
    soundfont: PathBuf,
    soundfont_stamp: Option<oc_audio::bounded_file::FileStamp>,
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

enum BoundedRead<'a> {
    Master {
        prefix: &'a BoundedPrefix,
        selected: Option<Vec<usize>>,
        frames: usize,
    },
    Sampler {
        prefix: &'a sampler::SamplerPrefix,
        frames: usize,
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
            } => owner.render_states_current(stamps),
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

pub(in crate::render_cache) use crate::render_memory::MetadataBudget;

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
    pub(crate) fn set_eager_pcm_budget(&mut self, bytes: usize) {
        self.eager_audition = true;
        self.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(bytes);
    }

    /// Keep only a bounded stereo result on the speculative worker's cache.
    pub(crate) fn retain_eager_audition(&mut self, bytes: usize) -> bool {
        let retained = matches!(self.bounded_range.as_ref(),
            Some(BoundedRange::Rendered(entry))
            if matches!(&entry.audio, PrefixAudio::Master { master, stamps, .. }
                if self.render_states_current(stamps)
                    && master.capacity().checked_mul(size_of::<f32>())
                        .and_then(|pcm| pcm.checked_add(entry.description_bytes))
                        .is_some_and(|total| total <= bytes)));
        if !retained {
            return false;
        }
        let entry = self.bounded_range.take();
        self.discard_cached_pcm();
        self.eager_media = None;
        self.bounded_range = entry;
        true
    }

    pub(crate) fn prepared_eager_score(&self) -> Option<Arc<Project>> {
        match self.bounded_range.as_ref()? {
            BoundedRange::Rendered(entry)
                if self.eager_audition
                    && matches!(entry.audio, PrefixAudio::Master { tracks: None, .. }) =>
            {
                Some(Arc::clone(&entry.project))
            }
            _ => None,
        }
    }

    /// Check a retained listening window without mixing, rendering, copying its
    /// PCM, or evicting the entry on a miss.
    pub fn has_cached_audition_range(
        &self,
        project: &Project,
        soundfont: &Path,
        rate: u32,
        request: &RangeRenderRequest,
    ) -> Result<bool, String> {
        self.probe_bounded_audition(project, soundfont, rate, request)
            .map(|entry| entry.is_some())
    }

    /// Read a retained listening window. A miss leaves the existing window
    /// available for other requests.
    pub fn probe_audition_range(
        &self,
        project: &Project,
        soundfont: &Path,
        rate: u32,
        request: &RangeRenderRequest,
    ) -> Result<Option<RangeRenderOutput>, String> {
        let Some(read) = self.probe_bounded_audition(project, soundfont, rate, request)? else {
            return Ok(None);
        };
        let audio = match read {
            BoundedRead::Master {
                prefix,
                selected,
                frames,
            } => prefix.direct_output(project, request, selected, frames),
            BoundedRead::Sampler { prefix, frames } => prefix.output(
                RangeRenderPass {
                    audition: true,
                    request,
                    frames,
                    workers: self.worker_options.unwrap_or_default(),
                },
                true,
            ),
        };
        if crate::render_cancel::stopped(self.cancel.as_ref()) {
            return Err(crate::render_cancel::cancelled());
        }
        Ok(Some(audio))
    }

    fn probe_bounded_audition(
        &self,
        project: &Project,
        soundfont: &Path,
        rate: u32,
        request: &RangeRenderRequest,
    ) -> Result<Option<BoundedRead<'_>>, String> {
        oc_dsl::version::resolve(project.ocp_version.as_deref())
            .map_err(|error| error.to_string())?;
        let frames = super::super::cache::validate_range(project, request)?;
        if crate::render_cancel::stopped(self.cancel.as_ref()) {
            return Err(crate::render_cancel::cancelled());
        }
        let entry = match self.bounded_range.as_ref() {
            Some(BoundedRange::Rendered(entry)) => entry,
            Some(BoundedRange::Sampler(prefix))
                if request.tracks.is_none()
                    && !request.stems
                    && self.stem_capture.is_none()
                    && prefix.covers(request.end_sample)
                    && prefix.matches(project, self, rate) =>
            {
                return Ok(Some(BoundedRead::Sampler { prefix, frames }));
            }
            _ => return Ok(None),
        };
        let selected = bounded_selection(project, request);
        let pass = RangeRenderPass {
            audition: true,
            request,
            frames,
            workers: self.worker_options.unwrap_or_default(),
        };
        if matches!(&entry.audio, PrefixAudio::Full(_) if selected.is_some())
            || !entry.matches(self, project, soundfont, rate, pass, selected.as_deref())
        {
            return Ok(None);
        }
        Ok(Some(BoundedRead::Master {
            prefix: entry,
            selected,
            frames,
        }))
    }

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
                PrefixAudio::Master { stamps, .. } => self.render_states_current(stamps),
            },
            Some(BoundedRange::Sampler(_)) => true,
            None => false,
        }
    }

    /// Cheap eligibility check for a transaction owner. Resource and
    /// dependency checks are deferred until the next request.
    pub fn has_recheckable_master(&self) -> bool {
        !self.eager_audition
            && matches!(&self.bounded_range,
            Some(BoundedRange::Rendered(entry)) if entry.local.is_some())
    }

    /// Cross a document edit with only a bounded stereo candidate. Its
    /// score, source deadlines and resource stamps are checked on read.
    /// No full render, subset graph or sampler cursor crosses the edit.
    pub fn into_recheckable_master(mut self) -> Self {
        let mut clean = Self::new();
        clean.range_origin = self.range_origin;
        if !self.has_recheckable_master() {
            return clean;
        }
        let Some(BoundedRange::Rendered(mut entry)) = self.bounded_range.take() else {
            return clean;
        };
        match &mut entry.audio {
            PrefixAudio::Master {
                tracks: Some(_), ..
            } => return clean,
            PrefixAudio::Master { .. } => {}
            PrefixAudio::Full(source) => {
                if source.is_dirty() {
                    return clean;
                }
                entry.audio = PrefixAudio::Master {
                    tracks: None,
                    master: source.master_buffer.take().expect("admitted master"),
                    stamps: std::mem::take(&mut source.native_state_stamps),
                    dependencies: None,
                };
            }
        }
        entry.recheck = true;
        clean.resource_root = self.resource_root.take();
        clean.pre_roll_seconds = self.pre_roll_seconds;
        clean.minimum_duration_seconds = self.minimum_duration_seconds;
        clean.bounded_range = Some(BoundedRange::Rendered(entry));
        clean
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
        // A terminal pass has a project-wide source horizon. Its old
        // deadlines cannot qualify a changed tail or arrangement end.
        let local = (selected.is_none() && !terminal)
            .then(|| WindowDependencies::from_render(&snapshot, &source))
            .flatten();
        let description = description
            + local.as_ref().map_or(0, WindowDependencies::bytes)
            + source.native_state_stamps.capacity()
                * size_of::<(PathBuf, oc_audio::bounded_file::FileStamp)>()
            + source
                .native_state_stamps
                .keys()
                .map(|path| path.capacity())
                .sum::<usize>();
        let full_eligible = !self.eager_audition
            && audition_start.is_none()
            && start == 0
            && description <= PROJECT_TEXT_BUDGET
            && eligible(project, selected.as_deref());
        if dependencies.is_none() && !full_eligible && !eligible_master(project) {
            return;
        }
        // Only a stem window saw the complete source program and full graph.
        // A truncated prefix can omit a later source of lookahead.
        let stem_mix = source.stem_window.take().is_some();
        let origins_match = stem_mix && source.master_origins_match;
        let audio = if !stem_mix
            && full_eligible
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
                || !self.render_states_current(&source.native_state_stamps)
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
            origins_match,
            project: Arc::new(snapshot),
            audition_start,
            audio,
            rate,
            start,
            end,
            terminal,
            description_bytes: description,
            local,
            recheck: false,
            soundfont: soundfont.to_path_buf(),
            soundfont_stamp: if self.eager_audition {
                // A used bank is already present in the ready media stamps.
                None
            } else {
                native_state_stamp(soundfont).ok()
            },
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
        let selected = bounded_selection(project, pass.request);
        if !entry.matches(self, project, soundfont, rate, pass, selected.as_deref()) {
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
            _ => entry.direct_output(project, pass.request, selected, pass.frames),
        };
        if crate::render_cancel::stopped(self.cancel.as_ref()) {
            return Err(crate::render_cancel::cancelled());
        }
        self.bounded_range = Some(BoundedRange::Rendered(entry));
        Ok(Some(output))
    }
}

fn bounded_selection(project: &Project, request: &RangeRenderRequest) -> Option<Vec<usize>> {
    let mut selected = request.tracks.clone()?;
    selected.sort_unstable();
    selected.dedup();
    expand_shared_output_groups(project, &mut selected);
    (selected.len() != project.tracks.len()).then_some(selected)
}

impl BoundedPrefix {
    fn matches(
        &self,
        owner: &RenderCache,
        project: &Project,
        soundfont: &Path,
        rate: u32,
        pass: RangeRenderPass<'_>,
        selected: Option<&[usize]>,
    ) -> bool {
        let RangeRenderPass {
            request, audition, ..
        } = pass;
        (self.audition_start.is_none() || audition)
            && self.rate == rate
            && !matches!(&self.audio, PrefixAudio::Master { tracks, .. } if tracks.as_deref() != selected)
            && self.soundfont == soundfont
            && (owner.eager_audition || self.soundfont_stamp == native_state_stamp(soundfont).ok())
            && self.resource_root == owner.resource_root
            && self.pre_roll == owner.pre_roll_seconds
            && self.minimum_duration == owner.minimum_duration_seconds
            && request.start_sample >= self.start
            && request.end_sample <= self.end
            // A complete request normally builds a master and its tails.
            && ((owner.eager_audition && audition) || !self.terminal || selected.is_some()
                || request.start_sample != 0 || request.end_sample != self.end)
            && !request.stems
            && owner.stem_capture.is_none()
            && self.score_matches(project, rate, selected.is_none(), owner.eager_audition)
            && self.audio.current(owner, project, soundfont)
    }

    fn score_matches(&self, project: &Project, rate: u32, master: bool, eager: bool) -> bool {
        if std::ptr::eq(self.project.as_ref(), project) {
            return true;
        }
        if eager || self.recheck {
            if !crate::eager::bounded_score_witness(project) {
                return false;
            }
            if master && let Some(local) = &self.local {
                return local.matches(&self.project, project, rate);
            }
        }
        same_project(&self.project, project)
    }

    fn direct_output(
        &self,
        project: &Project,
        request: &RangeRenderRequest,
        selected: Option<Vec<usize>>,
        frames: usize,
    ) -> RangeRenderOutput {
        let master = match &self.audio {
            PrefixAudio::Full(source) => source.master_buffer.as_deref().expect("admitted master"),
            PrefixAudio::Master { master, .. } => master,
        };
        RangeRenderOutput {
            audio: slice_stereo_range(master, request.start_sample - self.start, frames),
            stems: Vec::new(),
            sample_rate: self.rate,
            frames,
            audition_start: self.audition_start,
            window: selected.as_ref().map(|_| RangeWindowPath::Snapshot),
            tracks: selected.unwrap_or_else(|| (0..project.tracks.len()).collect()),
            cache_hit: true,
        }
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
    fn eager_window_uses_the_lowered_dag_and_preserves_a_ready_miss() {
        let authored = oc_dsl::authored::parse(
            r#"@project
  tempo: 120
@preset synth | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.05s, filter.cutoff: 5000Hz, output.loudness_trim_db: 0}
@bus wet
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=100ms, knee=0dB, makeup=0dB, mix=100%
    - room | reverb: mix=20%, decay=0.8s
@clip melody
  - voice | preset: synth, routes: [wet]
    @0 A4 w
    @4 A4 w
    @8 E4 w
    @12 E4 w

@clip detector
  - key | preset: synth, routes: [bus(wet).fx(duck).sidechain1: 100%]
    @0 D3 w
    @4 D3 w
    @8 D3 w
    @12 D3 w

@clip later_detector
  - key | preset: synth, routes: [bus(wet).fx(duck).sidechain1: 100%]
    @0 F3 w

@track lead
  clip: melody [0 - 16]
@track trigger
  clip: detector [0 - 16]
@track later
  clip: later_detector [12 - 16]
"#,
        )
        .unwrap();
        let project = authored.lower().unwrap();
        let lead = project
            .tracks
            .iter()
            .position(|track| {
                track
                    .phrases
                    .iter()
                    .any(|phrase| phrase.events.iter().any(|note| note.pitch.to_midi() == 69))
            })
            .unwrap();
        let key = project
            .tracks
            .iter()
            .position(|track| {
                track
                    .phrases
                    .iter()
                    .any(|phrase| phrase.events.iter().any(|note| note.pitch.to_midi() == 50))
            })
            .unwrap();
        let mut muted = authored.clone();
        muted
            .tracks
            .iter_mut()
            .find(|row| row.name == "trigger")
            .unwrap()
            .make_mut()
            .muted = true;
        // The later send keeps the same detector bound after muting the row.
        let muted = muted.lower().unwrap();
        let window = RangeRenderRequest {
            start_sample: 8_000,
            end_sample: 12_000,
            tracks: None,
            stems: false,
        };
        let rate = 8_000;
        let temp = tempfile::tempdir().unwrap();
        let bank = &temp.path().join("unused.sf2");
        let prepare = |project: &Project| {
            let mut cache = RenderCache::new();
            cache.set_eager_pcm_budget(8 * 1024 * 1024);
            let output = cache
                .render_audition_range(project, bank, rate, &mut HashMap::new(), window.clone())
                .unwrap();
            assert!(output.audition_start.is_some());
            assert!(cache.retain_eager_audition(2 * 1024 * 1024));
            assert!(output.audio.iter().any(|&sample| sample.abs() > 1e-4));
            (cache, output.audio)
        };
        let (mut cache, prepared) = prepare(&project);
        let source_renders = cache.render_counters().source_renders;
        let normal = |project: &Project| {
            let mut cache = RenderCache::new();
            cache.set_pattern_previews(false);
            let master = cache
                .render_full(project, bank, rate, &mut HashMap::new())
                .unwrap();
            slice_stereo_range(
                &master,
                window.start_sample,
                (window.end_sample - window.start_sample) as usize,
            )
        };
        let assert_matches_normal = |actual: &[f32], expected: &[f32]| {
            assert_eq!(actual.len(), expected.len());
            let peak_error = actual
                .iter()
                .zip(expected)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(peak_error < 0.001, "peak error {peak_error}");
        };
        let keyed = normal(&project);
        let unkeyed = normal(&muted);
        assert_matches_normal(&prepared, &keyed);
        assert_matches_normal(&prepare(&muted).1, &unkeyed);
        let energy = |audio: &[f32]| audio.iter().map(|&sample| sample * sample).sum::<f32>();
        assert!(energy(&keyed) < energy(&unkeyed) * 0.5);
        std::fs::write(bank, b"unused").unwrap();
        assert!(
            cache
                .has_cached_audition_range(&project, bank, rate, &window)
                .unwrap()
        );

        let mut future = project.clone();
        future.tracks[lead].phrases[0].events[2].pitch = oc_dsl::ast::Pitch::from_midi(67).unwrap();
        let hit = cache
            .probe_audition_range(&future, bank, rate, &window)
            .unwrap()
            .unwrap();
        assert!(hit.cache_hit);
        assert_eq!(hit.audio, prepared);
        assert_eq!(hit.audio, prepare(&future).1);

        let mut oversized = project.clone();
        oversized.patterns = (0..128)
            .map(|index| oc_dsl::ast::PatternDef {
                name: format!("unused-{index}"),
                instrument: project.tracks[lead].instrument.clone(),
                preset: None,
                engine: None,
                transpose: None,
                swing: None,
                bars: Some(1.0),
                effects: Vec::new(),
                events: Vec::new(),
                pedals: Vec::new(),
                hairpins: Vec::new(),
                controllers: Vec::new(),
                hits: Vec::new(),
                color: None,
            })
            .collect();
        assert!(
            !cache
                .has_cached_audition_range(&oversized, bank, rate, &window)
                .unwrap()
        );

        let mut key_edit = project.clone();
        key_edit.tracks[key].phrases[0].events[0].muted = true;
        let edited_key = normal(&key_edit);
        assert_matches_normal(&edited_key, &unkeyed);
        assert_matches_normal(&prepare(&key_edit).1, &edited_key);
        let mut source_edit = project.clone();
        source_edit.tracks[lead].phrases[0].events[0].pitch =
            oc_dsl::ast::Pitch::from_midi(72).unwrap();
        let mut tempo_edit = project.clone();
        tempo_edit
            .properties
            .tempo_map
            .push(oc_dsl::ast::TempoPoint {
                position: oc_dsl::ast::BarBeat::new(1, 2, 0),
                offset_quarters: 0.0,
                bpm: 110.0,
            });
        let mut mute_source = project.clone();
        mute_source.tracks[lead].mix.mute = true;
        let mut mute_bus = project.clone();
        mute_bus
            .buses
            .iter_mut()
            .find(|bus| bus.name == "wet")
            .unwrap()
            .mute = true;
        let mut solo_bus = project.clone();
        solo_bus
            .buses
            .iter_mut()
            .find(|bus| bus.name == "wet")
            .unwrap()
            .solo = true;
        let mut effect_edit = project.clone();
        effect_edit
            .buses
            .iter_mut()
            .flat_map(|bus| &mut bus.effects)
            .find(|effect| effect.label.as_deref() == Some("room"))
            .unwrap()
            .bypass = true;
        for edited in [
            &key_edit,
            &source_edit,
            &tempo_edit,
            &muted,
            &mute_source,
            &mute_bus,
            &solo_bus,
            &effect_edit,
        ] {
            assert!(
                !cache
                    .has_cached_audition_range(edited, bank, rate, &window)
                    .unwrap()
            );
        }
        let distant = RangeRenderRequest {
            start_sample: 24_000,
            end_sample: 28_000,
            ..window.clone()
        };
        assert!(
            cache
                .probe_audition_range(&project, bank, rate, &distant)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            cache
                .probe_audition_range(&project, bank, rate, &window)
                .unwrap()
                .unwrap()
                .audio,
            prepared
        );
        assert_eq!(cache.render_counters().source_renders, source_renders);

        let mut exact = RenderCache::new();
        exact.bounded_range = cache.bounded_range.take();
        let exported = exact
            .render_range(&project, bank, rate, &mut HashMap::new(), window)
            .unwrap();
        assert!(!exported.cache_hit);
        assert!(exported.audition_start.is_none());
    }

    #[test]
    fn eager_project_window_accounts_for_bus_and_master_lookahead_once() {
        let project = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset voice | source: builtin, plugin: "builtin.open_synth"
  params: {amp.release: 120ms, output.loudness_trim_db: 0}
@track t | preset: voice, instrument: synth/lead
  mix: | pan_law: balance, output: room
  @phrase late [25:1 - 29:1]
    C4 w
@bus room
  effects:
    - limiter: true_peak=false, lookahead=10ms
@master
  effects:
    - limiter: true_peak=false, lookahead=5ms
"#,
        )
        .unwrap();
        let rate = 8_000;
        let bank = Path::new("unused.sf2");
        let window = RangeRenderRequest {
            start_sample: 48 * u64::from(rate) - 80,
            end_sample: 48 * u64::from(rate) + 1920,
            tracks: None,
            stems: false,
        };
        let mut eager = RenderCache::new();
        eager.set_range_origin(RangeOrigin::Project);
        eager.set_eager_pcm_budget(2 * 1024 * 1024);
        let prepared = eager
            .render_audition_range(&project, bank, rate, &mut HashMap::new(), window.clone())
            .unwrap();
        assert!(prepared.audition_start.is_some_and(|frame| frame > 0));
        assert!(eager.retain_eager_audition(1024 * 1024));
        let hit = eager
            .probe_audition_range(&project, bank, rate, &window)
            .unwrap()
            .unwrap();
        let mut file = RenderCache::new();
        file.set_pattern_previews(false);
        let raw = file
            .render_full(&project, bank, rate, &mut HashMap::new())
            .unwrap();
        let expected = slice_stereo_range(&raw, window.start_sample + 80, 2000);
        assert!(expected.iter().any(|s| s.abs() > 0.001));
        assert_eq!(
            prepared
                .audio
                .iter()
                .zip(&expected)
                .position(|(a, b)| a != b),
            None
        );
        assert_eq!(hit.audio, prepared.audio);
    }

    #[test]
    fn eager_late_native_window_keeps_the_original_modulation_clock() {
        let project = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset voice | source: builtin, plugin: "builtin.open_synth"
  params: {lfo.pitch: 35ct, lfo.retrigger: true, amp.release: 120ms, output.loudness_trim_db: 0}
@track t | preset: voice, instrument: synth/lead
  mix: | pan_law: balance
  @phrase late [25:1 - 29:1]
    C4 w
"#,
        )
        .unwrap();
        let rate = 8_000;
        let bank = Path::new("unused.sf2");
        let window = RangeRenderRequest {
            start_sample: 49 * u64::from(rate),
            end_sample: 50 * u64::from(rate),
            tracks: None,
            stems: false,
        };
        let mut eager = RenderCache::new();
        eager.set_eager_pcm_budget(2 * 1024 * 1024);
        let prepared = eager
            .render_audition_range(&project, bank, rate, &mut HashMap::new(), window.clone())
            .unwrap();
        assert!(eager.retain_eager_audition(1024 * 1024));
        assert!(prepared.audio.iter().any(|sample| sample.abs() > 0.001));
        let expected = RenderCache::new()
            .render_range(&project, bank, rate, &mut HashMap::new(), window)
            .unwrap();
        assert_eq!(prepared.audio, expected.audio);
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
@clip lead
  - v | preset: tone
    @0 C4 w
    @4 E4 w

@clip take | sample: "bed.wav"

@track synth
  clip: lead [0 - 8]
@track bed
  clip: take [0 - 4]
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

        // A replacement with the same size and modification time still has a
        // different file identity.
        let original = std::fs::metadata(&wav).unwrap();
        let old = dir.path().join("old.wav");
        std::fs::rename(&wav, &old).unwrap();
        write_wav(0.6);
        std::fs::File::options()
            .write(true)
            .open(&wav)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(original.modified().unwrap()))
            .unwrap();
        let replaced = std::fs::metadata(&wav).unwrap();
        assert_eq!(original.len(), replaced.len());
        assert_eq!(original.modified().unwrap(), replaced.modified().unwrap());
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
