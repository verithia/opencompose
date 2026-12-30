//! The retained master uses the same source deadlines as its offline mix.
use super::*;
use oc_dsl::ast::{NoteEvent, PatternDef, Phrase, TimeRange, Track};
use oc_dsl::timing::ProjectClock;
use serde::Serialize;

pub(super) struct WindowDependencies {
    tracks: Vec<SourceDependency>,
}

struct SourceDependency {
    deadline: Option<u64>,
    stable_width: bool,
}

impl WindowDependencies {
    pub(super) fn from_render(project: &Project, source: &RenderCache) -> Option<Self> {
        let plan = source.audition_plan.as_ref();
        if !project.sections.is_empty()
            || plan.is_some_and(|plan| plan.tracks.len() != project.tracks.len())
            || (plan.is_none() && source.prefix_source_end.is_none())
        {
            return None;
        }
        // Source width can change the gain even on earlier samples. The
        // prepared channel proof covers plain future notes, and forced
        // balance fixes the fader law. A panned send still reads this class.
        let tracks = project
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| SourceDependency {
                // Exact prefixes admit every source through the same
                // latency-adjusted end. Listening plans can prove less.
                deadline: match plan {
                    Some(plan) => {
                        let input = &plan.tracks[index];
                        (!input.is_empty()).then_some(input.end)
                    }
                    None => source.prefix_source_end,
                },
                stable_width: source.track_channel_symmetry.get(index)
                    == Some(&oc_audio::ChannelSymmetry::DualMono)
                    // An exact prefix starts at zero. Stereo already heard
                    // cannot disappear after a later note changes, and a
                    // silent direct source contributes nothing at either
                    // gain law. A sparse plan cannot use this evidence.
                    || ((track.mix.stereo_balance
                        || (plan.is_none() && cold_track_width_is_final(source, project, index)))
                        && track.mix.sends.iter().all(|send| send.pan == 0.0)),
            })
            .collect();
        Some(Self { tracks })
    }

    pub(super) fn bytes(&self) -> usize {
        self.tracks.capacity() * size_of::<SourceDependency>()
    }

    pub(super) fn matches(&self, saved: &Project, requested: &Project, rate: u32) -> bool {
        let Project {
            name: _,
            ocp_version,
            properties,
            presets,
            tracks,
            patterns,
            buses,
            master,
            sections: _,
            markers: _,
            groups: _,
        } = requested;
        // The producer owns latency, solo closure, inserts and control
        // topology. Keep that configuration stable before using its demand.
        if !requested.sections.is_empty()
            || !oc_dsl::version::same_rules(saved.ocp_version.as_deref(), ocp_version.as_deref())
            || !same_wire(&saved.properties, properties)
            || !same_wire(&saved.presets, presets)
            || !same_wire(&saved.buses, buses)
            || !same_wire(&saved.master, master)
            || self.tracks.len() != tracks.len()
        {
            return false;
        }
        let Ok(clock) = ProjectClock::new(properties) else {
            return false;
        };
        let Some(saved_patterns) = pattern_index(&saved.patterns) else {
            return false;
        };
        let Some(requested_patterns) = pattern_index(patterns) else {
            return false;
        };
        let mut pattern_changes = HashMap::new();
        for ((source, before), after) in self.tracks.iter().zip(&saved.tracks).zip(tracks) {
            if !same_track_configuration(before, after) {
                return false;
            }
            let plain_clock = properties.mpe.is_none() && properties.swing.is_none();
            let past_deadline = |range: Option<&TimeRange>| {
                source.deadline.is_none_or(|end| {
                    source.stable_width
                        && plain_clock
                        && range.is_some_and(|range| {
                            clock
                                .quarter_notes_at(&range.start)
                                .and_then(|start| clock.sample_at_quarter(start, rate))
                                .is_ok_and(|start| start >= end)
                        })
                })
            };
            // Payload changes must preserve source configuration, even on a
            // muted lane whose port can still contribute graph alignment.
            let plain_native = |name: Option<&str>| {
                let name = name.or(before.preset.as_deref());
                name.and_then(|name| saved.presets.iter().find(|preset| preset.name == name))
                    .is_some_and(|preset| {
                        preset.source.as_deref() == Some("builtin")
                            && matches!(
                                preset.plugin.as_deref(),
                                Some(oc_synth::synth::PLUGIN_ID | "builtin.test_tone")
                            )
                            && preset.file.is_none()
                            && preset.effects.is_empty()
                            && preset.extends.is_none()
                    })
            };
            if before.phrases.len() != after.phrases.len()
                || before.inline_patterns.len() != after.inline_patterns.len()
                || !before.phrases.iter().zip(&after.phrases).all(|(a, b)| {
                    same_phrase_configuration(a, b)
                        && (std::ptr::eq(a.events.as_slice(), b.events.as_slice())
                            || same_wire(&a.events, &b.events)
                            || (plain_native(None)
                                && plain_phrase(a)
                                && plain_phrase(b)
                                && source.deadline.is_none_or(|end| {
                                    source.stable_width
                                        && plain_clock
                                        && same_notes_through(a, b, &clock, rate, end)
                                })))
                })
                || !before
                    .inline_patterns
                    .iter()
                    .zip(&after.inline_patterns)
                    .all(|(a, b)| {
                        same_wire(a, b)
                            || (plain_native(a.preset.as_deref())
                                && past_deadline(None)
                                && notes_only_pattern(a, b))
                    })
                || !before.pattern_clips().all(|clip| {
                    let change =
                        pattern_changes
                            .entry(clip.pattern.as_str())
                            .or_insert_with(|| {
                                match (
                                    saved_patterns.get(clip.pattern.as_str()),
                                    requested_patterns.get(clip.pattern.as_str()),
                                ) {
                                    (Some(a), Some(b)) if same_wire(*a, *b) => PatternChange::Same,
                                    (Some(a), Some(b)) if notes_only_pattern(a, b) => {
                                        PatternChange::Notes(a.preset.as_deref())
                                    }
                                    _ => PatternChange::Other,
                                }
                            });
                    match *change {
                        PatternChange::Same => true,
                        PatternChange::Notes(preset) => {
                            plain_native(preset)
                                && past_deadline(Some(&clip.time_range))
                                && clip.offset_quarters == 0.0
                                && clip.loop_quarters == 0.0
                        }
                        PatternChange::Other => false,
                    }
                })
            {
                return false;
            }
        }
        true
    }
}

