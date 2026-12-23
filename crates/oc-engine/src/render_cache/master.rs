//! Reuse a verified complete stereo result before interpretation or tail probing.
//! The presence of a master says nothing about availability of individual lanes.
use super::window::bounded::{MetadataBudget, same_project};
use super::*;
use std::fmt::Write;

// A partial timeline cannot prove which SFZ regions supplied the full song.
// The complete master records resolved sampler resources during preparation.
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
const FULL_TEXT_BUDGET: usize = 24 * 1024 * 1024;

pub(super) struct MasterIdentity {
    project: Project,
    soundfont: PathBuf,
    sampler: SamplerFiles,
}

#[derive(Default, PartialEq)]
pub(super) struct SamplerFiles {
    sources: HashMap<PathBuf, String>,
    regions: Vec<PathBuf>,
    bytes: usize,
    observed: std::collections::HashSet<Vec<u8>>,
}

impl SamplerFiles {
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
        if write!(MetadataBudget(FULL_TEXT_BUDGET), "{requested:?}").is_ok() {
            *prepared = Some(Box::new(MasterIdentity {
                project: requested.clone(),
                soundfont: soundfont.to_owned(),
                sampler,
            }));
        }
        false
    }
}
