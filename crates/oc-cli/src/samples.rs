//! Sample tools can address one unambiguous source window. Preserve the
//! definition and placement separately when publishing an edit.
use crate::project;
use anyhow::{Result, anyhow, bail, ensure};
use oc_dsl::{
    ast,
    authored::{
        self, ClipContent, ClipOffset, PlacedContent, Project, SampleClip, lowering::instance_key,
    },
    units::ExactDecimal,
};
use oc_engine::{
    vocal_analysis,
    vocal_tune::{self, AppliedTune, BakeKey, BakedMedia},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

fn window_error(name: &str) -> anyhow::Error {
    anyhow::Error::from(authored::lowering::LowerError::NotYetPlayable {
        owner: name.to_owned(),
        form: oc_dsl::error::PlaybackGap::ClipSource,
    })
    .context("Expected one untrimmed, unprocessed source window")
}

/// Include muted takes during measurement. A tune is a pending decision
/// evaluated against the uncorrected source, never part of the input audio.
pub fn measurement(project: &Project) -> Result<ast::Project> {
    let mut input = project.clone();
    let mut names = HashMap::new();
    let by_id: HashMap<_, _> = input
        .clips
        .iter()
        .enumerate()
        .map(|(i, c)| (Some(c.id), i))
        .collect();
    for row in &mut input.tracks {
        let row = row.make_mut();
        row.muted = false;
        for placement in &mut row.placements {
            placement.muted = false;
            let clip = match &mut placement.content {
                PlacedContent::Shared(r) => {
                    &mut input.clips[*by_id
                        .get(&r.id)
                        .ok_or_else(|| anyhow!("Unknown clip {}", r.name))?]
                }
                PlacedContent::Inline(d) => d,
            }
            .make_mut();
            if let ClipContent::Sample(sample) = &mut clip.content {
                if placement.loop_length.is_some()
                    || names
                        .insert(
                            instance_key(&clip.name, "sample"),
                            (clip.name.clone(), row.name.clone()),
                        )
                        .is_some()
                {
                    return Err(window_error(&clip.name));
                }
                sample.tune = None;
                sample.harmonies.clear();
            }
        }
    }
    let mut score = input.lower()?;
    for clip in score.audio_clips_mut() {
        let (name, row) = names
            .get(&clip.track)
            .ok_or_else(|| anyhow!("Missing sample identity"))?;
        clip.name = name.clone();
        clip.track = row.clone();
    }
    Ok(score)
}

fn sample_mut<'a>(
    project: &'a mut Project,
    name: &str,
) -> Result<(&'a mut SampleClip, &'a mut Option<ClipOffset>)> {
    let placement = project
        .tracks
        .iter_mut()
        .flat_map(|t| &mut t.make_mut().placements)
        .find(|p| match &p.content {
            PlacedContent::Inline(c) => c.name == name,
            PlacedContent::Shared(r) => r.name == name,
        })
        .ok_or_else(|| anyhow!("Sample '{name}' has no placement"))?;
    let clip = match &mut placement.content {
        PlacedContent::Shared(r) => project
            .clips
            .iter_mut()
            .find(|c| Some(c.id) == r.id)
            .ok_or_else(|| anyhow!("Unknown clip {name}"))?,
        PlacedContent::Inline(c) => c,
    };
    let ClipContent::Sample(sample) = &mut clip.make_mut().content else {
        bail!("Expected a sample clip")
    };
    Ok((sample, &mut placement.offset))
}

/// Alignment analyzes raw media. A new take correction replaces its
/// absolute trim and stretch. A reference must play at
/// the source clock and polarity being measured.
pub fn check_alignment_source(
    project: &Project,
    clip: &ast::AudioClip,
    reference: bool,
) -> Result<()> {
    // Lowering combines stretch and speed. Writing that effective ratio
    // back as stretch would apply the authored speed a second time.
    let has_speed = project.definitions().any(|definition| {
        definition.name == clip.name
            && matches!(&definition.content, ClipContent::Sample(s) if s.speed.unwrap_or(1.0) != 1.0)
    });
    if clip.source_slice.is_some() || clip.stretch_mode == ast::StretchMode::Varispeed || has_speed
    {
        bail!(
            "Cannot align sample '{}': alignment measures the original file. Remove source_range, reverse playback, speed changes and keep_pitch: false before aligning.",
            clip.name
        );
    }
    if (reference && (clip.offset_seconds != 0.0 || clip.stretch != 1.0 || clip.invert))
        || clip.stereo_offset_seconds != 0.0
        || clip.reverse
        || clip.bypass_processing
        || clip.tempo_follow
        || clip.pitch != 0.0
        || clip.formant != 0.0
        || !clip.warp_markers.is_empty()
        || clip.loop_seconds != 0.0
    {
        return Err(window_error(&clip.name));
    }
    Ok(())
}

pub fn update_alignment(
    project: &mut Project,
    before: &ast::AudioClip,
    after: &ast::AudioClip,
    rate: u32,
) -> Result<()> {
    let (sample, offset) = sample_mut(project, &before.name)?;
    if before.invert != after.invert {
        sample.invert = Some(after.invert);
    }
    if before.stretch != after.stretch {
        sample.stretch = (after.stretch != 1.0).then_some(after.stretch);
    }
    if before.offset_seconds != after.offset_seconds {
        // Store bounded microseconds. Verify the requested playback frame
        // before accepting the floating-point alignment estimate.
        let frames = |seconds: f64| (seconds * f64::from(rate)).round();
        let seconds = ExactDecimal::parse_decimal(&format!("{:.6}", after.offset_seconds))?;
        ensure!(
            frames(seconds.to_f64()) == frames(after.offset_seconds),
            "Alignment would change the requested start frame"
        );
        *offset = (after.offset_seconds != 0.0).then_some(ClipOffset::Seconds(seconds));
    }
    Ok(())
}

