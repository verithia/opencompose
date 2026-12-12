//! Project the engine's fresh SMF import into authored clips. This boundary
//! only accepts unedited import units, never a general playback score.
use oc_dsl::{
    ast::{self, ControllerKind, ParamValue, PitchBendValue},
    authored::*,
    controller::{BendInterval, percent_to_7bit},
    position::Position,
    units::Rational,
};
use oc_engine::midi::ImportResult;

/// Build and verify the exact text consumed by both interactive and batch
/// commands. Dataset pairs render the reopened document.
pub fn authored_import(import: &ImportResult) -> Result<Project, String> {
    for unit in &import.summary.tracks {
        // The MIDI reader records unsupported events as typed kind/count
        // pairs. A metadata skip is reportable. Never discard a performance
        // message or a complete controller-only part on the way to disk.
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
        version: score.ocp_version.clone(),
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
    for unit in import.summary.tracks.iter().filter(|s| !s.dropped) {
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
        let preset = format!("sound_{}", index + 1);
        project.presets.push(PresetDefinition {
            id: PresetId(id()),
            name: preset.clone(),
            source: if drum {
                PresetSource::Kit {
                    max_voices: None,
                    pads: vec![],
                    layers: vec![],
                }
            } else {
                PresetSource::Device {
                    kind: DeviceKind::Soundfont,
                    plugin: None,
                    program: Some(
                        unit.program.unwrap_or_else(|| {
                            oc_dsl::gm::instrument_to_program(&track.instrument)
                        }),
                    ),
                    file: None,
                    root_note: None,
                }
            },
            bend_range,
            create_from: None,
            state: None,
            params: vec![],
            effects: vec![],
        });
        tracks.push((track, preset, unit.note_count));
    }
    if tracks.len() != score.tracks.len() {
        return Err("unexpected MIDI destination tracks".into());
    }
    for (track, preset, count) in tracks {
        let mut row = TrackRow {
            id: TrackId(0),
            name: track.name.clone(),
            color: None,
            muted: false,
            placements: vec![],
        };
        let placement = PlacementId(id());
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
                let tick = Rational::new(1, import.summary.target_ppq.into())
                    .map_err(|e| e.to_string())?;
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
                let gate = ast::performance_gate_quarters(&note.modifiers)?
                    .ok_or("missing MIDI duration")?;
                let duration = Rational::from_f64_bounded(gate, import.summary.target_ppq.into())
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
                            ParamValue::Number(n)
                                if k == key && n.is_finite() && n.fract() == 0.0 =>
                            {
                                Some(*n as i128)
                            }
                            _ => None,
                        })
                        .ok_or_else(|| format!("missing drum timing field {key}"))?;
                    Rational::new(value, import.summary.target_ppq.into())
                        .map_err(|e| e.to_string())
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
        let definition = ClipDefinition {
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
                instruments: vec![InstrumentDefinition {
                    id: instrument,
                    name: "part".into(),
                    preset,
                    midi_channel: track.channel.map(MidiChannel::try_from).transpose()?,
                    transpose: None,
                    events,
                    main_mix: None,
                }],
            }),
        };
        row.placements.push(Placement {
            id: placement,
            name: None,
            pass: ProjectRange {
                start: Position::from_quarters(Rational::zero()),
                end: Position::from_quarters(definition.authored_length.unwrap()),
            },
            content: PlacedContent::Inline(Box::new(definition)),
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
        });
        row.id = TrackId(id());
        project.tracks.push(row);
    }
    let text = serialize(&project);
    let reopened = parse(&text).map_err(|e| e.to_string())?;
    if project != reopened || serialize(&reopened) != text {
        return Err("MIDI import cannot round-trip in clip notation".into());
    }
    reopened.schedule().map_err(|e| e.to_string())?;
    Ok(reopened)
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
    let controller =
        controller_number(param).ok_or_else(|| format!("cannot translate MIDI lane {param}"))?;
    Ok(ControllerKind::ControlChange { controller, value })
}

// The GM importer also emits resonance. It isn't a synth expression
// parameter, so it has no equivalent in the expression-name aliases.
fn controller_number(name: &str) -> Option<u8> {
    if name == "resonance" {
        Some(71)
    } else {
        oc_dsl::automation::automation_param_to_cc(name)
    }
}

/// Channel controllers representable by the engine's SMF lane writer.
pub fn midi_lane(controller: u8) -> Option<&'static str> {
    [
        "mod",
        "volume",
        "pan",
        "expression",
        "sustain",
        "resonance",
        "brightness",
    ]
    .into_iter()
    .find(|name| controller_number(name) == Some(controller))
}
