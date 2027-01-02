//! Reuse a verified complete stereo result before interpretation or tail probing.
//! The presence of a master says nothing about availability of individual lanes.
use super::cache::ScopedRenderError;
use super::window::bounded::{MetadataBudget, same_project};
use super::*;
use std::fmt::Write;

// Admit sampler audio only when preparation observed the complete patch,
// including silent regions and search precedence.
pub(super) fn native_master(project: &Project, sampler: bool) -> bool {
    project.presets.iter().all(|preset| {
        if sampler
            && preset.source.as_deref() == Some("builtin")
            && preset.plugin.as_deref() == Some(oc_synth::sampler::PLUGIN_ID)
        {
            return true;
        }
        matches!(
            (preset.source.as_deref(), preset.plugin.as_deref()),
            (None | Some("soundfont"), None)
                | (
                    Some("builtin"),
                    Some(
                        oc_synth::synth::PLUGIN_ID
                            | "builtin.test_tone"
                            | oc_synth::drumkit::PLUGIN_ID
                            | oc_synth::audio_region::PLUGIN_ID
                    )
                )
        )
    }) && oc_dsl::media::inserts(project).all(|effect| effect.effect_type.device_id().is_some())
}

// Never retain a second copy of the PCM. Like a prefix, the complete mix
// needs an exact project witness even for callers without a session epoch.
// Set a separate ceiling for expanded, multi-instrument projects.
pub(super) const FULL_TEXT_BUDGET: usize = 24 * 1024 * 1024;

pub(super) struct MasterIdentity {
    pub(super) project: Project,
    pub(super) description_bytes: usize,
    soundfont: PathBuf,
    pub(super) sampler: SamplerFiles,
}

impl MasterIdentity {
    pub(super) fn admit(
        requested: &Project,
        soundfont: &Path,
        sampler: SamplerFiles,
    ) -> Option<Box<Self>> {
        let mut remaining = MetadataBudget(FULL_TEXT_BUDGET);
        write!(&mut remaining, "{requested:?}").ok()?;
        Some(Box::new(Self {
            project: requested.clone(),
            description_bytes: FULL_TEXT_BUDGET - remaining.0,
            soundfont: soundfont.to_owned(),
            sampler,
        }))
    }
}

#[derive(Default, PartialEq)]
pub(super) struct SamplerFiles {
    sources: HashMap<PathBuf, String>,
    regions: Vec<PathBuf>,
    bytes: usize,
    observed: std::collections::HashSet<Vec<u8>>,
}

impl SamplerFiles {
    pub(super) fn metadata_bytes(&self) -> usize {
        self.bytes + self.sources.values().map(String::len).sum::<usize>()
    }

    // Recording the SFZ path alone misses opcode edits and changes to search
    // precedence. Re-resolve zones without constructing a sampler or decoding.
    pub(super) fn observe(
        &mut self,
        params: &[(String, oc_dsl::ast::ParamValue)],
        root: Option<&Path>,
        stamps: &mut NativeStateStamps,
    ) -> Option<()> {
        let key = serde_json::to_vec(params).ok()?;
        if self.observed.contains(&key) {
            return Some(());
        }
        self.bytes = self.bytes.checked_add(key.len())?;
        if self.bytes > 4 * 1024 * 1024 {
            return None;
        }
        self.observed.insert(key);
        let patch =
            oc_synth::sampler::patch_from_params_in(params, root, &mut self.sources).ok()?;
        if self.sources.values().map(String::len).sum::<usize>() > window::sampler::MAX_SFZ_BYTES {
            return None;
        }
        for region in patch.regions {
            let path = region.sample;
            self.bytes = self
                .bytes
                .checked_add(path.as_os_str().len() + size_of::<PathBuf>())?;
            if self.bytes > 4 * 1024 * 1024 {
                return None;
            }
            if !stamps.contains_key(&path) {
                stamps.insert(path.clone(), native_state_stamp(&path).ok()?);
            }
            self.regions.push(path);
        }
        Some(())
    }
}

