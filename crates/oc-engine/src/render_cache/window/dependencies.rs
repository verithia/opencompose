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
        let plan = source.audition_plan.as_ref()?;
        if !project.sections.is_empty() || plan.tracks.len() != project.tracks.len() {
            return None;
        }
        // Source width can change the gain even on earlier samples. The
        // prepared channel proof covers plain future notes, and forced
        // balance fixes the fader law. A panned send still reads this class.
        let tracks = plan
            .tracks
            .iter()
            .zip(&project.tracks)
            .enumerate()
            .map(|(index, (input, track))| SourceDependency {
                deadline: (!input.is_empty()).then_some(input.end),
                stable_width: source.track_channel_symmetry.get(index)
                    == Some(&oc_audio::ChannelSymmetry::DualMono)
                    || (track.mix.stereo_balance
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
                    same_wire(a, b)
                        || (plain_native(None)
                            && notes_only_phrase(a, b)
                            && source.deadline.is_none_or(|end| {
                                source.stable_width
                                    && plain_clock
                                    && same_notes_through(a, b, &clock, rate, end)
                            }))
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

fn notes_only_phrase(a: &Phrase, b: &Phrase) -> bool {
    a.name == b.name
        && a.channel == b.channel
        && same_wire(&a.time_range, &b.time_range)
        && [a, b].into_iter().all(|phrase| {
            phrase.pedals.is_empty()
                && phrase.hairpins.is_empty()
                && phrase.controllers.is_empty()
                && plain_notes(&phrase.events)
        })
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
    ) -> Option<Vec<&'a NoteEvent>> {
        let mut notes = Vec::new();
        for note in &phrase.events {
            if clock
                .sample_at_quarter(start + note.start_beat, rate)
                .ok()?
                < end
            {
                notes.push(note);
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
