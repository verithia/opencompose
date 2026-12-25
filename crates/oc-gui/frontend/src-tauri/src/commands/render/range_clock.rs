//! Stage synchronized WAV provenance beside the audio in the range transaction.

use super::RangeFiles;
use crate::render_clock::{
    self, DependencyScope, ManifestArtifact, RenderClock, RenderManifest, RenderSource, RenderTap,
    RenderValidity,
};
use oc_engine::render_cancel::CancelToken;
use std::path::{Path, PathBuf};

/// Mutable media or hosted processor state is qualified by one capture. A
/// document digest alone cannot establish that those dependencies are unchanged.
pub(super) fn dependency_scope(project: &oc_dsl::ast::Project) -> DependencyScope {
    if project.presets.iter().all(|preset| {
        preset.source.as_deref() == Some("builtin")
            && matches!(
                preset.plugin.as_deref(),
                Some("builtin.test_tone" | oc_device_schema::synth::SYNTH_PLUGIN_ID)
            )
    }) && oc_dsl::media::inserts(project).all(|effect| effect.effect_type.device_id().is_some())
        && oc_dsl::media::declarations(project).is_empty()
    {
        DependencyScope::Document
    } else {
        DependencyScope::Capture
    }
}

pub(super) struct ClockWriter(RenderManifest);

impl ClockWriter {
    pub(super) fn new(context: RenderClock, rows: Vec<RenderSource>) -> Self {
        let mix = RenderSource {
            tap: RenderTap::MasterOutput,
            validity: RenderValidity::Absent,
            track_index: None,
            owner_id: None,
            outputs: Vec::new(),
            attribution_limits: Vec::new(),
            mix_sum_member: false,
        };
        let artifacts = std::iter::once(mix)
            .chain(rows)
            .map(|source| ManifestArtifact {
                file: None,
                source,
                output_sha256: None,
                encoded_bytes: None,
            })
            .collect();
        Self(RenderManifest {
            schema: render_clock::MANIFEST_SCHEMA.to_owned(),
            context,
            artifacts,
        })
    }

    pub(super) fn record(
        &mut self,
        track_index: Option<usize>,
        path: &Path,
        staged: &Path,
        silent: bool,
        files: &mut RangeFiles,
        cancel: &CancelToken,
    ) -> Result<String, String> {
        let slot = track_index.map_or(0, |index| index + 1);
        let artifact = self
            .0
            .artifacts
            .get_mut(slot)
            .ok_or("Missing range clock source")?;
        if artifact.source.track_index != track_index {
            return Err("Mismatched range clock source".into());
        }
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("The synchronized capture requires a UTF-8 filename")?;
        let (hash, length) = render_clock::fingerprint(staged, Some(cancel.atomic()))?;
        artifact.file = Some(file.to_owned());
        artifact.output_sha256 = Some(hash.clone());
        artifact.encoded_bytes = Some(length);
        artifact.source.validity = if self.0.context.partial_render {
            RenderValidity::Partial
        } else if silent {
            RenderValidity::Silent
        } else {
            RenderValidity::Present
        };
        let clock = self
            .0
            .clock_for(&self.0.artifacts[slot])
            .ok_or("Missing range artifact clock")?;
        files.check()?;
        render_clock::write(
            &files.stage_metadata(&render_clock::sidecar_path(path)),
            &clock,
        )?;
        Ok(hash)
    }

    pub(super) fn finish(
        self,
        output: &Path,
        files: &mut RangeFiles,
    ) -> Result<(PathBuf, String), String> {
        files.check()?;
        let path = render_clock::manifest_path(output);
        let digest = render_clock::write(&files.stage_metadata(&path), &self.0)?;
        Ok((path, digest))
    }
}