impl RenderCache {
    /// Only the cache owner knows whether a final stereo mix survived a
    /// spill. A later request must still verify its inputs before slicing.
    pub fn retains_range_audio(&self) -> bool {
        self.has_bounded_range() || self.has_master_audio()
    }

    pub(super) fn has_master_audio(&self) -> bool {
        self.master_buffer.is_some()
            && !self.mix_dirty
            && (self.master_only() || !self.track_dirty.iter().any(|&dirty| dirty))
    }

    // Called after rechecking native resources, before instrument preparation.
    // Cache setters already invalidate on root, pre-roll, minimum duration,
    // rate, capture and budget changes. No live plug-in can take this path.
    pub(super) fn reuse_native_master(
        &mut self,
        requested: &Project,
        timeline: &Project,
        soundfont: &Path,
        sampler: Option<SamplerFiles>,
        prepared: &mut Option<Box<MasterIdentity>>,
    ) -> bool {
        let previous = self.master_identity.take();
        let Some(sampler) = sampler.filter(|_| native_master(timeline, true)) else {
            if previous.is_some() {
                self.mark_all_dirty();
            }
            return false;
        };
        if let Some(saved) = previous {
            if saved.sampler != sampler || saved.soundfont != soundfont {
                self.mark_all_dirty();
            } else if self.has_master_audio() {
                if same_project(&saved.project, requested) {
                    *prepared = Some(saved);
                    return true;
                }
                // Refresh the mix even without dirty hints. The normal source
                // fingerprints below still decide exactly which lanes changed.
                self.mark_mix_dirty();
            }
        }
        *prepared = MasterIdentity::admit(requested, soundfont, sampler);
        false
    }
}