fn directory(path: &Path) -> Result<PathBuf> {
    Ok(path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?)
}

pub fn apply(
    input: &Path,
    selector: &str,
    rate: u32,
    output: Option<&Path>,
) -> Result<AppliedTune> {
    let mut authored = project::read(input)?;
    let root = directory(input)?;
    if let Some(output) = output {
        ensure!(
            root == directory(output)?,
            "The baked project must live next to the source project"
        );
    }
    let score = measurement(&authored)?;
    let clip = vocal_analysis::resolve_clip(&score, selector).map_err(anyhow::Error::msg)?;
    let (sample, offset) = sample_mut(&mut authored, &clip.name)?;
    let settings = sample
        .tune
        .take()
        .ok_or_else(|| anyhow!("Sample '{}' has no tune: block", clip.name))?;
    if offset.is_some()
        || clip.stereo_offset_seconds != 0.0
        || !sample.supports_vocal_window()
        || !sample.harmonies.is_empty()
    {
        return Err(window_error(&clip.name));
    }
    let tune = settings.to_score_clip(&clip.name);
    let analyze = |clip: &ast::AudioClip| {
        vocal_analysis::analyze_clip(&score, clip, rate, Some(&root), &Default::default(), None)
            .map_err(anyhow::Error::msg)
    };
    let analysis = analyze(clip)?;
    let reference = tune
        .reference
        .as_deref()
        .map(|s| {
            let target = vocal_analysis::resolve_clip(&score, s).map_err(anyhow::Error::msg)?;
            ensure!(
                target.name == s && s != clip.name,
                "Invalid reference sample"
            );
            analyze(target)
        })
        .transpose()?;
    let resolved =
        vocal_tune::resolve_tune_with_reference(&score, clip, &tune, &analysis, reference.as_ref())
            .map_err(anyhow::Error::msg)?;
    let mut result = AppliedTune {
        resolved,
        baked: None,
        report: None,
        time: None,
        project_out: None,
    };
    let Some(output) = output else {
        return Ok(result);
    };
    let (key, window) = vocal_analysis::clip_stereo_playback(&score, clip, rate, Some(&root))
        .map_err(anyhow::Error::msg)?;
    ensure!(
        key.stamp() == analysis.key.stamp(),
        "The input changed during analysis"
    );
    let bake = BakeKey::for_resolved(&result.resolved, &tune, reference.as_ref().map(|r| &r.key))
        .map_err(anyhow::Error::msg)?;
    let stem = output
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("Missing output project name"))?;
    let relative = PathBuf::from(format!("{stem}.vocal"))
        .join(bake.dir_name())
        .join(bake.file_name(&clip.name));
    let path = root.join(&relative);
    let mut checked = root.clone();
    for part in &relative {
        checked.push(part);
        match checked.symlink_metadata() {
            Ok(meta) => ensure!(!meta.is_symlink(), "Bake path contains a symbolic link"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    let file = relative.to_string_lossy().replace('\\', "/");
    sample.sample = file.clone();
    project::canonical(&authored)?;
    let frames = window.len() / 2;
    let from_cache = path.try_exists()?;
    let samples = if from_cache {
        ensure!(
            path.canonicalize()?.starts_with(&root),
            "Bake path escapes the project"
        );
        let mut reader = oc_audio::wav::open_reader(&path)?;
        ensure!(
            reader.spec().sample_rate == rate
                && reader.spec().channels == 2
                && reader.spec().bits_per_sample == 32
                && reader.duration() as usize == frames,
            "Invalid cached bake"
        );
        oc_engine::wav::read_stereo_window(&mut reader, 0..frames).map_err(anyhow::Error::msg)?
    } else {
        let outcome = vocal_tune::shift_window(
            rate,
            &window,
            &tune,
            &result.resolved,
            &analysis.analysis.notes,
        )
        .map_err(anyhow::Error::msg)?;
        result.report = Some(outcome.report);
        result.time = outcome.time;
        outcome.samples
    };
    vocal_tune::measure_timing(&window, &samples, rate, &mut result.resolved);
    if !from_cache {
        let directory = path.parent().expect("bake directory");
        std::fs::create_dir_all(directory)?;
        ensure!(
            directory.canonicalize()?.starts_with(&root),
            "Bake path escapes the project"
        );
        let staged = tempfile::NamedTempFile::new_in(directory)?;
        oc_engine::wav::write_stereo_f32_wav(staged.path(), &samples, rate)
            .map_err(anyhow::Error::msg)?;
        staged.as_file().sync_all()?;
        staged.persist_noclobber(&path)?;
    }
    if let Err(error) = project::write(output, &authored) {
        if !from_cache {
            std::fs::remove_file(&path)?;
        }
        return Err(error);
    }
    result.baked = Some(BakedMedia {
        file,
        path,
        frames,
        sample_rate: rate,
        from_cache,
    });
    result.project_out = Some(output.to_owned());
    Ok(result)
}
