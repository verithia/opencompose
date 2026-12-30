//! Export adapter only. The SMF writer consumes explicit program settings
//! and scheduled channel controls directly. For other controllers, try the limited
//! lane conversion only when removing events preserves the note timeline.
use super::{ChannelAssignment, ExportOptions, ExportReport, ExportResult, ExportScope, MidiError};

type Result<T> = std::result::Result<T, MidiError>;
fn invalid(reason: impl ToString) -> MidiError {
    MidiError::InvalidExport {
        message: reason.to_string(),
    }
}
use oc_dsl::{
    ast::{self, AutomationLane, AutomationPoint, ControllerKind, ParamValue, PitchBendValue},
    authored::{
        ClipContent, EventKind, PlacedContent, PlacementId, Project,
        lowering::{Instance, Schedule, ScorePurpose},
    },
    controller::BendInterval,
    position::Position,
};

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
};

/// Export timeline rows using the authored schedule, including repeated
/// performances. Channel overrides and loss report indices refer to source rows.
pub fn export_clip_smf(document: &Project, options: &ExportOptions) -> Result<ExportResult> {
    let projection = project_rows(document, options)?;
    let mut result = super::export_authored_smf(&projection.score, &projection.options)?;
    projection.restore_rows(&mut result.report)?;
    if projection.skipped_audio > 0 {
        result.report.losses.push(super::LossItem {
            kind: super::LossKind::AudioClip,
            count: projection.skipped_audio,
            detail: "MIDI cannot carry sample placements. Export audio separately.".into(),
        });
    }
    Ok(result)
}

struct Projection {
    score: ast::Project,
    options: ExportOptions,
    source_rows: Vec<Option<usize>>,
    skipped_audio: usize,
}

impl Projection {
    fn restore_rows(&self, report: &mut ExportReport) -> Result<()> {
        for entry in &mut report.written {
            entry.track = self
                .source_rows
                .get(entry.track)
                .copied()
                .flatten()
                .ok_or_else(|| invalid("Missing source row for a MIDI performance"))?;
        }
        Ok(())
    }
}

fn project_rows(document: &Project, options: &ExportOptions) -> Result<Projection> {
    let ppq = options.ppq;
    let requested = options.scope.clone();
    let rows = match requested {
        ExportScope::Project => 0..document.tracks.len(),
        ExportScope::Track(i) => i..i.saturating_add(1),
        ExportScope::Tracks { start, end } => start..end,
    };
    document
        .tracks
        .get(rows.clone())
        .ok_or_else(|| invalid("Unknown timeline row"))?;
    let document = if matches!(requested, ExportScope::Project) {
        Cow::Borrowed(document)
    } else {
        let mut selected = document.clone();
        for (index, row) in selected.tracks.iter_mut().enumerate() {
            if !rows.contains(&index) {
                row.make_mut().muted = true;
            }
        }
        Cow::Owned(selected)
    };
    let mut overrides = HashMap::new();
    for assignment in &options.channels {
        if !rows.contains(&assignment.track) || !(1..=16).contains(&assignment.channel) {
            return Err(invalid(
                "MIDI channel overrides require a selected row and channel 1–16",
            ));
        }
        if overrides
            .insert(assignment.track, assignment.channel)
            .is_some()
        {
            return Err(invalid(
                "Provide at most one channel override per timeline row",
            ));
        }
    }
    let samples: HashSet<_> = document
        .clips
        .iter()
        .filter(|c| matches!(c.content, ClipContent::Sample(_)))
        .map(|c| c.name.as_str())
        .collect();
    let skipped_audio = document.tracks[rows.clone()]
        .iter()
        .filter(|row| !row.muted)
        .flat_map(|row| &row.placements)
        .filter(|p| {
            !p.muted
                && match &p.content {
                    PlacedContent::Shared(c) => samples.contains(c.name.as_str()),
                    PlacedContent::Inline(c) => matches!(c.content, ClipContent::Sample(_)),
                }
        })
        .count();
    let placements: HashMap<_, _> = document.tracks[rows.clone()]
        .iter()
        .zip(rows)
        .flat_map(|(row, index)| row.placements.iter().map(move |p| (p.id, index)))
        .collect();
    let plan = document.schedule().map_err(invalid)?;
    // The writer supports channel lanes. Only guard performances that
    // actually sound in the selected rows and placement windows.
    for instance in plan.instances.values() {
        for event in &instance.events {
            if !placements.contains_key(&event.placement) {
                continue;
            }
            let (EventKind::Notes { performance, .. } | EventKind::Hits { performance, .. }) =
                &event.event.kind
            else {
                continue;
            };
            let unsupported = if performance.bend.is_some() {
                "bend"
            } else if !performance.expression.is_empty() {
                "expression"
            } else if performance.articulation.is_some() {
                "articulation"
            } else {
                continue;
            };
            return Err(invalid(format!(
                "MIDI export cannot preserve per-note {unsupported} on '{}.{}'",
                instance.clip.name, instance.instrument.name
            )));
        }
    }
    let mut score = match document.lower_for(ScorePurpose::Midi) {
        Ok(score) => score,
        Err(oc_dsl::authored::lowering::LowerError::NotYetPlayable {
            form: oc_dsl::error::PlaybackGap::ControllerEvent,
            ..
        }) => with_controllers(&document, &plan, ppq)?,
        Err(error) => return Err(invalid(error)),
    };
    // The engine's SMF writer reads a program from track setup. Its
    // playback preset already carries the authored program verbatim.
    let programs: HashMap<_, _> = score
        .presets
        .iter()
        .filter_map(|p| Some((&p.name, p.program?)))
        .collect();
    for track in &mut score.tracks {
        if let Some(program) = track.preset.as_ref().and_then(|key| programs.get(key)) {
            track
                .engine_params
                .get_or_insert_default()
                .push(("midi_program".into(), ParamValue::Number((*program).into())));
        } else if !oc_dsl::instruments::is_drum_instrument(&track.instrument) {
            // The generic playback instrument would infer a GM patch.
            // No configured program means no outgoing setup message.
            track.instrument = ast::InstrumentPath::new("midi", "out");
        }
    }
    let scope = if matches!(requested, ExportScope::Project) {
        ExportScope::Project
    } else {
        selection(&plan, &score, &placements)?
    };
    let source_rows: Vec<_> = score
        .tracks
        .iter()
        .map(|track| {
            let instance = plan.instance_by_name(&track.name)?;
            placements.get(&instance.id.placement).copied()
        })
        .collect();
    let channels = source_rows
        .iter()
        .enumerate()
        .filter_map(|(track, row)| {
            let channel = *overrides.get(row.as_ref()?)?;
            Some(ChannelAssignment { track, channel })
        })
        .collect();
    Ok(Projection {
        score,
        source_rows,
        skipped_audio,
        options: ExportOptions {
            format: options.format,
            ppq,
            scope,
            channels,
        },
    })
}

