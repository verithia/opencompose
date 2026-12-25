//! Semantic validation for OpenCompose ASTs.

use crate::address::{
    Address, AddressErrorKind, CanonicalEffect, CanonicalOutput, CanonicalOwner,
    CanonicalParameter, CanonicalPoint, CanonicalRouteDestination, CanonicalSidechainOwner,
    CanonicalTarget, EffectSelector, MixCanonical, MixControl, ParameterIdentity, RouteDestination,
    RouteEntry, RouteScope, RouteTap, SidechainOwner,
};
use crate::ast::*;
use crate::diagnostics::{
    DiagnosticSubject, ValidationDiagnostic, ValidationReport, ValidationWarning,
    ValidationWarningKind,
};
use crate::error::{
    PlaybackGap, RouteMapErrorKind, RouteTargetErrorKind, UnsupportedControlKind,
    UnsupportedControlReason, ValidationError,
};
use crate::source_map::{EventContainer, ReferenceKind, SourceOwner, SourcePart, SourceSubject};
use crate::timing::PROJECT_TEMPO_BPM;
mod diagnostics;
mod scoped;
use diagnostics::Emissions;
pub use scoped::ScoreValidation;
use std::collections::{HashMap, HashSet};

/// Validate a project, returning every error.
pub fn validate(project: &Project) -> Result<(), Vec<ValidationError>> {
    let errors = validate_inner(project, &mut Emissions::default(), None, None);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Validate a project and return non-fatal warnings alongside errors.
pub fn validate_with_warnings(
    project: &Project,
) -> Result<Vec<ValidationWarning>, Vec<ValidationError>> {
    let report = validate_report(project);
    if report.errors.is_empty() {
        Ok(report.warnings)
    } else {
        Err(report.errors)
    }
}

/// Validate a project and keep both errors and warnings.
pub fn validate_report(project: &Project) -> ValidationReport {
    let mut warnings = Vec::new();
    let errors = validate_inner(
        project,
        &mut Emissions::default(),
        Some(&mut warnings),
        None,
    );
    ValidationReport { errors, warnings }
}

pub(crate) fn validate_diagnostics(project: &Project) -> Vec<ValidationDiagnostic> {
    let mut emissions = Emissions::enabled();
    let errors = validate_inner(project, &mut emissions, None, None);
    emissions.finish(errors)
}

fn validate_inner(
    project: &Project,
    emissions: &mut Emissions,
    warnings: Option<&mut Vec<ValidationWarning>>,
    mut units: Option<&mut scoped::Units<'_>>,
) -> Vec<ValidationError> {
    let mut errors = Vec::new();

    if let Err(error) = crate::version::resolve(project.ocp_version.as_deref()) {
        errors.push(ValidationError::InvalidValue {
            field: "@ocp".into(),
            value: error.to_string(),
        });
        return errors;
    }
    validate_project_properties(&project.properties, &mut errors);
    if let Err(error) = crate::timing::ProjectClock::new(&project.properties) {
        errors.push(ValidationError::InvalidValue {
            field: "project.clock".into(),
            value: error,
        });
    }

    let mut preset_names = HashSet::new();
    // Inheritance reads only the preset catalogue. Flat catalogues have no
    // parent edges to resolve, even when a performance comes or goes.
    if !units
        .as_ref()
        .is_some_and(|units| units.retains_preset_inheritance())
        && project
            .presets
            .iter()
            .any(|preset| preset.extends.is_some())
        && let Err(error) = crate::preset::resolve_checked(project)
    {
        let validation = ValidationError::InvalidValue {
            field: "preset.extends".into(),
            value: error.to_string(),
        };
        if let Some(index) = error.parent_reference_owner() {
            emissions.push(
                &mut errors,
                validation,
                SourceSubject {
                    owner: SourceOwner::Preset(index),
                    part: SourcePart::Reference {
                        kind: ReferenceKind::ParentPreset,
                        occurrence: 0,
                    },
                },
            );
        } else {
            errors.push(validation);
        }
    }
    for (index, preset) in project.presets.iter().enumerate() {
        if !preset_names.insert(preset.name.as_str()) {
            emissions.push(
                &mut errors,
                ValidationError::DuplicatePreset {
                    name: preset.name.clone(),
                },
                SourceSubject {
                    owner: SourceOwner::Preset(index),
                    part: SourcePart::Name,
                },
            );
        }
    }

    let mut track_names = HashSet::new();
    for (index, track) in project.tracks.iter().enumerate() {
        if !track_names.insert(track.name.as_str()) {
            emissions.push(
                &mut errors,
                ValidationError::DuplicateTrack {
                    name: track.name.clone(),
                },
                SourceSubject {
                    owner: SourceOwner::Track(index),
                    part: SourcePart::Name,
                },
            );
        }
    }

    let mut bus_names = HashSet::new();
    for (index, bus) in project.buses.iter().enumerate() {
        if !bus_names.insert(bus.name.as_str()) {
            emissions.push(
                &mut errors,
                ValidationError::DuplicateBus {
                    name: bus.name.clone(),
                },
                SourceSubject {
                    owner: SourceOwner::Bus(index),
                    part: SourcePart::Name,
                },
            );
        }
    }

    for (index, preset) in project.presets.iter().enumerate() {
        validate_preset(
            preset,
            &track_names,
            &bus_names,
            &mut errors,
            emissions,
            SourceSubject {
                owner: SourceOwner::Preset(index),
                part: SourcePart::Whole,
            },
        );
    }

    for (index, preset) in project.presets.iter().enumerate() {
        if let Some(parent) = &preset.extends
            && !preset_names.contains(parent.as_str())
        {
            emissions.push(
                &mut errors,
                ValidationError::UnknownPreset {
                    owner: format!("preset '{}'", preset.name),
                    preset: parent.clone(),
                },
                SourceSubject {
                    owner: SourceOwner::Preset(index),
                    part: SourcePart::Reference {
                        kind: ReferenceKind::ParentPreset,
                        occurrence: 0,
                    },
                },
            );
        }
    }

    let mut control_names = HashSet::new();
    for (index, source) in project.properties.control_sources.iter().enumerate() {
        if !control_names.insert(source.name.as_str()) {
            emissions.push(
                &mut errors,
                ValidationError::DuplicateControlSource {
                    name: source.name.clone(),
                },
                SourceSubject {
                    owner: SourceOwner::ControlSource(index),
                    part: SourcePart::Name,
                },
            );
        }
        validate_control_source(
            source,
            SourceOwner::ControlSource(index),
            project,
            &track_names,
            &mut errors,
            emissions,
        );
    }
    validate_control_links(
        &project.properties.control_links,
        project,
        &track_names,
        &mut errors,
        emissions,
    );
    for track in &project.tracks {
        let Some(gain) = &track.mix.control_gain else {
            continue;
        };
        if gain.source.trim().is_empty() {
            errors.push(ValidationError::InvalidValue {
                field: format!("track '{}' control", track.name),
                value: "missing control source".into(),
            });
        } else if !control_names.contains(gain.source.as_str()) {
            errors.push(ValidationError::UnknownControlSource {
                track: track.name.clone(),
                control: gain.source.clone(),
            });
        }
        if !gain.depth_db.is_finite() {
            errors.push(ValidationError::InvalidValue {
                field: format!("track '{}' control depth", track.name),
                value: gain.depth_db.to_string(),
            });
        }
    }

    let mut pattern_names = HashSet::new();
    for (index, pattern) in project.patterns.iter().enumerate() {
        if !pattern_names.insert(pattern.name.as_str()) {
            emissions.push(
                &mut errors,
                ValidationError::DuplicatePattern {
                    name: pattern.name.clone(),
                },
                SourceSubject {
                    owner: SourceOwner::Pattern(index),
                    part: SourcePart::Name,
                },
            );
        }
        validate_pattern_def(
            pattern,
            Some(SourceOwner::Pattern(index)),
            project,
            &preset_names,
            None,
            Some((SourceOwner::Pattern(index), EventContainer::Pattern, 0)),
            &mut errors,
            emissions,
        );
    }

    let track_context = TrackValidationContext {
        project,
        preset_names: &preset_names,
        pattern_names: &pattern_names,
        track_names: &track_names,
        bus_names: &bus_names,
    };
    for (index, track) in project.tracks.iter().enumerate() {
        if units.as_deref_mut().is_some_and(|units| units.reuse(index)) {
            continue;
        }
        crate::probe::record(crate::probe::Stage::ScoreUnit);
        let start = errors.len();
        validate_track(
            track,
            SourceOwner::Track(index),
            &track_context,
            &mut errors,
            emissions,
        );
        if let Some(units) = units.as_deref_mut() {
            units.validated(index, errors.len() == start);
        }
    }

    let mut audio_clip_names = HashSet::new();
    let mut audio_clips = HashMap::new();
    for (index, clip) in project.audio_clips().into_iter().enumerate() {
        if !audio_clip_names.insert(clip.name.as_str()) {
            emissions.push(
                &mut errors,
                ValidationError::DuplicateAudioClip {
                    name: clip.name.clone(),
                },
                SourceSubject {
                    owner: SourceOwner::AudioClip(index),
                    part: SourcePart::Name,
                },
            );
        }
        audio_clips.insert(clip.name.as_str(), clip);
        validate_audio_clip(
            clip,
            SourceOwner::AudioClip(index),
            &project.properties,
            &track_names,
            &mut errors,
            emissions,
        );
    }
    validate_vocal_tunes(
        &project.properties,
        &track_names,
        &audio_clips,
        &mut errors,
        emissions,
    );
    validate_vocal_harmonies(
        &project.properties,
        &track_names,
        &audio_clips,
        &mut errors,
        emissions,
    );

    for (bus_index, bus) in project.buses.iter().enumerate() {
        validate_bus(
            bus,
            bus_index,
            project,
            &track_names,
            &bus_names,
            &mut errors,
            emissions,
            SourceSubject {
                owner: SourceOwner::Bus(bus_index),
                part: SourcePart::Whole,
            },
        );
        validate_automation_lanes(
            &bus.automation,
            &bus.effects,
            &project.properties,
            &format!("bus '{}'", bus.name),
            None,
            &mut errors,
            emissions,
            SourceSubject {
                owner: SourceOwner::Bus(bus_index),
                part: SourcePart::Whole,
            },
        );
        let gain_start = errors.len();
        validate_gain_automation(
            &bus.gain_automation,
            &project.properties,
            &bus.name,
            &mut errors,
        );
        emissions.attribute(
            gain_start,
            errors.len(),
            SourceSubject {
                owner: SourceOwner::Bus(bus_index),
                part: SourcePart::Whole,
            },
        );
    }
    validate_routing_cycles(&project.buses, &mut errors, emissions);
    validate_signal_cycles(project, &track_names, &bus_names, &mut errors, emissions);

    let control_sources: HashMap<&str, &ControlSource> = project
        .properties
        .control_sources
        .iter()
        .map(|source| (source.name.as_str(), source))
        .collect();
    let route_sources = RouteSources {
        track_names: &track_names,
        bus_names: &bus_names,
        control_sources: &control_sources,
    };
    for (index, track) in project.tracks.iter().enumerate() {
        validate_input_routes(
            &format!("track '{}'", track.name),
            Some(track.name.as_str()),
            &track.effects,
            &track.input_routes,
            &route_sources,
            &mut errors,
            emissions,
            SourceSubject {
                owner: SourceOwner::Track(index),
                part: SourcePart::Whole,
            },
        );
    }
    for (index, bus) in project.buses.iter().enumerate() {
        validate_input_routes(
            &format!("bus '{}'", bus.name),
            None,
            &bus.effects,
            &bus.input_routes,
            &route_sources,
            &mut errors,
            emissions,
            SourceSubject {
                owner: SourceOwner::Bus(index),
                part: SourcePart::Whole,
            },
        );
    }
    validate_control_route_cycles(project, &control_sources, &mut errors, emissions);

    if let Some(master) = &project.master {
        validate_automation_lanes(
            &master.automation,
            &master.effects,
            &project.properties,
            "master",
            None,
            &mut errors,
            emissions,
            SourceSubject {
                owner: SourceOwner::Master,
                part: SourcePart::Whole,
            },
        );
        let gain_start = errors.len();
        validate_gain_automation(
            &master.gain_automation,
            &project.properties,
            "master",
            &mut errors,
        );
        emissions.attribute(
            gain_start,
            errors.len(),
            SourceSubject {
                owner: SourceOwner::Master,
                part: SourcePart::Whole,
            },
        );
        for effect in &master.effects {
            validate_effect(
                effect,
                EffectKeyOwner::Master,
                &track_names,
                &bus_names,
                &mut errors,
                emissions,
                SourceSubject {
                    owner: SourceOwner::Master,
                    part: SourcePart::Whole,
                },
            );
        }
        validate_input_routes(
            "master",
            None,
            &master.effects,
            &master.input_routes,
            &route_sources,
            &mut errors,
            emissions,
            SourceSubject {
                owner: SourceOwner::Master,
                part: SourcePart::Whole,
            },
        );
        if let Some(loudness) = master.loudness_target {
            validate_finite_range("master.loudness_target", loudness, -80.0, 0.0, &mut errors);
        }
        validate_finite_range(
            "master.volume_db",
            master.volume_db,
            -120.0,
            24.0,
            &mut errors,
        );
    }

    for (index, section) in project.sections.iter().enumerate() {
        let start = errors.len();
        if section.name.trim().is_empty() {
            errors.push(ValidationError::InvalidValue {
                field: "section.name".to_string(),
                value: section.name.clone(),
            });
        }
        validate_time_range_with(
            &section.time_range,
            &format!("section '{}'", section.name),
            Some(&project.properties),
            &mut errors,
        );
        if matches!(section.repeat, Some(0)) {
            errors.push(ValidationError::InvalidValue {
                field: format!("section '{}'.repeat", section.name),
                value: "0".to_string(),
            });
        }
        emissions.attribute(
            start,
            errors.len(),
            SourceSubject {
                owner: SourceOwner::Section(index),
                part: SourcePart::Whole,
            },
        );
    }

    let mut marker_names = HashSet::new();
    for (index, marker) in project.markers.iter().enumerate() {
        let start = errors.len();
        if marker.name.trim().is_empty() {
            errors.push(ValidationError::InvalidValue {
                field: "marker.name".to_string(),
                value: "a marker needs a name; write @marker \"verse\" @9:1".to_string(),
            });
        } else if !marker_names.insert(marker.name.as_str()) {
            errors.push(ValidationError::InvalidValue {
                field: format!("marker '{}'.name", marker.name),
                value: format!("another marker already uses the name '{}'", marker.name),
            });
        }
        let position = &marker.position;
        let display = position.canonical_project_text(Some(&project.properties));
        if position.bar == 0 || position.beat == 0 {
            errors.push(ValidationError::InvalidValue {
                field: format!("marker '{}'.position", marker.name),
                value: format!("{display} uses 0; bars and beats are 1-based"),
            });
        } else if position.subdivision >= 4 && position.exact.is_none() {
            errors.push(ValidationError::InvalidValue {
                field: format!("marker '{}'.position", marker.name),
                value: format!(
                    "{display} is outside its notated beat; write the remainder as a unit term"
                ),
            });
        } else if position.exact.is_some() {
            validate_exact_position(
                position,
                &format!("marker '{}'.position", marker.name),
                Some(&project.properties),
                &mut errors,
            );
        }
        emissions.attribute(
            start,
            errors.len(),
            SourceSubject {
                owner: SourceOwner::Marker(index),
                part: SourcePart::Whole,
            },
        );
    }

    if project.sections.len() > 1
        && let Ok(clock) = crate::timing::ProjectClock::new(&project.properties)
    {
        let mut previous_end = 0.0_f64;
        for (index, section) in project.sections.iter().enumerate() {
            let section_start = errors.len();
            let (Ok(start), Ok(end)) = (
                clock.quarter_notes_at(&section.time_range.start),
                clock.quarter_notes_at(&section.time_range.end),
            ) else {
                continue;
            };
            if end > start && start < previous_end - 1e-9 {
                errors.push(ValidationError::InvalidValue {
                    field: format!("section '{}'.time_range", section.name),
                    value: "sections must be ordered and must not overlap".to_string(),
                });
            }
            emissions.attribute(
                section_start,
                errors.len(),
                SourceSubject {
                    owner: SourceOwner::Section(index),
                    part: SourcePart::Whole,
                },
            );
            previous_end = previous_end.max(end);
        }
    }

    validate_groups(project, &mut errors, emissions);
    validate_address_targets_and_spans(project, &mut errors, warnings, emissions);

    errors
}

/// Groups reference clip identifiers, so a member must resolve and an
/// identifier must be unique. A group below the minimum size is a stale stub:
/// the editing commands prune it instead of writing it.
fn validate_groups(
    project: &Project,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let mut clip_ids = HashSet::new();
    let mut duplicate_clip_ids = HashSet::new();
    for clip in project
        .tracks
        .iter()
        .flat_map(|track| track.pattern_clips())
    {
        if let Some(id) = clip.id.as_deref() {
            if id.trim().is_empty() {
                errors.push(ValidationError::InvalidValue {
                    field: "clip.id".to_string(),
                    value: "a clip identifier cannot be empty".to_string(),
                });
            } else if !clip_ids.insert(id) {
                duplicate_clip_ids.insert(id);
            }
        }
    }
    for id in duplicate_clip_ids {
        errors.push(ValidationError::InvalidValue {
            field: "clip.id".to_string(),
            value: format!("two clips use the identifier '{id}'; identifiers are unique"),
        });
    }

    let mut group_ids = HashSet::new();
    for (index, group) in project.groups.iter().enumerate() {
        let start = errors.len();
        let subject = SourceSubject {
            owner: SourceOwner::Group(index),
            part: SourcePart::Whole,
        };
        if group.id.trim().is_empty() {
            errors.push(ValidationError::InvalidValue {
                field: "group.id".to_string(),
                value: "a group needs an identifier; write @group \"g1\" | members: […]"
                    .to_string(),
            });
            emissions.attribute(start, errors.len(), subject);
            continue;
        }
        if !group_ids.insert(group.id.as_str()) {
            errors.push(ValidationError::InvalidValue {
                field: format!("group '{}'.id", group.id),
                value: format!("two groups use the identifier '{}'", group.id),
            });
        }
        if group.members.len() < crate::ast::MIN_GROUP_MEMBERS {
            errors.push(ValidationError::InvalidValue {
                field: format!("group '{}'.members", group.id),
                value: format!(
                    "a group needs at least {} clips; it lists {}",
                    crate::ast::MIN_GROUP_MEMBERS,
                    group.members.len()
                ),
            });
        }
        let mut members = HashSet::new();
        for member in &group.members {
            if !members.insert(member.as_str()) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("group '{}'.members", group.id),
                    value: format!("'{member}' is listed twice"),
                });
            } else if !clip_ids.contains(member.as_str()) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("group '{}'.members", group.id),
                    value: format!(
                        "'{member}' names no clip; a member must carry clip id: {member}"
                    ),
                });
            }
        }
        emissions.attribute(start, errors.len(), subject);
    }
}

fn validate_project_properties(properties: &ProjectProperties, errors: &mut Vec<ValidationError>) {
    validate_finite_range(
        "tempo",
        properties.tempo,
        *PROJECT_TEMPO_BPM.start(),
        *PROJECT_TEMPO_BPM.end(),
        errors,
    );
    validate_time_signature(
        properties.time_signature.numerator,
        properties.time_signature.denominator,
        "time_signature",
        errors,
    );
    if let Some(settings) = &properties.picture_clock
        && let Err(error) = crate::timecode::TimecodeClock::from_settings(settings)
    {
        errors.push(ValidationError::InvalidValue {
            field: "picture_clock".into(),
            value: error,
        });
    }
    if let Some(swing) = properties.swing {
        validate_finite_range("swing", swing, 0.0, 100.0, errors);
    }
    if let Some(rate) = properties.export.and_then(|export| export.sample_rate)
        && !(8_000..=192_000).contains(&rate)
    {
        errors.push(ValidationError::InvalidValue {
            field: "export.sample_rate".into(),
            value: format!("sample rate {rate} Hz is outside 8000-192000"),
        });
    }
    if let Some(step) = properties.export.and_then(|export| export.resample)
        && step > 7
    {
        errors.push(ValidationError::InvalidValue {
            field: "export.resample".into(),
            value: format!("resampling step {step} is outside 0-7"),
        });
    }
    if let Some(export) = properties.export {
        if export.flac.level > MAX_FLAC_LEVEL {
            errors.push(ValidationError::InvalidValue {
                field: "export.flac.level".into(),
                value: format!(
                    "compression level {} is outside {MIN_FLAC_LEVEL}-{MAX_FLAC_LEVEL}",
                    export.flac.level
                ),
            });
        }
        if !export.flac.depth.is_integer() {
            errors.push(ValidationError::InvalidValue {
                field: "export.flac.depth".into(),
                value: format!(
                    "{} is not a FLAC depth; FLAC stores 16- or 24-bit integers",
                    export.flac.depth
                ),
            });
        }
        // The exact table depends on the MPEG version, which the encoder knows;
        // here the widest range every version accepts is refused early.
        if !(MIN_MP3_BITRATE_KBPS..=MAX_MP3_BITRATE_KBPS).contains(&export.mp3.bitrate) {
            errors.push(ValidationError::InvalidValue {
                field: "export.mp3.bitrate".into(),
                value: format!(
                    "bitrate {} kbps is outside {}-{} kbps",
                    export.mp3.bitrate, MIN_MP3_BITRATE_KBPS, MAX_MP3_BITRATE_KBPS
                ),
            });
        }
        if let Some(quality) = export.mp3.vbr_quality
            && quality > MAX_MP3_VBR_QUALITY
        {
            errors.push(ValidationError::InvalidValue {
                field: "export.mp3.vbr_quality".into(),
                value: format!(
                    "VBR quality {quality} is outside {MIN_MP3_VBR_QUALITY}-{MAX_MP3_VBR_QUALITY}; 0 is best and 9 smallest"
                ),
            });
        }
    }
    if let Some(step) = properties.live_resample
        && step > 7
    {
        errors.push(ValidationError::InvalidValue {
            field: "live_resample".into(),
            value: format!("resampling step {step} is outside 0-7"),
        });
    }
    for point in &properties.tempo_map {
        validate_bar_beat(
            &point.position,
            "tempo_map.position",
            Some(properties),
            errors,
        );
        validate_finite_range(
            "tempo_map.bpm",
            point.bpm,
            *PROJECT_TEMPO_BPM.start(),
            *PROJECT_TEMPO_BPM.end(),
            errors,
        );
    }
    for point in &properties.time_sig_map {
        validate_bar_beat(
            &point.position,
            "time_sig_map.position",
            Some(properties),
            errors,
        );
        if !crate::position::ExactMeterMap::is_bar_start(&point.position) {
            errors.push(ValidationError::InvalidValue {
                field: "time_sig_map.position".into(),
                value: "meter changes must start at a bar boundary".into(),
            });
        }
        validate_time_signature(point.numerator, point.denominator, "time_sig_map", errors);
    }
    for point in &properties.key_map {
        validate_bar_beat(
            &point.position,
            "key_map.position",
            Some(properties),
            errors,
        );
    }
    if let Some(mpe) = &properties.mpe {
        if let Some(range) = mpe.lower {
            validate_mpe_range("mpe.lower", range, 2, 16, errors);
        }
        if let Some(range) = mpe.upper {
            validate_mpe_range("mpe.upper", range, 1, 15, errors);
        }
        if let Some(bend_range) = mpe.bend_range
            && (!bend_range.is_finite()
                || bend_range <= oc_device_schema::midi::BEND_RANGE_MIN_SEMITONES
                || bend_range > oc_device_schema::midi::BEND_RANGE_MAX_SEMITONES)
        {
            errors.push(ValidationError::InvalidValue {
                field: "mpe.bend_range".to_string(),
                value: format!(
                    "{bend_range} must be above {} and at most {} semitones",
                    oc_device_schema::midi::BEND_RANGE_MIN_SEMITONES,
                    oc_device_schema::midi::BEND_RANGE_MAX_SEMITONES
                ),
            });
        }
        if let (Some(lower), Some(upper)) = (mpe.lower, mpe.upper) {
            let lower_high = lower.first.max(lower.last);
            let upper_low = upper.first.min(upper.last);
            if lower_high >= upper_low {
                errors.push(ValidationError::InvalidValue {
                    field: "mpe.zones".to_string(),
                    value: "lower and upper member ranges overlap".to_string(),
                });
            }
        }
    }
}

fn validate_mpe_range(
    field: &str,
    range: MpeMemberRange,
    minimum: u8,
    maximum: u8,
    errors: &mut Vec<ValidationError>,
) {
    for channel in [range.first, range.last] {
        if !(minimum..=maximum).contains(&channel) {
            errors.push(ValidationError::InvalidValue {
                field: field.to_string(),
                value: format!("channel {channel} outside {minimum}..={maximum}"),
            });
        }
    }
}

fn validate_preset(
    preset: &PresetDef,
    track_names: &HashSet<&str>,
    bus_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
    subject: SourceSubject,
) {
    if preset.name.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: "preset.name".to_string(),
            value: preset.name.clone(),
        });
    }
    if let Some(pitch) = &preset.root_note {
        validate_pitch_octave(
            &format!("preset '{}'.root_note", preset.name),
            pitch,
            errors,
        );
    }
    if matches!(preset.source.as_deref(), Some("soundfont")) && preset.program.is_none() {
        errors.push(ValidationError::InvalidValue {
            field: format!("preset '{}'.program", preset.name),
            value: "missing for soundfont source".to_string(),
        });
    }
    for effect in &preset.effects {
        validate_effect(
            effect,
            EffectKeyOwner::Preset(preset.name.as_str()),
            track_names,
            bus_names,
            errors,
            emissions,
            subject,
        );
    }
    if let Some(range) = preset.bend_range
        && (!range.is_finite()
            || range <= oc_device_schema::midi::BEND_RANGE_MIN_SEMITONES
            || range > oc_device_schema::midi::BEND_RANGE_MAX_SEMITONES)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("preset '{}'.bend_range", preset.name),
            value: format!(
                "{range} must be above {} and at most {} semitones",
                oc_device_schema::midi::BEND_RANGE_MIN_SEMITONES,
                oc_device_schema::midi::BEND_RANGE_MAX_SEMITONES
            ),
        });
    }
    if preset
        .params
        .iter()
        .any(|(key, _)| key == "midi_bend_range")
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("preset '{}'.params.midi_bend_range", preset.name),
            value: "set the preset's bend_range: instead".into(),
        });
    }
    validate_params(&format!("preset '{}'", preset.name), &preset.params, errors);
    if crate::serializer::is_kit_preset(preset) {
        validate_kit(preset, errors);
    }
}

/// Check the `pad.*` / `layer.*` document a `@kit` lowers to.
fn validate_kit(preset: &PresetDef, errors: &mut Vec<ValidationError>) {
    let owner = format!("kit '{}'", preset.name);
    let pads: HashSet<&str> = preset
        .params
        .iter()
        .filter_map(|(key, _)| {
            key.strip_prefix("pad.")
                .and_then(|rest| rest.split_once('.').map(|(pad, _)| pad))
        })
        .collect();
    let mut ranges: Vec<(String, u8, u8)> = Vec::new();
    for (key, value) in &preset.params {
        let Some(rest) = key.strip_prefix("layer.") else {
            continue;
        };
        let Some((pad, field)) = rest.split_once('.') else {
            continue;
        };
        let Some((index, field)) = field.split_once('.') else {
            continue;
        };
        if !pads.contains(pad) {
            errors.push(ValidationError::InvalidValue {
                field: format!("{owner}.{key}"),
                value: "layer targets an undeclared pad".to_string(),
            });
            continue;
        }
        if field == "low" || field == "high" {
            let number = value.as_f64().unwrap_or(-1.0);
            if !(f64::from(oc_device_schema::midi::SEVEN_BIT_MIN)
                ..=f64::from(oc_device_schema::midi::SEVEN_BIT_MAX))
                .contains(&number)
            {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{owner}.{key}"),
                    value: value.as_f64().map(|n| n.to_string()).unwrap_or_default(),
                });
                continue;
            }
            let Some(entry) = ranges
                .iter_mut()
                .find(|(name, _, _)| name == &format!("{pad}.{index}"))
            else {
                ranges.push((format!("{pad}.{index}"), number as u8, number as u8));
                continue;
            };
            if field == "low" {
                entry.1 = number as u8;
            } else {
                entry.2 = number as u8;
            }
        }
    }
    for (layer, low, high) in ranges {
        if low > high {
            errors.push(ValidationError::InvalidValue {
                field: format!("{owner}.layer.{layer}"),
                value: format!("inverted velocity range {low}-{high}"),
            });
        }
    }
}

