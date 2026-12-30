//! Stage synchronized WAV provenance beside the audio in the range transaction.

use super::{RangeFiles, range_rows::SignalTap};
use crate::render_clock::{
    self, DependencyScope, ManifestArtifact, RenderClock, RenderManifest, RenderSource, RenderTap,
    RenderValidity,
};
use oc_engine::render_cache::TapDependencies;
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

pub(super) enum Signal<'a> {
    Master,
    Track(usize),
    Explicit(&'a SignalTap),
}

pub(super) struct ClockWriter {
    manifest: RenderManifest,
    explicit: std::vec::IntoIter<TapDependencies>,
    remaining_media: usize,
}

impl ClockWriter {
    pub(super) fn new(
        context: RenderClock,
        rows: Vec<RenderSource>,
        master_dependencies: TapDependencies,
        row_dependencies: Vec<TapDependencies>,
        explicit: Vec<TapDependencies>,
    ) -> Self {
        let mix = RenderSource {
            tap: RenderTap::MasterOutput,
            validity: RenderValidity::Absent,
            track_index: None,
            bus: None,
            detector: None,
            stage: None,
            owner_id: None,
            outputs: Vec::new(),
            attribution_limits: Vec::new(),
            mix_sum_member: false,
        };
        let artifacts = std::iter::once((mix, master_dependencies))
            .chain(rows.into_iter().zip(row_dependencies))
            .map(|(source, dependencies)| ManifestArtifact {
                file: None,
                source,
                output_sha256: None,
                encoded_bytes: None,
                dependencies: Some(dependencies),
            })
            .collect();
        Self {
            manifest: RenderManifest {
                schema: render_clock::MANIFEST_SCHEMA.to_owned(),
                context,
                artifacts,
            },
            explicit: explicit.into_iter(),
            // Facts also appear in the individual sidecars. Bound the
            // aggregate carried in the manifest independently of the PCM.
            remaining_media: 1600,
        }
    }

    pub(super) fn record(
        &mut self,
        signal: Signal<'_>,
        path: &Path,
        staged: &Path,
        silent: bool,
        files: &mut RangeFiles,
        cancel: &CancelToken,
    ) -> Result<String, String> {
        let slot = match signal {
            Signal::Master => 0,
            Signal::Track(index) => index + 1,
            Signal::Explicit(tap) => {
                let slot = self.manifest.artifacts.len();
                self.manifest.artifacts.push(ManifestArtifact {
                    file: None,
                    source: RenderSource {
                        tap: tap.kind,
                        bus: (tap.kind == RenderTap::BusOutput).then(|| tap.target.clone()),
                        detector: (tap.kind == RenderTap::DetectorInput)
                            .then(|| tap.target.clone()),
                        stage: tap.stage.as_ref().map(|stage| stage.provenance.clone()),
                        owner_id: Some(tap.owner),
                        track_index: None,
                        validity: if tap.muted {
                            RenderValidity::Muted
                        } else {
                            RenderValidity::Absent
                        },
                        outputs: Vec::new(),
                        attribution_limits: Vec::new(),
                        mix_sum_member: false,
                    },
                    output_sha256: None,
                    encoded_bytes: None,
                    dependencies: Some(self.explicit.next().ok_or("Missing tap dependencies")?),
                });
                slot
            }
        };
        let artifact = self
            .manifest
            .artifacts
            .get_mut(slot)
            .ok_or("Missing range clock source")?;
        if matches!(signal, Signal::Track(index) if artifact.source.track_index != Some(index))
            || artifact.file.is_some()
        {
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
        if let Some(dependencies) = &mut artifact.dependencies {
            dependencies.limit_media(self.remaining_media);
            self.remaining_media -= dependencies.media.len();
        }
        artifact.source.validity = if self.manifest.context.partial_render {
            RenderValidity::Partial
        } else if artifact.source.validity == RenderValidity::Muted {
            RenderValidity::Muted
        } else if silent {
            RenderValidity::Silent
        } else {
            RenderValidity::Present
        };
        let clock = self
            .manifest
            .clock_for(&self.manifest.artifacts[slot])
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
        let mut manifest = self.manifest;
        for entry in &mut manifest.artifacts {
            if entry.file.is_none() {
                entry.dependencies = None;
            }
        }
        let digest = render_clock::write(&files.stage_metadata(&path), &manifest)?;
        Ok((path, digest))
    }
}
