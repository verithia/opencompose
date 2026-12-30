//! Project the engine's fresh SMF import into authored clips. This boundary
//! only accepts unedited import units, never a general playback score.
use super::{ImportResult, ImportSummary};
use oc_dsl::{
    ast::{self, ControllerKind, ParamValue, PitchBendValue},
    authored::*,
    controller::{BendInterval, percent_to_7bit},
    position::Position,
    units::Rational,
};

/// Build and verify the exact text consumed by both interactive and batch
/// commands. Dataset pairs render the reopened document.
pub fn authored_import(import: &ImportResult) -> Result<Project, String> {
    authored_import_with_channels(import, false).map(|(project, _)| project)
}

struct Part<'a> {
    source: usize,
    unit: usize,
    track: &'a ast::Track,
    preset: String,
    count: usize,
}

/// The importer must separate channels before building any events. Group
/// those intact instrument entries into playlist rows only after import.
/// Each channel remains identifiable in the summary. Target indices and
/// preset names refer to the published project, including grouped rows.
pub fn authored_import_with_channels(
    import: &ImportResult,
    split_channels: bool,
) -> Result<(Project, ImportSummary), String> {
    project_units(import, split_channels, &Default::default())
}

/// Interactive imports always keep CC-only channels. Only an explicit
/// channel opt-out may discard a performance during projection.
pub fn import_clip_rows(
    data: &[u8],
    name: Option<String>,
    mappings: Vec<super::TrackMapping>,
    split_channels: bool,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(super::ImportStage, f64),
) -> Result<(Project, ImportSummary), String> {
    let skipped = mappings
        .iter()
        .filter(|m| m.target == super::TrackTarget::Drop)
        .map(|m| (m.source_track, m.channel))
        .collect();
    let import = super::import::import_smf_authored_cancellable(
        data, name, false, mappings, cancel, progress,
    )
    .map_err(|e| e.to_string())?;
    project_units(&import, split_channels, &skipped)
}

