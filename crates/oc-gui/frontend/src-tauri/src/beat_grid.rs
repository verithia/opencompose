//! Where the beat grid `analyze_notes` reports comes from.
//!
//! Precedence: an explicit tempo/time_signature argument, the sidecar a
//! `render_range` output carries, an explicit `project` path, then the engine
//! default. Every origin but the arguments leaves a warning naming it.

use oc_engine::note_analysis::BeatGrid;

pub(crate) struct Resolved {
    pub grid: BeatGrid,
    pub warnings: Vec<String>,
}

#[derive(Clone, PartialEq)]
enum GridOrigin {
    Argument,
    /// The sidecar a `render_range` output carries.
    Render,
    Project(String),
    Default,
}

pub(crate) fn resolve(
    path: &str,
    tempo_arg: Option<f64>,
    signature_arg: Option<String>,
    project_arg: Option<String>,
) -> Result<Resolved, String> {
    // An explicit grid is independent of any sidecar or project on disk.
    let inferred = if tempo_arg.is_some() && signature_arg.is_some() {
        None
    } else if let Some(render) = crate::render_grid::read(std::path::Path::new(path)) {
        Some((render, GridOrigin::Render))
    } else if let Some(project_path) = project_arg {
        let limits = oc_dsl::source_map::SourceLimits::default();
        let limit = limits
            .document
            .max_encoded_bytes
            .min(limits.document.max_decoded_bytes);
        let bytes = oc_audio::bounded_file::read_regular_file(
            std::path::Path::new(&project_path),
            limit,
        )
        .map_err(|error| match error {
            oc_audio::bounded_file::ReadError::Io(_, message) => {
                format!("could not read project '{project_path}': {message}")
            }
            oc_audio::bounded_file::ReadError::Invalid(_) => format!(
                "could not read project '{project_path}': expected a stable regular file of at most {limit} bytes"
            ),
        })?;
        // Reading the opening clock does not require playable media or devices.
        let text = std::str::from_utf8(&bytes)
            .map_err(|error| format!("could not parse project '{project_path}': {error}"))?;
        let properties = oc_dsl::parser::parse_project_clock(text, limits)
            .map_err(|error| format!("could not parse project '{project_path}': {error}"))?;
        Some((
            crate::render_grid::RenderGrid::from_properties(&properties),
            GridOrigin::Project(project_path),
        ))
    } else {
        None
    };
    let default = oc_engine::note_analysis::BeatGrid::default();
    let (tempo, tempo_origin) = match tempo_arg {
        Some(tempo) => (tempo, GridOrigin::Argument),
        None => match &inferred {
            Some((render, origin)) => (render.tempo_bpm, origin.clone()),
            None => (default.tempo_bpm, GridOrigin::Default),
        },
    };
    let (numerator, denominator, signature_origin) = match signature_arg {
        Some(text) => {
            let (numerator, denominator) = parse_time_signature(&text)?;
            (numerator, denominator, GridOrigin::Argument)
        }
        None => match &inferred {
            Some((render, origin)) => {
                let (numerator, denominator) = parse_time_signature(&render.time_signature)?;
                (numerator, denominator, origin.clone())
            }
            None => (default.numerator, default.denominator, GridOrigin::Default),
        },
    };
    let grid = BeatGrid {
        tempo_bpm: tempo,
        numerator,
        denominator,
    };
    grid.validate()?;

    let mut warnings = Vec::new();
    match (&tempo_origin, &signature_origin) {
        (GridOrigin::Argument, GridOrigin::Argument) => {}
        (GridOrigin::Default, GridOrigin::Default) => warnings.push(format!(
            "no tempo or time signature was given and '{path}' has no render metadata: assuming \
             the engine default {} BPM {}; pass tempo, time_signature or project so the grid \
             matches the audio",
            tempo,
            grid.time_signature()
        )),
        (left, right) if left == right => {
            let source = match left {
                GridOrigin::Render => "the render metadata written by render_range".to_owned(),
                GridOrigin::Project(path) => format!("the project '{path}'"),
                _ => unreachable!(),
            };
            warnings.push(format!(
                "the beat grid ({} BPM, {}) came from {source}; pass tempo and time_signature to \
                 override",
                tempo,
                grid.time_signature()
            ));
        }
        _ => {
            if tempo_origin != GridOrigin::Argument {
                warnings.push(grid_assumption(
                    "tempo",
                    &format!("{tempo} BPM"),
                    &tempo_origin,
                ));
            }
            if signature_origin != GridOrigin::Argument {
                warnings.push(grid_assumption(
                    "time signature",
                    &grid.time_signature(),
                    &signature_origin,
                ));
            }
        }
    }
    if tempo_origin == GridOrigin::Default
        && let Some(assumption) = warnings.first_mut()
    {
        assumption.push_str(
            ". For pulse evidence, call audio_analyze with a beat_grid passage and confirm the meter and downbeat before applying a grid.",
        );
    }
    if let Some((render, source)) = &inferred
        && (render.tempo_changes > 0 || render.meter_changes > 0)
    {
        warnings.push(format!(
            "{} has {} tempo change(s) and {} time-signature change(s); the beat grid is constant, \
             so beats and bars are exact only while the opening grid holds",
            match source {
                GridOrigin::Render => "the render's project".to_owned(),
                GridOrigin::Project(path) => format!("the project '{path}'"),
                _ => unreachable!(),
            },
            render.tempo_changes,
            render.meter_changes
        ));
    }
    Ok(Resolved { grid, warnings })
}