/// The SMF writer selects playback sources. Each score performance belongs to
/// exactly one placement, so row selection addresses a performance rather than
/// every use of its clip definition.
fn selection(
    plan: &Schedule<'_>,
    score: &ast::Project,
    placements: &HashMap<PlacementId, usize>,
) -> Result<ExportScope> {
    let mut chosen = Vec::new();
    for (index, track) in score.tracks.iter().enumerate() {
        let Some(instance) = plan.instance_by_name(&track.name) else {
            continue;
        };
        // A muted row or placement has no performance, and a controller-only
        // pass still owns a synthetic entry and final pedal lift.
        if !placements.contains_key(&instance.id.placement) {
            continue;
        }
        if !instance.events.is_empty()
            || track
                .phrases
                .iter()
                .any(|phrase| !phrase.controllers.is_empty())
        {
            chosen.push(index);
        }
    }
    let Some(&first) = chosen.first() else {
        return Err(invalid("Selected rows have no active MIDI events"));
    };
    if chosen.windows(2).any(|pair| pair[0] + 1 != pair[1]) {
        return Err(invalid(
            "Selected rows do not map to a contiguous MIDI range",
        ));
    }
    Ok(if chosen.len() == 1 {
        ExportScope::Track(first)
    } else {
        ExportScope::Tracks {
            start: first,
            end: first + chosen.len(),
        }
    })
}

fn as_lane(kind: &EventKind, receiver: oc_dsl::controller::ControlReceiver) -> bool {
    matches!(kind, EventKind::Controller(control) if !receiver.schedules(control))
}