fn validate_control_source(
    source: &ControlSource,
    owner: SourceOwner,
    project: &Project,
    track_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let tap_subject = SourceSubject {
        owner,
        part: SourcePart::Reference {
            kind: ReferenceKind::ControlTap,
            occurrence: 0,
        },
    };
    if let Some(tap) = &source.tap {
        match tap {
            crate::address::ControlTapAddress::Clip { clip, .. } => {
                if resolve_clip_reference(project, clip).is_none() {
                    emissions.push(
                        errors,
                        ValidationError::InvalidAddress {
                            owner: format!("control source '{}'", source.name),
                            target: tap.canonical_text(),
                            kind: AddressErrorKind::UnknownClip,
                            reason: format!("unknown clip '{clip}'"),
                        },
                        tap_subject,
                    );
                }
            }
        }
        emissions.push(
            errors,
            ValidationError::NotYetPlayable {
                owner: format!("control source '{}'", source.name),
                path: format!("control_source:{}", source.name),
                form: PlaybackGap::ClipControlTap,
                detail: tap.canonical_text(),
            },
            tap_subject,
        );
    } else if !track_names.contains(source.source_track.as_str()) {
        emissions.push(
            errors,
            ValidationError::UnknownControlSourceTrack {
                control: source.name.clone(),
                track: source.source_track.clone(),
            },
            tap_subject,
        );
    }
    for (field, value, non_negative) in [
        ("attack", source.attack, true),
        ("release", source.release, true),
        ("scale", source.scale, false),
        ("offset", source.offset, false),
        ("lfo_depth", source.lfo_depth, false),
    ] {
        if !value.is_finite() || (non_negative && value < 0.0) {
            errors.push(ValidationError::InvalidValue {
                field: format!("control source '{}' {field}", source.name),
                value: value.to_string(),
            });
        }
    }
    if let Some(lfo) = &source.lfo
        && (!lfo.rate_hz.is_finite() || lfo.rate_hz <= 0.0)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("control source '{}' lfo rate", source.name),
            value: lfo.rate_hz.to_string(),
        });
    }
    if let Some(formula) = &source.formula
        && let Err(error) = crate::formula::Formula::parse(formula)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("control source '{}' formula", source.name),
            value: error,
        });
    }
}

fn validate_control_links(
    links: &[ControlLink],
    project: &Project,
    track_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let mut link_names = HashSet::new();
    for (index, link) in links.iter().enumerate() {
        let start = errors.len();
        if !link_names.insert(link.name.as_str()) {
            errors.push(ValidationError::InvalidValue {
                field: "control_link.name".into(),
                value: format!("'{}' is defined more than once", link.name),
            });
        }
        match &link.source {
            ControlLinkSource::MidiCc {
                channel,
                controller,
            } => {
                if !ControlLinkCcArgument::Channel.range().contains(channel) {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' channel", link.name),
                        value: channel.to_string(),
                    });
                }
                if !ControlLinkCcArgument::Controller
                    .range()
                    .contains(controller)
                {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' controller", link.name),
                        value: controller.to_string(),
                    });
                }
            }
            ControlLinkSource::Macro { index } => {
                if !(1..=8).contains(index) {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' macro", link.name),
                        value: index.to_string(),
                    });
                }
            }
            ControlLinkSource::PresetMacro { .. } => {
                if let Err(value) = link.source.resolve_macro_preset(project) {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' macro", link.name),
                        value,
                    });
                }
            }
            ControlLinkSource::ControlSource { name } => {
                if name.trim().is_empty()
                    || !project
                        .properties
                        .control_sources
                        .iter()
                        .any(|source| &source.name == name)
                {
                    emissions.push(
                        errors,
                        ValidationError::UnknownControlLinkSource {
                            link: link.name.clone(),
                            control_source: name.clone(),
                        },
                        SourceSubject {
                            owner: SourceOwner::ControlLink(index),
                            part: SourcePart::Reference {
                                kind: ReferenceKind::ControlLinkSource,
                                occurrence: 0,
                            },
                        },
                    );
                } else {
                    emissions.push(
                        errors,
                        ValidationError::NotYetPlayable {
                            owner: format!("control link '{}'", link.name),
                            path: format!("control_link:{}", link.name),
                            form: PlaybackGap::DeclaredControlSourceLink,
                            detail: name.clone(),
                        },
                        SourceSubject {
                            owner: SourceOwner::ControlLink(index),
                            part: SourcePart::Reference {
                                kind: ReferenceKind::ControlLinkSource,
                                occurrence: 0,
                            },
                        },
                    );
                }
            }
            ControlLinkSource::Lane { track, param } => {
                if !track_names.contains(track.as_str()) {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' lane track", link.name),
                        value: track.clone(),
                    });
                } else if param.trim().is_empty() {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' lane param", link.name),
                        value: "missing lane parameter".into(),
                    });
                } else if !project
                    .tracks
                    .iter()
                    .find(|candidate| &candidate.name == track)
                    .is_some_and(|candidate| {
                        candidate.automation().any(|lane| &lane.param == param)
                    })
                {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' lane", link.name),
                        value: format!("track '{track}' has no automation lane '{param}'"),
                    });
                }
            }
        }
        if link.targets.is_empty() {
            errors.push(ValidationError::InvalidValue {
                field: format!("control link '{}' targets", link.name),
                value: "a link needs at least one target".into(),
            });
        }
        let mut resolver = AddressResolver::new(project);
        let mut seen: HashSet<CanonicalTarget> = HashSet::new();
        for (target_index, target) in link.targets.iter().enumerate() {
            let target_subject = SourceSubject {
                owner: SourceOwner::ControlLink(index),
                part: SourcePart::Reference {
                    kind: ReferenceKind::ControlLinkTarget,
                    occurrence: target_index,
                },
            };
            if matches!(link.source, ControlLinkSource::PresetMacro { .. })
                && !target.is_mixer_effect_target(&link.source)
            {
                errors.push(ValidationError::InvalidValue {
                    field: format!("control link '{}' target param", link.name),
                    value: "a named preset macro needs a mixer effect target".into(),
                });
            }
            if let Some(address) = &target.address {
                let playback_gap = address_playback_gap(address);
                if let Err(issue) = resolver.validate_target(address) {
                    emissions.push(
                        errors,
                        ValidationError::InvalidAddress {
                            owner: format!("control link '{}'", link.name),
                            target: address.canonical_text(),
                            kind: issue.kind,
                            reason: issue.reason,
                        },
                        target_subject,
                    );
                } else {
                    if playback_gap.is_none() {
                        match resolver.canonical_target(address) {
                            Ok(canonical) => {
                                if !seen.insert(canonical) {
                                    errors.push(ValidationError::InvalidValue {
                                        field: format!("control link '{}' targets", link.name),
                                        value: format!(
                                            "'{}' is bound twice",
                                            address.canonical_text()
                                        ),
                                    });
                                }
                            }
                            Err(issue) => {
                                emissions.push(
                                    errors,
                                    ValidationError::InvalidAddress {
                                        owner: format!("control link '{}'", link.name),
                                        target: address.canonical_text(),
                                        kind: issue.kind,
                                        reason: issue.reason,
                                    },
                                    target_subject,
                                );
                            }
                        }
                    }
                    let playable = matches!(
                        address,
                        Address::BusEffect { parameter, .. } if !parameter.is_hosted()
                    );
                    if let Some((form, detail)) = playback_gap {
                        emissions.push(
                            errors,
                            ValidationError::NotYetPlayable {
                                owner: format!("control link '{}'", link.name),
                                path: format!("control_link:{}", link.name),
                                form,
                                detail,
                            },
                            target_subject,
                        );
                    } else if !playable {
                        emissions.push(
                            errors,
                            ValidationError::NotYetPlayable {
                                owner: format!("control link '{}'", link.name),
                                path: format!("control_link:{}", link.name),
                                form: PlaybackGap::UnsupportedControlLinkTarget,
                                detail: address.canonical_text(),
                            },
                            target_subject,
                        );
                    }
                }
            } else {
                let on_track = track_names.contains(target.track.as_str());
                let on_bus = project.buses.iter().any(|bus| bus.name == target.track);
                if on_track && on_bus {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' target track or bus", link.name),
                        value: target.track.clone(),
                    });
                } else if on_bus || target.track == "master" {
                    emissions.push(
                        errors,
                        ValidationError::InvalidAddress {
                            owner: format!("control link '{}'", link.name),
                            target: format!("{}:{}", target.track, target.param),
                            kind: AddressErrorKind::LegacyControlLinkRowReplaced,
                            reason: format!(
                                "write `target: bus({}).{}` instead of legacy `track:`/`param:` rows",
                                target.track, target.param
                            ),
                        },
                        target_subject,
                    );
                } else if !on_track {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' target track or bus", link.name),
                        value: target.track.clone(),
                    });
                }
                if target.param.trim().is_empty() {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' target param", link.name),
                        value: "missing parameter".into(),
                    });
                }
                let canonical = if let Some(track) = project
                    .tracks
                    .iter()
                    .find(|track| track.name == target.track)
                {
                    if let Some((effect_target, parameter)) =
                        crate::automation::effect_lane(&target.param)
                    {
                        let effect =
                            crate::automation::resolve_effect(&track.effects, effect_target)
                                .map(CanonicalEffect::Resolved)
                                .unwrap_or_else(|_| {
                                    CanonicalEffect::Label(effect_target.to_string())
                                });
                        CanonicalTarget {
                            owner: CanonicalOwner::Track(target.track.clone()),
                            output: CanonicalOutput::Port(1),
                            point: CanonicalPoint::EffectParameter {
                                effect,
                                parameter: CanonicalParameter::Schema(parameter.to_string()),
                            },
                        }
                    } else {
                        CanonicalTarget {
                            owner: CanonicalOwner::Track(target.track.clone()),
                            output: CanonicalOutput::Port(1),
                            point: CanonicalPoint::LegacyControlLane {
                                parameter: target.param.clone(),
                            },
                        }
                    }
                } else {
                    CanonicalTarget {
                        owner: CanonicalOwner::Bus(target.track.clone()),
                        output: CanonicalOutput::Port(1),
                        point: CanonicalPoint::LegacyControlLane {
                            parameter: target.param.clone(),
                        },
                    }
                };
                if !seen.insert(canonical) {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' targets", link.name),
                        value: format!("'{}:{}' is bound twice", target.track, target.param),
                    });
                }
            }
            if let Some(amount) = target.amount {
                if !amount.is_finite() || !(0.0..=1.0).contains(&amount) {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("control link '{}' amount", link.name),
                        value: amount.to_string(),
                    });
                } else {
                    emissions.push(
                        errors,
                        ValidationError::NotYetPlayable {
                            owner: format!("control link '{}'", link.name),
                            path: format!("control_link:{}", link.name),
                            form: PlaybackGap::ControlLinkAmount,
                            detail: amount.to_string(),
                        },
                        SourceSubject {
                            owner: SourceOwner::ControlLink(index),
                            part: SourcePart::Reference {
                                kind: ReferenceKind::ControlLinkAmount,
                                occurrence: target_index,
                            },
                        },
                    );
                }
            }
            if target.formula.input() == LinkFormulaInput::Midi7Bit && !link.source.is_midi() {
                errors.push(ValidationError::InvalidValue {
                    field: format!("control link '{}' formula", link.name),
                    value: format!(
                        "'{}' reads raw MIDI values; the source is not a MIDI CC",
                        target.formula
                    ),
                });
            }
            if let Err(value) = target.validate_value_mapping(&link.source) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("control link '{}' mapping", link.name),
                    value,
                });
            }
            if target.smoothing_ms > 60_000 {
                errors.push(ValidationError::InvalidValue {
                    field: format!("control link '{}' smoothing", link.name),
                    value: format!("{}ms is longer than 60s", target.smoothing_ms),
                });
            }
        }
        emissions.attribute(
            start,
            errors.len(),
            SourceSubject {
                owner: SourceOwner::ControlLink(index),
                part: SourcePart::Whole,
            },
        );
    }
}

fn validate_audio_clip(
    clip: &AudioClip,
    owner: SourceOwner,
    properties: &ProjectProperties,
    track_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    if clip.name.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: "audio_clip.name".to_string(),
            value: clip.name.clone(),
        });
    }
    if !track_names.contains(clip.track.as_str()) {
        emissions.push(
            errors,
            ValidationError::UnknownAudioClipTrack {
                clip: clip.name.clone(),
                track: clip.track.clone(),
            },
            SourceSubject {
                owner,
                part: SourcePart::Reference {
                    kind: ReferenceKind::Track,
                    occurrence: 0,
                },
            },
        );
    }
    if clip.file.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.file", clip.name),
            value: "empty path".to_string(),
        });
    } else if std::path::Path::new(&clip.file).is_absolute() {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.file", clip.name),
            value: "path must be relative to the project".to_string(),
        });
    }
    for (field, value) in [
        ("offset", clip.offset_seconds),
        ("loop", clip.loop_seconds),
        ("gain", clip.gain_db),
        ("fade_in", clip.fade_in_seconds),
        ("fade_out", clip.fade_out_seconds),
        ("crossfade", clip.crossfade_seconds),
    ] {
        let nonnegative = field != "gain";
        if !value.is_finite() || (nonnegative && value < 0.0) {
            errors.push(ValidationError::InvalidValue {
                field: format!("audio clip '{}'.{field}", clip.name),
                value: value.to_string(),
            });
        }
    }
    for (field, curve) in [
        ("fade_in_curve", clip.fade_curves.fade_in),
        ("fade_out_curve", clip.fade_curves.fade_out),
    ] {
        if let Some(handles) = curve
            && !handles.iter().all(|v| (0.0..=1.0).contains(v))
        {
            errors.push(ValidationError::InvalidValue {
                field: format!("audio clip '{}'.{field}", clip.name),
                value: "Bézier handles must be finite and within [0, 1]".into(),
            });
        }
    }
    if !clip.stereo_offset_seconds.is_finite() {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.stereo_offset", clip.name),
            value: clip.stereo_offset_seconds.to_string(),
        });
    }
    if !clip.stretch.is_finite() || clip.stretch <= 0.0 {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.stretch", clip.name),
            value: clip.stretch.to_string(),
        });
    }
    if !clip.pitch.is_finite() || clip.pitch.abs() > MAX_PITCH_SEMITONES {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.pitch", clip.name),
            value: clip.pitch.to_string(),
        });
    }
    if !clip.warp_markers.is_empty() {
        let mut source = 0.0;
        let mut target = 0.0;
        let valid = clip.warp_markers.len() <= 128
            && clip.stretch_mode != StretchMode::Off
            && !clip.tempo_follow
            && clip.warp_markers.iter().all(|marker| {
                let ordered = marker.source_seconds.is_finite()
                    && marker.target_seconds.is_finite()
                    && marker.source_seconds > source
                    && marker.target_seconds > target;
                source = marker.source_seconds;
                target = marker.target_seconds;
                ordered
            });
        if !valid {
            errors.push(ValidationError::InvalidValue {
                field: format!("audio clip '{}'.warp", clip.name),
                value: "use up to 128 increasing source and target anchors with stretching on and tempo follow off".into(),
            });
        }
    }
    // A varispeed clip compensates the tape shift of each section, which depends
    // on the media length and is bounded when the plan is built; only the stated
    // displacement can be checked here. Every other mode compensates for its own
    // pitch step, which is the clip's pitch.
    let correction = clip.formant
        - if clip.preserve_formants && clip.stretch_mode != StretchMode::Varispeed {
            clip.pitch
        } else {
            0.0
        };
    if !clip.formant.is_finite()
        || clip.formant.abs() > MAX_FORMANT_SEMITONES
        || correction.abs() > MAX_FORMANT_SEMITONES
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.formant", clip.name),
            value: format!(
                "formant shift and pitch compensation must each be within \
                 ±{MAX_FORMANT_SEMITONES} semitones"
            ),
        });
    }
    if clip.stretch_mode == StretchMode::Off && clip.formant != 0.0 {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.formant", clip.name),
            value: "formant shift needs a stretch mode other than off".into(),
        });
    }
    if clip
        .take_group
        .as_deref()
        .is_some_and(|group| group.trim().is_empty())
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.take_group", clip.name),
            value: "empty group".to_string(),
        });
    }
    if let Err(value) = crate::timing::ProjectClock::new(properties)
        .and_then(|clock| clock.audio_clip_range_seconds(clip))
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.placement", clip.name),
            value,
        });
    }
    validate_gain_envelope(clip, errors);
    if clip.take == Some(0) {
        errors.push(ValidationError::InvalidValue {
            field: format!("audio clip '{}'.take", clip.name),
            value: "take numbers start at 1".to_string(),
        });
    }
}

/// A gain envelope is either absent or at least two finite non-negative points
/// in original-file seconds, strictly increasing. Points outside the played
/// window are kept; the evaluator holds the nearest point at the edges.
fn validate_gain_envelope(clip: &AudioClip, errors: &mut Vec<ValidationError>) {
    if clip.gain_envelope.is_empty() {
        return;
    }
    let field = format!("audio clip '{}'.gain_envelope", clip.name);
    let refuse = |errors: &mut Vec<ValidationError>, value: String| {
        errors.push(ValidationError::InvalidValue {
            field: field.clone(),
            value,
        });
    };
    if clip.gain_envelope.len() < 2 {
        refuse(errors, "an envelope needs at least two points".to_string());
        return;
    }
    let positions: Vec<f64> = clip.gain_envelope.iter().map(|p| p.position).collect();
    for point in &clip.gain_envelope {
        if !point.position.is_finite() || point.position < 0.0 {
            refuse(errors, format!("position {}", point.position));
        }
        if !point.gain_db.is_finite() {
            refuse(errors, format!("gain {}dB", point.gain_db));
        }
    }
    for pair in positions.windows(2) {
        if pair[1] <= pair[0] {
            refuse(
                errors,
                format!("positions {} and {} are not ascending", pair[0], pair[1]),
            );
        }
    }
}

fn validate_vocal_tunes(
    properties: &ProjectProperties,
    track_names: &HashSet<&str>,
    audio_clips: &HashMap<&str, &AudioClip>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let mut clips_per_track: HashMap<&str, Vec<&str>> = HashMap::new();
    for clip in audio_clips.values() {
        clips_per_track
            .entry(clip.track.as_str())
            .or_default()
            .push(clip.name.as_str());
    }
    let mut names: HashSet<String> = HashSet::new();
    let mut tuned_clips: HashMap<String, String> = HashMap::new();
    for (index, tune) in properties.vocal_tunes.iter().enumerate() {
        let start = errors.len();
        let mut check = |tune: &VocalTune| {
            if tune.name.trim().is_empty() {
                errors.push(ValidationError::InvalidValue {
                    field: "vocal_tune.name".to_string(),
                    value: tune.name.clone(),
                });
            }
            if !names.insert(tune.name.clone()) {
                errors.push(ValidationError::DuplicateVocalTuneName {
                    name: tune.name.clone(),
                });
            }
            let clip_name = match (&tune.clip, &tune.track) {
                (Some(clip), None) => {
                    if !audio_clips.contains_key(clip.as_str()) {
                        errors.push(ValidationError::UnknownVocalTuneClip {
                            tune: tune.name.clone(),
                            clip: clip.clone(),
                        });
                        return;
                    }
                    clip.clone()
                }
                (None, Some(track)) => {
                    if !track_names.contains(track.as_str()) {
                        errors.push(ValidationError::UnknownVocalTuneTrack {
                            tune: tune.name.clone(),
                            track: track.clone(),
                        });
                        return;
                    }
                    let clips = clips_per_track
                        .get(track.as_str())
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    if clips.len() != 1 {
                        errors.push(ValidationError::MissingVocalTuneClip {
                            tune: tune.name.clone(),
                            track: track.clone(),
                        });
                        return;
                    }
                    clips[0].to_string()
                }
                (Some(clip), Some(track)) => {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("vocal tune '{}'.selector", tune.name),
                        value: format!("clip '{clip}' and track '{track}' are mutually exclusive"),
                    });
                    return;
                }
                (None, None) => {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("vocal tune '{}'.selector", tune.name),
                        value: "needs clip: or track:".to_string(),
                    });
                    return;
                }
            };
            validate_vocal_snap(tune, &clip_name, audio_clips, errors);
            if let Some(existing) = tuned_clips.insert(clip_name.clone(), tune.name.clone()) {
                errors.push(ValidationError::DuplicateVocalTuneClip {
                    tune: tune.name.clone(),
                    clip: clip_name,
                    existing,
                });
            }
            validate_finite_range(
                &format!("vocal tune '{}'.amount", tune.name),
                tune.amount,
                0.0,
                100.0,
                errors,
            );
            validate_finite_range(
                &format!("vocal tune '{}'.retune", tune.name),
                tune.retune_seconds,
                0.0,
                1.0,
                errors,
            );
            validate_finite_range(
                &format!("vocal tune '{}'.formant", tune.name),
                tune.formant_cents,
                -1200.0,
                1200.0,
                errors,
            );
            validate_finite_range(
                &format!("vocal tune '{}'.max_move", tune.name),
                tune.max_move_seconds,
                0.0,
                0.5,
                errors,
            );
            let mut last = f64::NEG_INFINITY;
            for (index, note) in tune.notes.iter().enumerate() {
                let field = format!("vocal tune '{}'.note[{}]", tune.name, index);
                if !note.at.is_finite() || note.at < 0.0 {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("{field}.at"),
                        value: note.at.to_string(),
                    });
                } else if note.at <= last {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("{field}.at"),
                        value: format!("{}: anchors must be strictly ascending", note.at),
                    });
                }
                last = note.at;
                if let Some(amount) = note.amount {
                    validate_finite_range(&format!("{field}.amount"), amount, 0.0, 100.0, errors);
                }
                if let Some(retune) = note.retune_seconds {
                    validate_finite_range(&format!("{field}.retune"), retune, 0.0, 1.0, errors);
                }
                if let Some(formant) = note.formant_cents {
                    validate_finite_range(
                        &format!("{field}.formant"),
                        formant,
                        -1200.0,
                        1200.0,
                        errors,
                    );
                }
                if let Some(start) = note.start_seconds
                    && (!start.is_finite() || start.abs() > tune.max_move_seconds)
                {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("{field}.start"),
                        value: format!(
                            "{start}s: the block moves at most ±{}s (max_move)",
                            tune.max_move_seconds
                        ),
                    });
                }
                if let Some(length) = note.length {
                    validate_finite_range(&format!("{field}.length"), length, 0.25, 4.0, errors);
                }
                if let Some(target) = note.target {
                    validate_vocal_target(&target, tune, properties, &field, errors);
                }
            }
        };
        check(tune);
        emissions.attribute(
            start,
            errors.len(),
            SourceSubject {
                owner: SourceOwner::VocalTune(index),
                part: SourcePart::Whole,
            },
        );
    }
}

/// Harmony blocks: the source clip is real, one voice per clip, and the
/// interval, level and pan are inside the ranges the bake can honour.
fn validate_vocal_harmonies(
    properties: &ProjectProperties,
    track_names: &HashSet<&str>,
    audio_clips: &HashMap<&str, &AudioClip>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let mut clips_per_track: HashMap<&str, Vec<&str>> = HashMap::new();
    for clip in audio_clips.values() {
        clips_per_track
            .entry(clip.track.as_str())
            .or_default()
            .push(clip.name.as_str());
    }
    let mut names: HashSet<String> = HashSet::new();
    let mut voiced_clips: HashMap<String, String> = HashMap::new();
    for (index, harmony) in properties.vocal_harmonies.iter().enumerate() {
        let start = errors.len();
        let mut check = |harmony: &VocalHarmony| {
            if harmony.name.trim().is_empty() {
                errors.push(ValidationError::InvalidValue {
                    field: "vocal_harmony.name".to_string(),
                    value: harmony.name.clone(),
                });
            }
            if !names.insert(harmony.name.clone()) {
                errors.push(ValidationError::DuplicateVocalHarmonyName {
                    name: harmony.name.clone(),
                });
            }
            let clip_name = match (&harmony.clip, &harmony.track) {
                (Some(clip), None) => {
                    if !audio_clips.contains_key(clip.as_str()) {
                        errors.push(ValidationError::UnknownVocalHarmonyClip {
                            harmony: harmony.name.clone(),
                            clip: clip.clone(),
                        });
                        return;
                    }
                    clip.clone()
                }
                (None, Some(track)) => {
                    if !track_names.contains(track.as_str()) {
                        errors.push(ValidationError::UnknownVocalHarmonyTrack {
                            harmony: harmony.name.clone(),
                            track: track.clone(),
                        });
                        return;
                    }
                    let clips = clips_per_track
                        .get(track.as_str())
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    if clips.len() != 1 {
                        errors.push(ValidationError::MissingVocalHarmonyClip {
                            harmony: harmony.name.clone(),
                            track: track.clone(),
                        });
                        return;
                    }
                    clips[0].to_string()
                }
                (Some(clip), Some(track)) => {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("vocal harmony '{}'.selector", harmony.name),
                        value: format!("clip '{clip}' and track '{track}' are mutually exclusive"),
                    });
                    return;
                }
                (None, None) => {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("vocal harmony '{}'.selector", harmony.name),
                        value: "needs clip: or track:".to_string(),
                    });
                    return;
                }
            };
            if let Some(existing) = voiced_clips.insert(clip_name.clone(), harmony.name.clone()) {
                errors.push(ValidationError::DuplicateVocalHarmonyClip {
                    harmony: harmony.name.clone(),
                    clip: clip_name,
                    existing,
                });
            }
            let field = format!("vocal harmony '{}'", harmony.name);
            if !(-12..=12).contains(&harmony.interval) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{field}.interval"),
                    value: format!(
                        "{}: the block accepts -12..=12 diatonic steps",
                        harmony.interval
                    ),
                });
            }
            if harmony.interval == 0 {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{field}.interval"),
                    value: "0: a unison copy is not a harmony".to_string(),
                });
            }
            validate_finite_range(
                &format!("{field}.level"),
                harmony.level_db,
                -60.0,
                12.0,
                errors,
            );
            validate_finite_range(&format!("{field}.pan"), harmony.pan, -1.0, 1.0, errors);
        };
        check(harmony);
        emissions.attribute(
            start,
            errors.len(),
            SourceSubject {
                owner: SourceOwner::VocalHarmony(index),
                part: SourcePart::Whole,
            },
        );
    }
}

/// Snap fields: the reference must be a real other clip, and a policy that
/// names one automatic source cannot also name the other.
fn validate_vocal_snap(
    tune: &VocalTune,
    clip_name: &str,
    audio_clips: &HashMap<&str, &AudioClip>,
    errors: &mut Vec<ValidationError>,
) {
    let field = |item: &str| format!("vocal tune '{}'.{item}", tune.name);
    if let Some(reference) = &tune.reference {
        if reference == clip_name {
            errors.push(ValidationError::InvalidValue {
                field: field("reference"),
                value: format!("'{reference}' is the tuned clip; it cannot reference itself"),
            });
        } else if !audio_clips.contains_key(reference.as_str()) {
            errors.push(ValidationError::UnknownVocalTuneReference {
                tune: tune.name.clone(),
                reference: reference.clone(),
            });
        }
        if tune.snap == VocalSnapPolicy::Scale {
            errors.push(ValidationError::InvalidValue {
                field: field("reference"),
                value: "snap: scale keeps the scale; drop reference: or use snap: auto".to_string(),
            });
        }
    }
    if tune.snap == VocalSnapPolicy::Reference && tune.reference.is_none() {
        errors.push(ValidationError::InvalidValue {
            field: field("snap"),
            value: "snap: reference needs reference: <audio clip>".to_string(),
        });
    }
    validate_finite_range(&field("cap"), tune.snap_cap_cents, 0.0, 1200.0, errors);
    validate_finite_range(&field("window"), tune.snap_window_cents, 0.0, 200.0, errors);
}

fn validate_vocal_target(
    target: &VocalTarget,
    tune: &VocalTune,
    properties: &ProjectProperties,
    field: &str,
    errors: &mut Vec<ValidationError>,
) {
    match target {
        VocalTarget::Pitch(midi) => {
            if Pitch::from_midi(*midi).is_none() {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{field}.tgt"),
                    value: format!("MIDI note {midi} must be within 0..127"),
                });
            }
        }
        VocalTarget::Cents(cents) => {
            validate_finite_range(&format!("{field}.tgt"), *cents, 0.0, 12_700.0, errors);
        }
        VocalTarget::Semitones(semitones) => {
            validate_finite_range(&format!("{field}.tgt"), *semitones, -48.0, 48.0, errors);
        }
        VocalTarget::OffsetCents(cents) => {
            validate_finite_range(&format!("{field}.tgt"), *cents, -4800.0, 4800.0, errors);
        }
        VocalTarget::Degree { degree, octave } => {
            if !(1..=7).contains(degree) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{field}.tgt"),
                    value: format!("degree {degree} must be 1..=7"),
                });
            }
            if !(-1..=9).contains(octave) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{field}.tgt"),
                    value: format!("octave {octave} must be -1..=9"),
                });
            }
            if tune.scale.is_none() && properties.key.is_none() && properties.key_map.is_empty() {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{field}.tgt"),
                    value: "a degree target needs a scale; set scale: or @project key:".to_string(),
                });
            }
        }
    }
}

struct TrackValidationContext<'a> {
    project: &'a Project,
    preset_names: &'a HashSet<&'a str>,
    pattern_names: &'a HashSet<&'a str>,
    track_names: &'a HashSet<&'a str>,
    bus_names: &'a HashSet<&'a str>,
}

