//! Track-scoped score validation across successive lowerings of one
//! document. A track's checks read the track itself, the project apart from
//! its tracks, and an outline of every track: its header, mix, inserts and
//! phrase headers, and the names other tracks resolve in its clip pool and
//! inline patterns, but no phrase or clip content. A track whose own value,
//! the rest of the project and every outline are unchanged keeps its result
//! from a successful validation. Tracks without cross-track reads can
//! keep their result even after a mute removes another performance.
//! Everything outside the per-track checks runs in full.
use super::*;
use std::sync::Arc;

/// The per-track results of the previous validation in this lineage.
#[derive(Clone, Debug, Default)]
pub struct ScoreValidation(Option<Arc<Snapshot>>);

#[derive(Debug)]
struct Snapshot {
    /// The project without its tracks.
    context: Arc<Project>,
    units: Vec<Arc<Track>>,
}

pub(super) struct Units<'a> {
    project: &'a Project,
    previous: Option<&'a Snapshot>,
    same_presets: bool,
    same_outlines: bool,
    retained_presets: Option<HashSet<&'a str>>,
    by_name: Option<HashMap<&'a str, &'a Arc<Track>>>,
    next: Vec<Option<Arc<Track>>>,
}

impl Units<'_> {
    pub(super) fn retains_preset_inheritance(&self) -> bool {
        self.same_presets
    }

    pub(super) fn reuse(&mut self, index: usize) -> bool {
        let Some(previous) = self.previous else {
            return false;
        };
        let track = &self.project.tracks[index];
        let prior = if self.same_outlines {
            previous.units.get(index)
        } else if independent(track)
            && self.retained_presets.as_ref().is_none_or(|presets| {
                track.patterns.is_empty()
                    && track.inline_patterns.is_empty()
                    && track.pattern_clip_count() == 0
                    && track
                        .preset
                        .as_deref()
                        .is_none_or(|name| presets.contains(name))
            })
        {
            // A removed performance shifts all following slots. The previous
            // snapshot succeeded, so its track names are unique.
            self.by_name
                .get_or_insert_with(|| {
                    previous
                        .units
                        .iter()
                        .map(|unit| (unit.name.as_str(), unit))
                        .collect()
                })
                .get(track.name.as_str())
                .copied()
        } else {
            None
        };
        let Some(unit) = prior.filter(|unit| unit.as_ref() == track) else {
            return false;
        };
        self.next[index] = Some(Arc::clone(unit));
        true
    }

    pub(super) fn validated(&mut self, index: usize, clean: bool) {
        if clean {
            self.next[index] = Some(Arc::new(self.project.tracks[index].clone()));
        }
    }
}

impl ScoreValidation {
    /// Validate like [`super::validate`], checking only the tracks that may
    /// have changed, and keep successful results for the next lowering.
    pub fn validate(&self, project: &Project) -> (Result<(), Vec<ValidationError>>, Self) {
        let previous = self
            .0
            .as_deref()
            .filter(|p| same_environment(&p.context, project));
        let same_context = previous.is_some_and(|p| p.context.presets == project.presets);
        // The score adapter emits a preset per performance. Removing one
        // must not evict the checks for every unrelated instrument.
        let retained_presets = previous
            .filter(|p| !same_context && p.units.len() != project.tracks.len())
            .map(|p| unchanged_presets(&p.context, project));
        let same_outlines = same_context
            && previous.is_some_and(|p| {
                p.units.len() == project.tracks.len()
                    && p.units
                        .iter()
                        .zip(&project.tracks)
                        .all(|(unit, track)| same_outline(unit, track))
            });
        let mut units = Units {
            project,
            previous: previous.filter(|_| same_context || retained_presets.is_some()),
            same_presets: same_context,
            retained_presets,
            same_outlines,
            by_name: None,
            next: vec![None; project.tracks.len()],
        };
        let errors = validate_inner(project, &mut Emissions::default(), None, Some(&mut units));
        // Hairpin checks can suppress a diagnostic already emitted by another
        // track, so an unsuccessful pass cannot establish which tracks are clean.
        if !errors.is_empty() {
            return (Err(errors), Self::default());
        }
        let context = match previous {
            Some(previous) if same_context => Arc::clone(&previous.context),
            _ => Arc::new(project_without_tracks(project)),
        };
        let units = units.next.into_iter().flatten().collect::<Vec<_>>();
        let next =
            (units.len() == project.tracks.len()).then(|| Arc::new(Snapshot { context, units }));
        (Ok(()), Self(next))
    }
}

fn project_without_tracks(project: &Project) -> Project {
    let Project {
        name,
        ocp_version,
        properties,
        presets,
        tracks: _,
        patterns,
        buses,
        master,
        sections,
        markers,
        groups,
    } = project;
    Project {
        name: name.clone(),
        ocp_version: ocp_version.clone(),
        properties: properties.clone(),
        presets: presets.clone(),
        tracks: Vec::new(),
        patterns: patterns.clone(),
        buses: buses.clone(),
        master: master.clone(),
        sections: sections.clone(),
        markers: markers.clone(),
        groups: groups.clone(),
    }
}

/// Only flat, unambiguous definitions can be checked in isolation.
fn unchanged_presets<'a>(before: &Project, after: &'a Project) -> HashSet<&'a str> {
    let old: HashMap<_, _> = before
        .presets
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    let mut seen = HashSet::new();
    let mut retained = HashSet::new();
    for preset in &after.presets {
        let name = preset.name.as_str();
        if !seen.insert(name) {
            retained.remove(name);
        } else if preset.extends.is_none() && old.get(name) == Some(&preset) {
            retained.insert(name);
        }
    }
    retained
}

