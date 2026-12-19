//! File-only stem export retains physical taps for one graph block at a time.

use super::*;
use crate::clip_pcm::{ClipPcm, ScratchLease};
use crate::render_cancel::{self, RenderError};
use crate::render_memory::PcmBudget;
use std::borrow::Cow;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::ops::Range;
use std::sync::{Arc, Mutex};

pub struct StemFileExportOptions<'a> {
    pub directory: &'a Path,
    pub song: &'a str,
    pub render: RenderOptions<'a>,
    pub selection: crate::graph::StemCaptureSelection,
    pub spec: EncodeSpec,
    pub publication: StemPublicationOptions<'a>,
}

pub struct StemFileExportReceipt {
    pub publication: StemPublicationReceipt,
    pub stems: usize,
    pub frames: usize,
}

/// Use the normal stem renderer and staged publisher. Compatible oversized
/// exports can spool their taps and read one completed stem at a time.
pub fn render_stems_to_files(
    project: &Project,
    soundfont: &Path,
    plugins: &mut HashMap<String, ClapInstance>,
    groups: Option<&StemGroups>,
    options: StemFileExportOptions<'_>,
) -> Result<StemFileExportReceipt, RenderError> {
    let StemFileExportOptions {
        directory,
        song,
        render,
        selection,
        spec,
        publication,
    } = options;
    let cancel = render.cancel.clone();
    let spool = Arc::new(Mutex::new(None::<StemSpool>));
    let writer = Arc::clone(&spool);
    let owned_groups = groups.cloned();
    let sink_cancel = cancel.clone();
    let sink = Box::new(
        move |project: &Project,
              frames: Range<usize>,
              total,
              capture: &mut crate::graph::StemCapture| {
            let stems =
                super::stem_buffers(project, capture, frames.len() * 2, owned_groups.as_ref());
            let mut writer = writer.lock().map_err(|_| "Cannot access the stem spool")?;
            if writer.is_none() {
                *writer = Some(StemSpool::new(&stems, total)?);
            }
            writer.as_mut().ok_or("Missing stem spool")?.append(
                frames,
                &stems,
                sink_cancel.as_ref(),
            )
        },
    );
    let (export, captured_in_memory) = super::render_stems_core(
        project,
        soundfont,
        plugins,
        render,
        selection,
        groups,
        Some(sink),
    )?;
    let spool = spool
        .lock()
        .map_err(|_| RenderError::Message("Cannot access the stem spool".into()))?
        .take();
    let frames = export.mix.len() / 2;
    let (receipt, stems) = if let Some(spool) = spool {
        if spool.frames != frames {
            return Err(RenderError::Message(
                "Stem capture length differs from the mix".into(),
            ));
        }
        let pcm = spool.finish().map_err(RenderError::Message)?;
        let count = pcm.stems.len();
        let receipt = super::write_stem_buffers(
            project,
            directory,
            song,
            &export,
            pcm.read(),
            spec,
            publication,
            cancel.as_ref(),
        );
        (receipt, count)
    } else if captured_in_memory {
        let receipt = super::write_stem_buffers(
            project,
            directory,
            song,
            &export,
            export.stems.iter().map(|stem| Ok(Cow::Borrowed(stem))),
            spec,
            publication,
            cancel.as_ref(),
        );
        (receipt, export.stems.len())
    } else {
        return Err(RenderError::Message(
            "render completed without stem capture".into(),
        ));
    };
    let publication = receipt.map_err(|error| {
        if error == render_cancel::CANCELLED_MESSAGE {
            RenderError::Cancelled
        } else {
            RenderError::Message(error)
        }
    })?;
    Ok(StemFileExportReceipt {
        publication,
        stems,
        frames,
    })
}

struct StemSpool {
    file: File,
    stems: Vec<StemExportBuffer>,
    frames: usize,
    written: usize,
    lease: ScratchLease,
    directory: tempfile::TempDir,
}

impl StemSpool {
    fn new(stems: &[StemExportBuffer], frames: usize) -> Result<Self, String> {
        let mut memory = PcmBudget::default();
        memory.stereo(frames, 1 + usize::from(!stems.is_empty()))?;
        let bytes = (frames as u64)
            .checked_mul(stems.len() as u64)
            .and_then(|frames| frames.checked_mul(size_of::<[f32; 2]>() as u64))
            .ok_or("Stem spool length overflow")?;
        let directory = tempfile::tempdir().map_err(io_error)?;
        let lease =
            crate::render_cache::render_disk_pool().reserve_on_volume(directory.path(), bytes)?;
        let file = tempfile::tempfile_in(directory.path()).map_err(io_error)?;
        let stems = stems
            .iter()
            .map(|stem| StemExportBuffer {
                role: stem.role,
                name: stem.name.clone(),
                output: stem.output.clone(),
                mix_sum_member: stem.mix_sum_member,
                samples: Vec::new(),
            })
            .collect();
        Ok(Self {
            file,
            stems,
            frames,
            written: 0,
            lease,
            directory,
        })
    }

