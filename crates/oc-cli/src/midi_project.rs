//! Export adapter only. The SMF writer consumes explicit program settings
//! and scheduled sustain directly. For other controllers, try the limited
//! lane conversion only when removing events preserves the note timeline.
use anyhow::{Result, bail, ensure};
use oc_dsl::{
    ast::{self, AutomationLane, AutomationPoint, ControllerKind, ParamValue, PitchBendValue},
    authored::{
        ClipContent, EventKind, PlacedContent, PlacementId, Project,
        lowering::{Instance, Schedule, ScorePurpose},
    },
    controller::BendInterval,
    position::Position,
};
use oc_engine::midi::ExportScope;
use std::collections::{BTreeMap, HashMap, HashSet};

pub fn for_export(
    document: &Project,
    ppq: u16,
    requested: ExportScope,
) -> Result<(ast::Project, ExportScope)> {
    let rows = match requested {
        ExportScope::Project => 0..document.tracks.len(),
        ExportScope::Track(i) => i..i.saturating_add(1),
        ExportScope::Tracks { start, end } => start..end,
    };
    let selected = document
        .tracks
        .get(rows)
        .ok_or_else(|| anyhow::anyhow!("Unknown playlist row"))?;
    let placements: HashSet<_> = selected
        .iter()
        .flat_map(|row| row.placements.iter().map(|p| p.id))
        .collect();
    let plan = document.schedule()?;
    // The writer supports channel lanes. Only guard performances that
    // actually sound in the selected rows and placement windows.
    for instance in plan.instances.values() {
        for event in &instance.events {
            if !placements.contains(&event.placement) {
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
            bail!(
                "MIDI export cannot preserve per-note {unsupported} on '{}.{}'",
                instance.clip.name,
                instance.instrument.name
            );
        }
    }
    let mut score = match document.lower_for(ScorePurpose::FullPerformance) {
        Ok(score) => score,
        Err(oc_dsl::authored::lowering::LowerError::NotYetPlayable {
            form: oc_dsl::error::PlaybackGap::ControllerEvent,
            ..
        }) => with_controllers(document, &plan, ppq)?,
        Err(error) => return Err(error.into()),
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
        selection(document, &plan, &score, &placements)?
    };
    Ok((score, scope))
}

/// The SMF writer selects playback sources. Resolve playlist rows through
/// stable placement IDs before turning the selected instances into a range.
fn selection(
    document: &Project,
    plan: &Schedule<'_>,
    score: &ast::Project,
    placements: &HashSet<PlacementId>,
) -> Result<ExportScope> {
    // An offset can leave only a synthetic entry and final pedal lift.
    // Such a placement owns messages even when its event list is empty.
    let mut included = HashSet::new();
    let mut excluded = HashSet::new();
    for placement in document
        .tracks
        .iter()
        .filter(|row| !row.muted)
        .flat_map(|row| &row.placements)
        .filter(|p| !p.muted)
    {
        let clip = match &placement.content {
            PlacedContent::Inline(c) => c.id,
            PlacedContent::Shared(r) => {
                r.id.ok_or_else(|| anyhow::anyhow!("Unresolved MIDI clip"))?
            }
        };
        if placements.contains(&placement.id) {
            included.insert(clip);
        } else {
            excluded.insert(clip);
        }
    }
    let mut chosen = Vec::new();
    for (index, track) in score.tracks.iter().enumerate() {
        let Some(instance) = plan.instances.get(&track.name) else {
            continue;
        };
        if track
            .phrases
            .iter()
            .any(|phrase| !phrase.controllers.is_empty())
        {
            if included.contains(&instance.clip.id) {
                ensure!(
                    !excluded.contains(&instance.clip.id),
                    "Selected rows share MIDI source '{}' with another row",
                    track.name
                );
                chosen.push(index);
            }
            continue;
        }
        let selected_count = instance
            .events
            .iter()
            .filter(|e| placements.contains(&e.placement))
            .count();
        if selected_count > 0 {
            ensure!(
                selected_count == instance.events.len(),
                "Selected rows share MIDI source '{}' with another row",
                track.name
            );
            chosen.push(index);
        }
    }
    let Some(&first) = chosen.first() else {
        bail!("Selected rows have no active MIDI events")
    };
    ensure!(
        chosen.windows(2).all(|pair| pair[0] + 1 == pair[1]),
        "Selected rows do not map to a contiguous MIDI range"
    );
    Ok(if chosen.len() == 1 {
        ExportScope::Track(first)
    } else {
        ExportScope::Tracks {
            start: first,
            end: first + chosen.len(),
        }
    })
}

fn as_lane(kind: &EventKind, scheduled_pedal: bool) -> bool {
    match kind {
        EventKind::Controller(ControllerKind::ControlChange { controller: 64, .. }) => {
            !scheduled_pedal
        }
        EventKind::Controller(_) => true,
        _ => false,
    }
}

fn with_controllers(document: &Project, plan: &Schedule<'_>, ppq: u16) -> Result<ast::Project> {
    let mut notes = document.clone();
    let mut windows = HashMap::new();
    for p in document.tracks.iter().flat_map(|t| &t.placements) {
        let name = match &p.content {
            PlacedContent::Inline(c) => &c.name,
            PlacedContent::Shared(r) => &r.name,
        };
        windows
            .entry(name)
            .and_modify(|ambiguous| *ambiguous = true)
            .or_insert(p.offset.is_some() || p.loop_length.is_some());
    }
    // A separate CC lane must not erase the pedal's entry chase, final
    // lift or exact-tick and channel checks on a supported receiver.
    let scheduled_pedals: HashSet<_> = plan
        .instances
        .values()
        .filter(|instance| instance.has_binary_sustain_receiver())
        .map(|instance| instance.instrument.id)
        .collect();
    // Removing explicitly positioned controller messages leaves every
    // note at exactly the position used by the authored schedule.
    for clip in notes.clips.iter_mut().chain(
        notes
            .tracks
            .iter_mut()
            .flat_map(|row| &mut row.placements)
            .filter_map(|p| match &mut p.content {
                PlacedContent::Inline(c) => Some(c.as_mut()),
                _ => None,
            }),
    ) {
        let ClipContent::Instrument(content) = &mut clip.content else {
            continue;
        };
        for instrument in &mut content.instruments {
            let keep_pedal = scheduled_pedals.contains(&instrument.id);
            if !instrument
                .events
                .iter()
                .any(|e| as_lane(&e.kind, keep_pedal))
            {
                continue;
            }
            ensure!(
                windows.get(&clip.name) == Some(&false)
                    && instrument.events.iter().all(|e| e.position.is_some()),
                "Controller export requires one untrimmed placement with explicit event positions for '{}'",
                clip.name
            );
            instrument.events.retain(|e| !as_lane(&e.kind, keep_pedal));
        }
    }
    let mut score = notes.lower_for(ScorePurpose::FullPerformance)?;
    for track in &mut score.tracks {
        if let Some(instance) = plan.instances.get(&track.name) {
            add_lanes(track, instance, ppq)?;
        }
    }
    Ok(score)
}

fn add_lanes(track: &mut ast::Track, instance: &Instance<'_>, ppq: u16) -> Result<()> {
    let mut lanes = BTreeMap::new();
    let mut occupied = HashSet::new();
    let scheduled_pedal = instance.has_binary_sustain_receiver();
    for scheduled in &instance.events {
        let EventKind::Controller(controller) = &scheduled.event.kind else {
            continue;
        };
        if !as_lane(&scheduled.event.kind, scheduled_pedal) {
            continue;
        }
        ensure!(
            Some(scheduled.channel) == track.channel,
            "Controller channel overrides cannot be exported by the track lane writer"
        );
        let (param, value) = lane(controller)?;
        let tick = (scheduled.start.to_f64() * f64::from(ppq)).round() as u64;
        ensure!(
            occupied.insert((param, tick)),
            "Two {param} events on '{}' would collapse at MIDI tick {tick}",
            track.name
        );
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
        ensure!(
            !track.automation().any(|l| l.param == param),
            "Conflicting automation for {param}"
        );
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
            let Some(param) = oc_data::midi2dsl::midi_lane(controller) else {
                bail!("CC{controller} has no MIDI export lane")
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
        } => bail!("Raw bends need a raw wheel export path"),
        ControllerKind::PolyPressure { .. } => bail!("Polyphonic pressure has no MIDI export lane"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
@track row
  clip: a [0 - 3]"#;
        let document = oc_dsl::authored::parse(text).unwrap();
        let (score, _) = for_export(&document, 480, ExportScope::Project).unwrap();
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
        assert!(score.tracks[1].automation().any(|lane| lane.param == "mod"));

        use oc_engine::midi::{ExportOptions, export_smf};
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
        let (score, _) = for_export(&shared, 480, ExportScope::Project).unwrap();
        assert!(export_smf(&score, &ExportOptions::default()).is_err());
    }

    #[test]
    fn midi_row_selection_refuses_an_unselected_pedal_chase_without_any_notes() {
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
        let (score, _) = for_export(&document, 480, ExportScope::Project).unwrap();
        assert_eq!(score.tracks[0].phrases[0].controllers.len(), 4);
        assert!(for_export(&document, 480, ExportScope::Track(0)).is_err());
        document.tracks[1].muted = true;
        assert!(for_export(&document, 480, ExportScope::Track(0)).is_ok());
    }
}