fn validate_track(
    track: &Track,
    owner: SourceOwner,
    context: &TrackValidationContext<'_>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let TrackValidationContext {
        project,
        preset_names,
        pattern_names,
        track_names,
        bus_names,
    } = *context;
    let properties = &project.properties;
    if let Err(reason) = crate::instruments::validate_midi_only_source(project, track) {
        errors.push(ValidationError::InvalidValue {
            field: format!("{}.instrument", track.name),
            value: reason,
        });
    }
    if track.name.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: "track.name".to_string(),
            value: track.name.clone(),
        });
    }
    if let Some(timeline) = &track.performance {
        if let Err(value) = timeline.validate() {
            errors.push(ValidationError::InvalidValue {
                field: format!("{}.performance", track.name),
                value,
            });
        }
        if !track.phrases.is_empty()
            || !track.patterns.is_empty()
            || !track.inline_patterns.is_empty()
            || track.pattern_clip_count() > 0
            || track.automation_count() > 0
        {
            errors.push(ValidationError::InvalidValue {
                field: format!("{}.performance", track.name),
                value: "performance commands cannot coexist with note-derived content or automation; for a sustain pedal write `@2.0 pedal down` in the phrase"
                    .into(),
            });
        }
    }
    validate_instrument_path(&track.name, &track.instrument, errors);
    if let Some(preset) = &track.preset
        && !preset_names.contains(preset.as_str())
    {
        emissions.push(
            errors,
            ValidationError::UnknownPreset {
                owner: format!("track '{}'", track.name),
                preset: preset.clone(),
            },
            SourceSubject {
                owner,
                part: SourcePart::Reference {
                    kind: ReferenceKind::Preset,
                    occurrence: 0,
                },
            },
        );
    }
    validate_mix(track, project, bus_names, errors, emissions, owner);
    if let Some(channel) = track.channel
        && !oc_device_schema::midi::is_channel(channel)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("track '{}'.channel", track.name),
            value: format!(
                "{channel} is outside {}..={}",
                oc_device_schema::midi::CHANNEL_MIN,
                oc_device_schema::midi::CHANNEL_MAX
            ),
        });
    }
    let source_controls =
        source_control_capability(project, track.preset.as_deref(), &track.instrument);
    for (field, value) in [("port", track.output_port), ("pair", track.output_pair)] {
        if let Some(value) = value
            && value > 63
        {
            errors.push(ValidationError::InvalidValue {
                field: format!("track '{}'.{field}", track.name),
                value: value.to_string(),
            });
        }
    }
    for effect in &track.effects {
        validate_effect(
            effect,
            EffectKeyOwner::Track(track.name.as_str()),
            track_names,
            bus_names,
            errors,
            emissions,
            SourceSubject {
                owner,
                part: SourcePart::Whole,
            },
        );
    }
    for (phrase_index, phrase) in track.phrases.iter().enumerate() {
        validate_phrase(
            &track.name,
            phrase,
            properties,
            &source_controls,
            owner,
            phrase_index,
            errors,
            emissions,
        );
    }
    for (pattern_index, pattern) in track.patterns.iter().enumerate() {
        validate_pattern(
            &track.name,
            pattern,
            properties,
            &source_controls,
            owner,
            pattern_index,
            errors,
            emissions,
        );
    }
    for (inline_index, pattern) in track.inline_patterns.iter().enumerate() {
        validate_pattern_def(
            pattern,
            None,
            project,
            preset_names,
            Some(&source_controls),
            Some((owner, EventContainer::InlinePattern, inline_index)),
            errors,
            emissions,
        );
    }
    for clip in track.pattern_clips() {
        if !pattern_names.contains(clip.pattern.as_str()) {
            errors.push(ValidationError::UnknownPattern {
                track: track.name.clone(),
                pattern: clip.pattern.clone(),
            });
        }
        validate_time_range_with(
            &clip.time_range,
            &format!("clip '{}' on track '{}'", clip.pattern, track.name),
            Some(properties),
            errors,
        );
        for (field, value) in [
            ("offset", clip.offset_quarters),
            ("loop", clip.loop_quarters),
        ] {
            if !value.is_finite() || value < 0.0 {
                errors.push(ValidationError::InvalidValue {
                    field: format!("clip '{}' on track '{}'.{field}", clip.pattern, track.name),
                    value: value.to_string(),
                });
            }
        }
        // A loop is the block's repeat period, so it cannot span the whole block.
        if clip.loop_quarters > 0.0
            && let Ok(clock) = crate::timing::ProjectClock::new(properties)
            && let (Ok(start), Ok(end)) = (
                clock.quarter_notes_at(&clip.time_range.start),
                clock.quarter_notes_at(&clip.time_range.end),
            )
            && clip.loop_quarters >= end - start - 1e-9
        {
            errors.push(ValidationError::InvalidValue {
                field: format!("clip '{}' on track '{}'.loop", clip.pattern, track.name),
                value: format!(
                    "{} beats is not shorter than the clip's {} beats",
                    clip.loop_quarters,
                    end - start
                ),
            });
        }
    }
    for (lane, automation) in track.automation().enumerate() {
        if !crate::automation::is_pitch_bend_lane(&automation.param) {
            continue;
        }
        for (point, anchor) in automation.points.iter().enumerate() {
            if let Err(reason) = crate::controller::BendInterval::from_point(&anchor.value)
                .and_then(|interval| interval.validate(source_controls.bend_range))
            {
                emissions.push(
                    errors,
                    ValidationError::InvalidBendPoint {
                        owner: track.name.clone(),
                        point,
                        range: source_controls.bend_range,
                        reason,
                    },
                    SourceSubject {
                        owner,
                        part: SourcePart::PitchBendPoint { lane, point },
                    },
                );
            }
        }
    }
    validate_automation_lanes(
        track.automation(),
        &track.effects,
        properties,
        &format!("track '{}'", track.name),
        synth_controls(project, track).as_ref(),
        errors,
        emissions,
        SourceSubject {
            owner,
            part: SourcePart::Whole,
        },
    );
    let gain_start = errors.len();
    validate_gain_automation(
        &track.gain_automation,
        properties,
        &format!("track '{}'", track.name),
        errors,
    );
    emissions.attribute(
        gain_start,
        errors.len(),
        SourceSubject {
            owner,
            part: SourcePart::Whole,
        },
    );
    validate_hairpins(track, project, properties, errors);
    if let Some(params) = &track.engine_params {
        if params.iter().any(|(key, _)| key == "midi_bend_range") {
            errors.push(ValidationError::InvalidValue {
                field: format!("track '{}'.engine_params.midi_bend_range", track.name),
                value: "set the preset's bend_range: instead".into(),
            });
        }
        validate_params(
            &format!("track '{}'.engine_params", track.name),
            params,
            errors,
        );
    }
}

/// What a MIDI source can accept from controller events.
#[derive(Clone)]
struct ControlSourceInfo {
    kind: crate::instruments::SourceKind,
    bend_range: f64,
    label: String,
}

impl ControlSourceInfo {
    fn has_midi(&self) -> bool {
        self.kind != crate::instruments::SourceKind::Audio
    }

    fn has_pitch_bend(&self) -> bool {
        !matches!(
            self.kind,
            crate::instruments::SourceKind::Audio | crate::instruments::SourceKind::DrumKit
        )
    }
}

/// Classify a track or pattern source for controller validation.
fn source_control_capability(
    project: &Project,
    preset_name: Option<&str>,
    instrument: &InstrumentPath,
) -> ControlSourceInfo {
    let label = match preset_name {
        Some(name) => format!("preset '{name}'"),
        None => format!("instrument '{}'", instrument.as_path()),
    };
    ControlSourceInfo {
        kind: crate::instruments::source_kind(project, preset_name, instrument),
        bend_range: crate::preset::bend_range_semitones(&project.presets, preset_name),
        label,
    }
}

fn controller_control_kind(kind: &ControllerKind) -> UnsupportedControlKind {
    match kind {
        ControllerKind::ControlChange { controller, .. } => UnsupportedControlKind::ControlChange {
            controller: *controller,
        },
        ControllerKind::PitchBend { .. } => UnsupportedControlKind::PitchBend,
        ControllerKind::ChannelPressure { .. } => UnsupportedControlKind::ChannelPressure,
        ControllerKind::PolyPressure { .. } => UnsupportedControlKind::PolyPressure,
    }
}

fn push_controller_error(
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
    subject: Option<SourceSubject>,
    error: ValidationError,
) {
    match subject {
        Some(subject) => emissions.push(errors, error, subject),
        None => errors.push(error),
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_controllers(
    owner: &str,
    controllers: &[ControllerEvent],
    source: &ControlSourceInfo,
    subject_base: Option<(SourceOwner, EventContainer, usize)>,
    end_limit: Option<f64>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    for (index, event) in controllers.iter().enumerate() {
        let field = format!("{owner}.controllers[{index}]");
        let subject = subject_base.map(|(owner, container, container_index)| SourceSubject {
            owner,
            part: SourcePart::Controller {
                container,
                index: container_index,
                occurrence: index,
            },
        });
        if !event.start_beat.is_finite() || event.start_beat < 0.0 {
            push_controller_error(
                errors,
                emissions,
                subject,
                ValidationError::InvalidValue {
                    field: format!("{field}.start_beat"),
                    value: event.start_beat.to_string(),
                },
            );
        }
        if let Some(channel) = event.channel
            && !oc_device_schema::midi::is_channel(channel)
        {
            push_controller_error(
                errors,
                emissions,
                subject,
                ValidationError::InvalidValue {
                    field: format!("{field}.channel"),
                    value: format!(
                        "{channel} is outside {}..={}",
                        oc_device_schema::midi::CHANNEL_MIN,
                        oc_device_schema::midi::CHANNEL_MAX
                    ),
                },
            );
        }
        if let Some(limit) = end_limit
            && event.start_beat > limit + 0.000_1
        {
            push_controller_error(
                errors,
                emissions,
                subject,
                ValidationError::InvalidValue {
                    field: format!("{field}.start_beat"),
                    value: format!(
                        "{} beats is past the end of {owner} ({limit} beats)",
                        event.start_beat
                    ),
                },
            );
        }
        if !source.has_midi() {
            push_controller_error(
                errors,
                emissions,
                subject,
                ValidationError::UnsupportedControl {
                    owner: owner.to_string(),
                    control: controller_control_kind(&event.kind),
                    reason: UnsupportedControlReason::NoMidiInput,
                    source_name: source.label.clone(),
                },
            );
        }
        match &event.kind {
            ControllerKind::ControlChange { controller, value } => {
                if !oc_device_schema::midi::is_seven_bit(*controller) {
                    push_controller_error(
                        errors,
                        emissions,
                        subject,
                        ValidationError::InvalidValue {
                            field: format!("{field}.controller"),
                            value: controller.to_string(),
                        },
                    );
                }
                if !oc_device_schema::midi::is_seven_bit(*value) {
                    push_controller_error(
                        errors,
                        emissions,
                        subject,
                        ValidationError::InvalidValue {
                            field: format!("{field}.value"),
                            value: value.to_string(),
                        },
                    );
                }
            }
            ControllerKind::ChannelPressure { pressure } => {
                if !oc_device_schema::midi::is_seven_bit(*pressure) {
                    push_controller_error(
                        errors,
                        emissions,
                        subject,
                        ValidationError::InvalidValue {
                            field: format!("{field}.pressure"),
                            value: pressure.to_string(),
                        },
                    );
                }
            }
            ControllerKind::PolyPressure { note, pressure } => {
                if !oc_device_schema::midi::is_seven_bit(*pressure) {
                    push_controller_error(
                        errors,
                        emissions,
                        subject,
                        ValidationError::InvalidValue {
                            field: format!("{field}.pressure"),
                            value: pressure.to_string(),
                        },
                    );
                }
                if note.checked_to_midi().is_none() {
                    push_controller_error(
                        errors,
                        emissions,
                        subject,
                        ValidationError::InvalidValue {
                            field: format!("{field}.note"),
                            value: format!(
                                "{} is outside MIDI {}..={}",
                                note.to_text(),
                                oc_device_schema::midi::SEVEN_BIT_MIN,
                                oc_device_schema::midi::SEVEN_BIT_MAX
                            ),
                        },
                    );
                }
            }
            ControllerKind::PitchBend { value } => {
                if source.has_midi() && !source.has_pitch_bend() {
                    push_controller_error(
                        errors,
                        emissions,
                        subject,
                        ValidationError::UnsupportedControl {
                            owner: owner.to_string(),
                            control: UnsupportedControlKind::PitchBend,
                            reason: UnsupportedControlReason::NotPitchedSource,
                            source_name: source.label.clone(),
                        },
                    );
                }
                match value {
                    PitchBendValue::Raw { value } => {
                        if !oc_device_schema::midi::is_pitch_bend(*value) {
                            push_controller_error(
                                errors,
                                emissions,
                                subject,
                                ValidationError::InvalidValue {
                                    field: format!("{field}.bend"),
                                    value: format!(
                                        "{value} is outside {}..={}",
                                        oc_device_schema::midi::PITCH_BEND_MIN,
                                        oc_device_schema::midi::PITCH_BEND_MAX
                                    ),
                                },
                            );
                        }
                    }
                    PitchBendValue::Semitones { semitones } => {
                        if !semitones.is_finite() {
                            push_controller_error(
                                errors,
                                emissions,
                                subject,
                                ValidationError::InvalidValue {
                                    field: format!("{field}.bend"),
                                    value: semitones.to_string(),
                                },
                            );
                        } else if source.has_midi()
                            && source.has_pitch_bend()
                            && semitones.abs() > source.bend_range + 1e-9
                        {
                            push_controller_error(
                                errors,
                                emissions,
                                subject,
                                ValidationError::InvalidValue {
                                    field: format!("{field}.bend"),
                                    value: format!(
                                        "{semitones}st is outside the preset range -{}st..={}st",
                                        source.bend_range, source.bend_range
                                    ),
                                },
                            );
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_pattern_def(
    pattern: &PatternDef,
    owner: Option<SourceOwner>,
    project: &Project,
    preset_names: &HashSet<&str>,
    fallback_source: Option<&ControlSourceInfo>,
    controller_subject: Option<(SourceOwner, EventContainer, usize)>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let properties = &project.properties;
    if pattern.name.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: "pattern.name".to_string(),
            value: pattern.name.clone(),
        });
    }
    validate_instrument_path(
        &format!("pattern '{}'", pattern.name),
        &pattern.instrument,
        errors,
    );
    if let Some(preset) = &pattern.preset
        && !preset_names.contains(preset.as_str())
    {
        let error = ValidationError::UnknownPreset {
            owner: format!("pattern '{}'", pattern.name),
            preset: preset.clone(),
        };
        if let Some(owner) = owner {
            emissions.push(
                errors,
                error,
                SourceSubject {
                    owner,
                    part: SourcePart::Reference {
                        kind: ReferenceKind::Preset,
                        occurrence: 0,
                    },
                },
            );
        } else {
            errors.push(error);
        }
    }
    if let Some(transpose) = pattern.transpose
        && !(-127..=127).contains(&transpose)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("pattern '{}'.transpose", pattern.name),
            value: format!("{transpose} is outside -127..=127 semitones"),
        });
    }
    if let Some(swing) = pattern.swing {
        validate_finite_range(
            &format!("pattern '{}'.swing", pattern.name),
            swing,
            0.0,
            100.0,
            errors,
        );
    }
    if let Some(bars) = pattern.bars
        && (!bars.is_finite() || bars <= 0.0)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("pattern '{}'.bars", pattern.name),
            value: format!("{bars} is not a length above zero"),
        });
    }
    for event in &pattern.events {
        validate_note_event(&format!("pattern '{}'", pattern.name), event, errors);
    }
    let mut content_end: f64 = 0.0;
    for event in &pattern.events {
        let gate = performance_gate_quarters(&event.modifiers)
            .ok()
            .flatten()
            .unwrap_or(event.duration.to_beats());
        content_end = content_end.max(event.start_beat + gate);
    }
    validate_pedals(
        &format!("pattern '{}'", pattern.name),
        "pattern",
        &pattern.pedals,
        (content_end > 0.0).then_some(content_end),
        &pattern.events,
        errors,
    );
    let hairpin_field = format!("pattern '{}'.hairpins", pattern.name);
    for mark in &pattern.hairpins {
        if !mark.beat.is_finite() || mark.beat < 0.0 {
            errors.push(ValidationError::InvalidValue {
                field: hairpin_field.clone(),
                value: format!(
                    "{} at beat {}: the position must be finite and at or after 0",
                    mark.kind.keyword(),
                    mark.beat
                ),
            });
        }
    }
    if !pattern.hairpins.is_empty()
        && let Ok(clock) = crate::timing::ProjectClock::new(properties)
        && let Err(value) =
            crate::dynamics::expand_pattern_with(pattern, &clock, 0.0, None, Some(0.0))
    {
        errors.push(ValidationError::InvalidValue {
            field: hairpin_field,
            value,
        });
    }
    for hit in &pattern.hits {
        validate_hit_event(&format!("pattern '{}'", pattern.name), hit, errors);
    }
    let own_source =
        source_control_capability(project, pattern.preset.as_deref(), &pattern.instrument);
    let use_fallback = pattern.preset.is_none()
        && matches!(
            pattern
                .instrument
                .category
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "" | "unknown"
        );
    let source = if use_fallback {
        fallback_source.cloned().unwrap_or(own_source)
    } else {
        own_source
    };
    validate_controllers(
        &format!("pattern '{}'", pattern.name),
        &pattern.controllers,
        &source,
        controller_subject,
        Some(pattern.length_quarters()),
        errors,
        emissions,
    );
}

/// Refuse hairpins that cannot expand, and expansions that collide with the
/// track's own gain clips.
fn validate_hairpins(
    track: &Track,
    project: &Project,
    properties: &ProjectProperties,
    errors: &mut Vec<ValidationError>,
) {
    let mut generated = Vec::new();
    for phrase in &track.phrases {
        if phrase.hairpins.is_empty() {
            continue;
        }
        let field = format!(
            "phrase '{}' on track '{}'.hairpins",
            phrase.name, track.name
        );
        for mark in &phrase.hairpins {
            if !mark.beat.is_finite() || mark.beat < 0.0 {
                errors.push(ValidationError::InvalidValue {
                    field: field.clone(),
                    value: format!(
                        "{} at beat {}: the position must be finite and at or after 0",
                        mark.kind.keyword(),
                        mark.beat
                    ),
                });
            }
        }
        match crate::dynamics::expand_phrase(phrase, properties) {
            Ok(expansions) => generated.extend(expansions.into_iter().map(|one| one.clip)),
            Err(value) => errors.push(ValidationError::InvalidValue { field, value }),
        }
    }
    if let Ok(clock) = crate::timing::ProjectClock::new(properties) {
        match crate::dynamics::pattern_placement_clips(track, project, &clock) {
            Ok(clips) => generated.extend(clips),
            // A mark that cannot expand was already named with its pattern; do
            // not repeat it for every placement. A loop-seam overlap is new.
            Err(value) => {
                let reported = errors.iter().any(|error| {
                    matches!(error, ValidationError::InvalidValue { value: seen, .. } if seen == &value)
                });
                if !reported {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("track '{}'.patterns.hairpins", track.name),
                        value,
                    });
                }
            }
        }
    }
    if generated.is_empty() {
        return;
    }
    if let Err(value) = crate::dynamics::merge_clips(&track.name, &track.gain_automation, generated)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("track '{}'.gain_automation", track.name),
            value,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_phrase(
    track: &str,
    phrase: &Phrase,
    properties: &ProjectProperties,
    source: &ControlSourceInfo,
    owner: SourceOwner,
    phrase_index: usize,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    if phrase.name.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: "phrase.name".to_string(),
            value: phrase.name.clone(),
        });
    }
    if let Some(channel) = phrase.channel
        && !oc_device_schema::midi::is_channel(channel)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("phrase '{}'.channel", phrase.name),
            value: format!(
                "{channel} is outside {}..={}",
                oc_device_schema::midi::CHANNEL_MIN,
                oc_device_schema::midi::CHANNEL_MAX
            ),
        });
    }
    let mut phrase_beats = None;
    if let Some(range) = &phrase.time_range {
        validate_time_range_with(
            range,
            &format!("phrase '{}' on track '{}'", phrase.name, track),
            Some(properties),
            errors,
        );
        let beats = match crate::timing::ProjectClock::new(properties).and_then(|clock| {
            Ok(clock.quarter_notes_at(&range.end)? - clock.quarter_notes_at(&range.start)?)
        }) {
            Ok(beats) => beats,
            Err(error) => {
                errors.push(ValidationError::InvalidValue {
                    field: format!("phrase '{}'.time_range", phrase.name),
                    value: error,
                });
                return;
            }
        };
        phrase_beats = Some(beats);
        for event in &phrase.events {
            let gate = performance_gate_quarters(&event.modifiers)
                .ok()
                .flatten()
                .unwrap_or(event.duration.to_beats());
            if event.start_beat + gate > beats + 0.000_1 {
                errors.push(ValidationError::TimeRangeOutOfBounds {
                    track: track.to_string(),
                    phrase: phrase.name.clone(),
                });
                break;
            }
        }
    }
    for event in &phrase.events {
        validate_note_event(
            &format!("phrase '{}' on track '{}'", phrase.name, track),
            event,
            errors,
        );
    }
    validate_pedals(
        &format!("phrase '{}' on track '{}'", phrase.name, track),
        "phrase",
        &phrase.pedals,
        phrase_beats,
        &phrase.events,
        errors,
    );
    validate_controllers(
        &format!("phrase '{}' on track '{}'", phrase.name, track),
        &phrase.controllers,
        source,
        Some((owner, EventContainer::Phrase, phrase_index)),
        phrase_beats,
        errors,
        emissions,
    );
}

