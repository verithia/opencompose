//! Sample tools can address one unambiguous source window. Preserve the
//! definition and placement separately when publishing an edit.
use crate::project;
use anyhow::{Result, anyhow, bail, ensure};
use oc_dsl::{
    ast::{self, VocalTune, VocalTuneNote},
    authored::{
        self, ClipContent, ClipOffset, PlacedContent, Project, SampleClip,
        lowering::{ScorePurpose, instance_key},
    },
    position::Position,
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

fn tune_window(name: &str, sample: &SampleClip, has_offset: bool) -> Result<()> {
    if has_offset
        || sample.stretch.unwrap_or(1.0) != 1.0
        || sample.pitch.is_some()
        || sample.formant.is_some()
        || sample.invert == Some(true)
        || sample.bypass_processing == Some(true)
        || sample.source_range.is_some()
        || sample.speed.is_some()
        || sample.reverse == Some(true)
        || !sample.warp.is_empty()
    {
        return Err(window_error(name));
    }
    Ok(())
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
        row.muted = false;
        for placement in &mut row.placements {
            placement.muted = false;
            let clip = match &mut placement.content {
                PlacedContent::Shared(r) => {
                    &mut input.clips[*by_id
                        .get(&r.id)
                        .ok_or_else(|| anyhow!("Unknown clip {}", r.name))?]
                }
                PlacedContent::Inline(d) => d.as_mut(),
            };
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
        .flat_map(|t| &mut t.placements)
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
        PlacedContent::Inline(c) => c.as_mut(),
    };
    let ClipContent::Sample(sample) = &mut clip.content else {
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

fn tune(name: &str, input: &authored::Tune) -> VocalTune {
    let defaults = VocalTune::default();
    VocalTune {
        name: format!("{name}_tune"),
        clip: Some(name.to_owned()),
        track: None,
        scale: match input.scale {
            Some(authored::Scale::Key(key)) => Some(key),
            _ => None,
        },
        snap: input.snap.unwrap_or(defaults.snap),
        reference: input.reference.clone(),
        snap_cap_cents: input.cap.unwrap_or(defaults.snap_cap_cents),
        snap_window_cents: input.window.unwrap_or(defaults.snap_window_cents),
        max_move_seconds: input
            .max_move
            .map_or(defaults.max_move_seconds, ExactDecimal::to_f64),
        amount: input.settings.amount.unwrap_or(defaults.amount),
        retune_seconds: input
            .settings
            .retune
            .map_or(defaults.retune_seconds, ExactDecimal::to_f64),
        formant_cents: input.settings.formant.unwrap_or(defaults.formant_cents),
        vibrato: input.settings.vibrato.unwrap_or(defaults.vibrato),
        notes: input
            .notes
            .iter()
            .map(|n| VocalTuneNote {
                at: n.at.to_f64(),
                authored_position: Some(Box::new(Position::from_seconds(n.at))),
                target: n.target,
                amount: n.settings.amount,
                retune_seconds: n.settings.retune.map(ExactDecimal::to_f64),
                formant_cents: n.settings.formant,
                start_seconds: n.start.map(ExactDecimal::to_f64),
                length: n.length,
                vibrato: n.settings.vibrato,
                bypass: n.bypass.unwrap_or_default(),
            })
            .collect(),
    }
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
    tune_window(
        &clip.name,
        sample,
        offset.is_some() || clip.stereo_offset_seconds != 0.0,
    )?;
    let tune = tune(&clip.name, &settings);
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

/// The engine's tune coordinates are relative to the measured window.
/// Only a single untrimmed, unwarped placement shares original-file time.
pub fn render(
    project: &Project,
    purpose: ScorePurpose,
    capabilities: &oc_dsl::authored::validation::Capabilities,
) -> Result<ast::Project> {
    let (score, ()) = render_with_tuning(project, |project| {
        Ok((project.lower_with_capabilities(purpose, capabilities)?, ()))
    })?;
    Ok(score)
}

pub fn render_stems(
    project: &Project,
    capabilities: &oc_dsl::authored::validation::Capabilities,
) -> Result<(ast::Project, oc_engine::render::StemGroups)> {
    render_with_tuning(project, |project| {
        Ok(oc_engine::render::StemGroups::lower(project, capabilities)?)
    })
}

fn render_with_tuning<T>(
    project: &Project,
    lower: impl FnOnce(&Project) -> Result<(ast::Project, T)>,
) -> Result<(ast::Project, T)> {
    if !project
        .definitions()
        .any(|c| matches!(&c.content,ClipContent::Sample(s) if s.tune.is_some()))
    {
        return lower(project);
    }
    let mut playback = project.clone();
    let mut tunes = Vec::new();
    let mut windows = HashMap::new();
    for placement in project.tracks.iter().flat_map(|r| &r.placements) {
        let name = match &placement.content {
            PlacedContent::Shared(r) => &r.name,
            PlacedContent::Inline(c) => &c.name,
        };
        let ambiguous = placement.loop_length.is_some()
            || placement.offset.is_some()
            || placement.stereo_offset.is_some();
        windows
            .entry(name.as_str())
            .and_modify(|bad| *bad = true)
            .or_insert(ambiguous);
    }
    let mut definitions = playback.clips.iter_mut().chain(
        playback
            .tracks
            .iter_mut()
            .flat_map(|r| &mut r.placements)
            .filter_map(|p| match &mut p.content {
                PlacedContent::Inline(c) => Some(c.as_mut()),
                _ => None,
            }),
    );
    for c in &mut definitions {
        let ClipContent::Sample(s) = &mut c.content else {
            continue;
        };
        let Some(settings) = s.tune.take() else {
            continue;
        };
        let Some(ambiguous) = windows.get(c.name.as_str()) else {
            continue;
        };
        tune_window(&c.name, s, *ambiguous)?;
        if let Some(reference) = &settings.reference
            && (reference == &c.name || windows.get(reference.as_str()) != Some(&false))
        {
            return Err(window_error(reference));
        }
        tunes.push((instance_key(&c.name, "sample"), tune(&c.name, &settings)));
    }
    let (mut score, metadata) = lower(&playback)?;
    let mut clips = HashMap::new();
    for clip in score.audio_clips_mut() {
        clips
            .entry(clip.track.clone())
            .or_insert_with(Vec::new)
            .push(clip.name.clone());
    }
    for (key, mut settings) in tunes {
        let Some(names) = clips.get(&key) else {
            continue;
        };
        let [name] = names.as_slice() else {
            bail!("Tuning needs one playback window")
        };
        settings.clip = Some(name.clone());
        if let Some(reference) = &mut settings.reference {
            let Some([target]) = clips
                .get(&instance_key(reference, "sample"))
                .map(Vec::as_slice)
            else {
                bail!("Tuning needs a single reference window")
            };
            *reference = target.clone();
        }
        score.properties.vocal_tunes.push(settings);
    }
    oc_dsl::validate(&score).map_err(|errors| anyhow!("Invalid tuning: {errors:?}"))?;
    Ok((score, metadata))
}
