//! Track-scoped score validation across successive lowerings of one
//! document. A track's checks read the track itself, the project apart from
//! its tracks, and an outline of every track: its header, mix, inserts and
//! phrase headers, and the names other tracks resolve in its clip pool and
//! inline patterns, but no phrase or clip content. A track whose own value,
//! the rest of the project and every outline are unchanged keeps its result
//! from a successful validation. Everything outside the per-track checks
//! runs in full.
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
    reusable: bool,
    next: Vec<Option<Arc<Track>>>,
}

impl Units<'_> {
    pub(super) fn reuse(&mut self, index: usize) -> bool {
        let Some(unit) = self
            .previous
            .filter(|_| self.reusable)
            .and_then(|previous| previous.units.get(index))
            .filter(|unit| unit.as_ref() == &self.project.tracks[index])
        else {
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
        let previous = self.0.as_deref();
        let same_context = previous.is_some_and(|p| same_context(&p.context, project));
        let reusable = same_context
            && previous.is_some_and(|p| {
                p.units.len() == project.tracks.len()
                    && p.units
                        .iter()
                        .zip(&project.tracks)
                        .all(|(unit, track)| same_outline(unit, track))
            });
        let mut units = Units {
            project,
            previous,
            reusable,
            next: vec![None; project.tracks.len()],
        };
        let errors = validate_inner(
            project,
            &mut Emissions::default(),
            &mut Vec::new(),
            Some(&mut units),
        );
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

/// Every field except the tracks.
fn same_context(a: &Project, b: &Project) -> bool {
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
    } = a;
    *name == b.name
        && *ocp_version == b.ocp_version
        && *properties == b.properties
        && *presets == b.presets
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