enum PatternChange<'a> {
    Same,
    Notes(Option<&'a str>),
    Other,
}

fn pattern_index(patterns: &[PatternDef]) -> Option<HashMap<&str, &PatternDef>> {
    let index: HashMap<_, _> = patterns.iter().map(|p| (p.name.as_str(), p)).collect();
    (index.len() == patterns.len()).then_some(index)
}

fn same_wire<T: PartialEq + Serialize>(a: &T, b: &T) -> bool {
    a == b
        && serde_json::to_vec(a)
            .is_ok_and(|bytes| serde_json::to_vec(b).is_ok_and(|other| bytes == other))
}

fn same_clips(a: &Track, b: &Track) -> bool {
    a.clips == b.clips
        && a.clips.iter().zip(b.clips.iter()).all(|(a, b)| {
            use oc_dsl::ast::ClipPayload;
            match (&a.payload, &b.payload) {
                (ClipPayload::Pattern(a), ClipPayload::Pattern(b)) => same_wire(a, b),
                (ClipPayload::Audio(a), ClipPayload::Audio(b)) => same_wire(a, b),
                (ClipPayload::Automation(a), ClipPayload::Automation(b)) => same_wire(a, b),
                _ => false,
            }
        })
}

fn same_track_configuration(a: &Track, b: &Track) -> bool {
    let Track {
        name,
        instrument,
        preset,
        engine,
        mix,
        effects,
        phrases: _,
        patterns,
        inline_patterns: _,
        clips: _,
        gain_automation,
        engine_params,
        performance,
        channel,
        output_port,
        output_pair,
        input_routes,
    } = a;
    *name == b.name
        && *instrument == b.instrument
        && *preset == b.preset
        && *engine == b.engine
        && same_wire(mix, &b.mix)
        && same_wire(effects, &b.effects)
        && same_wire(patterns, &b.patterns)
        && same_wire(gain_automation, &b.gain_automation)
        && same_wire(engine_params, &b.engine_params)
        && same_wire(performance, &b.performance)
        && *channel == b.channel
        && *output_port == b.output_port
        && *output_pair == b.output_pair
        && same_wire(input_routes, &b.input_routes)
        && same_clips(a, b)
}