/// Every shared field except the presets, checked separately.
fn same_environment(a: &Project, b: &Project) -> bool {
    let Project {
        name,
        ocp_version,
        properties,
        presets: _,
        tracks: _,
        patterns,
        buses,
        master,
        sections,
        markers,
        groups,
    } = a;
    *name == b.name
        && *ocp_version == b.ocp_version
        && *properties == b.properties
        && *patterns == b.patterns
        // Track checks resolve buses by name and sidechains through inserts;
        // a node's level, routes and automation are checked outside them.
        && buses
            .iter()
            .map(|bus| (&bus.name, &bus.effects))
            .eq(b.buses.iter().map(|bus| (&bus.name, &bus.effects)))
        && master.as_ref().map(|m| &m.effects) == b.master.as_ref().map(|m| &m.effects)
        && master.is_some() == b.master.is_some()
        && *sections == b.sections
        && *markers == b.markers
        && *groups == b.groups
}

/// Keep this in sync with validate_track. MIDI-only sources consult
/// other tracks' audio clips, inserts can use a named sidechain key, and
/// a detector send can resolve an insert outside this track. Ordinary bus
/// sends and presets depend only on the already checked shared context.
fn independent(track: &Track) -> bool {
    !track.instrument.is_midi_only()
        && track.effects.is_empty()
        && track.mix.sends.iter().all(|send| {
            matches!(
                send.destination,
                None | Some(RouteDestination::Master | RouteDestination::Bus(_))
            )
        })
}

/// Everything another track's checks can read: all but phrase content.
fn same_outline(a: &Track, b: &Track) -> bool {
    let Track {
        name,
        instrument,
        preset,
        engine,
        mix,
        effects,
        phrases,
        patterns,
        inline_patterns,
        clips,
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
        && *mix == b.mix
        && *effects == b.effects
        && phrases.len() == b.phrases.len()
        && phrases.iter().zip(&b.phrases).all(|(a, b)| {
            let Phrase {
                identified_notes: _,
                name,
                playlist_lane,
                time_range: _,
                events: _,
                pedals: _,
                hairpins: _,
                controllers: _,
                channel,
            } = a;
            *name == b.name && *playlist_lane == b.playlist_lane && *channel == b.channel
        })
        && *patterns == b.patterns
        // Clip and pattern lookups by name, and MIDI-only ownership checks.
        && inline_patterns
            .iter()
            .map(|p| (&p.name, p.preset.is_some()))
            .eq(b.inline_patterns.iter().map(|p| (&p.name, p.preset.is_some())))
        && clips
            .audio_clips()
            .map(|c| (&c.name, &c.track))
            .eq(b.clips.audio_clips().map(|c| (&c.name, &c.track)))
        && clips
            .pattern_clips()
            .map(|c| (&c.id, &c.pattern))
            .eq(b.clips.pattern_clips().map(|c| (&c.id, &c.pattern)))
        && *gain_automation == b.gain_automation
        && *engine_params == b.engine_params
        && *performance == b.performance
        && *channel == b.channel
        && *output_port == b.output_port
        && *output_pair == b.output_pair
        && *input_routes == b.input_routes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{self, Stage};

    #[test]
    fn preset_inheritance_reuses_a_successful_catalogue_and_keeps_error_order() {
        let mut project = crate::parse(concat!(
            "@project\n@preset base\n@preset child\n@preset other\n",
            "@track t | instrument: synth/lead_square\n  @phrase a [1:1 - 2:1]\n    C4 q\n",
        ))
        .unwrap();
        let work = probe::scope();
        let (flat, cached) = ScoreValidation::default().validate(&project);
        flat.unwrap();
        assert_eq!(work.work(Stage::PresetResolution), 0);

        project.presets[1].extends = Some("base".into());
        let (inherited, cached) = cached.validate(&project);
        inherited.unwrap();
        let one = usize::from(probe::ENABLED);
        assert_eq!(work.work(Stage::PresetResolution), one);

        project.tracks[0].phrases[0].events[0].velocity = Some(64);
        let (edited, cached) = cached.validate(&project);
        edited.unwrap();
        assert_eq!(work.work(Stage::PresetResolution), one);

        project.presets[1].extends = Some("missing".into());
        project.presets[2].extends = Some("absent".into());
        let (refused, _) = cached.validate(&project);
        let errors = refused.unwrap_err();
        assert_eq!(work.work(Stage::PresetResolution), 2 * one);
        let diagnostics = validate_diagnostics(&project);
        for (error, diagnostic) in errors.iter().zip(&diagnostics) {
            assert_eq!(error.to_string(), diagnostic.error.to_string());
        }
        assert_eq!(errors.len(), diagnostics.len());
        assert!(matches!(
            diagnostics.as_slice(),
            [
                ValidationDiagnostic {
                    error: ValidationError::InvalidValue { field, .. },
                    subject: DiagnosticSubject::Located(SourceSubject {
                        owner: SourceOwner::Preset(1),
                        part: SourcePart::Reference {
                            kind: ReferenceKind::ParentPreset,
                            occurrence: 0,
                        },
                    }),
                },
                ValidationDiagnostic { error: ValidationError::UnknownPreset { preset: missing, .. }, .. },
                ValidationDiagnostic { error: ValidationError::UnknownPreset { preset: absent, .. }, .. },
            ] if field == "preset.extends" && missing == "missing" && absent == "absent"
        ));
    }
}