fn with_controllers(document: &Project, plan: &Schedule<'_>, ppq: u16) -> Result<ast::Project> {
    let mut notes = document.clone();
    let mut windows = HashMap::new();
    for p in document
        .tracks
        .iter()
        .filter(|row| !row.muted)
        .flat_map(|row| &row.placements)
        .filter(|placement| !placement.muted)
    {
        let name = match &p.content {
            PlacedContent::Inline(c) => &c.name,
            PlacedContent::Shared(r) => &r.name,
        };
        let ambiguous = p.offset.is_some() || p.loop_length.is_some();
        windows
            .entry(name)
            .and_modify(|prior| *prior |= ambiguous)
            .or_insert(ambiguous);
    }
    // A separate CC lane must not erase the pedal's entry chase, final
    // lift or exact-tick and channel checks on a supported receiver.
    let receivers: HashMap<_, _> = plan
        .instances
        .values()
        .map(|instance| (instance.instrument.id, instance.control_receiver()))
        .collect();
    // Removing explicitly positioned controller messages leaves every
    // note at exactly the position used by the authored schedule.
    for clip in notes.clips.iter_mut().chain(
        notes
            .tracks
            .iter_mut()
            .flat_map(|row| &mut row.make_mut().placements)
            .filter_map(|p| match &mut p.content {
                PlacedContent::Inline(c) => Some(c),
                _ => None,
            }),
    ) {
        let clip = clip.make_mut();
        let ClipContent::Instrument(content) = &mut clip.content else {
            continue;
        };
        for instrument in &mut content.instruments {
            let Some(&receiver) = receivers.get(&instrument.id) else {
                continue;
            };
            if !instrument.events.iter().any(|e| as_lane(&e.kind, receiver)) {
                continue;
            }
            let Some(unrepresentable) = windows.get(&clip.name) else {
                continue;
            };
            if *unrepresentable || instrument.events.iter().any(|e| e.position.is_none()) {
                return Err(invalid(format!(
                    "Controller export requires untrimmed placements with explicit event positions for '{}'",
                    clip.name
                )));
            }
            instrument.events.retain(|e| !as_lane(&e.kind, receiver));
        }
    }
    let mut score = notes.lower_for(ScorePurpose::Midi).map_err(invalid)?;
    for track in &mut score.tracks {
        if let Some(instance) = plan.instance_by_name(&track.name) {
            add_lanes(track, instance, ppq)?;
        }
    }
    Ok(score)
}

fn add_lanes(track: &mut ast::Track, instance: &Instance<'_>, ppq: u16) -> Result<()> {
    let mut lanes = BTreeMap::new();
    let mut occupied = HashSet::new();
    let receiver = instance.control_receiver();
    for scheduled in &instance.events {
        let EventKind::Controller(controller) = &scheduled.event.kind else {
            continue;
        };
        if !as_lane(&scheduled.event.kind, receiver) {
            continue;
        }
        if Some(scheduled.channel) != track.channel {
            return Err(invalid(
                "Controller channel overrides cannot be exported by the track lane writer",
            ));
        }
        let (param, value) = lane(controller)?;
        let tick = (scheduled.start.to_f64() * f64::from(ppq)).round() as u64;
        if !occupied.insert((param, tick)) {
            return Err(invalid(format!(
                "Two {param} events on '{}' would collapse at MIDI tick {tick}",
                track.name
            )));
        }
        let points = lanes.entry(param).or_insert_with(Vec::new);
        points.push(AutomationPoint {
            position: Position::from_quarters(scheduled.start),
            value,
            curve: ast::Curve::Linear,
            curvature: None,
            tension: None,
        });
    }
    for (param, points) in lanes {
        if track.automation().any(|l| l.param == param) {
            return Err(invalid(format!("Conflicting automation for {param}")));
        }
        track.push_automation(AutomationLane {
            param: param.into(),
            points,
            ppq: ppq.into(),
            ..Default::default()
        });
    }
    Ok(())
}