fn same_phrase_configuration(a: &Phrase, b: &Phrase) -> bool {
    let Phrase {
        identified_notes,
        name,
        playlist_lane,
        time_range,
        events: _,
        pedals,
        hairpins,
        controllers,
        channel,
    } = a;
    *name == b.name
        && *identified_notes == b.identified_notes
        && *playlist_lane == b.playlist_lane
        && same_wire(time_range, &b.time_range)
        && same_wire(pedals, &b.pedals)
        && same_wire(hairpins, &b.hairpins)
        && same_wire(controllers, &b.controllers)
        && *channel == b.channel
}

fn plain_phrase(phrase: &Phrase) -> bool {
    phrase.pedals.is_empty()
        && phrase.hairpins.is_empty()
        && phrase.controllers.is_empty()
        && plain_notes(&phrase.events)
}

fn same_notes_through(a: &Phrase, b: &Phrase, clock: &ProjectClock, rate: u32, end: u64) -> bool {
    let start = match a.time_range.as_ref() {
        Some(range) => match clock.quarter_notes_at(&range.start) {
            Ok(start) => start,
            Err(_) => return false,
        },
        None => 0.0,
    };
    fn prefix<'a>(
        phrase: &'a Phrase,
        clock: &ProjectClock,
        rate: u32,
        start: f64,
        end: u64,
    ) -> Option<Vec<(usize, &'a NoteEvent)>> {
        let mut notes = Vec::new();
        for (ordinal, note) in phrase.events.iter().enumerate() {
            if clock
                .sample_at_quarter(start + note.start_beat, rate)
                .ok()?
                < end
            {
                // Presets can route a note by ordinal even with project MPE off.
                notes.push((ordinal, note));
            }
        }
        Some(notes)
    }
    match (
        prefix(a, clock, rate, start, end),
        prefix(b, clock, rate, start, end),
    ) {
        (Some(a), Some(b)) => same_wire(&a, &b),
        _ => false,
    }
}

fn notes_only_pattern(a: &PatternDef, b: &PatternDef) -> bool {
    a.name == b.name
        && a.preset == b.preset
        && a.instrument == b.instrument
        && a.engine == b.engine
        && a.transpose == b.transpose
        && a.bars == b.bars
        && [a, b].into_iter().all(|pattern| {
            pattern.swing.is_none()
                && pattern.effects.is_empty()
                && pattern.hits.is_empty()
                && pattern.pedals.is_empty()
                && pattern.hairpins.is_empty()
                && pattern.controllers.is_empty()
                && plain_notes(&pattern.events)
        })
}

fn plain_notes(notes: &[NoteEvent]) -> bool {
    notes.iter().all(|note| {
        note.start_beat.is_finite()
            && note.start_beat >= 0.0
            && note.position.is_none()
            && note.channel.is_none()
            && note.articulation.is_none()
            && note.vibrato.is_none()
            && note.expression.is_none()
            && note.pitch_bend.is_none()
            && !note.grace
            && note.modifiers.is_empty()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpret::{InterpretSettings, MidiMessage, try_interpret_render_at};

    #[test]
    fn future_note_order_cannot_change_a_prefix_member_channel() {
        let project = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {mpe.enabled: true, mpe.lower_first: 3, mpe.lower_last: 4}
@track t | preset: p, instrument: synth/lead
  mix: | pan_law: balance
  @phrase notes [1:1 - 3:1]
    C4 w
    E4 w
"#,
        )
        .unwrap();
        assert!(project.properties.mpe.is_none());
        let rate = 8_000;
        let window = WindowDependencies {
            tracks: vec![SourceDependency {
                deadline: Some(4_000),
                stable_width: true,
            }],
        };
        let mut edited = project.clone();
        edited.tracks[0].phrases[0].events[1].pitch = oc_dsl::ast::Pitch::from_midi(67).unwrap();
        assert!(window.matches(&project, &edited, rate));

        edited.tracks[0].phrases[0].events.swap(0, 1);
        let first_channel = |project: &Project| {
            try_interpret_render_at(
                project,
                &InterpretSettings {
                    sample_rate: rate,
                    ..Default::default()
                },
                None,
            )
            .unwrap()
            .into_iter()
            .find_map(|event| match event.event {
                MidiMessage::NoteOn { channel, .. } if event.time_samples == 0 => Some(channel),
                _ => None,
            })
            .unwrap()
        };
        assert_ne!(first_channel(&project), first_channel(&edited));
        assert!(!window.matches(&project, &edited, rate));
    }
}