    fn append(
        &mut self,
        frames: Range<usize>,
        block: &[StemExportBuffer],
        cancel: Option<&render_cancel::CancelToken>,
    ) -> Result<(), String> {
        if frames.start != self.written
            || frames.end > self.frames
            || block.len() != self.stems.len()
        {
            return Err("Stem capture changed during the render".into());
        }
        for (index, (stem, expected)) in block.iter().zip(&self.stems).enumerate() {
            if render_cancel::stopped(cancel) {
                return Err(render_cancel::cancelled());
            }
            if stem.name != expected.name
                || stem.role != expected.role
                || stem.output != expected.output
                || stem.mix_sum_member != expected.mix_sum_member
                || stem.samples.len() != frames.len() * 2
            {
                return Err("Stem capture changed during the render".into());
            }
            let position = (index as u64 * self.frames as u64 + frames.start as u64)
                * size_of::<[f32; 2]>() as u64;
            self.file
                .seek(SeekFrom::Start(position))
                .map_err(io_error)?;
            self.file
                .write_all(bytemuck::cast_slice(&stem.samples))
                .map_err(io_error)?;
        }
        self.written = frames.end;
        Ok(())
    }

    fn finish(self) -> Result<SpooledStems, String> {
        if self.written != self.frames {
            return Err("Stem capture ended before the mix".into());
        }
        let frames = self
            .frames
            .checked_mul(self.stems.len())
            .ok_or("Stem spool length overflow")?;
        Ok(SpooledStems {
            pcm: ClipPcm::temporary_file(self.file, frames, 0, self.lease),
            stems: self.stems,
            frames: self.frames,
            _directory: self.directory,
        })
    }
}

struct SpooledStems {
    pcm: ClipPcm,
    stems: Vec<StemExportBuffer>,
    frames: usize,
    _directory: tempfile::TempDir,
}

impl SpooledStems {
    fn read(&self) -> impl Iterator<Item = Result<Cow<'_, StemExportBuffer>, String>> {
        self.stems.iter().enumerate().map(|(index, stem)| {
            let start = index * self.frames;
            let mut stem = stem.clone();
            stem.samples = self.pcm.window(start..start + self.frames)?;
            Ok(Cow::Owned(stem))
        })
    }
}

fn io_error(error: std::io::Error) -> String {
    format!("Cannot spool stem audio: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_spill_preserves_stem_file_pcm_order_and_manifest() {
        let root = tempfile::tempdir().unwrap();
        let project = oc_dsl::parse("@project").unwrap();
        let stems = [
            (StemRole::Track, "lead", 0.125_f32),
            (StemRole::Bus, "room", 0.25),
        ]
        .map(|(role, name, level)| StemExportBuffer {
            role,
            name: name.into(),
            output: Some("master".into()),
            mix_sum_member: true,
            samples: vec![level, -level, level * 2.0, -level * 2.0],
        });
        let mut spool = StemSpool::new(&stems, 2).unwrap();
        for frame in 0..2 {
            let block = stems.clone().map(|mut stem| {
                stem.samples = stem.samples[frame * 2..frame * 2 + 2].to_vec();
                stem
            });
            spool.append(frame..frame + 1, &block, None).unwrap();
        }
        let spool = spool.finish().unwrap();
        let temporary = spool._directory.path().to_path_buf();
        let export = StemsExport {
            mix: vec![0.375, -0.375, 0.75, -0.75],
            stems: stems.into(),
            sample_rate: 8000,
            loudness: None,
        };
        let plain = root.path().join("memory");
        let streamed = root.path().join("disk");
        let spec = EncodeSpec::for_project(&project, 8000);
        let publication = || StemPublicationOptions {
            manifest: StemManifestOptions {
                analyze_levels: false,
            },
            mix_output: None,
        };
        write_stems_export_batch(&project, &plain, "mix", &export, spec, publication()).unwrap();
        write_stem_buffers(
            &project,
            &streamed,
            "mix",
            &export,
            spool.read(),
            spec,
            publication(),
            None,
        )
        .unwrap();
        for file in std::fs::read_dir(&plain).unwrap() {
            let file = file.unwrap();
            assert_eq!(
                std::fs::read(file.path()).unwrap(),
                std::fs::read(streamed.join(file.file_name())).unwrap()
            );
        }
        drop(spool);
        assert!(!temporary.exists());
    }
}