fn lane(message: &ControllerKind) -> Result<(&'static str, ParamValue)> {
    let percentage = |value: u8| ParamValue::Percentage(f64::from(value) * 100.0 / 127.0);
    Ok(match *message {
        ControllerKind::ControlChange { controller, value } => {
            let Some(param) = super::gm::cc_to_lane(controller) else {
                return Err(invalid(format!("CC{controller} has no MIDI export lane")));
            };
            (param, percentage(value))
        }
        ControllerKind::ChannelPressure { pressure } => ("pressure", percentage(pressure)),
        ControllerKind::PitchBend {
            value: PitchBendValue::Semitones { semitones },
        } => (
            "pitch_bend",
            BendInterval::from_semitones(semitones).point(),
        ),
        ControllerKind::PitchBend {
            value: PitchBendValue::Raw { .. },
        } => return Err(invalid("Raw bends need a raw wheel export path")),
        ControllerKind::PolyPressure { .. } => {
            return Err(invalid("Polyphonic pressure has no MIDI export lane"));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_scope_maps_every_part_and_keeps_pedal_and_retrigger_on_reimport() {
        let doc = oc_dsl::authored::parse(
            r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line | length: 4q
  - a | preset: p, ch: 2
    @0 cc64 127
    @1 C4 8th
    @2 C4 8th
    @3 cc64 0
  - b | preset: p, ch: 3
    @1 E4 q
@track first
  clip: line [0 - 4]
@track second
  clip: line [4 - 7], offset: 1q"#,
        )
        .unwrap();
        let options = ExportOptions {
            scope: ExportScope::Track(1),
            ..Default::default()
        };
        let out = export_clip_smf(&doc, &options).unwrap();
        let reports = &out.report.written;
        assert_eq!(reports.len(), 2);
        assert!(reports.iter().all(|r| r.track == 1));
        assert_eq!(
            reports
                .iter()
                .map(|r| (r.channel, r.notes))
                .collect::<Vec<_>>(),
            [(2, 2), (3, 1)]
        );
        let import = crate::midi::import_smf_authored(
            &out.bytes,
            None,
            crate::midi::AuthoringProfile::Application { keep_empty: false },
        )
        .unwrap();
        assert_eq!(import.summary.sustain_expanded_notes, 0);
        let roundtrip = crate::midi::authored_import(&import).unwrap();
        let plan = roundtrip.schedule().unwrap();
        let mut notes = Vec::new();
        let mut pedals = Vec::new();
        for event in plan.instances.values().flat_map(|i| &i.events) {
            match &event.event.kind {
                EventKind::Notes { .. } => notes.push((
                    event.channel,
                    event.start.to_f64(),
                    event.end.unwrap().to_f64(),
                )),
                EventKind::Controller(c) => {
                    pedals.push((event.channel, event.start.to_f64(), c.binary_sustain()))
                }
                _ => {}
            }
        }
        notes.sort_by_key(|n| n.0);
        assert_eq!(notes, [(2, 4., 4.5), (2, 5., 5.5), (3, 4., 5.)]);
        assert_eq!(pedals, [(2, 4., Some(127)), (2, 6., Some(0))]);
    }

    #[test]
    fn midi_lane_fallback_keeps_scheduled_pedals_and_their_export_guards() {
        let text = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip a
  - keys | preset: p
    @0 cc64 127
    @0 C4 5/8q
  - other | preset: p, ch: 2
    @0 D4 q
    @1 cc1 90
    @2 cc11 110
@track row
  clip: a [0 - 3]"#;
        let document = oc_dsl::authored::parse(text).unwrap();
        let score = project_rows(&document, &ExportOptions::default())
            .unwrap()
            .score;
        let pedals = &score.tracks[0].phrases[0].controllers;
        let edges: Vec<_> = pedals
            .iter()
            .map(|e| (e.start_beat, e.kind.binary_sustain()))
            .collect();
        assert_eq!(edges, [(0.0, Some(127)), (3.0, Some(0))]);
        assert!(
            !score.tracks[0]
                .automation()
                .any(|lane| lane.param == "sustain")
        );
        assert!(
            score.tracks[1]
                .automation()
                .any(|lane| lane.param == "expression")
        );
        assert!(matches!(
            score.tracks[1].phrases[0].controllers[0].kind,
            ControllerKind::ControlChange {
                controller: 1,
                value: 90
            }
        ));

        use crate::midi::export_smf;
        assert!(export_smf(&score, &ExportOptions::default()).is_ok());
        assert!(
            export_smf(
                &score,
                &ExportOptions {
                    ppq: 1,
                    ..Default::default()
                }
            )
            .is_err()
        );
        let shared = oc_dsl::authored::parse(&text.replace("ch: 2", "ch: 1")).unwrap();
        let score = project_rows(&shared, &ExportOptions::default())
            .unwrap()
            .score;
        assert!(export_smf(&score, &ExportOptions::default()).is_err());
    }

    #[test]
    fn midi_row_selection_isolates_a_repeated_clips_pedal_chase() {
        let mut document = oc_dsl::authored::parse(
            r#"@preset p | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "tone.wav"}
@clip a | length: 4q
  - keys | preset: p
    @0 cc64 127
    @1 C4 q
@track first
  clip: a [0 - 3]
@track next
  clip: a [4 - 5], offset: 3q"#,
        )
        .unwrap();
        let score = project_rows(&document, &ExportOptions::default())
            .unwrap()
            .score;
        assert_eq!(score.tracks.len(), 2);
        assert_eq!(score.tracks[0].phrases[0].controllers.len(), 2);
        assert_eq!(score.tracks[1].phrases[0].controllers.len(), 2);
        // The second placement's entry chase belongs to its own performance;
        // selecting the first row no longer drags that chase into the export.
        assert!(
            export_clip_smf(
                &document,
                &ExportOptions {
                    scope: ExportScope::Track(0),
                    ..Default::default()
                }
            )
            .is_ok()
        );
        document.tracks[1].make_mut().muted = true;
        assert!(
            export_clip_smf(
                &document,
                &ExportOptions {
                    scope: ExportScope::Track(0),
                    ..Default::default()
                }
            )
            .is_ok()
        );
    }
}