/// Refuse pedal marks that cannot play: a lift with nothing down, a second
/// press while down, and a mark past the content it would hold.
fn validate_pedals(
    label: &str,
    kind: &str,
    pedals: &[PedalEvent],
    content_beats: Option<f64>,
    events: &[NoteEvent],
    errors: &mut Vec<ValidationError>,
) {
    let field = format!("{label}.pedals");
    let mut down_at = None;
    for pedal in pedals {
        let state = if pedal.down { "down" } else { "up" };
        if !pedal.beat.is_finite() || pedal.beat < 0.0 {
            errors.push(ValidationError::InvalidValue {
                field: field.clone(),
                value: format!(
                    "pedal {state} at beat {}: the position must be finite and at or after 0",
                    pedal.beat
                ),
            });
            continue;
        }
        if let Some(limit) = content_beats
            && pedal.beat > limit + 1e-6
        {
            errors.push(ValidationError::InvalidValue {
                field: field.clone(),
                value: format!(
                    "pedal {state} at beat {} is past the end of the {kind} ({limit} beats)",
                    pedal.beat
                ),
            });
            continue;
        }
        match (pedal.down, down_at) {
            (true, Some(since)) => errors.push(ValidationError::InvalidValue {
                field: field.clone(),
                value: format!(
                    "pedal down at beat {} while the pedal is already down since beat {since}",
                    pedal.beat
                ),
            }),
            (false, None) => errors.push(ValidationError::InvalidValue {
                field: field.clone(),
                value: format!(
                    "pedal up at beat {} without a pedal down before it",
                    pedal.beat
                ),
            }),
            (true, None) => down_at = Some(pedal.beat),
            (false, Some(_)) => down_at = None,
        }
    }
    if !pedals.is_empty() && events.is_empty() {
        errors.push(ValidationError::InvalidValue {
            field,
            value: "pedal needs notes to hold: put it where the container has note events".into(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_pattern(
    track: &str,
    pattern: &Pattern,
    properties: &ProjectProperties,
    source: &ControlSourceInfo,
    owner: SourceOwner,
    pattern_index: usize,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    if pattern.name.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: "pattern.name".to_string(),
            value: pattern.name.clone(),
        });
    }
    if pattern.repeat == 0 {
        errors.push(ValidationError::InvalidValue {
            field: format!("track '{}'.pattern '{}'.repeat", track, pattern.name),
            value: "0".to_string(),
        });
    }
    let mut end_limit = None;
    if let Some(range) = &pattern.time_range {
        validate_time_range_with(
            range,
            &format!("pattern '{}' on track '{}'", pattern.name, track),
            Some(properties),
            errors,
        );
        if let Ok(clock) = crate::timing::ProjectClock::new(properties)
            && let (Ok(start), Ok(end)) = (
                clock.quarter_notes_at(&range.start),
                clock.quarter_notes_at(&range.end),
            )
        {
            end_limit = Some((end - start).max(0.0));
        }
    }
    for hit in &pattern.hits {
        validate_hit_event(
            &format!("pattern '{}' on track '{}'", pattern.name, track),
            hit,
            errors,
        );
    }
    validate_controllers(
        &format!("pattern '{}' on track '{}'", pattern.name, track),
        &pattern.controllers,
        source,
        Some((owner, EventContainer::Pattern, pattern_index)),
        end_limit,
        errors,
        emissions,
    );
}

// The lane collection plus its owner/attribution context is one validation unit.
#[allow(clippy::too_many_arguments)]
fn validate_automation_lanes<'a>(
    lanes: impl IntoIterator<Item = &'a AutomationLane>,
    effects: &[Effect],
    properties: &ProjectProperties,
    owner: &str,
    synth: Option<&SynthControls>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
    subject: SourceSubject,
) {
    let start = errors.len();
    let lanes: Vec<_> = lanes.into_iter().collect();
    validate_dynamic_eq_lanes(&lanes, effects, properties, owner, errors);
    for lane in lanes {
        let field = format!("{owner}.automation.{}", lane.param);
        if lane.ppq > 96000 {
            errors.push(ValidationError::InvalidValue {
                field: format!("{field}.ppq"),
                value: lane.ppq.to_string(),
            });
        }
        if !lane.smoothing_ms.is_finite() || !(0.0..=MAX_SMOOTHING_MS).contains(&lane.smoothing_ms)
        {
            errors.push(ValidationError::InvalidValue {
                field: format!("{field}.smoothing"),
                value: lane.smoothing_ms.to_string(),
            });
        }
        // A muted clip is silent, not exempt: its span and its points still
        // have to make sense once the mute is lifted.
        if let Some(range) = &lane.time_range {
            validate_time_range_with(range, &field, Some(properties), errors);
        } else if lane.playlist_lane.is_some() {
            errors.push(ValidationError::InvalidAutomationLane {
                owner: owner.to_string(),
                lane: lane.param.clone(),
                reason: "a playlist row requires a scoped automation clip".into(),
            });
        }
        let typed_address = lane.address.is_some();
        let compact_curve = lane
            .points
            .iter()
            .any(|point| point.curve.needs_segments() || point.curvature.is_some());
        let effect_target = if typed_address {
            lane.address
                .as_ref()
                .is_some_and(|address| address.effect_selector().is_some())
        } else {
            lane.effect_lane().is_some()
        };
        let encoded_parameter =
            crate::automation::decode_plugin_automation_param(&lane.param).is_some();
        let pitch_bend =
            lane.continuous_pitch && crate::automation::is_pitch_bend_lane(&lane.param);
        if !typed_address
            && ((lane.value_mapping.is_some() && !effect_target)
                || (compact_curve && !effect_target && !encoded_parameter && !pitch_bend))
        {
            errors.push(ValidationError::InvalidAutomationLane {
                owner:owner.to_string(),lane:lane.param.clone(),
                reason:"compact curves require an effect or encoded plugin parameter; value mappings require an effect-parameter lane".into()
            });
        }
        if !typed_address {
            if let Err(reason) =
                crate::automation::validate_encoded_parameter_curve(lane, synth.is_some())
            {
                errors.push(ValidationError::InvalidAutomationLane {
                    owner: owner.to_string(),
                    lane: lane.param.clone(),
                    reason,
                });
            }
            if lane.value_mapping.is_some() {
                let result = crate::timing::ProjectClock::new(properties).and_then(|clock| {
                    crate::automation::LaneCurve::new(lane, &clock, 48_000, |value| match value {
                        ParamValue::Number(value) => Ok(*value),
                        _ => Err("mapped automation currently requires numeric anchors".into()),
                    })
                    .and_then(|_curve| {
                        if lane.muted && crate::automation::is_detached_effect_lane(&lane.param) {
                            return Ok(());
                        }
                        let (target, parameter) = lane
                            .effect_lane()
                            .ok_or("mapped automation requires an effect target")?;
                        let index = crate::automation::resolve_effect(effects, target)?;
                        let effect = &effects[index];
                        let device_id = effect.effect_type.device_id();
                        if device_id.is_none()
                            && !matches!(effect.effect_type, EffectType::Plugin(_))
                        {
                            return Err(
                                "mapped automation recipient has no declared numeric domain".into(),
                            );
                        }
                        crate::automation::validate_mapped_bounds(
                            parameter,
                            device_id,
                            Some(crate::automation::authored_mapped_bounds(lane)?),
                        )
                    })
                });
                if let Err(reason) = result {
                    errors.push(ValidationError::InvalidAutomationLane {
                        owner: owner.to_string(),
                        lane: lane.param.clone(),
                        reason,
                    });
                }
            }
        } else if lane.value_mapping.is_some()
            && let Err(reason) = crate::timing::ProjectClock::new(properties).and_then(|clock| {
                crate::automation::LaneCurve::new(lane, &clock, 48_000, |value| match value {
                    ParamValue::Number(value) => Ok(*value),
                    _ => Err("mapped automation currently requires numeric anchors".into()),
                })
                .map(|_| ())
            })
        {
            errors.push(ValidationError::InvalidAutomationLane {
                owner: owner.to_string(),
                lane: lane.param.clone(),
                reason,
            });
        }
        let effect_lane = !typed_address && lane.param.contains('.');
        if !typed_address
            && lane.is_recorded()
            && (!effect_lane || lane.time_range.is_none() || lane.points.is_empty())
        {
            errors.push(ValidationError::InvalidAutomationLane {
                owner: owner.to_string(),
                lane: lane.param.clone(),
                reason: "Recorded automation requires samples and a scoped effect parameter."
                    .to_string(),
            });
        }
        if typed_address {
            // Typed address targets validate in the address pass; curves,
            // smoothing and LFO are legal on both parameter and mixer targets.
        } else if effect_lane {
            validate_effect_lane(lane, effects, owner, synth, errors);
        } else if lane.smoothing_ms != 0.0
            || (!encoded_parameter
                && !pitch_bend
                && lane.points.iter().any(|point| point.curve != Curve::Linear))
        {
            errors.push(ValidationError::InvalidAutomationLane {
                owner: owner.to_string(),
                lane: lane.param.clone(),
                reason:
                    "curves and smoothing apply to effect-parameter lanes; a control lane is an event step list"
                        .to_string(),
            });
        }
        if !typed_address
            && !effect_lane
            && let Some(reason) = synth.and_then(|synth| synth_lane_reason(lane, synth))
        {
            errors.push(ValidationError::InvalidAutomationLane {
                owner: owner.to_string(),
                lane: lane.param.clone(),
                reason,
            });
        }
        if lane.is_lfo() {
            if !typed_address && !effect_lane {
                errors.push(ValidationError::InvalidAutomationLane {
                    owner: owner.to_string(),
                    lane: lane.param.clone(),
                    reason:
                        "LFO mode applies to effect-parameter lanes; a control lane is an event step list"
                            .to_string(),
                });
            }
            if let Err(reason) = crate::automation::validate_lane_lfo(&lane.lfo) {
                errors.push(ValidationError::InvalidAutomationLane {
                    owner: owner.to_string(),
                    lane: lane.param.clone(),
                    reason,
                });
            }
        }
        let tick_clock = if lane.ppq == 0 {
            None
        } else {
            crate::timing::ProjectClock::new(properties).ok()
        };
        for point in &lane.points {
            if lane.ppq != 0 {
                if let Some(clock) = &tick_clock
                    && let Err(value) = clock.quarter_notes_at_ppq(&point.position, lane.ppq)
                {
                    errors.push(ValidationError::InvalidValue {
                        field: field.clone(),
                        value,
                    });
                }
            } else {
                validate_bar_beat(&point.position, &field, Some(properties), errors);
            }
            validate_param_value(&field, &point.value, errors);
            if matches!(point.curve, Curve::Bezier(_)) && point.value.as_f64().is_none() {
                errors.push(ValidationError::InvalidAutomationLane {
                    owner: owner.to_string(),
                    lane: lane.param.clone(),
                    reason: "Bézier interpolation requires numeric anchors".into(),
                });
            }
            if let Some(curvature) = point.curvature
                && (point.curve != Curve::Exponential
                    || !oc_device_schema::automation_curves::valid_curvature(curvature))
            {
                errors.push(ValidationError::InvalidAutomationLane {
                    owner: owner.to_string(),
                    lane: lane.param.clone(),
                    reason: "curvature requires curve=exponential and the supported finite range"
                        .into(),
                });
            }
            if let Some(tension) = point.tension {
                if point.curve != Curve::Smooth {
                    errors.push(ValidationError::InvalidAutomationLane {
                        owner: owner.to_string(),
                        lane: lane.param.clone(),
                        reason: "tension needs curve=smooth".to_string(),
                    });
                } else if !tension.is_finite() || !(0.0..=1.0).contains(&tension) {
                    errors.push(ValidationError::InvalidValue {
                        field: format!("{field}.tension"),
                        value: tension.to_string(),
                    });
                }
            }
        }
    }
    emissions.attribute(start, errors.len(), subject);
}

fn validate_dynamic_eq_lanes(
    lanes: &[&AutomationLane],
    effects: &[Effect],
    properties: &ProjectProperties,
    owner: &str,
    errors: &mut Vec<ValidationError>,
) {
    use crate::automation::{
        DynamicEqLaneControl, DynamicEqLaneMode, LaneCurve, dynamic_eq_kind,
        dynamic_eq_lane_control, dynamic_eq_octaves, resolve_effect,
    };
    let clock = crate::timing::ProjectClock::new(properties).ok();
    let mut modes: HashMap<_, DynamicEqLaneMode> = HashMap::new();
    let mut targets = Vec::new();
    for lane in lanes
        .iter()
        .filter(|lane| lane.address.is_none() && !lane.muted)
    {
        let Some((effect, parameter)) = lane.effect_lane() else {
            continue;
        };
        let Ok(index) = resolve_effect(effects, effect) else {
            continue;
        };
        if effects[index].effect_type != EffectType::DynamicEq {
            continue;
        }
        let Some((band, control)) = dynamic_eq_lane_control(parameter) else {
            continue;
        };
        let bounds = if control == DynamicEqLaneControl::Width {
            clock.as_ref().and_then(|clock| {
                LaneCurve::new(lane, clock, 48_000, |value| {
                    dynamic_eq_octaves(value).ok_or_else(|| "width requires octaves".into())
                })
                .ok()?
                .value_bounds()
            })
        } else {
            None
        };
        modes
            .entry((index, band))
            .or_default()
            .observe(control, bounds);
        targets.push((lane, index, band, control, bounds));
    }
    for (lane, index, band, control, bounds) in targets {
        let effect = &effects[index];
        let param = |suffix| {
            let name = format!("{band}_{suffix}");
            effect
                .params
                .iter()
                .find(|(key, _)| *key == name)
                .map(|entry| &entry.1)
        };
        if let Some(kind) = modes[&(index, band)].inactive(
            control,
            param("type").and_then(dynamic_eq_kind).unwrap_or_default(),
            param("width")
                .and_then(dynamic_eq_octaves)
                .unwrap_or_default(),
            bounds,
        ) {
            errors.push(ValidationError::InactiveDynamicEqLane {
                owner: owner.into(),
                lane: lane.param.clone(),
                kind,
            });
        }
    }
}

/// General MIDI control names a control lane may use on a built-in synth track.
/// They are the vocabulary MIDI import and export share, so a lane keeps its
/// meaning across a round trip; a name outside it is refused.
fn is_gm_control_name(normalized: &str) -> bool {
    matches!(
        normalized,
        "mod"
            | "modulation"
            | "vibrato"
            | "volume"
            | "vol"
            | "pan"
            | "expression"
            | "dynamics"
            | "sustain"
            | "sustainpedal"
            | "damper"
            | "damperpedal"
            | "halfpedal"
            | "resonance"
            | "brightness"
            | "timbre"
            | "pressure"
            | "aftertouch"
            | "channelpressure"
    )
}

/// The control names a built-in OpenSynth track can automate: the preset's own
/// control declarations, which the interpreter turns into patch parameters.
struct SynthControls {
    declared: HashSet<String>,
}

/// Control declarations a built-in synth track resolves, or None when the
/// track plays another sound source.
fn synth_controls(project: &Project, track: &Track) -> Option<SynthControls> {
    let resolved_preset;
    let params: &[(String, ParamValue)] = match track.preset.as_deref() {
        Some(name) => {
            resolved_preset = crate::preset::resolve_preset(&project.presets, name).ok()?;
            let preset = &resolved_preset;
            if preset.plugin.as_deref() != Some(oc_device_schema::synth::SYNTH_PLUGIN_ID) {
                return None;
            }
            &preset.params
        }
        None => {
            let instrument = crate::instruments::track_instrument(project, track)?;
            if crate::instruments::default_patch_plugin(instrument)
                != Some(oc_device_schema::synth::SYNTH_PLUGIN_ID)
            {
                return None;
            }
            return Some(SynthControls {
                declared: HashSet::new(),
            });
        }
    };
    let mut declared = HashSet::new();
    for (name, _) in params {
        let normalized = crate::automation::normalize_param_name(name);
        // `control.<lane>.param` and `control.<lane>.cc` map a lane name onto
        // something the synth does read.
        if let Some(control) = normalized
            .strip_prefix("control")
            .and_then(|rest| {
                rest.strip_suffix("param")
                    .or_else(|| rest.strip_suffix("cc14"))
                    .or_else(|| rest.strip_suffix("cc"))
            })
            .filter(|control| !control.is_empty())
        {
            declared.insert(control.to_string());
        }
    }
    Some(SynthControls { declared })
}

/// Why a control lane on a built-in synth track cannot sound.
fn synth_lane_reason(lane: &AutomationLane, synth: &SynthControls) -> Option<String> {
    let normalized = crate::automation::normalize_param_name(&lane.param);
    if crate::automation::is_pitch_bend_lane(&lane.param) {
        return None;
    }
    if crate::automation::decode_plugin_automation_param(&lane.param).is_some() {
        return None;
    }
    if synth.declared.contains(&normalized) {
        return None;
    }
    if is_gm_control_name(&normalized) {
        return None;
    }
    const WORKS: &str = "the General MIDI controls (mod, volume, pan, expression, sustain, resonance, brightness, pressure), pitch_bend and patch parameters written as pluginparam_<hex>";
    Some(format!(
        "the built-in synth has no control named '{}', so this lane is silent; it reads {WORKS}",
        lane.param
    ))
}

/// `<effect>.<parameter>` lanes must name one declared effect of the owner and
/// a parameter that effect exposes.
fn validate_effect_lane(
    lane: &AutomationLane,
    effects: &[Effect],
    owner: &str,
    synth: Option<&SynthControls>,
    errors: &mut Vec<ValidationError>,
) {
    if lane.muted && crate::automation::is_detached_effect_lane(&lane.param) {
        return;
    }
    if synth.is_some() && oc_device_schema::synth::is_known_param(&lane.param) {
        errors.push(ValidationError::InvalidAutomationLane {
            owner: owner.to_string(),
            lane: lane.param.clone(),
            reason: format!(
                "the built-in synth patch parameter '{}' is not an effect or control lane; write it as {}",
                lane.param,
                crate::automation::encode_plugin_automation_param(&lane.param)
            ),
        });
        return;
    }
    let lane_reason = match crate::automation::effect_lane(&lane.param) {
        Some((target, parameter))
            if is_lane_identifier(target) && is_lane_identifier(parameter) =>
        {
            match crate::automation::resolve_effect(effects, target) {
                Ok(index) => match oc_device_schema::effect_slot::SlotControl::from_id(parameter) {
                    Some(control) => {
                        if let Err(kind) =
                            crate::automation::validate_slot_lane_typed(lane, control)
                        {
                            errors.push(ValidationError::InvalidSlotAutomationLane {
                                owner: owner.to_string(),
                                lane: lane.param.clone(),
                                kind,
                            });
                            return;
                        }
                        None
                    }
                    None => {
                        let effect = &effects[index];
                        if !crate::automation::supports_bezier_effect(
                            &effect.effect_type,
                            parameter,
                        ) && lane
                            .points
                            .iter()
                            .any(|point| matches!(point.curve, Curve::Bezier(_)))
                        {
                            Some(
                                "Bézier interpolation requires a continuous effect parameter"
                                    .into(),
                            )
                        } else {
                            crate::automation::validate_device_param(effect, parameter).err()
                        }
                    }
                },
                Err(reason) => Some(reason),
            }
        }
        _ => Some(
            "effect lanes are <effect>.<parameter> with identifier names, or fx<N>.<parameter>"
                .to_string(),
        ),
    };
    if let Some(reason) = lane_reason {
        errors.push(ValidationError::InvalidAutomationLane {
            owner: owner.to_string(),
            lane: lane.param.clone(),
            reason,
        });
    }
}

fn is_lane_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_alphabetic() || first == b'_' || first == b'/' => {}
        _ => return false,
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'/')
}

fn validate_gain_automation(
    clips: &[GainAutomation],
    properties: &ProjectProperties,
    owner: &str,
    errors: &mut Vec<ValidationError>,
) {
    if clips.is_empty() {
        return;
    }
    let clock = match crate::timing::ProjectClock::new(properties) {
        Ok(clock) => clock,
        Err(value) => {
            errors.push(ValidationError::InvalidValue {
                field: format!("{owner}.gain_automation"),
                value,
            });
            return;
        }
    };
    let mut last_end = None;
    for clip in clips {
        let segments = clip.interpolation == GainInterpolation::Segments;
        if segments {
            if let Err(value) = crate::gain_automation::compile_segments(clip, &clock, 48_000) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{owner}.gain_automation"),
                    value,
                });
            }
        } else if clip.value_mapping.is_some() || clip.preserve_discontinuities {
            errors.push(ValidationError::InvalidValue {
                field: format!("{owner}.gain_automation"),
                value: "mapping and discontinuities require interpolation=Segments".into(),
            });
        }
        if clip.ppq == 0 || clip.ppq > 96000 {
            errors.push(ValidationError::InvalidValue {
                field: format!("{owner}.gain_automation.ppq"),
                value: clip.ppq.to_string(),
            });
            continue;
        }
        let mut invalid_position = false;
        for position in std::iter::once(&clip.time_range.start)
            .chain(std::iter::once(&clip.time_range.end))
            .chain(clip.points.iter().map(|p| &p.position))
        {
            if let Err(value) = clock.quarter_notes_at_ppq(position, clip.ppq) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{owner}.gain_automation"),
                    value,
                });
                invalid_position = true;
            }
        }
        if invalid_position {
            continue;
        }
        let beat = |p: &BarBeat| {
            clock
                .quarter_notes_at_ppq(p, clip.ppq)
                .expect("checked gain position")
        };
        validate_time_range_with(&clip.time_range, owner, Some(properties), errors);
        let start = beat(&clip.time_range.start);
        let end = beat(&clip.time_range.end);
        if last_end.is_some_and(|previous| start < previous) || clip.points.is_empty() {
            errors.push(ValidationError::InvalidValue {
                field: format!("{owner}.gain_automation"),
                value: "overlapping/unsorted or empty clips".into(),
            });
        }
        last_end = Some(end);
        let mut previous = None;
        for p in &clip.points {
            if !segments && (p.curve.needs_segments() || p.curvature.is_some()) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{owner}.gain_automation.points"),
                    value: "compact gain points require interpolation=Segments".into(),
                });
            }
            validate_bar_beat(&p.position, owner, Some(properties), errors);
            let position = beat(&p.position);
            // A point on the range end is the last interpolated value, not an
            // out-of-range position, so it stays legal.
            if (!segments && (position < start || position > end))
                || previous.is_some_and(|v| {
                    if segments && clip.preserve_discontinuities {
                        position < v
                    } else {
                        position <= v
                    }
                })
            {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{owner}.gain_automation.points"),
                    value: "out of range or not strictly increasing".into(),
                });
            }
            previous = Some(position);
            match p.value {
                ParamValue::Number(v) if segments && clip.value_mapping.is_some() => {
                    if !v.is_finite() {
                        errors.push(ValidationError::InvalidValue {
                            field: owner.into(),
                            value: "gain mapping input must be finite".into(),
                        });
                    }
                }
                ParamValue::Number(v) => validate_finite_range(owner, v, 0.0, 16.0, errors),
                _ => errors.push(ValidationError::InvalidValue {
                    field: owner.into(),
                    value: "gain must be a linear numeric factor".into(),
                }),
            }
        }
    }
}

// The route collection and its owner/attribution context are one validation unit.
#[allow(clippy::too_many_arguments)]
fn validate_bus(
    bus: &Bus,
    bus_index: usize,
    project: &Project,
    track_names: &HashSet<&str>,
    bus_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
    subject: SourceSubject,
) {
    if bus.name.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: "bus.name".to_string(),
            value: bus.name.clone(),
        });
    }
    validate_finite_range(
        &format!("bus '{}'.volume_db", bus.name),
        bus.volume_db,
        -120.0,
        24.0,
        errors,
    );
    validate_bus_routes(bus, bus_index, project, bus_names, errors, emissions);
    for effect in &bus.effects {
        validate_effect(
            effect,
            EffectKeyOwner::Bus(bus.name.as_str()),
            track_names,
            bus_names,
            errors,
            emissions,
            subject,
        );
    }
}

struct RouteSources<'a> {
    track_names: &'a HashSet<&'a str>,
    bus_names: &'a HashSet<&'a str>,
    control_sources: &'a HashMap<&'a str, &'a ControlSource>,
}

/// Refuse a cycle over the union of audio routes and key edges. Bus-route cycles
/// keep their own message; a cycle that only closes through a key edge is
/// reported here, naming its members.
/// Validate the device-input routes of one owner's chain.
///
/// A control route must name a declared `@control_source` and a device that
/// declares a control port; an audio route must name a track (or, on a bus, a
/// bus) and a device with an audio key port. The control route is the one edge
/// kind that does not form a signal loop: control is evaluated before its
/// consumer, so only the feed track reading its own output is refused.
// The route collection plus its owner/attribution context is one validation unit.
#[allow(clippy::too_many_arguments)]
fn validate_input_routes(
    owner: &str,
    consumer_track: Option<&str>,
    effects: &[Effect],
    routes: &[InputRoute],
    sources: &RouteSources<'_>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
    subject: SourceSubject,
) {
    let start = errors.len();
    let RouteSources {
        track_names,
        bus_names,
        control_sources,
    } = *sources;
    let mut seen: HashMap<(RouteKind, String), ()> = HashMap::new();
    for route in routes {
        if seen
            .insert((route.kind, route.target.clone()), ())
            .is_some()
        {
            errors.push(ValidationError::DuplicateInputRoute {
                owner: owner.to_string(),
                target: route.target.clone(),
                kind: route.kind.as_str().to_string(),
            });
        }
        let effect = match crate::automation::resolve_effect(effects, &route.target) {
            Ok(index) => &effects[index],
            Err(reason) => {
                errors.push(ValidationError::InvalidRouteTarget {
                    owner: owner.to_string(),
                    target: route.target.clone(),
                    kind: RouteTargetErrorKind::UnknownEffect,
                    reason,
                });
                continue;
            }
        };
        let effect_name = effect.effect_type.lane_name().to_string();
        let device = effect
            .effect_type
            .device_id()
            .and_then(oc_device_schema::find_device);
        match route.kind {
            RouteKind::Midi => {
                if !track_names.contains(route.source.as_str()) {
                    errors.push(ValidationError::UnknownRouteSource {
                        owner: owner.to_string(),
                        kind: "midi".into(),
                        name: route.source.clone(),
                    });
                }
                if !matches!(effect.effect_type, EffectType::Plugin(_)) {
                    errors.push(ValidationError::InvalidRouteTarget {
                        owner: owner.to_string(),
                        target: route.target.clone(),
                        kind: RouteTargetErrorKind::MidiInputMissing,
                        reason: "device has no MIDI input".into(),
                    });
                }
            }
            RouteKind::Audio => {
                if route.source == consumer_track.unwrap_or("") {
                    errors.push(ValidationError::SidechainSelfKey {
                        owner: owner.to_string(),
                        key: route.source.clone(),
                    });
                    continue;
                }
                let is_track = track_names.contains(route.source.as_str());
                let is_bus = bus_names.contains(route.source.as_str());
                if !is_track && !is_bus {
                    errors.push(ValidationError::UnknownRouteSource {
                        owner: owner.to_string(),
                        kind: "audio".into(),
                        name: route.source.clone(),
                    });
                    continue;
                }
                if consumer_track.is_some() && is_bus {
                    errors.push(ValidationError::SidechainKeyBusOnTrack {
                        owner: owner.to_string(),
                        key: route.source.clone(),
                    });
                    continue;
                }
                if let Some(device) = device
                    && !device
                        .ports
                        .iter()
                        .any(|port| port.kind == oc_device_schema::PortKind::Audio && !port.sums)
                {
                    errors.push(ValidationError::InvalidRouteTarget {
                        owner: owner.to_string(),
                        target: route.target.clone(),
                        kind: RouteTargetErrorKind::AudioKeyInputMissing,
                        reason: format!("{effect_name} has no audio key input"),
                    });
                }
            }
            RouteKind::Control => {
                let Some(source) = control_sources.get(route.source.as_str()) else {
                    errors.push(ValidationError::UnknownRouteSource {
                        owner: owner.to_string(),
                        kind: "control".into(),
                        name: route.source.clone(),
                    });
                    continue;
                };
                if let Some(track) = consumer_track
                    && source.source_track == track
                {
                    errors.push(ValidationError::ControlRouteCycle {
                        owner: owner.to_string(),
                        control: source.name.clone(),
                        reason: format!(
                            "control source '{}' reads track '{}', which is the track using it",
                            source.name, source.source_track
                        ),
                    });
                    continue;
                }
                if let Some(device) = device {
                    if !device
                        .ports
                        .iter()
                        .any(|port| port.kind == oc_device_schema::PortKind::Control)
                    {
                        let ports = device
                            .ports
                            .iter()
                            .map(|port| port.id)
                            .collect::<Vec<_>>()
                            .join(", ");
                        errors.push(ValidationError::ControlInputRefused {
                            owner: owner.to_string(),
                            effect: effect_name,
                            ports,
                        });
                    }
                } else {
                    errors.push(ValidationError::ControlInputRefused {
                        owner: owner.to_string(),
                        effect: effect_name,
                        ports: "plugin (no control input)".into(),
                    });
                }
            }
        }
    }
    emissions.attribute(start, errors.len(), subject);
}

/// Refuse a loop over control edges. A control edge is evaluated before its
/// consumer, so a feed track downstream of its own consumer would be a loop.
/// A track reading its own control input is reported per route, not here.
fn validate_control_route_cycles(
    project: &Project,
    control_sources: &HashMap<&str, &ControlSource>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let error_start = errors.len();
    let mut names: Vec<&str> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for track in &project.tracks {
        if !index.contains_key(track.name.as_str()) {
            index.insert(track.name.as_str(), names.len());
            names.push(track.name.as_str());
        }
    }
    let mut edges = vec![Vec::new(); names.len()];
    for track in &project.tracks {
        let Some(&consumer) = index.get(track.name.as_str()) else {
            continue;
        };
        for route in track
            .input_routes
            .iter()
            .filter(|route| route.kind == RouteKind::Control)
        {
            let Some(source) = control_sources.get(route.source.as_str()) else {
                continue;
            };
            let Some(&feed) = index.get(source.source_track.as_str()) else {
                continue;
            };
            if feed != consumer {
                edges[feed].push(consumer);
            }
        }
    }
    let cyclic = cyclic_nodes(&edges);
    let Some(start) = (0..cyclic.len()).find(|node| cyclic[*node]) else {
        return;
    };
    let Some(cycle) = cycle_through(start, &edges, &cyclic) else {
        return;
    };
    let labels: Vec<String> = cycle
        .iter()
        .map(|node| format!("track '{}'", names[*node]))
        .collect();
    errors.push(ValidationError::ControlRouteLoop {
        cycle: labels.join(" -> "),
    });
    emissions.attribute(
        error_start,
        errors.len(),
        SourceSubject {
            owner: SourceOwner::Project,
            part: SourcePart::Whole,
        },
    );
}

fn validate_signal_cycles(
    project: &Project,
    track_names: &HashSet<&str>,
    bus_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let start = errors.len();
    let mut nodes: Vec<&str> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for name in project
        .tracks
        .iter()
        .map(|track| track.name.as_str())
        .chain(project.buses.iter().map(|bus| bus.name.as_str()))
    {
        if !index.contains_key(name) {
            index.insert(name, nodes.len());
            nodes.push(name);
        }
    }
    let mut edges = vec![Vec::new(); nodes.len()];
    for track in &project.tracks {
        let Some(&from) = index.get(track.name.as_str()) else {
            continue;
        };
        let targets = track
            .mix
            .sends
            .iter()
            .map(|send| send.target.as_str())
            .chain(
                track
                    .mix
                    .output
                    .as_deref()
                    .filter(|output| *output != "master"),
            );
        for target in targets {
            if let Some(&to) = index.get(target) {
                edges[from].push(to);
            }
        }
    }
    for bus in &project.buses {
        let Some(&from) = index.get(bus.name.as_str()) else {
            continue;
        };
        let route_targets: Vec<&str> = bus
            .route_entries
            .iter()
            .filter_map(|entry| match &entry.destination {
                RouteDestination::Bus(name) if name != "master" => Some(name.as_str()),
                _ => None,
            })
            .collect();
        for route in route_targets {
            if let Some(&to) = index.get(route) {
                edges[from].push(to);
            }
        }
    }
    let mut key_edges: Vec<(usize, usize)> = Vec::new();
    let mut add_key = |from: Option<usize>, to: Option<usize>| {
        if let (Some(from), Some(to)) = (from, to) {
            edges[from].push(to);
            key_edges.push((from, to));
        }
    };
    for track in &project.tracks {
        for effect in &track.effects {
            let Some(source) = &effect.sidechain_source else {
                continue;
            };
            if track_names.contains(source.as_str()) && !bus_names.contains(source.as_str()) {
                add_key(
                    index.get(source.as_str()).copied(),
                    index.get(track.name.as_str()).copied(),
                );
            }
        }
        for route in track
            .input_routes
            .iter()
            .filter(|route| route.kind == RouteKind::Audio)
        {
            if track_names.contains(route.source.as_str())
                && !bus_names.contains(route.source.as_str())
            {
                add_key(
                    index.get(route.source.as_str()).copied(),
                    index.get(track.name.as_str()).copied(),
                );
            }
        }
    }
    for bus in &project.buses {
        for effect in &bus.effects {
            let Some(source) = &effect.sidechain_source else {
                continue;
            };
            if source != &bus.name
                && (track_names.contains(source.as_str()) || bus_names.contains(source.as_str()))
            {
                add_key(
                    index.get(source.as_str()).copied(),
                    index.get(bus.name.as_str()).copied(),
                );
            }
        }
        for route in bus
            .input_routes
            .iter()
            .filter(|route| route.kind == RouteKind::Audio)
        {
            if route.source != bus.name
                && (track_names.contains(route.source.as_str())
                    || bus_names.contains(route.source.as_str()))
            {
                add_key(
                    index.get(route.source.as_str()).copied(),
                    index.get(bus.name.as_str()).copied(),
                );
            }
        }
    }
    let mut cyclic = cyclic_nodes(&edges);
    let mut reported: HashSet<Vec<usize>> = HashSet::new();
    while let Some(start) = (0..cyclic.len()).find(|node| cyclic[*node]) {
        let Some(cycle) = cycle_through(start, &edges, &cyclic) else {
            cyclic[start] = false;
            continue;
        };
        let mut members: Vec<usize> = cycle[..cycle.len() - 1].to_vec();
        members.sort_unstable();
        let through_key = cycle
            .windows(2)
            .any(|pair| key_edges.contains(&(pair[0], pair[1])));
        if through_key && reported.insert(members) {
            let labels: Vec<String> = cycle
                .iter()
                .map(|node| {
                    let name = nodes[*node];
                    if bus_names.contains(name) {
                        format!("bus '{name}'")
                    } else {
                        format!("track '{name}'")
                    }
                })
                .collect();
            errors.push(ValidationError::SidechainCycle {
                cycle: labels.join(" -> "),
            });
        }
        for node in cycle {
            cyclic[node] = false;
        }
    }
    emissions.attribute(
        start,
        errors.len(),
        SourceSubject {
            owner: SourceOwner::Project,
            part: SourcePart::Whole,
        },
    );
}

/// Nodes that survive peeling every zero-indegree node: each is on a cycle or
/// downstream of one.
fn cyclic_nodes(edges: &[Vec<usize>]) -> Vec<bool> {
    let mut indegree = vec![0_usize; edges.len()];
    for targets in edges {
        for &target in targets {
            indegree[target] += 1;
        }
    }
    let mut ready: Vec<usize> = (0..edges.len())
        .filter(|index| indegree[*index] == 0)
        .collect();
    while let Some(node) = ready.pop() {
        for &next in &edges[node] {
            indegree[next] -= 1;
            if indegree[next] == 0 {
                ready.push(next);
            }
        }
    }
    indegree.into_iter().map(|degree| degree > 0).collect()
}

/// One cycle inside the residual graph, closed on its first node.
fn cycle_through(start: usize, edges: &[Vec<usize>], cyclic: &[bool]) -> Option<Vec<usize>> {
    let mut path = vec![start];
    let mut visited = vec![usize::MAX; edges.len()];
    visited[start] = 0;
    let mut node = start;
    loop {
        let next = *edges[node].iter().find(|next| cyclic[**next])?;
        if visited[next] != usize::MAX {
            let mut cycle = path[visited[next]..].to_vec();
            cycle.push(next);
            return Some(cycle);
        }
        visited[next] = path.len();
        path.push(next);
        node = next;
    }
}