// Dependency preparation and hit validation must agree even for a mix
// containing both SFZ regions and native clips. No PCM is decoded here.
impl RenderCache {
    pub(super) fn native_resources(
        &self,
        project: &Project,
        lane_project: &Project,
        authored_presets: &[PresetDef],
        soundfont_path: &Path,
        cache_master: bool,
    ) -> Result<(NativeStateStamps, Option<SamplerFiles>), ScopedRenderError> {
        let cancel = &self.cancel;
        let mut sampler_files = cache_master.then(master::SamplerFiles::default);
        let mut stamps = HashMap::new();
        if cache_master && let Ok(stamp) = native_state_stamp(soundfont_path) {
            stamps.insert(soundfont_path.to_owned(), stamp);
        }
        for file in oc_dsl::media::insert_state_files(project) {
            let path = self.resource_root.as_deref().map_or_else(
                || PathBuf::from(file),
                |root| oc_dsl::media::resolve(root, Path::new(file)),
            );
            // A selected chain is responsible for refusing a broken state file.
            // Watch present files even when a render does not select their chain.
            if let Ok(stamp) = native_state_stamp(&path) {
                stamps.insert(path, stamp);
            }
        }
        for clip in project.audio_clips() {
            if let Ok(path) =
                crate::audio_clip::resolve_path(&clip.file, self.resource_root.as_deref())
                && !stamps.contains_key(&path)
                && let Ok(stamp) = native_state_stamp(&path)
            {
                stamps.insert(path, stamp);
            }
        }
        for preset in &lane_project.presets {
            if matches!(preset.source.as_deref(), None | Some("soundfont"))
                && let Some(file) = preset.file.as_deref()
            {
                let path = self.resource_root.as_deref().map_or_else(
                    || PathBuf::from(file),
                    |root| oc_dsl::media::resolve(root, Path::new(file)),
                );
                if !stamps.contains_key(&path)
                    && let Ok(stamp) = native_state_stamp(&path)
                {
                    stamps.insert(path, stamp);
                }
            }
        }
        for track in &lane_project.tracks {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            let preset = lane_project
                .presets
                .iter()
                .find(|p| Some(&p.name) == track.preset.as_ref());
            if let Some(preset) = preset
                && let Some(path) = vst_instrument_state_path(
                    authored_presets,
                    preset,
                    track,
                    self.resource_root.as_deref(),
                )
                && !stamps.contains_key(&path)
                && let Ok(stamp) = native_state_stamp(&path)
            {
                stamps.insert(path, stamp);
            }
            let params = crate::preset::builtin_track_params_untrimmed(lane_project, preset, track);
            // Imported or state-backed patches may read sibling assets outside
            // the declared document. They still require normal preparation.
            if params.iter().any(|(name, _)| {
                matches!(
                    oc_dsp::schema::synth::classify_project_asset_key(name),
                    Some(
                        oc_dsp::schema::synth::SynthAssetKind::NativeStateDocument
                            | oc_dsp::schema::synth::SynthAssetKind::LinkedPresetFile
                            | oc_dsp::schema::synth::SynthAssetKind::LinkedContentDirectory
                    )
                )
            }) {
                sampler_files = None;
            }
            if preset.and_then(|p| p.plugin.as_deref()) == Some(oc_synth::sampler::PLUGIN_ID)
                && let Some(files) = &mut sampler_files
                && files
                    .observe(&params, self.resource_root.as_deref(), &mut stamps)
                    .is_none()
            {
                sampler_files = None;
            }
            if preset.and_then(|p| p.plugin.as_deref()) == Some(oc_synth::audio_region::PLUGIN_ID) {
                let (document, path) =
                    oc_synth::audio_region::load_document(&params, self.resource_root.as_deref())?;
                stamps.insert(path.clone(), native_state_stamp(&path)?);
                for file in document.media_files()? {
                    let media = path.parent().ok_or("missing region root")?.join(file);
                    stamps.insert(media.clone(), native_state_stamp(&media)?);
                }
            }
            for (name, value) in &params {
                let resource = match name.as_str() {
                    "sampler.sfz_file" => "sampler patch",
                    "sampler.sample_file" => "sampler audio",
                    other => match oc_dsp::schema::synth::classify_project_asset_key(other) {
                        Some(oc_dsp::schema::synth::SynthAssetKind::NativeStateDocument) => {
                            "OpenSynth state"
                        }
                        Some(oc_dsp::schema::synth::SynthAssetKind::LinkedPresetFile) => {
                            "linked synth preset"
                        }
                        Some(oc_dsp::schema::synth::SynthAssetKind::AudioFile) => "synth asset",
                        Some(oc_dsp::schema::synth::SynthAssetKind::LinkedContentDirectory)
                        | None => continue,
                    },
                };
                let oc_dsl::ast::ParamValue::String(value) = value else {
                    return Err(format!("{resource} must be a path string").into());
                };
                let path = Path::new(value);
                let resolved = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    self.resource_root
                        .as_ref()
                        .ok_or_else(|| {
                            format!("relative {resource} requires project resource root")
                        })?
                        .join(path)
                };
                let stamp = native_state_stamp(&resolved)
                    .map_err(|error| format!("{resource}: {error}"))?;
                stamps.insert(resolved, stamp);
            }
            if preset.and_then(|p| p.plugin.as_deref()) == Some(oc_synth::drumkit::PLUGIN_ID) {
                for (_, value) in params
                    .iter()
                    .filter(|(name, _)| name.starts_with("layer.") && name.ends_with(".sample"))
                {
                    let oc_dsl::ast::ParamValue::String(value) = value else {
                        continue;
                    };
                    if value.is_empty() {
                        continue;
                    }
                    let path = Path::new(value);
                    let resolved = if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        self.resource_root
                            .as_ref()
                            .ok_or("relative drum-kit sample requires project resource root")?
                            .join(path)
                    };
                    // A missing sample is reported by the instrument and stays silent.
                    if !stamps.contains_key(&resolved) && resolved.is_file() {
                        stamps.insert(resolved.clone(), native_state_stamp(&resolved)?);
                    }
                }
            }
        }
        Ok((stamps, sampler_files))
    }
}