fn grid_assumption(field: &str, value: &str, origin: &GridOrigin) -> String {
    let argument = field.replace(' ', "_");
    match origin {
        GridOrigin::Render => format!(
            "the {field} {value} came from the render metadata written by render_range; pass \
             {argument} to override"
        ),
        GridOrigin::Project(path) => format!(
            "the {field} {value} came from the project '{path}'; pass {argument} to override"
        ),
        GridOrigin::Default => format!(
            "the {field} was assumed to be {value} (the engine default; no {argument} argument and \
             no render metadata); pass {argument} to override"
        ),
        GridOrigin::Argument => unreachable!(),
    }
}

/// `4/4`, `3/4`, `6/8` into a meter the engine clock accepts.
fn parse_time_signature(text: &str) -> Result<(u8, u8), String> {
    let (numerator, denominator) = text
        .split_once('/')
        .ok_or_else(|| format!("time_signature must look like \"4/4\", got '{text}'"))?;
    let numerator = numerator
        .trim()
        .parse::<u8>()
        .map_err(|_| format!("time_signature numerator must be a number, got '{text}'"))?;
    let denominator = denominator
        .trim()
        .parse::<u8>()
        .map_err(|_| format!("time_signature denominator must be a number, got '{text}'"))?;
    Ok((numerator, denominator))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_grid::{self, RenderGrid};

    #[test]
    fn an_authored_clock_fills_only_the_missing_field_without_loading_media() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("range.wav");
        let path = wav.to_str().unwrap();
        let project = dir.path().join("grid.ocp");
        std::fs::write(
            &project,
            r#"@track drums
  @clip hit [1:1 - 2:1] | sample: "missing.wav"
@project // Clock follows the track declaration.
  tempo: 110
    @2:1 80
  time_signature: 4/4
    @3:1 7/8
"#,
        )
        .unwrap();
        std::fs::write(render_grid::sidecar_path(&wav), "malformed").unwrap();
        let project_path = Some(project.to_string_lossy().into_owned());
        let result = resolve(path, Some(90.0), None, project_path.clone()).unwrap();
        assert_eq!(result.grid.tempo_bpm, 90.0);
        assert_eq!(result.grid.time_signature(), "4/4");
        assert_eq!(result.warnings.len(), 2);

        let result = resolve(path, None, Some("3/4".into()), project_path).unwrap();
        assert_eq!(result.grid.tempo_bpm, 110.0);
        assert_eq!(result.grid.time_signature(), "3/4");
        assert_eq!(result.warnings.len(), 2);
    }

    #[test]
    fn a_score_clock_is_read_without_lowering_or_loading_its_clips() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("range.wav");
        let project = dir.path().join("grid.ocp");
        let source = r#"@ocp "0.2.0"
@project "Score clock" | tempo: 105, time_signature: 6/8
  automation_normalization: 2
@audio_clip hit [1:1 - 2:1] | track: drums
  file: "missing.wav"
@track drums | instrument: audio/clip
"#;
        assert!(oc_dsl::parse(source).is_ok());
        std::fs::write(&project, source).unwrap();
        let result = resolve(
            wav.to_str().unwrap(),
            None,
            None,
            Some(project.to_string_lossy().into_owned()),
        )
        .unwrap();
        assert_eq!(result.grid.tempo_bpm, 105.0);
        assert_eq!(result.grid.time_signature(), "6/8");
    }

    #[test]
    fn malformed_project_headers_do_not_supply_grid_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("range.wav");
        let project = dir.path().join("grid.ocp");
        for source in [
            "@project\n  tempo: invalid\n@track drums\n",
            "@project\n  time_signature: 256/4\n@track drums\n",
            "@project\n  tempo: 120\n  tempo: 100\n@track drums\n",
            "@project\n  time_signature: 4/4\n    @2:2 3/4\n@track drums\n",
            "@project\n  tempo: 120\n@track drums\n@project\n  tempo: 105\n",
        ] {
            std::fs::write(&project, source).unwrap();
            let error = resolve(
                wav.to_str().unwrap(),
                None,
                None,
                Some(project.to_string_lossy().into_owned()),
            )
            .err()
            .unwrap();
            assert!(error.contains("could not parse project"), "{error}");
        }
    }

    #[test]
    fn only_missing_grid_fields_use_their_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("range.wav");
        let path = wav.to_str().unwrap();
        let missing = Some(
            dir.path()
                .join("missing.ocp")
                .to_string_lossy()
                .into_owned(),
        );
        let mut grid = RenderGrid {
            tempo_bpm: 96.0,
            time_signature: "invalid".into(),
            tempo_changes: 0,
            meter_changes: 0,
        };
        render_grid::write(&wav, &grid);
        let result = resolve(path, None, Some("3/4".into()), missing.clone()).unwrap();
        assert_eq!(result.grid.tempo_bpm, 96.0);
        assert_eq!(result.grid.time_signature(), "3/4");
        assert_eq!(result.warnings.len(), 1);
        grid.time_signature = "6/8".into();
        render_grid::write(&wav, &grid);
        let result = resolve(path, Some(120.0), None, missing.clone()).unwrap();
        assert_eq!(result.grid.tempo_bpm, 120.0);
        assert_eq!(result.grid.time_signature(), "6/8");
        assert_eq!(result.warnings.len(), 1);
        let mut bytes = serde_json::to_vec(&grid).unwrap();
        bytes.resize(render_grid::MAX_GRID_BYTES, b' ');
        std::fs::write(render_grid::sidecar_path(&wav), &bytes).unwrap();
        assert_eq!(render_grid::read(&wav), Some(grid));
        bytes.push(b' ');
        std::fs::write(render_grid::sidecar_path(&wav), bytes).unwrap();
        assert!(render_grid::read(&wav).is_none());
        assert!(resolve(path, Some(120.0), None, missing).is_err());
    }
}