fn validate_routing_cycles(
    buses: &[Bus],
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    // Peel the acyclic part once. A bus feeding two branches that rejoin
    // must not multiply the cost of checking every downstream path.
    let names: HashMap<_, _> = buses
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.as_str(), i))
        .collect();
    let edges: Vec<Vec<_>> = buses
        .iter()
        .map(|bus| {
            bus.route_entries
                .iter()
                .filter_map(|route| match &route.destination {
                    RouteDestination::Bus(name) => names.get(name.as_str()).copied(),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let residual = cyclic_nodes(&edges);
    for (index, bus) in buses.iter().enumerate() {
        let root = names[bus.name.as_str()];
        if !residual[root] {
            continue;
        }
        let start = errors.len();
        if let Some(path) = routing_cycle_at(root, &edges, &residual) {
            let cycle = path
                .into_iter()
                .map(|i| buses[i].name.as_str())
                .collect::<Vec<_>>()
                .join(" -> ");
            errors.push(ValidationError::RoutingCycle { cycle });
        }
        emissions.attribute(
            start,
            errors.len(),
            SourceSubject {
                owner: SourceOwner::Bus(index),
                part: SourcePart::Whole,
            },
        );
    }
}

// Unlike a signal-cycle summary, a routing diagnostic belongs to every
// bus on the cycle. A residual node can also be downstream of a cycle.
// Search for a return to this specific root in declaration order.
fn routing_cycle_at(start: usize, edges: &[Vec<usize>], residual: &[bool]) -> Option<Vec<usize>> {
    let mut seen = vec![false; edges.len()];
    let mut stack = vec![(start, edges[start].iter())];
    seen[start] = true;
    while let Some((_, targets)) = stack.last_mut() {
        let Some(&next) = targets.next() else {
            stack.pop();
            continue;
        };
        if next == start {
            return Some(stack.into_iter().map(|(i, _)| i).chain([start]).collect());
        }
        if residual[next] && !seen[next] {
            seen[next] = true;
            stack.push((next, edges[next].iter()));
        }
    }
    None
}

fn validate_mix(
    track: &Track,
    project: &Project,
    bus_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
    owner: SourceOwner,
) {
    let mix = &track.mix;
    let name = &track.name;
    validate_finite_range(
        &format!("track '{}'.volume_db", name),
        mix.volume_db,
        -120.0,
        24.0,
        errors,
    );
    validate_finite_range(&format!("track '{}'.pan", name), mix.pan, -1.0, 1.0, errors);
    if let Some(output) = &mix.output
        && output != "master"
        && !bus_names.contains(output.as_str())
    {
        errors.push(ValidationError::UnknownBus {
            track: name.to_string(),
            bus: output.clone(),
        });
    }
    let subject = |kind: ReferenceKind, occurrence: usize| SourceSubject {
        owner,
        part: SourcePart::Reference { kind, occurrence },
    };
    let mut route_names = HashSet::new();
    let mut destinations: Vec<(usize, CanonicalRouteDestination)> = Vec::new();
    for (send_index, send) in mix.sends.iter().enumerate() {
        let destination_label = send
            .destination
            .as_ref()
            .map(RouteDestination::canonical_text)
            .unwrap_or_else(|| send.target.clone());
        let destination_key = send
            .destination
            .as_ref()
            .map(|destination| resolved_destination_identity(project, destination))
            .unwrap_or_else(|| CanonicalRouteDestination::Bus(send.target.clone()));
        destinations.push((send_index, destination_key));
        if let Some(destination) = &send.destination {
            if let Err(issue) = validate_route_destination(project, destination) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteTarget {
                        owner: format!("track '{name}'"),
                        target: destination.canonical_text(),
                        kind: issue.kind,
                        reason: issue.reason,
                    },
                    subject(ReferenceKind::SendDestination, send_index),
                );
            }
            match destination {
                RouteDestination::Sidechain { .. } => {
                    emissions.push(
                        errors,
                        ValidationError::NotYetPlayable {
                            owner: format!("track '{name}'"),
                            path: format!("track:{name}.mix"),
                            form: PlaybackGap::SidechainSend,
                            detail: destination.canonical_text(),
                        },
                        subject(ReferenceKind::SendDestination, send_index),
                    );
                }
                RouteDestination::Master => {
                    emissions.push(
                        errors,
                        ValidationError::NotYetPlayable {
                            owner: format!("track '{name}'"),
                            path: format!("track:{name}.mix"),
                            form: PlaybackGap::SendMasterDestination,
                            detail: destination.canonical_text(),
                        },
                        subject(ReferenceKind::SendDestination, send_index),
                    );
                }
                RouteDestination::Bus(_) => {}
            }
        } else if !bus_names.contains(send.target.as_str()) {
            emissions.push(
                errors,
                ValidationError::UnknownBus {
                    track: name.to_string(),
                    bus: send.target.clone(),
                },
                subject(ReferenceKind::SendDestination, send_index),
            );
        }
        if send.effective_tap() == RouteTap::PreFx {
            emissions.push(
                errors,
                ValidationError::NotYetPlayable {
                    owner: format!("track '{name}'"),
                    path: format!("track:{name}.mix"),
                    form: PlaybackGap::SendPreFxTap,
                    detail: destination_label.clone(),
                },
                subject(ReferenceKind::SendTap, send_index),
            );
        }
        if send.amount.is_finite() && !(0.0..=4.0).contains(&send.amount) {
            emissions.push(
                errors,
                ValidationError::InvalidRouteMap {
                    owner: format!("track '{name}'"),
                    destination: destination_label.clone(),
                    kind: RouteMapErrorKind::LevelOutOfRange,
                    reason: format!("level {} is outside 0..=4 linear gain", send.amount),
                },
                subject(ReferenceKind::SendLevel, send_index),
            );
        } else if !send.amount.is_finite() {
            emissions.push(
                errors,
                ValidationError::InvalidRouteMap {
                    owner: format!("track '{name}'"),
                    destination: destination_label.clone(),
                    kind: RouteMapErrorKind::LevelOutOfRange,
                    reason: format!("level {} is not finite", send.amount),
                },
                subject(ReferenceKind::SendLevel, send_index),
            );
        }
        if !send.pan.is_finite() || !(-1.0..=1.0).contains(&send.pan) {
            emissions.push(
                errors,
                ValidationError::InvalidRouteMap {
                    owner: format!("track '{name}'"),
                    destination: destination_label.clone(),
                    kind: RouteMapErrorKind::PanOutOfRange,
                    reason: format!("pan {} is outside -1..=1", send.pan),
                },
                subject(ReferenceKind::SendPan, send_index),
            );
        }
        if let Some(layout) = &send.layout {
            emissions.push(
                errors,
                ValidationError::NotYetPlayable {
                    owner: format!("track '{name}'"),
                    path: format!("track:{name}.mix"),
                    form: PlaybackGap::SendRouteLayout,
                    detail: destination_label.clone(),
                },
                subject(ReferenceKind::SendLayout, send_index),
            );
            if layout.trim().is_empty() || layout.chars().any(char::is_control) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteMap {
                        owner: format!("track '{name}'"),
                        destination: destination_label.clone(),
                        kind: RouteMapErrorKind::EmptyLayout,
                        reason: "layout map name is empty or contains control characters".into(),
                    },
                    subject(ReferenceKind::SendLayout, send_index),
                );
            }
        }
        if let RouteScope::Placement(placement) = &send.scope {
            if placement.trim().is_empty() || placement.chars().any(char::is_control) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteMap {
                        owner: format!("track '{name}'"),
                        destination: destination_label.clone(),
                        kind: RouteMapErrorKind::EmptyPlacement,
                        reason: "placement scope name is empty or contains control characters"
                            .into(),
                    },
                    subject(ReferenceKind::SendScope, send_index),
                );
            }
            if !matches!(send.destination, Some(RouteDestination::Sidechain { .. })) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteMap {
                        owner: format!("track '{name}'"),
                        destination: destination_label.clone(),
                        kind: RouteMapErrorKind::PlacementNotSidechain,
                        reason: "placement scope applies only to a sidechain receiver".into(),
                    },
                    subject(ReferenceKind::SendScope, send_index),
                );
            }
        }
        if let Some(route_name) = &send.name {
            if route_name.trim().is_empty() || route_name.chars().any(char::is_control) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteMap {
                        owner: format!("track '{name}'"),
                        destination: destination_label.clone(),
                        kind: RouteMapErrorKind::EmptyName,
                        reason: "route name is empty or contains control characters".into(),
                    },
                    subject(ReferenceKind::SendName, send_index),
                );
            } else if !route_names.insert(route_name.clone()) {
                emissions.push(
                    errors,
                    ValidationError::DuplicateRouteName {
                        owner: format!("track '{name}'"),
                        name: route_name.clone(),
                    },
                    subject(ReferenceKind::SendName, send_index),
                );
            }
        }
        if let Some(source) = &send.source {
            let hosts_plugin = source.owner == track.name
                || track.preset.as_deref() == Some(source.owner.as_str());
            if !hosts_plugin {
                errors.push(ValidationError::InvalidValue {
                    field: format!("track '{}'.send '{}'.source", name, destination_label),
                    value: source.owner.clone(),
                });
            }
            if source.output < 2 {
                errors.push(ValidationError::InvalidValue {
                    field: format!("track '{}'.send '{}'.source", name, destination_label),
                    value: format!("{}.out{}", source.owner, source.output),
                });
            }
        }
    }
    for (index, (send_index, destination)) in destinations.iter().enumerate() {
        for (other_index, other_destination) in &destinations[index + 1..] {
            if destination != other_destination {
                continue;
            }
            if mix.sends[*send_index].name.is_none() || mix.sends[*other_index].name.is_none() {
                emissions.push(
                    errors,
                    ValidationError::DuplicateRouteDestination {
                        owner: format!("track '{name}'"),
                        destination: mix.sends[*send_index]
                            .destination
                            .as_ref()
                            .map(RouteDestination::canonical_text)
                            .unwrap_or_else(|| mix.sends[*send_index].target.clone()),
                        reason:
                            "two sends share a destination; name every send to keep distinct edges"
                                .into(),
                    },
                    subject(ReferenceKind::SendDestination, *other_index),
                );
                break;
            }
        }
    }
    for (field, value) in [
        ("display_name", &mix.overrides.display_name),
        ("color", &mix.overrides.color),
    ] {
        if let Some(value) = value
            && (value.trim().is_empty() || value.len() > 64 || value.chars().any(char::is_control))
        {
            errors.push(ValidationError::InvalidValue {
                field: format!("track '{}'.{field}", name),
                value: value.clone(),
            });
        }
    }
}

/// The node whose effect chain carries a key, which fixes what may key it.
#[derive(Clone, Copy)]
enum EffectKeyOwner<'a> {
    /// A track chain reads only another track's post-insert buffer.
    Track(&'a str),
    /// A bus chain may read a track or another bus.
    Bus(&'a str),
    /// The master chain may read a track or a bus.
    Master,
    /// A preset chain takes its host at render time, so only existence is known.
    Preset(&'a str),
}

impl EffectKeyOwner<'_> {
    fn label(&self) -> String {
        match self {
            Self::Track(name) => format!("track '{name}'"),
            Self::Bus(name) => format!("bus '{name}'"),
            Self::Master => "master".to_string(),
            Self::Preset(name) => format!("preset '{name}'"),
        }
    }

    fn own_name(&self) -> Option<&str> {
        match *self {
            Self::Track(name) | Self::Bus(name) => Some(name),
            Self::Master | Self::Preset(_) => None,
        }
    }
}

fn validate_effect(
    effect: &Effect,
    owner: EffectKeyOwner<'_>,
    track_names: &HashSet<&str>,
    bus_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
    subject: SourceSubject,
) {
    use oc_device_schema::effect_slot::SlotControl;
    let start = errors.len();
    let label = owner.label();
    let controls = effect.effect_type.scalar_controls();
    for (name, value) in &effect.params {
        if name == SlotControl::WET_ID
            && let Err(reason) = crate::automation::slot_point_value(SlotControl::Wet, value)
        {
            errors.push(ValidationError::InvalidValue {
                field: format!("{label}.effect.{name}"),
                value: reason,
            });
        }
        if let Some(params) = controls
            && name != SlotControl::WET_ID
            && params
                .param(name)
                .and_then(|p| value.insert_value(p))
                .is_none()
        {
            errors.push(ValidationError::InvalidEffectParam {
                effect: effect.effect_type.lane_name().into(),
                param: name.clone(),
            });
        }
    }
    if let EffectType::Plugin(plugin) = &effect.effect_type
        && plugin.trim().is_empty()
    {
        errors.push(ValidationError::InvalidEffectParam {
            effect: "plugin".to_string(),
            param: "id".to_string(),
        });
    }
    if effect.effect_type == EffectType::Gain {
        use oc_device_schema::ParamUnit::Fraction;
        let schema = oc_device_schema::find_device("gain").expect("gain device schema");
        for (name, value) in &effect.params {
            if name == SlotControl::WET_ID {
                continue;
            }
            let valid = schema.param(name).and_then(|param| {
                let number = match (param.unit, value) {
                    (Fraction, ParamValue::Number(v)) => Some(*v),
                    (Fraction, ParamValue::Percentage(v)) => Some(v / 100.0),
                    (Fraction, _) => None,
                    (_, value) => value.as_f64(),
                }?;
                Some((param, number))
            });
            if let Some((param, value)) = valid {
                validate_finite_range(
                    &format!("gain.{}", param.id),
                    value,
                    param.min,
                    param.max,
                    errors,
                );
            } else {
                errors.push(ValidationError::InvalidEffectParam {
                    effect: "gain".into(),
                    param: name.clone(),
                });
            }
        }
    }
    if effect.effect_type == EffectType::TransferShaper {
        let mut has_asset = false;
        for (name, value) in &effect.params {
            if name == SlotControl::WET_ID {
                continue;
            }
            let valid = if matches!(name.as_str(), "curve" | "curve_file") {
                let unique = !std::mem::replace(&mut has_asset, true);
                unique
                    && match (name.as_str(), value) {
                        ("curve", ParamValue::String(text)) => {
                            oc_device_schema::transfer_curve::TransferCurve::decode(text).is_ok()
                        }
                        ("curve_file", ParamValue::String(path)) => !path.trim().is_empty(),
                        _ => false,
                    }
            } else {
                oc_device_schema::transfer_curve::PARAMS
                    .iter()
                    .find(|p| p.id == name)
                    .is_some_and(|p| {
                        value
                            .as_f64()
                            .is_some_and(|v| v.is_finite() && (p.min..=p.max).contains(&v))
                    })
            };
            if !valid {
                errors.push(ValidationError::InvalidEffectParam {
                    effect: "transfer_shaper".into(),
                    param: name.clone(),
                });
            }
        }
    }
    if effect.effect_type == EffectType::DynamicEq {
        validate_dynamic_eq(&effect.params, errors);
    }
    if let Some(source) = &effect.sidechain_source {
        validate_sidechain_key(source, owner, &label, track_names, bus_names, errors);
    }
    validate_params(&format!("{label}.effect"), &effect.params, errors);
    emissions.attribute(start, errors.len(), subject);
}

fn validate_sidechain_key(
    source: &str,
    owner: EffectKeyOwner<'_>,
    label: &str,
    track_names: &HashSet<&str>,
    bus_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
) {
    let is_track = track_names.contains(source);
    let is_bus = bus_names.contains(source);
    if owner.own_name() == Some(source) {
        errors.push(ValidationError::SidechainSelfKey {
            owner: label.to_string(),
            key: source.to_string(),
        });
        return;
    }
    if is_track && is_bus {
        errors.push(ValidationError::AmbiguousSidechainKey {
            owner: label.to_string(),
            key: source.to_string(),
        });
        return;
    }
    if let EffectKeyOwner::Preset(_) = owner {
        if !is_track && !is_bus {
            errors.push(ValidationError::UnknownSidechainKey {
                owner: label.to_string(),
                key: source.to_string(),
            });
        }
        return;
    }
    if let EffectKeyOwner::Track(_) = owner
        && is_bus
    {
        errors.push(ValidationError::SidechainKeyBusOnTrack {
            owner: label.to_string(),
            key: source.to_string(),
        });
        return;
    }
    if !is_track && !is_bus {
        errors.push(ValidationError::UnknownSidechainKey {
            owner: label.to_string(),
            key: source.to_string(),
        });
    }
}

enum DynamicEqField {
    Switch,
    BandType,
    Slope,
    Channel,
    Frequency,
    Q,
    Width,
    Gain,
    OutputGain,
    Threshold,
    Range,
    Attack,
    Release,
}

fn dynamic_eq_field(name: &str) -> Option<DynamicEqField> {
    if matches!(name, "auto_gain" | "oversample" | "oversample_fir") {
        return Some(DynamicEqField::Switch);
    }
    if name == "output_gain" {
        return Some(DynamicEqField::OutputGain);
    }
    if let Some(rest) = name
        .strip_prefix("low_cut_")
        .or_else(|| name.strip_prefix("high_cut_"))
    {
        return match rest {
            "enabled" => Some(DynamicEqField::Switch),
            "freq" => Some(DynamicEqField::Frequency),
            "q" => Some(DynamicEqField::Q),
            "slope" => Some(DynamicEqField::Slope),
            _ => None,
        };
    }
    let rest = name.strip_prefix("band")?;
    let (index, field) = rest.split_once('_')?;
    let index: usize = index.parse().ok()?;
    if !(1..=oc_device_schema::DYNAMIC_EQ_CENTER_FREQUENCIES.len()).contains(&index) {
        return None;
    }
    match field {
        "enabled" | "dynamic" | "solo" | "sidechain" => Some(DynamicEqField::Switch),
        "type" => Some(DynamicEqField::BandType),
        "slope" => Some(DynamicEqField::Slope),
        "channel" => Some(DynamicEqField::Channel),
        "freq" => Some(DynamicEqField::Frequency),
        "q" => Some(DynamicEqField::Q),
        "width" => Some(DynamicEqField::Width),
        "gain" => Some(DynamicEqField::Gain),
        "threshold" => Some(DynamicEqField::Threshold),
        "range" => Some(DynamicEqField::Range),
        "attack" => Some(DynamicEqField::Attack),
        "release" => Some(DynamicEqField::Release),
        _ => None,
    }
}

fn dynamic_eq_channel(name: &str) -> bool {
    matches!(name, "stereo" | "mid" | "side" | "left" | "right")
}

fn validate_dynamic_eq(params: &[(String, ParamValue)], errors: &mut Vec<ValidationError>) {
    let fields: HashMap<_, _> = params
        .iter()
        .map(|(name, value)| (name.as_str(), value))
        .collect();
    for (name, value) in params {
        if name == oc_device_schema::effect_slot::SlotControl::WET_ID {
            continue;
        }
        let Some(field) = dynamic_eq_field(name) else {
            errors.push(ValidationError::InvalidEffectParam {
                effect: "dynamic_eq".into(),
                param: name.clone(),
            });
            continue;
        };
        let field_name = format!("dynamic_eq.{name}");
        let invalid = |errors: &mut Vec<ValidationError>| {
            errors.push(ValidationError::InvalidEffectParam {
                effect: "dynamic_eq".into(),
                param: name.clone(),
            });
        };
        match field {
            DynamicEqField::Switch => {
                let valid = match value {
                    ParamValue::Bool(_) => true,
                    ParamValue::Number(number) => {
                        number.is_finite() && (*number == 0.0 || *number == 1.0)
                    }
                    _ => false,
                };
                if !valid {
                    invalid(errors);
                }
            }
            DynamicEqField::BandType => match value {
                ParamValue::String(kind)
                    if oc_device_schema::dynamic_eq_band_code(kind).is_some() => {}
                _ => invalid(errors),
            },
            DynamicEqField::Slope => {
                let valid = match value {
                    ParamValue::Number(code) => {
                        code.fract() == 0.0
                            && (0.0..oc_device_schema::DYNAMIC_EQ_CUT_SLOPES.len() as f64)
                                .contains(code)
                    }
                    ParamValue::String(label) => {
                        oc_device_schema::dynamic_eq_cut_slope_code(label).is_some()
                    }
                    _ => false,
                };
                if !valid {
                    invalid(errors);
                }
            }
            DynamicEqField::Channel => match value {
                ParamValue::String(channel) if dynamic_eq_channel(channel) => {}
                ParamValue::Number(number) => {
                    if !(number.is_finite() && (0.0..=4.0).contains(number)) {
                        invalid(errors);
                    }
                }
                _ => invalid(errors),
            },
            DynamicEqField::Frequency => {
                if let Some(number) = unit_number(value, Unit::Frequency) {
                    validate_finite_range(&field_name, number, 20.0, 20_000.0, errors);
                } else {
                    invalid(errors);
                }
            }
            DynamicEqField::Q => {
                if let Some(number) = unit_number(value, Unit::Number) {
                    let (min, max) = oc_device_schema::DYNAMIC_EQ_Q_RANGE;
                    validate_finite_range(&field_name, number, min, max, errors);
                } else {
                    invalid(errors);
                }
            }
            DynamicEqField::Width => {
                let number = crate::automation::dynamic_eq_octaves(value);
                if let Some(number) = number {
                    validate_finite_range(
                        &field_name,
                        number,
                        0.0,
                        oc_device_schema::DYNAMIC_EQ_MAX_WIDTH_OCTAVES,
                        errors,
                    );
                    let band = name.trim_end_matches("_width");
                    let kind = fields
                        .get(format!("{band}_type").as_str())
                        .and_then(|value| crate::automation::dynamic_eq_kind(value))
                        .unwrap_or_default();
                    if oc_device_schema::validate_dynamic_eq_width(
                        kind,
                        number,
                        fields.contains_key(format!("{band}_q").as_str()),
                    )
                    .is_err()
                    {
                        invalid(errors);
                    }
                } else {
                    invalid(errors);
                }
            }
            DynamicEqField::Gain => {
                if let Some(number) = unit_number(value, Unit::Db) {
                    validate_finite_range(&field_name, number, -24.0, 24.0, errors);
                } else {
                    invalid(errors);
                }
            }
            DynamicEqField::OutputGain => {
                if let Some(number) = unit_number(value, Unit::Db) {
                    let (min, max) = oc_device_schema::DYNAMIC_EQ_OUTPUT_GAIN_DB_RANGE;
                    validate_finite_range(&field_name, number, min, max, errors);
                } else {
                    invalid(errors);
                }
            }
            DynamicEqField::Threshold => {
                if let Some(number) = unit_number(value, Unit::Db) {
                    validate_finite_range(&field_name, number, -60.0, 0.0, errors);
                } else {
                    invalid(errors);
                }
            }
            DynamicEqField::Range => {
                if let Some(number) = unit_number(value, Unit::Db) {
                    validate_finite_range(&field_name, number, -24.0, 24.0, errors);
                } else {
                    invalid(errors);
                }
            }
            DynamicEqField::Attack | DynamicEqField::Release => {
                if let Some(milliseconds) = unit_number(value, Unit::Milliseconds) {
                    let (min, max) = if matches!(field, DynamicEqField::Attack) {
                        (0.1, 200.0)
                    } else {
                        (5.0, 2000.0)
                    };
                    validate_finite_range(&field_name, milliseconds, min, max, errors);
                } else {
                    invalid(errors);
                }
            }
        }
    }
}

enum Unit {
    Frequency,
    Db,
    Number,
    Milliseconds,
}

fn unit_number(value: &ParamValue, unit: Unit) -> Option<f64> {
    match (value, unit) {
        (ParamValue::Number(number), _) => Some(*number),
        (ParamValue::Frequency(number), Unit::Frequency) => Some(*number),
        (ParamValue::Db(number), Unit::Db) => Some(*number),
        (ParamValue::Time(seconds), Unit::Milliseconds) => Some(seconds * 1000.0),
        _ => None,
    }
}

fn validate_pitch_octave(field: &str, pitch: &Pitch, errors: &mut Vec<ValidationError>) {
    if !(-1..=9).contains(&pitch.octave) {
        errors.push(ValidationError::InvalidValue {
            field: field.into(),
            value: format!("pitch octave {} must be -1..=9", pitch.octave),
        });
    } else if pitch.semitone_number() < 0 {
        errors.push(ValidationError::InvalidValue {
            field: field.into(),
            value: "pitch must not fall below C-1".into(),
        });
    }
}

fn validate_note_event(owner: &str, event: &NoteEvent, errors: &mut Vec<ValidationError>) {
    validate_pitch_octave(&format!("{owner}.note.pitch"), &event.pitch, errors);
    if let Err(value) = performance_gate_quarters(&event.modifiers) {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.note.gate_quarters"),
            value,
        });
    }
    validate_finite_range(
        &format!("{owner}.note.start_beat"),
        event.start_beat,
        0.0,
        f64::MAX,
        errors,
    );
    if event.duration.to_beats() <= 0.0 || !event.duration.to_beats().is_finite() {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.note.duration"),
            value: format!("{} beats", event.duration.to_beats()),
        });
    }
    if let Some(velocity) = event.velocity
        && (velocity == 0 || !oc_device_schema::midi::is_seven_bit(velocity))
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.note.velocity"),
            value: velocity.to_string(),
        });
    }
    if let Some(channel) = event.channel
        && !oc_device_schema::midi::is_channel(channel)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.note.channel"),
            value: format!(
                "{channel} is outside {}..={}",
                oc_device_schema::midi::CHANNEL_MIN,
                oc_device_schema::midi::CHANNEL_MAX
            ),
        });
    }
    if let Some(bend) = event.pitch_bend {
        validate_finite_range(
            &format!("{owner}.note.pitch_bend"),
            bend,
            -2400.0,
            2400.0,
            errors,
        );
    }
    for (key, value) in &event.modifiers {
        validate_param_value(&format!("{owner}.note.{key}"), value, errors);
    }
    if let Err(message) = crate::gliss::form(&event.modifiers) {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.note.{}", crate::gliss::MODIFIER),
            value: message,
        });
    }
    match crate::ornament::form(&event.modifiers) {
        Ok(Some(ornament)) => {
            if let Err(message) = crate::ornament::check_combinations(ornament, event) {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{owner}.note.{}", crate::ornament::MODIFIER),
                    value: message,
                });
            }
        }
        Ok(None) => {}
        Err(message) => errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.note.{}", crate::ornament::MODIFIER),
            value: message,
        }),
    }
}

fn validate_hit_event(owner: &str, hit: &HitEvent, errors: &mut Vec<ValidationError>) {
    if let Err(value) = performance_gate_quarters(&hit.modifiers) {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.hit.gate_quarters"),
            value,
        });
    }
    if hit.drum.trim().is_empty() {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.hit.drum"),
            value: hit.drum.clone(),
        });
    }
    if hit.position.beat == 0 {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.hit.beat"),
            value: "0".to_string(),
        });
    }
    if let Some(velocity) = hit.velocity
        && (velocity == 0 || !oc_device_schema::midi::is_seven_bit(velocity))
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.hit.velocity"),
            value: format!("{velocity} is outside 1..=127"),
        });
    }
    if let Some(channel) = hit.channel
        && !oc_device_schema::midi::is_channel(channel)
    {
        errors.push(ValidationError::InvalidValue {
            field: format!("{owner}.hit.channel"),
            value: format!(
                "{channel} is outside {}..={}",
                oc_device_schema::midi::CHANNEL_MIN,
                oc_device_schema::midi::CHANNEL_MAX
            ),
        });
    }
    let mut midi_fields = HashSet::new();
    for (key, value) in &hit.modifiers {
        if matches!(key.as_str(), "grid_offset_beats" | "timing_offset_beats") {
            let local = if key == "grid_offset_beats" {
                hit.anchor_quarters()
            } else {
                hit.written_quarters()
            };
            let valid = matches!(value, ParamValue::Number(number)
                if number.is_finite() && (-0.125..=0.125).contains(number) && local + number >= 0.0);
            if !midi_fields.insert(key) || !valid {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{owner}.hit.{key}"),
                    value: format!("{value:?}"),
                });
            }
        }
        if matches!(key.as_str(), "midi_note" | "velocity") {
            let minimum = if key == "velocity" { 1.0 } else { 0.0 };
            let valid = matches!(value, ParamValue::Number(number)
                if number.is_finite()
                    && number.fract() == 0.0
                    && *number >= minimum
                    && *number <= f64::from(oc_device_schema::midi::SEVEN_BIT_MAX));
            if !midi_fields.insert(key) || !valid {
                errors.push(ValidationError::InvalidValue {
                    field: format!("{owner}.hit.{key}"),
                    value: format!("{value:?}"),
                });
            }
        }
        validate_param_value(&format!("{owner}.hit.{key}"), value, errors);
    }
}

fn validate_instrument_path(
    track: &str,
    instrument: &InstrumentPath,
    errors: &mut Vec<ValidationError>,
) {
    if instrument.category.trim().is_empty() || instrument.name.trim().is_empty() {
        errors.push(ValidationError::UnknownInstrument {
            track: track.to_string(),
            path: instrument.as_path(),
        });
    }
}

fn validate_time_signature(
    numerator: u8,
    denominator: u8,
    field: &str,
    errors: &mut Vec<ValidationError>,
) {
    if numerator == 0 || numerator > 32 {
        errors.push(ValidationError::InvalidValue {
            field: format!("{field}.numerator"),
            value: numerator.to_string(),
        });
    }
    if !matches!(denominator, 1 | 2 | 4 | 8 | 16 | 32 | 64) {
        errors.push(ValidationError::InvalidValue {
            field: format!("{field}.denominator"),
            value: denominator.to_string(),
        });
    }
}

fn validate_time_range_with(
    range: &TimeRange,
    owner: &str,
    properties: Option<&ProjectProperties>,
    errors: &mut Vec<ValidationError>,
) {
    let before = errors.len();
    validate_bar_beat(&range.start, &format!("{owner}.start"), properties, errors);
    validate_bar_beat(&range.end, &format!("{owner}.end"), properties, errors);
    if errors.len() > before {
        return;
    }
    let reverse = if range.start.exact.is_none() && range.end.exact.is_none() {
        bar_beat_order(&range.end) <= bar_beat_order(&range.start)
    } else if range.start.time_terms().is_some() || range.end.time_terms().is_some() {
        match properties
            .and_then(|properties| crate::timing::ProjectClock::new(properties).ok())
            .and_then(|clock| {
                Some((
                    clock.quarter_notes_at(&range.start).ok()?,
                    clock.quarter_notes_at(&range.end).ok()?,
                ))
            }) {
            Some((start, end)) => end <= start,
            None => bar_beat_order(&range.end) <= bar_beat_order(&range.start),
        }
    } else {
        match (
            range.start.resolve_musical_exact(properties),
            range.end.resolve_musical_exact(properties),
        ) {
            (Ok(start), Ok(end)) => end <= start,
            _ => bar_beat_order(&range.end) <= bar_beat_order(&range.start),
        }
    };
    if reverse {
        errors.push(ValidationError::InvalidTimeRange {
            owner: owner.to_string(),
        });
    }
}