fn project_units(
    import: &ImportResult,
    split_channels: bool,
    skipped: &std::collections::BTreeSet<(usize, Option<u8>)>,
) -> Result<(Project, ImportSummary), String> {
    let mut summary = import.summary.clone();
    if import.summary.sustain_expanded_notes != 0 {
        return Err("MIDI authoring needs the original key releases and pedal messages".into());
    }
    for unit in &import.summary.tracks {
        // The MIDI reader records unsupported events as typed kind/count
        // pairs. A metadata skip is reportable. Never discard a performance
        // message or a complete controller-only part on the way to disk.
        if unit.dropped && skipped.contains(&(unit.source_track, unit.channel)) {
            continue;
        }
        if unit.dropped && (unit.note_count > 0 || !unit.lanes.is_empty()) {
            return Err(format!(
                "{}: omitted MIDI performance; retain empty tracks to import controllers",
                unit.name
            ));
        }
        for event in &unit.ignored {
            if !matches!(
                event.kind.as_str(),
                "track_number"
                    | "text"
                    | "copyright"
                    | "lyric"
                    | "marker"
                    | "cue_point"
                    | "program_name"
                    | "device_name"
            ) {
                return Err(format!(
                    "{}: cannot represent {} MIDI event(s) of kind {}",
                    unit.name, event.count, event.kind
                ));
            }
        }
    }
    let score = &import.project;
    let properties = &score.properties;
    let mut project = Project {
        name: score.name.clone(),
        version: Some(oc_dsl::DSL_VERSION.to_owned()),
        clock: ProjectClockSpec {
            tempo: Some(properties.tempo),
            time_signature: Some(properties.time_signature),
            key: properties.key,
            tempo_map: properties.tempo_map.clone(),
            time_sig_map: properties.time_sig_map.clone(),
            key_map: properties.key_map.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ids = 1_u64..;
    let mut id = || ids.next().expect("bounded MIDI import");
    let mut tracks = Vec::new();
    for (unit_index, unit) in import
        .summary
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.dropped)
    {
        let index = unit.target_track.ok_or("missing MIDI target")?;
        if index != tracks.len() {
            return Err(
                "a MIDI import into an existing track needs an authored destination".into(),
            );
        }
        let track = score.tracks.get(index).ok_or("missing MIDI track")?;
        let drum = oc_dsl::instruments::is_drum_instrument(&track.instrument);
        if drum && unit.program.is_some() {
            return Err(format!(
                "{} selects a drum program the built-in kit cannot represent",
                track.name
            ));
        }
        let bend_range = track
            .preset
            .as_ref()
            .and_then(|name| score.presets.iter().find(|p| p.name == *name))
            .and_then(|preset| preset.bend_range);
        // With no program change, use the owner's default instrument,
        // leaving the receiver's MIDI program unconfigured.
        let preset = format!("sound_{}", index + 1);
        let mut params = vec![];
        project.presets.push(Shared::new(PresetDefinition {
            id: PresetId(id()),
            name: preset.clone(),
            source: if drum {
                PresetSource::Kit {
                    max_voices: None,
                    pads: vec![],
                    layers: vec![],
                }
            } else if unit.program.is_some() {
                PresetSource::Device {
                    kind: DeviceKind::Soundfont,
                    plugin: None,
                    program: unit.program,
                    file: None,
                    root_note: None,
                }
            } else {
                let default = oc_dsl::instruments::default_preset_definition(&track.instrument)
                    .ok_or("No default source for an unconfigured MIDI instrument")?;
                for (key, v) in default.params {
                    let ParamValue::Number(n) = v else {
                        return Err(format!("Unsupported default instrument setting {key}"));
                    };
                    let path = oc_dsl::address::SchemaPath::new(
                        key.split('.').map(String::from).collect(),
                    )
                    .map_err(|_| format!("Unsupported default instrument key {key}"))?;
                    params.push((
                        oc_dsl::address::ParameterIdentity::SchemaPath(path),
                        Value::Number(n),
                    ));
                }
                PresetSource::Device {
                    kind: DeviceKind::Builtin,
                    plugin: default.plugin,
                    program: None,
                    file: None,
                    root_note: None,
                }
            },
            bend_range,
            create_from: None,
            state: None,
            params,
            effects: vec![],
        }));
        tracks.push(Part {
            source: unit.source_track,
            unit: unit_index,
            track,
            preset,
            count: unit.note_count,
        });
    }
    if tracks.len() != score.tracks.len() {
        return Err("unexpected MIDI destination tracks".into());
    }
    for (row, group) in tracks
        .chunk_by(|a, b| !split_channels && a.source == b.source)
        .enumerate()
    {
        let track = group[0].track;
        let mut end = Rational::zero();
        let mut instruments = Vec::with_capacity(group.len());
        for part in group {
            let (entry, extent) = instrument(part, import.summary.target_ppq, properties, &mut id)?;
            end = end.max(extent);
            let report = &mut summary.tracks[part.unit];
            report.target_track = Some(row);
            report.name = track.name.clone();
            report.preset = Some(entry.preset.clone());
            instruments.push(entry);
        }
        project.clips.push(Shared::new(ClipDefinition {
            id: ClipId(id()),
            name: track.name.clone(),
            color: None,
            authored_length: Some(if end.is_zero() {
                Rational::from_i128(1)
            } else {
                end
            }),
            content: ClipContent::Instrument(InstrumentClip {
                step: StepMode::Follow,
                outputs: vec![],
                instruments,
            }),
        }));
    }
    for definition in &project.clips {
        let placement = Placement {
            id: PlacementId(id()),
            name: None,
            pass: ProjectRange {
                start: Position::from_quarters(Rational::zero()),
                end: Position::from_quarters(definition.authored_length.unwrap()),
            },
            content: PlacedContent::Shared(ClipReference {
                id: Some(definition.id),
                name: definition.name.clone(),
            }),
            offset: None,
            loop_length: None,
            fades: BoundaryFades {
                fade_in: None,
                fade_out: None,
                fade_in_curve: None,
                fade_out_curve: None,
                crossfade: None,
            },
            trim: None,
            take_group: None,
            take: None,
            stereo_offset: None,
            muted: false,
        };
        project.tracks.push(Shared::new(TrackRow {
            id: TrackId(id()),
            name: definition.name.clone(),
            color: None,
            muted: false,
            placements: vec![placement],
        }));
    }
    let (text, reopened) =
        serialize_and_reopen(&project, Default::default()).map_err(|e| e.to_string())?;
    if project != reopened || serialize(&reopened) != text {
        return Err("MIDI import cannot round-trip in clip notation".into());
    }
    if let Some(error) = reopened
        .validate()
        .into_iter()
        .find(|f| f.severity() == validation::Severity::Error)
    {
        return Err(format!("{}: {error}. {}", error.code(), error.hint()));
    }
    reopened.schedule().map_err(|e| e.to_string())?;
    Ok((reopened, summary))
}

fn instrument(
    part: &Part<'_>,
    ppq: u16,
    properties: &ast::ProjectProperties,
    id: &mut impl FnMut() -> u64,
) -> Result<(InstrumentDefinition, Rational), String> {
    let track = part.track;
    let count = part.count;
    let instrument = InstrumentId(id());
    let mut events = vec![];
    let mut end = Rational::zero();
    for lane in track.automation() {
        for point in &lane.points {
            let at = point.position.resolve_musical_exact(Some(properties))?;
            let controller = message(&lane.param, &point.value)?;
            events.push(InstrumentEvent {
                id: EventId(id()),
                position: Some(Position::from_quarters(at)),
                channel: None,
                kind: EventKind::Controller(controller),
            });
            let tick = Rational::new(1, ppq.into()).map_err(|e| e.to_string())?;
            end = end.max(at.checked_add(tick).map_err(|e| e.to_string())?);
        }
    }
    let mut notes = 0;
    for phrase in &track.phrases {
        for note in &phrase.events {
            let at = note
                .position
                .as_deref()
                .ok_or("missing MIDI start")?
                .resolve_musical_exact(None)?;
            let gate =
                ast::performance_gate_quarters(&note.modifiers)?.ok_or("missing MIDI duration")?;
            let duration = Rational::from_f64_bounded(gate, ppq.into())
                .filter(|q| q.to_f64() == gate)
                .ok_or("unrepresentable MIDI duration")?;
            end = end.max(at.checked_add(duration).map_err(|e| e.to_string())?);
            events.push(InstrumentEvent {
                id: EventId(id()),
                position: Some(Position::from_quarters(at)),
                channel: note.channel.map(MidiChannel::try_from).transpose()?,
                kind: EventKind::Notes {
                    pitches: vec![note.pitch],
                    performance: Performance {
                        duration: Some(duration),
                        velocity: note.velocity,
                        dynamics: note.dynamics,
                        articulation: None,
                        bend: None,
                        expression: vec![],
                    },
                },
            });
            notes += 1;
        }
    }
    for pattern in &track.patterns {
        for hit in &pattern.hits {
            let tick = |key: &str| -> Result<Rational, String> {
                let value = hit
                    .modifiers
                    .iter()
                    .find_map(|(k, v)| match v {
                        ParamValue::Number(n) if k == key && n.is_finite() && n.fract() == 0.0 => {
                            Some(*n as i128)
                        }
                        _ => None,
                    })
                    .ok_or_else(|| format!("missing drum timing field {key}"))?;
                Rational::new(value, ppq.into()).map_err(|e| e.to_string())
            };
            let pitch = hit
                .modifiers
                .iter()
                .find_map(|(k, v)| match v {
                    ParamValue::Number(n)
                        if k == "midi_note"
                            && (u8::MIN as f64..=u8::MAX as f64).contains(n)
                            && n.fract() == 0.0 =>
                    {
                        ast::Pitch::from_midi(*n as u8)
                    }
                    _ => None,
                })
                .ok_or("missing MIDI percussion key")?;
            let at = tick("midi_start_tick")?;
            let duration = tick("midi_duration_ticks")?;
            end = end.max(at.checked_add(duration).map_err(|e| e.to_string())?);
            events.push(InstrumentEvent {
                id: EventId(id()),
                position: Some(Position::from_quarters(at)),
                channel: None,
                kind: EventKind::Notes {
                    pitches: vec![pitch],
                    performance: Performance {
                        duration: Some(duration),
                        velocity: hit.velocity,
                        dynamics: hit.dynamics,
                        articulation: None,
                        bend: None,
                        expression: vec![],
                    },
                },
            });
            notes += 1;
        }
    }
    if count != notes {
        return Err("MIDI notes do not match import summary".into());
    }
    let entry = InstrumentDefinition {
        id: instrument,
        name: track
            .channel
            .map_or_else(|| "part".into(), |ch| format!("part_{ch}")),
        preset: part.preset.clone(),
        midi_channel: track.channel.map(MidiChannel::try_from).transpose()?,
        transpose: None,
        events,
        main_mix: None,
    };
    Ok((entry, end))
}

fn message(param: &str, value: &ParamValue) -> Result<ControllerKind, String> {
    if oc_dsl::automation::is_pitch_bend_lane(param) {
        let interval = BendInterval::from_point(value).map_err(|e| e.to_string())?;
        return Ok(ControllerKind::PitchBend {
            value: PitchBendValue::Semitones {
                semitones: interval.semitones(),
            },
        });
    }
    let ParamValue::Percentage(percent) = value else {
        return Err(format!("invalid MIDI value for {param}"));
    };
    let value = percent_to_7bit(*percent).map_err(|e| e.to_string())?;
    if param == "pressure" {
        return Ok(ControllerKind::ChannelPressure { pressure: value });
    }
    let controller = super::gm::lane_to_cc(param)
        .ok_or_else(|| format!("cannot translate MIDI lane {param}"))?;
    Ok(ControllerKind::ControlChange { controller, value })
}