fn validate_bar_beat(
    position: &BarBeat,
    field: &str,
    properties: Option<&ProjectProperties>,
    errors: &mut Vec<ValidationError>,
) {
    if position.bar == 0 || position.beat == 0 {
        errors.push(ValidationError::InvalidValue {
            field: field.to_string(),
            value: format!(
                "{} uses 0; bars and beats are 1-based",
                position.canonical_project_text(properties)
            ),
        });
        return;
    }
    if position.exact.is_some() {
        validate_exact_position(position, field, properties, errors);
    }
}

fn validate_exact_position(
    position: &BarBeat,
    field: &str,
    properties: Option<&ProjectProperties>,
    errors: &mut Vec<ValidationError>,
) {
    let Some(exact) = position.exact() else {
        return;
    };
    if exact.has_time {
        let Some(properties) = properties else {
            return;
        };
        let clock = match crate::timing::ProjectClock::new(properties) {
            Ok(clock) => clock,
            Err(value) => {
                errors.push(ValidationError::InvalidValue {
                    field: field.to_string(),
                    value,
                });
                return;
            }
        };
        if let Err(value) = clock.quarter_notes_at(position) {
            errors.push(ValidationError::InvalidValue {
                field: field.to_string(),
                value,
            });
        }
        return;
    }
    match position.resolve_musical_exact(properties) {
        Ok(quarter) if quarter.is_negative() => {
            errors.push(ValidationError::InvalidValue {
                field: field.to_string(),
                value: "position must not be negative".into(),
            });
        }
        Ok(_) => {}
        Err(message) => {
            errors.push(ValidationError::InvalidValue {
                field: field.to_string(),
                value: message,
            });
        }
    }
}

fn validate_params(
    owner: &str,
    params: &[(String, ParamValue)],
    errors: &mut Vec<ValidationError>,
) {
    let mut names = HashSet::new();
    for (key, value) in params {
        if key.trim().is_empty() || !names.insert(key.as_str()) {
            errors.push(ValidationError::InvalidValue {
                field: format!("{owner}.param"),
                value: key.clone(),
            });
        }
        validate_param_value(&format!("{owner}.{key}"), value, errors);
    }
}

fn validate_param_value(field: &str, value: &ParamValue, errors: &mut Vec<ValidationError>) {
    if let Some(value) = value.as_f64()
        && !value.is_finite()
    {
        errors.push(ValidationError::InvalidValue {
            field: field.to_string(),
            value: value.to_string(),
        });
    }
}

fn validate_finite_range(
    field: &str,
    value: f64,
    min: f64,
    max: f64,
    errors: &mut Vec<ValidationError>,
) {
    if !value.is_finite() || value < min || value > max {
        errors.push(ValidationError::OutOfRange {
            field: field.to_string(),
            value,
            min,
            max,
        });
    }
}

fn bar_beat_order(position: &BarBeat) -> (u32, u32, u32) {
    (position.bar, position.beat, position.subdivision)
}

/// Outgoing route entries stored on the bus.
fn effective_bus_routes(bus: &Bus) -> &[RouteEntry] {
    &bus.route_entries
}

struct RouteTargetIssue {
    kind: RouteTargetErrorKind,
    reason: String,
}

impl RouteTargetIssue {
    fn new(kind: RouteTargetErrorKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
        }
    }
}

pub(crate) fn sidechain_inputs(effect: &EffectType) -> Option<usize> {
    let device = effect.device_id().and_then(oc_device_schema::find_device)?;
    Some(
        device
            .ports
            .iter()
            .filter(|port| port.kind == oc_device_schema::PortKind::Audio && !port.sums)
            .count(),
    )
}

fn validate_sidechain_input(effect: &Effect, input: u32) -> Result<(), RouteTargetIssue> {
    let Some(aux_count) = sidechain_inputs(&effect.effect_type) else {
        // Hosted effects require a loaded port inventory.
        return Ok(());
    };
    if input as usize > aux_count {
        let name = effect.effect_type.lane_name();
        if aux_count == 0 {
            return Err(RouteTargetIssue::new(
                RouteTargetErrorKind::AuxiliaryInputMissing,
                format!(
                    "effect '{name}' has no auxiliary audio input; sidechain{input} cannot bind"
                ),
            ));
        }
        return Err(RouteTargetIssue::new(
            RouteTargetErrorKind::AuxiliaryInputOutOfRange,
            format!(
                "effect '{name}' has {aux_count} auxiliary audio input(s); sidechain{input} is unavailable"
            ),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct AddressIssue {
    kind: AddressErrorKind,
    reason: String,
}

impl AddressIssue {
    fn new(kind: AddressErrorKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
        }
    }
}

fn resolve_effect_index(
    effects: &[Effect],
    selector: &EffectSelector,
) -> Result<usize, AddressIssue> {
    match selector {
        EffectSelector::Position(index) => {
            if *index == 0 || *index > effects.len() {
                Err(AddressIssue::new(
                    AddressErrorKind::EffectPositionOutOfRange,
                    format!(
                        "effect index {index} is out of range; the chain has {} effect(s)",
                        effects.len()
                    ),
                ))
            } else {
                Ok(*index - 1)
            }
        }
        EffectSelector::Label(label) => {
            let matches: Vec<usize> = effects
                .iter()
                .enumerate()
                .filter(|(_, effect)| effect.label.as_deref() == Some(label.as_str()))
                .map(|(index, _)| index)
                .collect();
            match matches.as_slice() {
                [index] => Ok(*index),
                [] => {
                    let labels: Vec<&str> = effects
                        .iter()
                        .filter_map(|effect| effect.label.as_deref())
                        .collect();
                    Err(AddressIssue::new(
                        AddressErrorKind::EffectLabelMissing,
                        if labels.is_empty() {
                            format!(
                                "unknown effect label `fx({label})`; the chain has no labelled effects"
                            )
                        } else {
                            format!(
                                "unknown effect label `fx({label})`; labelled effects: {}",
                                labels.join(", ")
                            )
                        },
                    ))
                }
                matches => Err(AddressIssue::new(
                    AddressErrorKind::EffectLabelAmbiguous,
                    format!(
                        "effect label `fx({label})` matches {} chain entries; labels must be unique",
                        matches.len()
                    ),
                )),
            }
        }
    }
}

fn validate_parameter_for_effect(
    effect: &Effect,
    parameter: &ParameterIdentity,
) -> Result<(), AddressIssue> {
    match parameter {
        ParameterIdentity::Hosted { .. } => {
            if matches!(effect.effect_type, EffectType::Plugin(_)) {
                Ok(())
            } else {
                Err(AddressIssue::new(
                    AddressErrorKind::HostedParameterOnBuiltin,
                    format!(
                        "effect '{}' is built in; hosted `\"Label\"#<id>` parameters bind only on plugin effects",
                        effect.effect_type.lane_name()
                    ),
                ))
            }
        }
        ParameterIdentity::SchemaPath(path) => {
            let joined = path.joined();
            crate::automation::validate_device_param(effect, &joined)
                .map_err(|reason| AddressIssue::new(AddressErrorKind::ParameterInvalid, reason))
        }
    }
}

enum ClipReference<'a> {
    Audio { track: &'a Track },
    Pattern { track: Option<&'a Track> },
}

impl<'a> ClipReference<'a> {
    fn label(&self) -> Option<&'a Track> {
        match self {
            Self::Audio { track } => Some(track),
            Self::Pattern { track } => *track,
        }
    }
}

fn resolve_clip_reference<'a>(project: &'a Project, name: &str) -> Option<ClipReference<'a>> {
    for track in &project.tracks {
        if track.audio_clips().any(|clip| clip.name == name) {
            return Some(ClipReference::Audio { track });
        }
    }
    for track in &project.tracks {
        if track
            .pattern_clips()
            .any(|clip| clip.id.as_deref() == Some(name))
        {
            return Some(ClipReference::Pattern { track: Some(track) });
        }
    }
    if project.patterns.iter().any(|pattern| pattern.name == name)
        || project
            .tracks
            .iter()
            .flat_map(|track| track.inline_patterns.iter())
            .any(|pattern| pattern.name == name)
    {
        return Some(ClipReference::Pattern { track: None });
    }
    None
}

fn clip_route_count(project: &Project, name: &str, destination: &str) -> Option<usize> {
    let reference = resolve_clip_reference(project, name)?;
    let direct_track = reference.label();
    let mut count = 0usize;
    let mut consider = |track: &Track| {
        if destination == "master" {
            if track
                .mix
                .output
                .as_deref()
                .is_none_or(|out| out == "master")
            {
                count += 1;
            }
            for send in &track.mix.sends {
                if matches!(send.destination, Some(RouteDestination::Master)) {
                    count += 1;
                }
            }
        } else {
            if track.mix.output.as_deref() == Some(destination) {
                count += 1;
            }
            for send in &track.mix.sends {
                let matches = match &send.destination {
                    Some(RouteDestination::Bus(bus)) => bus == destination,
                    Some(_) => false,
                    None => send.target == destination,
                };
                if matches {
                    count += 1;
                }
            }
        }
    };
    if let Some(track) = direct_track {
        consider(track);
    } else if let Some(ClipReference::Pattern { .. }) = Some(&reference) {
        for track in &project.tracks {
            if track
                .pattern_clips()
                .any(|clip| clip.pattern == name || clip.id.as_deref() == Some(name))
            {
                consider(track);
            }
        }
    }
    Some(count)
}

fn validate_route_destination(
    project: &Project,
    destination: &RouteDestination,
) -> Result<(), RouteTargetIssue> {
    match destination {
        RouteDestination::Master => Ok(()),
        RouteDestination::Bus(name) => {
            if project.buses.iter().any(|bus| &bus.name == name) {
                Ok(())
            } else {
                Err(RouteTargetIssue::new(
                    RouteTargetErrorKind::UnknownBus,
                    format!("unknown bus '{name}'"),
                ))
            }
        }
        RouteDestination::Sidechain {
            owner: SidechainOwner::Bus(name),
            effect,
            input,
        } => {
            let bus = project
                .buses
                .iter()
                .find(|bus| &bus.name == name)
                .ok_or_else(|| {
                    RouteTargetIssue::new(
                        RouteTargetErrorKind::UnknownBus,
                        format!("unknown bus '{name}'"),
                    )
                })?;
            let index = resolve_effect_index(&bus.effects, effect).map_err(|issue| {
                RouteTargetIssue::new(RouteTargetErrorKind::UnknownEffect, issue.reason)
            })?;
            validate_sidechain_input(&bus.effects[index], *input)
        }
        RouteDestination::Sidechain {
            owner: SidechainOwner::Master,
            effect,
            input,
        } => {
            let master = project.master.as_ref().ok_or_else(|| {
                RouteTargetIssue::new(
                    RouteTargetErrorKind::UnknownEffect,
                    "the master has no effect chain",
                )
            })?;
            let index = resolve_effect_index(&master.effects, effect).map_err(|issue| {
                RouteTargetIssue::new(RouteTargetErrorKind::UnknownEffect, issue.reason)
            })?;
            validate_sidechain_input(&master.effects[index], *input)
        }
        RouteDestination::Sidechain {
            owner: SidechainOwner::Clip { clip, .. },
            ..
        } => {
            if resolve_clip_reference(project, clip).is_none() {
                return Err(RouteTargetIssue::new(
                    RouteTargetErrorKind::UnknownClip,
                    format!("unknown clip '{clip}'"),
                ));
            }
            Ok(())
        }
    }
}

struct AddressResolver<'a> {
    project: &'a Project,
    preset_effects: HashMap<String, Vec<Effect>>,
}

impl<'a> AddressResolver<'a> {
    fn new(project: &'a Project) -> Self {
        Self {
            project,
            preset_effects: HashMap::new(),
        }
    }

    fn resolved_preset(&self, name: &str) -> Result<PresetDef, AddressIssue> {
        crate::preset::resolve_preset(&self.project.presets, name)
            .map_err(|reason| AddressIssue::new(AddressErrorKind::UnknownPreset, reason))
    }

    fn preset_effects(&mut self, name: &str) -> Result<&[Effect], AddressIssue> {
        if !self.preset_effects.contains_key(name) {
            let preset = self.resolved_preset(name)?;
            self.preset_effects.insert(name.to_string(), preset.effects);
        }
        Ok(self
            .preset_effects
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or(&[]))
    }

    fn resolve_address_effect(&mut self, address: &Address) -> Result<Option<usize>, AddressIssue> {
        let selector = address.effect_selector();
        match address {
            Address::BusEffect { bus, .. } => {
                let bus_entry = self
                    .project
                    .buses
                    .iter()
                    .find(|candidate| &candidate.name == bus)
                    .ok_or_else(|| {
                        AddressIssue::new(
                            AddressErrorKind::UnknownBus,
                            format!("unknown bus '{bus}'"),
                        )
                    })?;
                let selector = selector.expect("bus effect selector");
                resolve_effect_index(&bus_entry.effects, selector).map(Some)
            }
            Address::MasterEffect { .. } => {
                let selector = selector.expect("master effect selector");
                let Some(master) = &self.project.master else {
                    return Err(AddressIssue::new(
                        AddressErrorKind::UnknownEffect,
                        "project has no @master effect chain",
                    ));
                };
                resolve_effect_index(&master.effects, selector).map(Some)
            }
            Address::PresetOutputEffect { preset, .. } => {
                let selector = selector.expect("preset effect selector");
                let effects = self.preset_effects(preset)?;
                resolve_effect_index(effects, selector).map(Some)
            }
            Address::ClipOutputEffect { clip, .. } => {
                let Some(reference) = resolve_clip_reference(self.project, clip) else {
                    return Err(AddressIssue::new(
                        AddressErrorKind::UnknownClip,
                        format!("unknown clip '{clip}'"),
                    ));
                };
                let Some(track) = reference.label() else {
                    return Ok(None);
                };
                if track.effects.is_empty() {
                    return Ok(None);
                }
                let selector = selector.expect("clip effect selector");
                resolve_effect_index(&track.effects, selector).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn validate_target(&mut self, address: &Address) -> Result<(), AddressIssue> {
        match address {
            Address::PresetParameter { preset, parameter } => {
                let resolved = self.resolved_preset(preset)?;
                if parameter.is_hosted() && resolved.source.as_deref() == Some("builtin") {
                    return Err(AddressIssue::new(
                        AddressErrorKind::HostedParameterOnBuiltin,
                        format!(
                            "preset '{preset}' is built in; hosted `\"Label\"#<id>` parameters bind only on plugin presets"
                        ),
                    ));
                }
                if let ParameterIdentity::SchemaPath(path) = parameter
                    && path.parts().is_empty()
                {
                    return Err(AddressIssue::new(
                        AddressErrorKind::EmptyParameter,
                        "parameter path is empty",
                    ));
                }
                Ok(())
            }
            Address::PresetOutputEffect {
                preset, parameter, ..
            } => {
                self.resolved_preset(preset)?;
                if let ParameterIdentity::SchemaPath(path) = parameter
                    && path.parts().is_empty()
                {
                    return Err(AddressIssue::new(
                        AddressErrorKind::EmptyParameter,
                        "parameter path is empty",
                    ));
                }
                let index = self
                    .resolve_address_effect(address)?
                    .expect("preset effect resolved");
                let effects = self.preset_effects(preset)?;
                validate_parameter_for_effect(&effects[index], parameter)
            }
            Address::BusEffect {
                bus,
                effect,
                parameter,
            } => {
                let bus_entry = self
                    .project
                    .buses
                    .iter()
                    .find(|candidate| &candidate.name == bus)
                    .ok_or_else(|| {
                        AddressIssue::new(
                            AddressErrorKind::UnknownBus,
                            format!("unknown bus '{bus}'"),
                        )
                    })?;
                let index = resolve_effect_index(&bus_entry.effects, effect)?;
                validate_parameter_for_effect(&bus_entry.effects[index], parameter)
            }
            Address::BusMix { bus, control } => {
                let bus_entry = self
                    .project
                    .buses
                    .iter()
                    .find(|candidate| &candidate.name == bus)
                    .ok_or_else(|| {
                        AddressIssue::new(
                            AddressErrorKind::UnknownBus,
                            format!("unknown bus '{bus}'"),
                        )
                    })?;
                if let MixControl::To { destination } = control {
                    let target = if destination == "master" {
                        RouteDestination::Master
                    } else {
                        if !self
                            .project
                            .buses
                            .iter()
                            .any(|candidate| &candidate.name == destination)
                        {
                            return Err(AddressIssue::new(
                                AddressErrorKind::UnknownBus,
                                format!("unknown bus '{destination}'"),
                            ));
                        }
                        RouteDestination::Bus(destination.clone())
                    };
                    let routes = effective_bus_routes(bus_entry);
                    let count = routes
                        .iter()
                        .filter(|entry| entry.destination == target)
                        .count();
                    match count {
                        0 => {
                            return Err(AddressIssue::new(
                                AddressErrorKind::RouteTargetUnknown,
                                format!("bus '{bus}' has no route to '{destination}'"),
                            ));
                        }
                        1 => {}
                        _ => {
                            return Err(AddressIssue::new(
                                AddressErrorKind::RouteTargetAmbiguous,
                                format!(
                                    "route-level target `bus({bus}).to({destination})` is ambiguous: {count} routes share that destination; name the route"
                                ),
                            ));
                        }
                    }
                }
                Ok(())
            }
            Address::MasterMix { .. } => Ok(()),
            Address::MasterEffect { parameter, .. } => {
                let index = self.resolve_address_effect(address)?.ok_or_else(|| {
                    AddressIssue::new(
                        AddressErrorKind::UnknownEffect,
                        "master effect did not resolve",
                    )
                })?;
                let master = self.project.master.as_ref().expect("resolved master");
                validate_parameter_for_effect(&master.effects[index], parameter)
            }
            Address::ClipParameter {
                clip, parameter, ..
            } => {
                if resolve_clip_reference(self.project, clip).is_none() {
                    return Err(AddressIssue::new(
                        AddressErrorKind::UnknownClip,
                        format!("unknown clip '{clip}'"),
                    ));
                }
                if let ParameterIdentity::SchemaPath(path) = parameter
                    && path.parts().is_empty()
                {
                    return Err(AddressIssue::new(
                        AddressErrorKind::EmptyParameter,
                        "parameter path is empty",
                    ));
                }
                Ok(())
            }
            Address::ClipMix { clip, control, .. } => {
                if resolve_clip_reference(self.project, clip).is_none() {
                    return Err(AddressIssue::new(
                        AddressErrorKind::UnknownClip,
                        format!("unknown clip '{clip}'"),
                    ));
                }
                if let MixControl::To { destination } = control {
                    if destination != "master"
                        && !self
                            .project
                            .buses
                            .iter()
                            .any(|candidate| &candidate.name == destination)
                    {
                        return Err(AddressIssue::new(
                            AddressErrorKind::UnknownBus,
                            format!("unknown bus '{destination}'"),
                        ));
                    }
                    match clip_route_count(self.project, clip, destination) {
                        Some(0) => {
                            return Err(AddressIssue::new(
                                AddressErrorKind::RouteTargetUnknown,
                                format!("clip '{clip}' has no route to '{destination}'"),
                            ));
                        }
                        Some(1) => {}
                        Some(count) => {
                            return Err(AddressIssue::new(
                                AddressErrorKind::RouteTargetAmbiguous,
                                format!(
                                    "route-level target `clip({clip}).mix.to({destination})` is ambiguous: {count} routes share that destination"
                                ),
                            ));
                        }
                        None => {
                            return Err(AddressIssue::new(
                                AddressErrorKind::ClipTargetUnresolved,
                                format!("clip '{clip}' routes cannot be resolved yet"),
                            ));
                        }
                    }
                }
                Ok(())
            }
            Address::ClipOutputEffect {
                clip, parameter, ..
            } => {
                let Some(reference) = resolve_clip_reference(self.project, clip) else {
                    return Err(AddressIssue::new(
                        AddressErrorKind::UnknownClip,
                        format!("unknown clip '{clip}'"),
                    ));
                };
                if let ParameterIdentity::SchemaPath(path) = parameter
                    && path.parts().is_empty()
                {
                    return Err(AddressIssue::new(
                        AddressErrorKind::EmptyParameter,
                        "parameter path is empty",
                    ));
                }
                if let Some(track) = reference.label()
                    && !track.effects.is_empty()
                    && let Some(selector) = address.effect_selector()
                {
                    let index = resolve_effect_index(&track.effects, selector)?;
                    validate_parameter_for_effect(&track.effects[index], parameter)?;
                }
                Ok(())
            }
        }
    }

    fn canonical_target(&mut self, address: &Address) -> Result<CanonicalTarget, AddressIssue> {
        let mut target = address.canonical_target_with_ports(None).map_err(|error| {
            AddressIssue::new(AddressErrorKind::OutputSelectorUndefined, error.to_string())
        })?;
        if let Some(index) = self.resolve_address_effect_optional(address)?
            && let CanonicalPoint::EffectParameter { effect, .. } = &mut target.point
        {
            *effect = CanonicalEffect::Resolved(index);
        }
        Ok(target)
    }

    fn resolve_address_effect_optional(
        &mut self,
        address: &Address,
    ) -> Result<Option<usize>, AddressIssue> {
        if address.effect_selector().is_none() {
            return Ok(None);
        }
        self.resolve_address_effect(address)
    }
}

fn canonical_lane_target(
    resolver: &mut AddressResolver<'_>,
    owner_kind: LegacyOwnerKind,
    lane: &AutomationLane,
    effects: &[Effect],
) -> (CanonicalTarget, String, String) {
    let display = lane
        .address
        .as_ref()
        .map(Address::canonical_text)
        .unwrap_or_else(|| lane.param.clone());
    if let Some(address) = &lane.address {
        if let Ok(target) = resolver.canonical_target(address) {
            let path = canonical_path(&target);
            return (target, display, path);
        }
        let fallback = address.canonical_target();
        let path = canonical_path(&fallback);
        return (fallback, display, path);
    }
    let owner = match owner_kind {
        LegacyOwnerKind::Track(name) => CanonicalOwner::Track(name),
        LegacyOwnerKind::Bus(name) => CanonicalOwner::Bus(name),
        LegacyOwnerKind::Master => CanonicalOwner::Master,
    };
    let identity = crate::automation::automation_target_identity(&lane.param);
    let point = if let Some((target, parameter)) = crate::automation::effect_lane(&identity) {
        let effect = crate::automation::resolve_effect(effects, target)
            .map(CanonicalEffect::Resolved)
            .unwrap_or_else(|_| CanonicalEffect::Label(target.to_string()));
        CanonicalPoint::EffectParameter {
            effect,
            parameter: CanonicalParameter::Schema(parameter.to_string()),
        }
    } else {
        match crate::automation::normalize_param_name(&lane.param).as_str() {
            "volume" | "vol" => CanonicalPoint::Mix(MixCanonical::Vol),
            "pan" => CanonicalPoint::Mix(MixCanonical::Pan),
            _ => CanonicalPoint::LegacyControlLane {
                parameter: identity.into_owned(),
            },
        }
    };
    let target = CanonicalTarget {
        owner,
        output: CanonicalOutput::Port(1),
        point,
    };
    let path = canonical_path(&target);
    (target, display, path)
}

#[derive(Clone)]
enum LegacyOwnerKind {
    Track(String),
    Bus(String),
    Master,
}

fn canonical_path(target: &CanonicalTarget) -> String {
    match &target.owner {
        CanonicalOwner::Preset(name) => format!("preset:{name}"),
        CanonicalOwner::Clip { clip, .. } => format!("clip:{clip}"),
        CanonicalOwner::Bus(name) => format!("bus:{name}"),
        CanonicalOwner::Master => "master".into(),
        CanonicalOwner::Track(name) => format!("track:{name}"),
        CanonicalOwner::Pattern(name) => format!("preset:{name}"),
    }
}

fn resolved_destination_identity(
    project: &Project,
    destination: &RouteDestination,
) -> CanonicalRouteDestination {
    if let RouteDestination::Sidechain {
        owner,
        effect,
        input,
    } = destination
    {
        let chain = match owner {
            SidechainOwner::Master => project
                .master
                .as_ref()
                .map(|master| (CanonicalSidechainOwner::Master, &master.effects)),
            SidechainOwner::Bus(name) => project
                .buses
                .iter()
                .find(|bus| &bus.name == name)
                .map(|bus| (CanonicalSidechainOwner::Bus(name.clone()), &bus.effects)),
            SidechainOwner::Clip { .. } => None,
        };
        if let Some((owner, chain)) = chain
            && let Ok(index) = crate::automation::resolve_effect_selector(chain, effect)
        {
            return CanonicalRouteDestination::Sidechain {
                owner,
                effect: CanonicalEffect::Resolved(index),
                input: *input,
            };
        }
    }
    destination.canonical_destination()
}

/// A form the parser and formatter keep, but the current engine cannot play yet.
pub(crate) fn address_playback_gap(address: &Address) -> Option<(PlaybackGap, String)> {
    if let Some(selector) = address.output_selector()
        && !selector.is_main_port()
    {
        return Some((PlaybackGap::OutputSelector, selector.canonical_text()));
    }
    if let Some(EffectSelector::Label(label)) = address.effect_selector()
        && label.contains('.')
    {
        return Some((PlaybackGap::EffectLabelProjection, label.clone()));
    }
    None
}

fn validate_bus_routes(
    bus: &Bus,
    bus_index: usize,
    project: &Project,
    bus_names: &HashSet<&str>,
    errors: &mut Vec<ValidationError>,
    emissions: &mut Emissions,
) {
    let entries = effective_bus_routes(bus);
    let owner = format!("bus '{}'", bus.name);
    let owner_path = format!("bus:{}.routes", bus.name);
    let subject = |kind: ReferenceKind, index: usize| SourceSubject {
        owner: SourceOwner::Bus(bus_index),
        part: SourcePart::Reference {
            kind,
            occurrence: index,
        },
    };
    let mut names = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let destination_text = entry.destination.canonical_text();
        match &entry.destination {
            RouteDestination::Bus(name) => {
                if name != "master" && !bus_names.contains(name.as_str()) {
                    emissions.push(
                        errors,
                        ValidationError::UnknownRoute {
                            bus: bus.name.clone(),
                            route: name.clone(),
                        },
                        subject(ReferenceKind::BusRoute, index),
                    );
                }
            }
            RouteDestination::Sidechain { .. } => {
                if let Err(issue) = validate_route_destination(project, &entry.destination) {
                    emissions.push(
                        errors,
                        ValidationError::InvalidRouteTarget {
                            owner: owner.clone(),
                            target: destination_text.clone(),
                            kind: issue.kind,
                            reason: issue.reason,
                        },
                        subject(ReferenceKind::BusRoute, index),
                    );
                }
                emissions.push(
                    errors,
                    ValidationError::NotYetPlayable {
                        owner: owner.clone(),
                        path: owner_path.clone(),
                        form: PlaybackGap::SidechainRoute,
                        detail: destination_text.clone(),
                    },
                    subject(ReferenceKind::BusRoute, index),
                );
            }
            RouteDestination::Master => {}
        }
        if !entry.level.is_default() {
            emissions.push(
                errors,
                ValidationError::NotYetPlayable {
                    owner: owner.clone(),
                    path: owner_path.clone(),
                    form: PlaybackGap::BusRouteLevel,
                    detail: destination_text.clone(),
                },
                subject(ReferenceKind::RouteLevel, index),
            );
        }
        if !entry.level.amount.is_finite() || !(0.0..=4.0).contains(&entry.level.amount) {
            emissions.push(
                errors,
                ValidationError::InvalidRouteMap {
                    owner: owner.clone(),
                    destination: destination_text.clone(),
                    kind: RouteMapErrorKind::LevelOutOfRange,
                    reason: format!("level {} is outside 0..=4 linear gain", entry.level.amount),
                },
                subject(ReferenceKind::RouteLevel, index),
            );
        }
        if entry.tap != RouteTap::Post {
            emissions.push(
                errors,
                ValidationError::NotYetPlayable {
                    owner: owner.clone(),
                    path: owner_path.clone(),
                    form: PlaybackGap::BusRouteTap,
                    detail: destination_text.clone(),
                },
                subject(ReferenceKind::RouteTap, index),
            );
        }
        if entry.pan.to_bits() != 0.0_f64.to_bits() {
            emissions.push(
                errors,
                ValidationError::NotYetPlayable {
                    owner: owner.clone(),
                    path: owner_path.clone(),
                    form: PlaybackGap::BusRoutePan,
                    detail: destination_text.clone(),
                },
                subject(ReferenceKind::RoutePan, index),
            );
        }
        if !entry.pan.is_finite() || !(-1.0..=1.0).contains(&entry.pan) {
            emissions.push(
                errors,
                ValidationError::InvalidRouteMap {
                    owner: owner.clone(),
                    destination: destination_text.clone(),
                    kind: RouteMapErrorKind::PanOutOfRange,
                    reason: format!("pan {} is outside -1..=1", entry.pan),
                },
                subject(ReferenceKind::RoutePan, index),
            );
        }
        if let Some(layout) = &entry.layout {
            emissions.push(
                errors,
                ValidationError::NotYetPlayable {
                    owner: owner.clone(),
                    path: owner_path.clone(),
                    form: PlaybackGap::BusRouteLayout,
                    detail: destination_text.clone(),
                },
                subject(ReferenceKind::RouteLayout, index),
            );
            if layout.trim().is_empty() || layout.chars().any(char::is_control) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteMap {
                        owner: owner.clone(),
                        destination: destination_text.clone(),
                        kind: RouteMapErrorKind::EmptyLayout,
                        reason: "layout map name is empty or contains control characters".into(),
                    },
                    subject(ReferenceKind::RouteLayout, index),
                );
            }
        }
        if let RouteScope::Placement(name) = &entry.scope {
            emissions.push(
                errors,
                ValidationError::NotYetPlayable {
                    owner: owner.clone(),
                    path: owner_path.clone(),
                    form: PlaybackGap::BusRouteScope,
                    detail: destination_text.clone(),
                },
                subject(ReferenceKind::RouteScope, index),
            );
            if name.trim().is_empty() || name.chars().any(char::is_control) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteMap {
                        owner: owner.clone(),
                        destination: destination_text.clone(),
                        kind: RouteMapErrorKind::EmptyPlacement,
                        reason: "placement scope name is empty or contains control characters"
                            .into(),
                    },
                    subject(ReferenceKind::RouteScope, index),
                );
            }
            if !matches!(entry.destination, RouteDestination::Sidechain { .. }) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteMap {
                        owner: owner.clone(),
                        destination: destination_text.clone(),
                        kind: RouteMapErrorKind::PlacementNotSidechain,
                        reason: "placement scope applies only to a sidechain receiver".into(),
                    },
                    subject(ReferenceKind::RouteScope, index),
                );
            }
        }
        if let Some(name) = &entry.name {
            if name.trim().is_empty() || name.chars().any(char::is_control) {
                emissions.push(
                    errors,
                    ValidationError::InvalidRouteMap {
                        owner: owner.clone(),
                        destination: destination_text.clone(),
                        kind: RouteMapErrorKind::EmptyName,
                        reason: "route name is empty or contains control characters".into(),
                    },
                    subject(ReferenceKind::RouteName, index),
                );
            } else if !names.insert(name.clone()) {
                emissions.push(
                    errors,
                    ValidationError::DuplicateRouteName {
                        owner: owner.clone(),
                        name: name.clone(),
                    },
                    subject(ReferenceKind::RouteName, index),
                );
            }
        }
    }
    for (index, entry) in entries.iter().enumerate() {
        for other in &entries[index + 1..] {
            if resolved_destination_identity(project, &entry.destination)
                != resolved_destination_identity(project, &other.destination)
            {
                continue;
            }
            if entry.name.is_none() || other.name.is_none() {
                emissions.push(
                    errors,
                    ValidationError::DuplicateRouteDestination {
                        owner: owner.clone(),
                        destination: entry.destination.canonical_text(),
                        reason:
                            "two routes share a destination; name every route to keep distinct edges"
                                .into(),
                    },
                    subject(ReferenceKind::BusRoute, index),
                );
                break;
            }
        }
    }
}
struct LaneOwner<'a> {
    subject: SourceSubject,
    label: String,
    kind: LegacyOwnerKind,
    lanes: Vec<&'a AutomationLane>,
    effects: &'a [Effect],
}

struct LaneEntry<'a> {
    subject: SourceSubject,
    owner_label: String,
    lane: &'a AutomationLane,
    target: CanonicalTarget,
    display: String,
    path: String,
}

fn preset_chain_contains(definitions: &[PresetDef], used: Option<&str>, target: &str) -> bool {
    let Some(used) = used else {
        return false;
    };
    if used == target {
        return true;
    }
    crate::preset::resolve_preset_with_layers(definitions, used)
        .map(|resolution| resolution.layers.iter().any(|layer| layer.name == target))
        .unwrap_or(false)
}

fn preset_has_inheriting_instrument(project: &Project, preset: &str) -> bool {
    project
        .tracks
        .iter()
        .any(|track| preset_chain_contains(&project.presets, track.preset.as_deref(), preset))
        || project
            .patterns
            .iter()
            .chain(
                project
                    .tracks
                    .iter()
                    .flat_map(|track| track.inline_patterns.iter()),
            )
            .any(|pattern| {
                preset_chain_contains(&project.presets, pattern.preset.as_deref(), preset)
            })
}

fn validate_address_targets_and_spans(
    project: &Project,
    errors: &mut Vec<ValidationError>,
    mut warnings: Option<&mut Vec<ValidationWarning>>,
    emissions: &mut Emissions,
) {
    let properties = &project.properties;
    let mut owners: Vec<LaneOwner<'_>> = Vec::new();
    for (index, track) in project.tracks.iter().enumerate() {
        owners.push(LaneOwner {
            subject: SourceSubject {
                owner: SourceOwner::Track(index),
                part: SourcePart::Whole,
            },
            label: format!("track '{}'", track.name),
            kind: LegacyOwnerKind::Track(track.name.clone()),
            lanes: track.automation().collect(),
            effects: &track.effects,
        });
    }
    for (index, bus) in project.buses.iter().enumerate() {
        owners.push(LaneOwner {
            subject: SourceSubject {
                owner: SourceOwner::Bus(index),
                part: SourcePart::Whole,
            },
            label: format!("bus '{}'", bus.name),
            kind: LegacyOwnerKind::Bus(bus.name.clone()),
            lanes: bus.automation.iter().collect(),
            effects: &bus.effects,
        });
    }
    if let Some(master) = &project.master {
        owners.push(LaneOwner {
            subject: SourceSubject {
                owner: SourceOwner::Master,
                part: SourcePart::Whole,
            },
            label: "master".to_string(),
            kind: LegacyOwnerKind::Master,
            lanes: master.automation.iter().collect(),
            effects: &master.effects,
        });
    }

    let mut resolver = AddressResolver::new(project);
    let mut entries: Vec<LaneEntry<'_>> = Vec::new();
    let mut shared_preset_targets: HashMap<String, Vec<String>> = HashMap::new();
    for owner in &owners {
        for (lane_index, lane) in owner.lanes.iter().enumerate() {
            let lane_subject = SourceSubject {
                owner: owner.subject.owner,
                part: SourcePart::Reference {
                    kind: ReferenceKind::AutomationTarget,
                    occurrence: lane_index,
                },
            };
            let owner_path = match &owner.kind {
                LegacyOwnerKind::Track(name) => format!("track:{name}.automation"),
                LegacyOwnerKind::Bus(name) => format!("bus:{name}.automation"),
                LegacyOwnerKind::Master => "master.automation".to_string(),
            };
            if let Some(address) = &lane.address {
                match resolver.validate_target(address) {
                    Ok(()) => {}
                    Err(issue) => {
                        emissions.push(
                            errors,
                            ValidationError::InvalidAddress {
                                owner: owner.label.clone(),
                                target: address.canonical_text(),
                                kind: issue.kind,
                                reason: issue.reason,
                            },
                            lane_subject,
                        );
                    }
                }
                let (form, detail) = address_playback_gap(address)
                    .unwrap_or((PlaybackGap::TypedAutomationLane, address.canonical_text()));
                emissions.push(
                    errors,
                    ValidationError::NotYetPlayable {
                        owner: owner.label.clone(),
                        path: owner_path.clone(),
                        form,
                        detail,
                    },
                    lane_subject,
                );
                if let Some(ParameterIdentity::SchemaPath(path)) = address.parameter_identity()
                    && let Some(control) =
                        oc_device_schema::effect_slot::SlotControl::from_id(&path.joined())
                    && matches!(resolver.resolve_address_effect(address), Ok(Some(_)))
                    && let Err(kind) = crate::automation::validate_slot_lane_typed(lane, control)
                {
                    emissions.push(
                        errors,
                        ValidationError::InvalidSlotAutomationLane {
                            owner: owner.label.clone(),
                            lane: lane.param.clone(),
                            kind,
                        },
                        lane_subject,
                    );
                }
                if let Some(warnings) = warnings.as_deref_mut()
                    && let Some(preset) = address.preset_name()
                {
                    shared_preset_targets
                        .entry(preset.to_string())
                        .or_default()
                        .push(address.canonical_text());
                    if project
                        .presets
                        .iter()
                        .any(|candidate| candidate.name == preset)
                        && !preset_has_inheriting_instrument(project, preset)
                    {
                        warnings.push(ValidationWarning {
                            warning: ValidationWarningKind::PresetTargetWithoutInstrument {
                                preset: preset.to_string(),
                                target: address.canonical_text(),
                            },
                            subject: DiagnosticSubject::Located(lane_subject),
                        });
                    }
                }
            }
            if lane
                .address
                .as_ref()
                .is_some_and(Address::selects_non_main_output)
            {
                continue;
            }
            let (target, display, path) =
                canonical_lane_target(&mut resolver, owner.kind.clone(), lane, owner.effects);
            entries.push(LaneEntry {
                subject: lane_subject,
                owner_label: owner.label.clone(),
                lane,
                target,
                display,
                path,
            });
        }
    }

    let range_text = |range: Option<TimeRange>| match range {
        Some(range) => format!(
            "[{} - {}]",
            range.start.canonical_project_text(Some(properties)),
            range.end.canonical_project_text(Some(properties))
        ),
        None => "over the whole timeline".to_string(),
    };
    if let Ok(clock) = crate::timing::ProjectClock::new(properties) {
        let lane_bounds = |lane: &AutomationLane| -> Option<(f64, f64)> {
            match &lane.time_range {
                None => Some((f64::NEG_INFINITY, f64::INFINITY)),
                Some(range) => Some((
                    crate::automation::lane_quarter(&clock, lane, &range.start).ok()?,
                    crate::automation::lane_quarter(&clock, lane, &range.end).ok()?,
                )),
            }
        };
        let mut group_map: HashMap<CanonicalTarget, usize> = HashMap::new();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            if let Some(&group) = group_map.get(&entry.target) {
                groups[group].push(index);
            } else {
                let group = groups.len();
                group_map.insert(entry.target.clone(), group);
                groups.push(vec![index]);
            }
        }
        // Compute each bound once. Error-only consumers can discard a
        // disjoint group in time order. Overlapping groups still produce
        // every diagnostic in the original declaration order.
        let bounds: Vec<_> = entries
            .iter()
            .map(|entry| lane_bounds(entry.lane))
            .collect();
        for group in groups {
            if group.len() < 2 {
                continue;
            }
            if warnings.is_none() {
                let mut spans: Vec<_> = group.iter().filter_map(|&index| bounds[index]).collect();
                spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                if spans.iter().all(|(a, b)| a <= b) && spans.windows(2).all(|w| w[0].1 <= w[1].0) {
                    continue;
                }
            }
            for (left_pos, &left_index) in group.iter().enumerate() {
                for &right_index in &group[left_pos + 1..] {
                    let left = &entries[left_index];
                    let right = &entries[right_index];
                    let (Some((left_start, left_end)), Some((right_start, right_end))) =
                        (bounds[left_index], bounds[right_index])
                    else {
                        continue;
                    };
                    let overlap = left_start < right_end && right_start < left_end;
                    if overlap {
                        let owner = if left.owner_label == right.owner_label {
                            left.owner_label.clone()
                        } else {
                            format!("{} and {}", left.owner_label, right.owner_label)
                        };
                        let aliases = if left.display == right.display {
                            String::new()
                        } else {
                            format!(" (written as '{}' and '{}')", left.display, right.display)
                        };
                        emissions.push(
                            errors,
                            ValidationError::AutomationOverlap {
                                owner,
                                path: left.path.clone(),
                                target: left.display.clone(),
                                first: range_text(left.lane.time_range.clone()),
                                second: range_text(right.lane.time_range.clone()),
                                aliases,
                            },
                            left.subject,
                        );
                    }
                    if let Some(warnings) = warnings.as_deref_mut()
                        && (left.lane.hold || right.lane.hold)
                    {
                        let (hold, other) = if left.lane.hold && !right.lane.hold {
                            (left, right)
                        } else if right.lane.hold && !left.lane.hold {
                            (right, left)
                        } else if left_start <= right_start {
                            (left, right)
                        } else {
                            (right, left)
                        };
                        let hold_start = if std::ptr::eq(hold, left) {
                            left_start
                        } else {
                            right_start
                        };
                        let (other_start, other_end) = if std::ptr::eq(hold, left) {
                            (right_start, right_end)
                        } else {
                            (left_start, left_end)
                        };
                        if hold_start <= other_start && other_end >= hold_start {
                            let target = if hold.display == other.display {
                                hold.display.clone()
                            } else {
                                format!("{} / {}", hold.display, other.display)
                            };
                            warnings.push(ValidationWarning {
                                warning: ValidationWarningKind::HoldSuperseded {
                                    owner: hold.owner_label.clone(),
                                    target,
                                    first: range_text(hold.lane.time_range.clone()),
                                    second: range_text(other.lane.time_range.clone()),
                                },
                                subject: DiagnosticSubject::Located(hold.subject),
                            });
                        }
                    }
                }
            }
        }
    }

    let Some(warnings) = warnings else { return };
    // Shared-preset target warnings also apply to control-link targets.
    for (index, link) in project.properties.control_links.iter().enumerate() {
        for (target_index, target) in link.targets.iter().enumerate() {
            let Some(address) = &target.address else {
                continue;
            };
            let Some(preset) = address.preset_name() else {
                continue;
            };
            if project
                .presets
                .iter()
                .any(|candidate| candidate.name == preset)
                && !preset_has_inheriting_instrument(project, preset)
            {
                warnings.push(ValidationWarning {
                    warning: ValidationWarningKind::PresetTargetWithoutInstrument {
                        preset: preset.to_string(),
                        target: address.canonical_text(),
                    },
                    subject: DiagnosticSubject::Located(SourceSubject {
                        owner: SourceOwner::ControlLink(index),
                        part: SourcePart::Reference {
                            kind: ReferenceKind::ControlLinkTarget,
                            occurrence: target_index,
                        },
                    }),
                });
            }
        }
    }

    // Local preset automation on one use excludes shared preset automation
    // for that use. Output mix controls are a distinct domain and never switch
    // preset ownership.
    if !shared_preset_targets.is_empty() {
        for (track_index, track) in project.tracks.iter().enumerate() {
            let Some(track_preset) = track.preset.as_deref() else {
                continue;
            };
            let mut local_targets: Vec<String> = Vec::new();
            for lane in track.automation() {
                if lane
                    .address
                    .as_ref()
                    .is_some_and(Address::selects_non_main_output)
                {
                    continue;
                }
                let (target, display, _) = canonical_lane_target(
                    &mut resolver,
                    LegacyOwnerKind::Track(track.name.clone()),
                    lane,
                    &track.effects,
                );
                if target.is_local_sound_parameter() {
                    local_targets.push(display);
                }
            }
            let Some(local_target) = local_targets.first() else {
                continue;
            };
            let mut excluded = Vec::new();
            let mut matched_presets = Vec::new();
            for (preset, targets) in &shared_preset_targets {
                if preset_chain_contains(&project.presets, Some(track_preset), preset) {
                    matched_presets.push(preset.clone());
                    for target in targets {
                        if !excluded.contains(target) {
                            excluded.push(target.clone());
                        }
                    }
                }
            }
            for preset in matched_presets {
                warnings.push(ValidationWarning {
                    warning: ValidationWarningKind::EffectiveOwnershipChanged {
                        preset,
                        owner: format!("track '{}'", track.name),
                        local_target: local_target.clone(),
                        excluded_targets: excluded.clone(),
                    },
                    subject: DiagnosticSubject::Located(SourceSubject {
                        owner: SourceOwner::Track(track_index),
                        part: SourcePart::Whole,
                    }),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn high_resolution_ranges_preserve_beat_order() {
        let early = super::BarBeat::new(12, 2, 48_000);
        let late = super::BarBeat::new(12, 4, 0);
        let mut errors = Vec::new();
        super::validate_time_range_with(
            &super::TimeRange {
                start: early.clone(),
                end: late.clone(),
            },
            "automation",
            None,
            &mut errors,
        );
        assert!(errors.is_empty());
        super::validate_time_range_with(
            &super::TimeRange {
                start: late,
                end: early,
            },
            "automation",
            None,
            &mut errors,
        );
        assert!(matches!(
            errors.as_slice(),
            [super::ValidationError::InvalidTimeRange { .. }]
        ));
    }

    #[test]
    fn root_reference_inline_pattern_does_not_borrow_a_root_or_track_subject() {
        let mut project = crate::parse("@project\n@pattern p | preset: absent, instrument: synth/lead\n  events:\n    @0 C4 q\n@track t\n").unwrap();
        let pattern = project.patterns.pop().unwrap();
        project.tracks[0].inline_patterns.push(pattern);
        let diagnostics = validate_diagnostics(&project);
        let reference = diagnostics
            .iter()
            .find(|diagnostic| matches!(diagnostic.error, ValidationError::UnknownPreset { .. }))
            .unwrap();
        assert_eq!(
            reference.subject,
            crate::diagnostics::DiagnosticSubject::UnknownSubject
        );
        let legacy = validate(&project).unwrap_err();
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| format!("{:?}", diagnostic.error))
                .collect::<Vec<_>>(),
            legacy
                .iter()
                .map(|error| format!("{error:?}"))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn root_reference_audio_programmatic_mismatch_keeps_exact_owner_and_legacy_order() {
        let mut project = crate::parse("@project\n@audio_clip same [1:1 - 2:1] | track: b\n  file: \"a.wav\"\n@audio_clip same [1:1 - 2:1] | track: a\n  file: \"b.wav\"\n@track a\n@track b\n").unwrap();
        for clip in project.audio_clips_mut() {
            clip.track = "absent".into();
        }
        let diagnostics = validate_diagnostics(&project);
        let legacy = validate(&project).unwrap_err();
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| format!("{:?}", diagnostic.error))
                .collect::<Vec<_>>(),
            legacy
                .iter()
                .map(|error| format!("{error:?}"))
                .collect::<Vec<_>>()
        );
        let subjects: Vec<_> = diagnostics
            .iter()
            .filter(|diagnostic| {
                matches!(
                    diagnostic.error,
                    ValidationError::UnknownAudioClipTrack { .. }
                )
            })
            .map(|diagnostic| diagnostic.subject)
            .collect();
        assert_eq!(
            subjects,
            (0..2)
                .map(
                    |index| crate::diagnostics::DiagnosticSubject::Located(SourceSubject {
                        owner: SourceOwner::AudioClip(index),
                        part: SourcePart::Reference {
                            kind: ReferenceKind::Track,
                            occurrence: 0
                        }
                    })
                )
                .collect::<Vec<_>>()
        );
    }

    use super::*;

    #[test]
    fn the_project_export_rate_must_sit_inside_the_sampler_range() {
        for (rate, accepted) in [
            (8_000u32, true),
            (44_100, true),
            (192_000, true),
            (0, false),
            (7_999, false),
            (192_001, false),
        ] {
            let project =
                crate::parse(&format!("@project\n  export: {{sample_rate: {rate}}}\n")).unwrap();
            let result = validate(&project);
            assert_eq!(result.is_ok(), accepted, "{rate}: {result:?}");
            if !accepted {
                let messages = result
                    .unwrap_err()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>();
                assert!(
                    messages
                        .iter()
                        .any(|message| message.contains("export.sample_rate")),
                    "{rate}: {messages:?}"
                );
            }
        }
    }

    #[test]
    fn mp3_export_bitrate_and_vbr_quality_are_validated_at_the_boundary() {
        for bitrate in [8u32, 192, 320] {
            let project = crate::parse(&format!(
                "@project\n  export: {{container: mp3, mp3: {{bitrate: {bitrate}}}}}\n"
            ))
            .unwrap();
            assert!(validate(&project).is_ok(), "{bitrate}: {project:?}");
        }
        for bitrate in ["0", "321", "9999"] {
            let project = crate::parse(&format!(
                "@project\n  export: {{container: mp3, mp3: {{bitrate: {bitrate}}}}}\n"
            ))
            .unwrap();
            let messages = validate(&project)
                .unwrap_err()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            assert!(
                messages
                    .iter()
                    .any(|message| message.contains("export.mp3.bitrate")),
                "{bitrate}: {messages:?}"
            );
        }

        let project =
            crate::parse("@project\n  export: {container: mp3, mp3: {vbr_quality: 10}}\n").unwrap();
        let messages = validate(&project)
            .unwrap_err()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("export.mp3.vbr_quality")),
            "{messages:?}"
        );
    }

    #[test]
    fn flac_export_depth_and_level_are_validated_at_the_boundary() {
        for level in [0u8, 5, 8] {
            let project = crate::parse(&format!(
                "@project\n  export: {{flac: {{level: {level}}}}}\n"
            ))
            .unwrap();
            assert!(validate(&project).is_ok(), "{level}: {project:?}");
        }
        for level in ["9", "999"] {
            let project = crate::parse(&format!(
                "@project\n  export: {{flac: {{level: {level}}}}}\n"
            ))
            .unwrap();
            let messages = validate(&project)
                .unwrap_err()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            assert!(
                messages
                    .iter()
                    .any(|message| message.contains("export.flac.level")),
                "{level}: {messages:?}"
            );
        }

        let project = crate::parse("@project\n  export: {flac: {depth: f32}}\n").unwrap();
        let messages = validate(&project)
            .unwrap_err()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("export.flac.depth")),
            "{messages:?}"
        );
    }

    #[test]
    fn audio_clip_pitch_validates_the_semitone_range() {
        let source = "@project \"Pitch\"\n  tempo: 120\n@audio_clip hit [1:1 - 3:1] | track: tape\n  file: \"hit.wav\"\n@track tape | instrument: audio/clip\n";
        for (value, accepted) in [
            (24.0, true),
            (-24.0, true),
            (0.25, true),
            (24.01, false),
            (-24.01, false),
            (f64::NAN, false),
            (f64::INFINITY, false),
        ] {
            let mut project = crate::parse(source).unwrap();
            project.audio_clip_mut(0).unwrap().pitch = value;
            let result = validate(&project);
            assert_eq!(result.is_ok(), accepted, "{value}: {result:?}");
            if !accepted {
                let messages = result
                    .unwrap_err()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>();
                assert!(
                    messages.iter().any(|message| message.contains("pitch")),
                    "{value}: {messages:?}"
                );
            }
        }
    }

    #[test]
    fn audio_clip_gain_envelope_keeps_points_outside_the_played_window() {
        let with_envelope = |envelope: &str| {
            format!(
                "@project \"Envelope\"\n  tempo: 120\n@audio_clip hit [1:1 - 3:1] | track: tape\n  file: \"hit.wav\"\n{envelope}@track tape | instrument: audio/clip\n"
            )
        };
        let accepted = [
            "  gain_envelope:\n    @0s 0dB\n    @4s 0dB\n",
            "  gain_envelope:\n    @0s 0dB\n    @2s -6dB\n    @4s 0dB\n",
            "  gain_envelope:\n    @0s 0dB\n    @1.6s -6dB\n",
            "  gain_envelope:\n    @2s -6dB\n    @4s 0dB\n",
            "  gain_envelope:\n    @0s 0dB\n    @6s -6dB\n",
            "  gain_envelope:\n    @10s 0dB\n    @12s -6dB\n",
        ];
        for envelope in accepted {
            let project = crate::parse(&with_envelope(envelope)).unwrap();
            assert!(validate(&project).is_ok(), "{envelope}: {project:?}");
        }
        let refused = [
            "  gain_envelope:\n    @0s 0dB\n",
            "  gain_envelope:\n    @0s 0dB\n    @2s -6dB\n    @2s 0dB\n    @4s 0dB\n",
            "  gain_envelope:\n    @0s 0dB\n    @3s 0dB\n    @1s -6dB\n    @4s 0dB\n",
        ];
        for envelope in refused {
            let project = crate::parse(&with_envelope(envelope)).unwrap();
            let messages = validate(&project)
                .unwrap_err()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            assert!(
                messages
                    .iter()
                    .any(|message| message.contains("gain_envelope")),
                "{envelope}: {messages:?}"
            );
        }
        let mut empty = crate::parse(&with_envelope(
            "  gain_envelope:\n    @0s 0dB\n    @4s 0dB\n",
        ))
        .unwrap();
        empty.audio_clip_mut(0).unwrap().gain_envelope.clear();
        assert!(validate(&empty).is_ok());
    }

    #[test]
    fn dynamic_eq_automation_respects_the_reachable_width_mode() {
        let report = |settings: &str, lanes: &str| {
            let source = format!(
                "@project\n@bus wet\n  routes: [master]\n  effects:\n    - dynamic_eq: {settings}\n  automation: {lanes}\n"
            );
            validate(&crate::parse(&source).unwrap())
                .err()
                .unwrap_or_default()
        };
        let q = "fx1.band1_q {1:1=1, 2:1=3}";
        assert!(report("band1_width=1", q).iter().any(|error| matches!(
            error,
            ValidationError::InactiveDynamicEqLane {
                kind: crate::automation::DynamicEqLaneError::QHiddenByWidth,
                ..
            }
        )));
        let shelf = "fx1.band1_width {1:1=1, 2:1=2}";
        assert!(
            report("band1_type=low_shelf", shelf)
                .iter()
                .any(|error| matches!(
                    error,
                    ValidationError::InactiveDynamicEqLane {
                        kind: crate::automation::DynamicEqLaneError::WidthInactive,
                        ..
                    }
                ))
        );
        let moving = format!("{q}\n  automation: fx1.band1_width {{1:1=1, 2:1=0}}");
        assert!(report("band1_width=1", &moving).is_empty());
        assert!(!report("band1_width=1, band1_q=2", q).is_empty());
    }

    #[test]
    fn dynamic_eq_validates_numeric_ranges_and_param_names() {
        let valid = crate::parse(
            "@project\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - dynamic_eq: band1_enabled=true, band1_type=bell, band1_freq=1kHz, band1_q=1, band1_gain=+3dB, band1_dynamic=true, band1_threshold=-30dB, band1_range=-6dB, band1_attack=10ms, band1_release=120ms, low_cut_enabled=true, low_cut_freq=30Hz, low_cut_q=0.707, high_cut_enabled=true, high_cut_freq=18kHz\n",
        )
        .unwrap();
        assert!(validate(&valid).is_ok());
        let seventh = crate::parse(
            "@project\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - dynamic_eq: band7_enabled=true, band7_type=high_cut, band7_freq=12kHz, band7_gain=-3dB, band7_sidechain=true, auto_gain=true, oversample=true, oversample_fir=true, output_gain=+4.71dB, band7_slope=\"48 dB/oct\", low_cut_slope=1\n",
        )
        .unwrap();
        assert!(validate(&seventh).is_ok());
        let width = crate::parse(
            "@project\n@master\n  effects:\n    - dynamic_eq: band1_width=1.25oct, band2_q=2, band2_width=0\n",
        )
        .unwrap();
        assert!(validate(&width).is_ok());
        let extended = crate::parse(
            "@project\n@bus wet\n  routes: [master]\n  effects:\n    - dynamic_eq: band12_enabled=true, band12_type=high_cut, band12_q=1\n  automation: fx1.band12_freq {1:1=12000Hz, 2:1=8000Hz}\n",
        )
        .unwrap();
        assert!(validate(&extended).is_ok());
        let automated_mode = crate::parse(
            "@project\n@bus wet\n  routes: [master]\n  effects:\n    - dynamic_eq: oversample_fir=true\n  automation: fx1.oversample_fir {1:1=1, 2:1=0}\n",
        )
        .unwrap();
        let errors = validate(&automated_mode).unwrap_err();
        assert!(errors.iter().any(|error| matches!(error,
            ValidationError::InvalidAutomationLane { lane, .. } if lane == "fx1.oversample_fir"
        )));

        for param in [
            "band1_freq=19Hz",
            "band1_freq=21kHz",
            "band1_q=0.05",
            "band1_q=21",
            "band1_width=-0.1oct",
            "band1_width=8.1oct",
            "band1_width=1.25st",
            "band1_gain=25dB",
            "band1_gain=-25dB",
            "output_gain=25dB",
            "output_gain=-25dB",
            "output_gain=1kHz",
            "oversample=2",
            "oversample=1kHz",
            "oversample_fir=2",
            "band1_threshold=1dB",
            "band1_threshold=-61dB",
            "band1_range=25dB",
            "band1_attack=0.05ms",
            "band1_attack=201ms",
            "band1_release=4ms",
            "band1_release=2001ms",
            "band1_type=wobble",
            "band1_enabled=2",
            "band1_wobble=1",
            "band13_enabled=true",
            "band7_sidechain=2",
            "band7_slope=1.5",
            "band7_slope=4",
            "low_cut_slope=steeper",
            "low_cut_slope=\"1.2 dB/oct\"",
        ] {
            let project = crate::parse(&format!(
                "@project\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - dynamic_eq: {param}\n"
            ))
            .unwrap();
            assert!(validate(&project).is_err(), "accepted {param}");
        }
    }

    #[test]
    fn drum_microtiming_rejects_invalid_domains_and_pre_origin_hits() {
        for value in ["0.126", "-0.01", "true", "50%"] {
            let p = crate::parse(&format!("@project\n@track drums | instrument: drums/acoustic_kit\n  @pattern main [1:1 - 2:1]\n    kick 1:0 mf timing_offset_beats={value}\n")).unwrap();
            assert!(validate(&p).is_err(), "accepted {value}");
        }
    }

    #[test]
    fn drum_grid_offsets_reject_invalid_domains_and_duplicates() {
        for modifiers in [
            "grid_offset_beats=-0.01",
            "grid_offset_beats=0.126",
            "grid_offset_beats=50%",
            "grid_offset_beats=0.1 grid_offset_beats=0.02",
            "grid_offset_beats=0.01 timing_offset_beats=-0.02",
        ] {
            let source = format!(
                "@project\n@track drums | instrument: drums/acoustic_kit\n  @pattern main [1:1 - 2:1]\n    kick 1:0 mf {modifiers}\n"
            );
            let project = crate::parse(&source).unwrap();
            assert!(validate(&project).is_err(), "accepted {modifiers}");
        }
    }

    fn pedal_phrase(marks: &str) -> Vec<ValidationError> {
        let source = format!(
            "@project\n  tempo: 120\n  time_signature: 4/4\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    C4 h mf\n    E4 h mf\n{marks}"
        );
        validate(&crate::parse(&source).unwrap()).expect_err("the pedal should be refused")
    }

    fn pedal_message(errors: &[ValidationError]) -> String {
        errors
            .iter()
            .map(|error| error.to_string())
            .find(|message| message.contains("pedal"))
            .unwrap_or_else(|| panic!("no pedal refusal in {errors:?}"))
    }

    #[test]
    fn the_performance_refusal_names_the_pedal_form() {
        let project = crate::parse(
            "@project\n@track piano | instrument: piano/acoustic_grand\n  performance: { @0.0 ch 1 cc 64 127; }\n  @phrase p [1:1 - 3:1]\n    C4 h mf\n",
        )
        .unwrap();
        let errors = validate(&project).unwrap_err();
        let message = errors
            .iter()
            .map(|error| error.to_string())
            .find(|message| message.contains("performance commands"))
            .expect("the performance refusal fires");
        assert!(message.contains("`@2.0 pedal down`"), "{message}");
    }

    #[test]
    fn pedal_up_before_down_is_refused() {
        let message = pedal_message(&pedal_phrase("    @0 pedal up\n"));
        assert!(message.contains("pedal up at beat 0"), "{message}");
        assert!(message.contains("without a pedal down"), "{message}");
    }

    #[test]
    fn a_second_pedal_down_while_down_is_refused() {
        let message = pedal_message(&pedal_phrase(
            "    @0 pedal down\n    @2 pedal down\n    @3 pedal up\n",
        ));
        assert!(message.contains("pedal down at beat 2"), "{message}");
        assert!(message.contains("already down since beat 0"), "{message}");
    }

    #[test]
    fn a_pedal_past_the_phrase_range_is_refused() {
        let message = pedal_message(&pedal_phrase("    @0 pedal down\n    @9 pedal up\n"));
        assert!(message.contains("past the end of the"), "{message}");
        assert!(message.contains("phrase"), "{message}");
        assert!(message.contains("8 beats"), "{message}");
    }

    #[test]
    fn a_well_formed_pedal_validates() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    C4 h mf\n    @1 pedal down\n    E4 h mf\n    @3 pedal up\n    rest h\n";
        let project = crate::parse(source).unwrap();
        assert!(validate(&project).is_ok());
    }

    #[test]
    fn phrase_bounds_follow_denominator_and_meter_map() {
        let mut project = crate::parse("@project\n  time_signature: 3/2\n    @2:1 7/8\n@track a | instrument: piano/acoustic_grand\n  @phrase main [1:1 - 3:1]\n    @8 C4 q mf\n").unwrap();
        assert!(validate(&project).is_ok()); // 6 + 3.5 quarters, not 3 + 3.
        project.tracks[0].phrases[0].events[0].start_beat = 9.0;
        assert!(
            validate(&project)
                .unwrap_err()
                .iter()
                .any(|e| matches!(e, ValidationError::TimeRangeOutOfBounds { .. }))
        );
    }

    #[test]
    fn validates_explicit_drum_midi_fields_without_clamping() {
        for (key, value) in [
            ("midi_note", -1.0),
            ("midi_note", 128.0),
            ("midi_note", 35.5),
            ("velocity", 0.0),
            ("velocity", 128.0),
            ("velocity", f64::NAN),
        ] {
            let hit = HitEvent {
                drum: "kick".into(),
                position: BeatPosition {
                    beat: 1,
                    subdivision: 0,
                },
                dynamics: None,
                velocity: None,
                channel: None,
                articulation: None,
                modifiers: vec![(key.into(), ParamValue::Number(value))],
            };
            let mut errors = Vec::new();
            validate_hit_event("test", &hit, &mut errors);
            assert!(!errors.is_empty(), "accepted {key}={value}");
        }
        let mut hit = HitEvent {
            drum: "kick".into(),
            position: BeatPosition {
                beat: 1,
                subdivision: 0,
            },
            dynamics: None,
            velocity: None,
            channel: None,
            articulation: None,
            modifiers: vec![
                ("midi_note".into(), ParamValue::Number(0.0)),
                ("velocity".into(), ParamValue::Number(127.0)),
            ],
        };
        let mut errors = Vec::new();
        validate_hit_event("test", &hit, &mut errors);
        assert!(errors.is_empty());
        hit.modifiers
            .push(("velocity".into(), ParamValue::Number(20.0)));
        validate_hit_event("test", &hit, &mut errors);
        assert!(!errors.is_empty());
    }

    fn empty_project() -> Project {
        Project {
            name: None,
            ocp_version: None,
            properties: ProjectProperties::default(),
            presets: Vec::new(),
            tracks: Vec::new(),
            patterns: Vec::new(),
            buses: Vec::new(),
            master: None,
            sections: Vec::new(),
            markers: Vec::new(),
            groups: Vec::new(),
        }
    }

    #[test]
    fn accepts_minimal_project() {
        assert!(validate(&empty_project()).is_ok());
    }

    #[test]
    fn reports_duplicate_tracks_and_unknown_references() {
        let mut project = empty_project();
        project.tracks.push(Track {
            name: "piano".to_string(),
            instrument: InstrumentPath::new("piano", "acoustic_grand"),
            preset: Some("missing".to_string()),
            engine: None,
            mix: MixState {
                sends: vec![Send {
                    target: "verb".to_string(),
                    amount: 0.5,
                    source: None,
                    pre_fader: false,
                    pan: 0.0,
                    destination: None,
                    tap: crate::address::RouteTap::Post,
                    layout: None,
                    scope: crate::address::RouteScope::All,
                    name: None,
                }],
                ..MixState::default()
            },
            effects: Vec::new(),
            phrases: Vec::new(),
            patterns: Vec::new(),
            inline_patterns: Vec::new(),
            clips: {
                let mut pool = ClipPool::new();
                pool.push_pattern(Clip {
                    pattern: "missing_pattern".to_string(),
                    time_range: TimeRange {
                        start: BarBeat::new(1, 1, 0),
                        end: BarBeat::new(2, 1, 0),
                    },
                    offset_quarters: 0.0,
                    loop_quarters: 0.0,
                    id: None,
                });
                pool
            },
            gain_automation: Vec::new(),
            engine_params: None,
            performance: None,
            channel: None,
            output_port: None,
            output_pair: None,
            input_routes: vec![],
        });
        project.tracks.push(project.tracks[0].clone());

        let messages = validate(&project)
            .unwrap_err()
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(messages.contains("Track 'piano' is defined multiple times"));
        assert!(messages.contains("Unknown preset reference: 'missing'"));
        assert!(messages.contains("Unknown bus reference: 'verb'"));
        assert!(messages.contains("Unknown pattern reference: 'missing_pattern'"));
    }

    #[test]
    fn reports_invalid_ranges_and_values() {
        let mut project = empty_project();
        project.properties.tempo = f64::NAN;
        project.properties.time_signature.denominator = 3;
        project.sections.push(Section {
            name: "bad".to_string(),
            time_range: TimeRange {
                start: BarBeat::new(2, 1, 0),
                end: BarBeat::new(1, 1, 0),
            },
            repeat: Some(0),
            label: None,
            flags: None,
        });

        let messages = validate(&project)
            .unwrap_err()
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(messages.contains("Invalid value for tempo"));
        assert!(messages.contains("time_signature.denominator"));
        assert!(messages.contains("Invalid time range"));
        assert!(messages.contains("section 'bad'.repeat"));
    }

    #[test]
    fn pan_out_of_range_names_the_value_and_the_legal_range() {
        let project = crate::parse(
            "@project\n@track t | instrument: piano/acoustic_grand\n  mix: | pan: 18\n",
        )
        .unwrap();
        let messages = validate(&project)
            .unwrap_err()
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            messages.contains("track 't'.pan: 18 (valid range -1..=1)"),
            "{messages}"
        );
    }

    #[test]
    fn route_walk_excludes_acyclic_fanout_and_reports_only_true_cycle_members() {
        // A chain of diamonds has exponentially many paths but few edges.
        let mut edges = vec![Vec::new(); 301];
        for base in (0..300).step_by(3) {
            edges[base].extend([base + 1, base + 2]);
            edges[base + 1].push(base + 3);
            edges[base + 2].push(base + 3);
        }
        assert!(!cyclic_nodes(&edges).into_iter().any(|active| active));
        edges[5].push(3);
        edges[300].push(300);
        let residual = cyclic_nodes(&edges);
        assert_eq!(routing_cycle_at(3, &edges, &residual), Some(vec![3, 5, 3]));
        assert_eq!(routing_cycle_at(6, &edges, &residual), None);
        assert_eq!(
            routing_cycle_at(300, &edges, &residual),
            Some(vec![300, 300])
        );
    }

    #[test]
    fn accepts_master_and_bus_targets_but_rejects_routing_cycles() {
        let mut project = empty_project();
        project.buses = vec![
            Bus {
                routes_explicit: false,
                route_entries: vec![RouteEntry::plain_name("glue")],
                gain_automation: Vec::new(),
                automation: Vec::new(),
                name: "room".to_string(),
                effects: vec![],
                volume_db: 0.0,
                mute: false,
                solo: false,
                input_routes: vec![],
            },
            Bus {
                routes_explicit: false,
                route_entries: vec![RouteEntry::plain_name("master")],
                gain_automation: Vec::new(),
                automation: Vec::new(),
                name: "glue".to_string(),
                effects: vec![],
                volume_db: 0.0,
                mute: false,
                solo: false,
                input_routes: vec![],
            },
        ];
        assert!(validate(&project).is_ok());

        project.buses[1].set_routes(vec!["room".to_string()]);
        let messages = validate(&project)
            .unwrap_err()
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(messages.contains("Bus routing cycle"));
    }

    fn messages(text: &str) -> String {
        let project = crate::parse(text).unwrap();
        validate(&project)
            .unwrap_err()
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn effect_lane_naming_an_unknown_effect_is_rejected() {
        let text = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: verb.mix {1:1=1}\n",
        );
        assert!(
            text.contains("Invalid automation lane 'verb.mix'"),
            "{text}"
        );
        assert!(text.contains("unknown effect 'verb'"), "{text}");
        assert!(text.contains("the chain has: gain"), "{text}");
    }

    #[test]
    fn insert_controls_round_trip_and_validate_on_track_bus_and_master() {
        let source = "@project\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=2, slot/wet=30%, bypass=true\n  automation: fx1.slot/enabled {1:1=false, 1:2=true}\n@bus aux\n  effects:\n    - gain: factor=3\n  automation: fx1.slot/wet {1:1=0, 1:2=1}\n@master\n  effects:\n    - plugin(\"vst3.some_plugin\")\n  automation: fx1.slot/wet {1:1=25%}\n";
        let project = crate::parse(source).unwrap();
        validate(&project).unwrap();
        assert_eq!(crate::parse(&crate::serialize(&project)).unwrap(), project);
        let invalid_effect =
            crate::parse(&source.replace("slot/wet=30%", "slot/wet=130%")).unwrap();
        let errors = crate::validate(&invalid_effect).unwrap_err();
        assert!(
            errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidValue { field, .. } if field.ends_with(".slot/wet")
            )),
            "{errors:?}"
        );
        for (changed, expected_kind) in [
            (
                source.replace("1:2=true", "1:2=0.5"),
                crate::automation::SlotLaneError::EnabledRequiresBoolOrUnit,
            ),
            (
                source.replace("1:1=false", "1:1=false curve=smooth"),
                crate::automation::SlotLaneError::EnabledRequiresSteppedAnchors,
            ),
            (
                source.replace("1:2=1}", "1:2=1.1}"),
                crate::automation::SlotLaneError::WetRequiresFraction,
            ),
        ] {
            let changed = crate::parse(&changed).unwrap();
            let errors = crate::validate(&changed).unwrap_err();
            assert!(
                errors.iter().any(|error| matches!(
                    error,
                    ValidationError::InvalidSlotAutomationLane { kind, .. }
                        if *kind == expected_kind
                )),
                "{errors:?}"
            );
        }
    }

    #[test]
    fn effect_lane_naming_an_unknown_parameter_is_rejected() {
        let text = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.ceiling {1:1=1}\n",
        );
        assert!(
            text.contains("Invalid automation lane 'gain.ceiling'"),
            "{text}"
        );
        assert!(
            text.contains("effect 'gain' has no parameter 'ceiling'"),
            "{text}"
        );
        assert!(text.contains("expected one of: factor, mix"), "{text}");
    }

    #[test]
    fn effect_lane_needs_a_unique_type_or_a_chain_position() {
        let ambiguous = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n    - gain: factor=0.5\n  automation: gain.factor {1:1=1}\n",
        );
        assert!(ambiguous.contains("matches 2 chain entries"), "{ambiguous}");
        assert!(ambiguous.contains("fx1..fx2"), "{ambiguous}");

        let out_of_range = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: fx2.factor {1:1=1}\n",
        );
        assert!(
            out_of_range.contains("effect index 2 is out of range"),
            "{out_of_range}"
        );
    }

    #[test]
    fn valid_effect_lanes_pass_on_track_bus_master_and_plugin_effects() {
        let project = crate::parse(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n    - plugin(\"vst3.test.fake\")\n  automation: gain.factor {1:1=1}\n  automation: fx2.Cutoff {1:1=0.5}\n  automation: plugin.Mix {1:1=0.5}\n@bus b\n  routes: [master]\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=0.5}\n@master\n  effects:\n    - limiter: ceiling=-1dB\n  automation: limiter.ceiling {1:1=-3dB}\n",
        )
        .unwrap();
        assert!(validate(&project).is_ok());
    }

    #[test]
    fn tension_needs_the_smooth_curve_and_stays_in_range() {
        let mismatched = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=1 tension=0.5}\n",
        );
        assert!(
            mismatched.contains("tension needs curve=smooth"),
            "{mismatched}"
        );

        let out_of_range = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=1 curve=smooth tension=1.5}\n",
        );
        assert!(out_of_range.contains("tension"), "{out_of_range}");
    }

    #[test]
    fn a_builtin_synth_lane_that_can_change_nothing_is_refused_with_what_works() {
        let unknown = messages(
            "@project\n  tempo: 120\n@track lead | instrument: synth/lead_square\n  automation: filter_cutoff {1:1=20%, 3:1=80%}\n",
        );
        assert!(
            unknown.contains("no control named 'filter_cutoff'"),
            "{unknown}"
        );
        assert!(unknown.contains("volume"), "{unknown}");
        assert!(
            unknown.contains("pluginparam_<hex>"),
            "the refusal names the working form: {unknown}"
        );

        let patch = messages(
            "@project\n  tempo: 120\n@track lead | instrument: synth/lead_square\n  automation: filter.cutoff {1:1=20%, 3:1=80%}\n",
        );
        assert!(
            patch.contains("pluginparam_66696c7465722e6375746f6666"),
            "the refusal shows the patch parameter's lane name: {patch}"
        );

        for lane in [
            "volume",
            "pan",
            "expression",
            "modulation",
            "sustain",
            // General MIDI names outlive the track's instrument, so a project
            // keeps them across a MIDI export and import.
            "brightness",
            "resonance",
            "pressure",
            "pitch_bend",
            "pluginparam_66696c7465722e6375746f6666",
        ] {
            let unit = if lane == "pitch_bend" { "st" } else { "" };
            let project = crate::parse(&format!(
                "@project\n  tempo: 120\n@track lead | instrument: synth/lead_square\n  automation: {lane} {{1:1=0.2{unit}, 3:1=0.8{unit}}}\n"
            ))
            .unwrap();
            assert!(
                validate(&project).is_ok(),
                "{lane} is a lane the synth reads"
            );
        }

        // A preset can declare a readable lane name for a patch parameter.
        let declared = crate::parse(
            "@project\n  tempo: 120\n@preset lead\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {control_cutoff_param: \"filter.cutoff\"}\n@track lead | instrument: synth/lead_square, preset: lead\n  automation: cutoff {1:1=0.2, 3:1=0.8}\n",
        )
        .unwrap();
        assert!(validate(&declared).is_ok());

        // A SoundFont track keeps accepting a controller lane the synth ignores.
        let soundfont = crate::parse(
            "@project\n  tempo: 120\n@preset grand\n  source: soundfont\n  program: 0\n@track keys | instrument: piano/acoustic_grand, preset: grand\n  automation: brightness {1:1=20%, 3:1=80%}\n",
        )
        .unwrap();
        assert!(validate(&soundfont).is_ok());
    }

    #[test]
    fn curves_and_smoothing_need_an_effect_parameter_lane() {
        let smoothing = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  automation: modulation smoothing=25ms {1:1=1}\n",
        );
        assert!(
            smoothing.contains("curves and smoothing apply to effect-parameter lanes"),
            "{smoothing}"
        );

        let curve = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  automation: modulation {1:1=1 curve=half_sine}\n",
        );
        assert!(
            curve.contains("curves and smoothing apply to effect-parameter lanes"),
            "{curve}"
        );

        let linear = crate::parse(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  automation: modulation {1:1=1, 2:1=0.5}\n",
        )
        .unwrap();
        assert!(validate(&linear).is_ok());
    }

    #[test]
    fn smoothing_time_is_bounded() {
        let text = messages(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor smoothing=120s {1:1=1}\n",
        );
        assert!(text.contains("smoothing"), "{text}");
    }

    #[test]
    fn native_control_relabeling_cannot_bypass_overlap_and_detached_lanes_stay_muted() {
        let key = |label| crate::automation::vst3_automation_key([5; 16], 42, label);
        let check = |lanes: &str| {
            let p = crate::parse(&format!(
                "@project\n@bus b\n  effects:\n    - plugin(\"vst3.test\")\n{lanes}"
            ))
            .unwrap();
            validate(&p)
        };
        let overlap = format!(
            "  automation: fx1.{} [1:1 - 3:1] {{1:1=0.3}}\n  automation: fx1.{} [2:1 - 4:1] {{2:1=0.8}}\n",
            key("Cutoff"),
            key("Tone")
        );
        assert!(
            check(&overlap)
                .unwrap_err()
                .iter()
                .any(|e| matches!(e, ValidationError::AutomationOverlap { .. }))
        );
        let detached = format!(
            "  automation: detached_fx1.{} [1:1 - 3:1] muted {{1:1=0.3}}\n",
            key("Tone")
        );
        check(&detached).unwrap();
        assert!(check(&detached.replace(" muted", "")).is_err());
    }

    /// One target carries clips that hand over at an edge, and never two lanes
    /// that write at once. A lane without a span owns the whole timeline.
    #[test]
    fn clips_on_one_target_must_not_overlap() {
        let header = "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n";
        let check = |lanes: &str| {
            let project = crate::parse(&format!("{header}{lanes}")).unwrap();
            validate(&project)
        };
        for accepted in [
            // Adjacent clips share an edge.
            "  automation: gain.factor [1:1 - 3:1] {1:1=1}\n  automation: gain.factor [3:1 - 5:1] {3:1=0.5}\n",
            // Muted lanes are still valid documents.
            "  automation: gain.factor [1:1 - 3:1] muted {1:1=1}\n",
            // Different targets never collide.
            "  automation: gain.factor [1:1 - 3:1] {1:1=1}\n",
        ] {
            let result = check(accepted);
            assert!(result.is_ok(), "{accepted}: {result:?}");
        }
        for (rejected, named) in [
            (
                "  automation: gain.factor [1:1 - 3:1] {1:1=1}\n  automation: gain.factor [2:1 - 4:1] {2:1=0.5}\n",
                "lanes [1:1 - 3:1] and [2:1 - 4:1] overlap",
            ),
            (
                "  automation: gain.factor [1:1 - 5:1] {1:1=1}\n  automation: gain.factor [2:1 - 3:1] {2:1=0.5}\n",
                "lanes [1:1 - 5:1] and [2:1 - 3:1] overlap",
            ),
            (
                "  automation: gain.factor {1:1=1}\n  automation: gain.factor [2:1 - 3:1] {2:1=0.5}\n",
                "lanes over the whole timeline and [2:1 - 3:1] overlap",
            ),
            // A mute hides the lane but does not excuse the overlap.
            (
                "  automation: gain.factor [1:1 - 3:1] muted {1:1=1}\n  automation: gain.factor [2:1 - 4:1] {2:1=0.5}\n",
                "lanes [1:1 - 3:1] and [2:1 - 4:1] overlap",
            ),
            // A muted lane's span is still a real span.
            (
                "  automation: gain.factor [3:1 - 1:1] muted {1:1=1}\n",
                "end must be after start",
            ),
        ] {
            let result = check(rejected);
            assert!(result.is_err(), "{rejected} should be refused");
            let text = result
                .unwrap_err()
                .into_iter()
                .map(|error| error.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.contains(named), "{named}: {text}");
        }
    }

    #[test]
    fn bus_lane_parameter_comes_from_its_own_chain() {
        let text = messages(
            "@project\n  tempo: 120\n@bus b\n  routes: [master]\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=1}\n@master\n  effects:\n    - gain: factor=1\n  automation: gain.threshold {1:1=1}\n",
        );
        assert!(
            text.contains("Invalid automation lane 'gain.threshold'"),
            "{text}"
        );
        assert!(text.contains("has no parameter 'threshold'"), "{text}");
    }

    fn vocal_header() -> &'static str {
        "@project\n  tempo: 120\n  key: A major\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n"
    }

    #[test]
    fn vocal_tune_references_a_real_clip() {
        let text = messages(&format!(
            "{}{}@track vocal | instrument: audio/clip\n",
            vocal_header(),
            "@vocal_tune t | clip: missing\n  amount: 0%\n"
        ));
        assert!(
            text.contains("Unknown audio clip reference: 'missing'"),
            "{text}"
        );

        let text = messages(&format!(
            "{}{}@track vocal | instrument: audio/clip\n",
            vocal_header(),
            "@vocal_tune t | track: ghost\n  amount: 0%\n"
        ));
        assert!(text.contains("Unknown track reference: 'ghost'"), "{text}");
    }

    #[test]
    fn vocal_tune_needs_exactly_one_selector() {
        let none = messages(&format!(
            "{}@vocal_tune t\n  amount: 0%\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(none.contains("needs clip: or track:"), "{none}");

        let both = messages(&format!(
            "{}@vocal_tune t | clip: lead, track: vocal\n  amount: 0%\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(both.contains("mutually exclusive"), "{both}");
    }

    #[test]
    fn one_clip_gets_one_tune_block() {
        let text = messages(&format!(
            "{}{}{}@track vocal | instrument: audio/clip\n",
            vocal_header(),
            "@vocal_tune first | clip: lead\n  amount: 0%\n",
            "@vocal_tune second | clip: lead\n  amount: 0%\n"
        ));
        assert!(text.contains("already has a vocal tune"), "{text}");
    }

    #[test]
    fn vocal_tune_ranges_are_bounded() {
        let amount = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  amount: 120%\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(amount.contains("vocal tune 't'.amount"), "{amount}");

        let cents = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  amount: 0%\n    @0s 20000ct\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(cents.contains("vocal tune 't'.note[0].tgt"), "{cents}");

        let retune = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  amount: 0%\n  retune: 2s\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(retune.contains("vocal tune 't'.retune"), "{retune}");
    }

    #[test]
    fn vocal_timing_fields_are_bounded_statically() {
        let start = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  amount: 0%\n    @0s start=150ms\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(start.contains("vocal tune 't'.note[0].start"), "{start}");
        assert!(start.contains("max_move"), "{start}");

        let under_cap = format!(
            "{}@vocal_tune t | clip: lead\n  amount: 0%\n  max_move: 200ms\n    @0s start=150ms\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        );
        let project = crate::parse(&under_cap).unwrap();
        validate(&project).unwrap();

        let length = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  amount: 0%\n    @0s length=0.1\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(length.contains("vocal tune 't'.note[0].length"), "{length}");

        let cap = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  amount: 0%\n  max_move: 2s\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(cap.contains("vocal tune 't'.max_move"), "{cap}");
    }

    #[test]
    fn vocal_snap_needs_a_real_other_clip() {
        let unknown = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  snap: reference\n  reference: ghost\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(
            unknown.contains("Unknown reference clip: 'ghost'"),
            "{unknown}"
        );

        let own = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  snap: reference\n  reference: lead\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(own.contains("cannot reference itself"), "{own}");

        let no_reference = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  snap: reference\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(
            no_reference.contains("snap: reference needs reference:"),
            "{no_reference}"
        );

        let both = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  snap: scale\n  reference: guide\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(both.contains("snap: scale keeps the scale"), "{both}");
    }

    #[test]
    fn vocal_snap_ranges_are_bounded() {
        for (field, value) in [("cap", "-5ct"), ("window", "250ct")] {
            let text = messages(&format!(
                "{}@vocal_tune t | clip: lead\n  {field}: {value}\n@track vocal | instrument: audio/clip\n",
                vocal_header()
            ));
            assert!(text.contains(&format!("vocal tune 't'.{field}")), "{text}");
        }
    }

    #[test]
    fn vocal_tune_anchors_must_be_strictly_ascending() {
        let text = messages(&format!(
            "{}@vocal_tune t | clip: lead\n  amount: 0%\n    @1s A3\n    @0.5s A4\n@track vocal | instrument: audio/clip\n",
            vocal_header()
        ));
        assert!(
            text.contains("anchors must be strictly ascending"),
            "{text}"
        );
    }

    #[test]
    fn degree_targets_need_a_scale_and_a_track_needs_one_clip() {
        let no_scale = messages(
            "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_tune t | clip: lead\n  amount: 0%\n    @0s 5@4\n@track vocal | instrument: audio/clip\n",
        );
        assert!(
            no_scale.contains("a degree target needs a scale"),
            "{no_scale}"
        );

        let two_clips = messages(
            "@project\n  tempo: 120\n  key: A major\n@audio_clip one [1:1 - 2:1] | track: vocal\n  file: \"one.wav\"\n@audio_clip two [2:1 - 3:1] | track: vocal\n  file: \"two.wav\"\n@vocal_tune t | track: vocal\n  amount: 0%\n@track vocal | instrument: audio/clip\n",
        );
        assert!(
            two_clips.contains("must own exactly one audio clip"),
            "{two_clips}"
        );
    }

    #[test]
    fn a_track_effect_key_must_name_a_track() {
        let text = messages(
            "@project\n@bus drums\n  routes: [master]\n@track bass | instrument: bass/electric_bass\n  effects:\n    - compression: sidechain=drums, ratio=4:1\n",
        );
        assert!(text.contains("bass") && text.contains("drums"), "{text}");
        assert!(text.contains("is a bus"), "{text}");

        let unknown = messages(
            "@project\n@track bass | instrument: bass/electric_bass\n  effects:\n    - compression: sidechain=ghost\n",
        );
        assert!(
            unknown.contains("Unknown sidechain key 'ghost'"),
            "{unknown}"
        );

        let ok = crate::parse(
            "@project\n@track kick | instrument: drums/acoustic_kit\n@track bass | instrument: bass/electric_bass\n  effects:\n    - compression: sidechain=kick\n",
        )
        .unwrap();
        assert!(validate(&ok).is_ok());
    }

    #[test]
    fn key_cycles_and_self_keys_are_rejected_with_their_members() {
        let mutual = messages(
            "@project\n@bus a\n  routes: [master]\n  effects:\n    - compression: sidechain=b\n@bus b\n  routes: [master]\n  effects:\n    - compression: sidechain=a\n",
        );
        assert!(mutual.contains("Sidechain key cycle"), "{mutual}");
        assert!(mutual.contains("'a'") && mutual.contains("'b'"), "{mutual}");

        let union = messages(
            "@project\n@bus a\n  routes: [b]\n  effects:\n    - compression: sidechain=b\n@bus b\n  routes: [master]\n",
        );
        assert!(union.contains("Sidechain key cycle"), "{union}");
        assert!(
            union.contains("bus 'a'") && union.contains("bus 'b'"),
            "{union}"
        );

        let self_key = messages(
            "@project\n@bus a\n  routes: [master]\n  effects:\n    - compression: sidechain=a\n",
        );
        assert!(self_key.contains("names its own chain"), "{self_key}");

        let track_self = messages(
            "@project\n@track a | instrument: keys/piano\n  effects:\n    - compression: sidechain=a\n",
        );
        assert!(track_self.contains("names its own chain"), "{track_self}");
    }
}
