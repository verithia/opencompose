//! Facts shared by all replacement comparisons for one selected instrument.

use super::*;
use oc_dsl::{
    address::{Address, RouteDestination, SidechainOwner},
    authored::{AuthoredRoutes, Bus, ControlLink, OutputMix, Shared},
};
use std::{borrow::Cow, cell::OnceCell, collections::HashMap};

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Work {
    pub(super) definitions: usize,
    pub(super) instruments: usize,
    pub(super) control_targets: usize,
    pub(super) routes: usize,
    pub(super) events: usize,
    pub(super) source_pads: usize,
    pub(super) target_pads: usize,
    pub(super) pad_comparisons: usize,
    pub(super) comparisons: usize,
}

#[cfg(test)]
thread_local! {
    pub(super) static WORK: std::cell::Cell<Work> = std::cell::Cell::new(Work::default());
}

macro_rules! work {
    ($field:ident) => {
        #[cfg(test)]
        WORK.with(|work| {
            let mut counts = work.get();
            counts.$field += 1;
            work.set(counts);
        })
    };
}

/// The declarations consulted by replacement inspection.
pub(crate) struct ProjectView<'a> {
    pub(super) presets: Cow<'a, [Shared<PresetDefinition>]>,
    clips: Cow<'a, [Shared<ClipDefinition>]>,
    buses: Cow<'a, [Shared<Bus>]>,
    links: Cow<'a, [ControlLink]>,
}

impl<'a> From<&'a Project> for ProjectView<'a> {
    fn from(project: &'a Project) -> Self {
        Self {
            presets: Cow::Borrowed(&project.presets),
            clips: Cow::Borrowed(&project.clips),
            buses: Cow::Borrowed(&project.buses),
            links: Cow::Borrowed(&project.controls.links),
        }
    }
}

impl<'a> ProjectView<'a> {
    pub(crate) fn for_candidate(project: &'a Project) -> Self {
        Self {
            presets: Cow::Borrowed(&[]),
            ..Self::from(project)
        }
    }

    pub(crate) fn into_owned(self) -> ProjectView<'static> {
        ProjectView {
            presets: Cow::Owned(self.presets.into_owned()),
            clips: Cow::Owned(self.clips.into_owned()),
            buses: Cow::Owned(self.buses.into_owned()),
            links: Cow::Owned(self.links.into_owned()),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Candidate<'a> {
    pub(super) id: Option<PresetId>,
    pub(super) name: Option<&'a str>,
    pub(super) source: &'a PresetSource,
    pub(super) effects: &'a [OutputEffects],
}

impl<'a> From<&'a PresetDefinition> for Candidate<'a> {
    fn from(preset: &'a PresetDefinition) -> Self {
        Self {
            id: Some(preset.id),
            name: Some(&preset.name),
            source: &preset.source,
            effects: &preset.effects,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Candidates<'a> {
    Catalog,
    Single(Option<&'a str>),
}

#[derive(Default)]
pub(super) struct BindingPolicy {
    pub(super) preserve_local: bool,
    pub(super) allow_inherited_automation_loss: bool,
}

pub(super) struct Analysis<'a> {
    current_name: &'a str,
    current_id: PresetId,
    project: ProjectFacts<'a>,
    performance: Performance<'a>,
    has_aux_outputs: bool,
    has_aux_effects: bool,
}

impl<'a> Analysis<'a> {
    pub(super) fn new(
        project: &'a ProjectView<'_>,
        clip: &'a ClipDefinition,
        part: &'a InstrumentDefinition,
        old: &'a PresetDefinition,
        candidates: Candidates<'a>,
    ) -> Option<Self> {
        let ClipContent::Instrument(score) = &clip.content else {
            return None;
        };
        Some(Self {
            current_name: &part.preset,
            current_id: old.id,
            project: ProjectFacts::collect(project, &clip.name, part, candidates),
            performance: Performance::collect(part, &old.source),
            has_aux_outputs: score
                .outputs
                .iter()
                .any(|o| o.instrument == part.id && !o.selector.is_main_port()),
            has_aux_effects: aux_effects(&old.effects),
        })
    }

    pub(super) fn use_count(&self, name: &str) -> usize {
        self.project.presets.get(name).map_or(0, |p| p.uses)
    }

    pub(super) fn compare(&self, candidate: Candidate<'_>) -> ReplacementImpact {
        self.compare_bindings(candidate, BindingPolicy::default())
    }

    pub(super) fn compare_bindings(
        &self,
        candidate: Candidate<'_>,
        policy: BindingPolicy,
    ) -> ReplacementImpact {
        work!(comparisons);
        let mut impact = ReplacementImpact {
            status: ReplacementStatus::Compatible,
            reason: None,
            affected_notes: self.performance.notes,
            used_pads: self.performance.used_pads.clone(),
            mismatched_pads: Vec::new(),
            target_pads: Vec::new(),
            family_change: self.performance.kit.is_some()
                != matches!(candidate.source, PresetSource::Kit { .. }),
            has_aux_outputs: self.has_aux_outputs,
            has_aux_effects: self.has_aux_effects || aux_effects(candidate.effects),
            has_automation: self.project.local.automation || self.project.inherited.automation,
            has_control_links: self.project.local.control_links
                || self.project.inherited.control_links,
            has_incoming_sidechains: self.project.incoming_sidechains,
        };
        let candidate_controls = candidate
            .name
            .and_then(|name| self.project.presets.get(name));
        if let Some(preset) = candidate_controls {
            impact.has_automation |= preset.controls.automation;
            impact.has_control_links |= preset.controls.control_links;
        }

        let blocked_automation = (!policy.preserve_local && self.project.local.automation)
            || (!policy.allow_inherited_automation_loss && self.project.inherited.automation)
            || candidate_controls.is_some_and(|preset| preset.controls.automation);
        let blocked_links = (!policy.preserve_local && self.project.local.control_links)
            || self.project.inherited.control_links
            || candidate_controls.is_some_and(|preset| preset.controls.control_links);
        let blocked_sidechains = !policy.preserve_local && impact.has_incoming_sidechains;

        if candidate.id == Some(self.current_id) || candidate.name == Some(self.current_name) {
            impact.status = ReplacementStatus::Current;
            impact.reason = Some("Currently assigned preset.".into());
            impact.family_change = false;
        } else if blocked_automation || blocked_links || blocked_sidechains {
            let mut parts = Vec::new();
            if blocked_automation {
                parts.push("automation");
            }
            if blocked_links {
                parts.push("control links");
            }
            if blocked_sidechains {
                parts.push("incoming sidechains");
            }
            impact.status = ReplacementStatus::Bound;
            impact.reason = Some(format!(
                "Has {} bound to this instrument or preset.",
                parts.join(", ")
            ));
        } else if impact.has_aux_outputs || impact.has_aux_effects {
            impact.status = ReplacementStatus::Incompatible;
            impact.reason = Some(
                "Uses auxiliary output ports or per-port effects that cannot be remapped automatically."
                    .into(),
            );
        } else if impact.family_change && impact.affected_notes > 0 {
            let affected_notes = impact.affected_notes;
            impact.status = ReplacementStatus::Incompatible;
            impact.reason = Some(format!(
                "Switches between melodic instrument and drum kit ({affected_notes} note(s) would not transfer)."
            ));
        }

        if let PresetSource::Kit { pads, .. } = candidate.source {
            let mut names = Vec::with_capacity(pads.len());
            let mut notes = HashMap::new();
            let source = self
                .performance
                .kit
                .as_ref()
                .filter(|_| impact.status == ReplacementStatus::Compatible);
            for pad in pads {
                work!(target_pads);
                names.push(pad.name.clone());
                if source.is_some() {
                    notes.insert(pad.name.as_str(), pad.note.checked_to_midi());
                }
            }
            impact.target_pads = names;
            if let Some(source) = source {
                compare_pads(&mut impact, source.rows(&self.performance.hits), &notes);
            }
        }
        impact
    }
}

fn aux_effects(effects: &[OutputEffects]) -> bool {
    effects.iter().any(|group| !group.selector.is_main_port())
}

#[derive(Default)]
struct ControlFacts {
    automation: bool,
    control_links: bool,
}

#[derive(Default)]
struct PresetFacts {
    uses: usize,
    controls: ControlFacts,
}

#[derive(Default)]
struct ProjectFacts<'a> {
    local: ControlFacts,
    inherited: ControlFacts,
    incoming_sidechains: bool,
    presets: HashMap<&'a str, PresetFacts>,
}

impl<'a> ProjectFacts<'a> {
    fn collect(
        project: &'a ProjectView<'_>,
        clip: &str,
        part: &InstrumentDefinition,
        candidates: Candidates<'a>,
    ) -> Self {
        let mut facts = Self::default();
        let catalog = matches!(candidates, Candidates::Catalog);
        let matches_incoming = |mix: &OutputMix| {
            matches!(&mix.routes, AuthoredRoutes::Explicit(routes) if routes.iter().any(|send| {
                work!(routes);
                matches!(&send.destination, RouteDestination::Sidechain {
                    owner: SidechainOwner::Clip { clip: c, instrument, .. }, ..
                } if c == clip && instrument == &part.name)
            }))
        };

        for target in project.links.iter().flat_map(|link| &link.targets) {
            work!(control_targets);
            if let Some(flags) = facts.control_target(&target.target, clip, part, candidates) {
                flags.control_links = true;
            }
        }
        facts.incoming_sidechains = project.buses.iter().any(|bus| matches_incoming(&bus.mix));
        for definition in project.clips.iter() {
            if !catalog
                && facts.local.automation
                && facts.inherited.automation
                && facts.incoming_sidechains
            {
                break;
            }
            work!(definitions);
            match &definition.content {
                ClipContent::Automation(lane) => {
                    if let Some(flags) = facts.control_target(&lane.target, clip, part, candidates)
                    {
                        flags.automation = true;
                    }
                }
                ClipContent::Sample(sample) => {
                    facts.incoming_sidechains =
                        facts.incoming_sidechains || matches_incoming(&sample.mix);
                }
                ClipContent::Instrument(score) => {
                    for instrument in &score.instruments {
                        if facts.incoming_sidechains && !catalog {
                            break;
                        }
                        work!(instruments);
                        if catalog {
                            facts.presets.entry(&instrument.preset).or_default().uses += 1;
                        }
                        facts.incoming_sidechains = facts.incoming_sidechains
                            || instrument.main_mix.as_ref().is_some_and(matches_incoming);
                    }
                    facts.incoming_sidechains = facts.incoming_sidechains
                        || score.outputs.iter().any(|out| matches_incoming(&out.mix));
                }
            }
        }
        facts
    }

    fn control_target(
        &mut self,
        target: &'a Address,
        clip: &str,
        part: &InstrumentDefinition,
        candidates: Candidates<'_>,
    ) -> Option<&mut ControlFacts> {
        if let Some(name) = target.preset_name() {
            return if name == part.preset
                || matches!(candidates, Candidates::Single(Some(candidate)) if name == candidate)
            {
                Some(&mut self.inherited)
            } else if matches!(candidates, Candidates::Catalog) {
                Some(&mut self.presets.entry(name).or_default().controls)
            } else {
                None
            };
        }
        matches!(
            target,
            Address::ClipParameter { clip: c, instrument, .. }
            | Address::ClipOutputEffect { clip: c, instrument, .. }
            if c == clip && instrument == &part.name
        )
        .then_some(&mut self.local)
    }
}

struct ComparedPad<'a> {
    name: &'a str,
    midi: Option<u8>,
    hits: usize,
}

struct SourceKit<'a> {
    pads: &'a [Pad],
    compared: OnceCell<Vec<ComparedPad<'a>>>,
}

impl<'a> SourceKit<'a> {
    fn rows(&self, hits: &BTreeMap<&'a str, usize>) -> &[ComparedPad<'a>] {
        self.compared.get_or_init(|| {
            // Empty performances still expose layout differences in source declaration order.
            if hits.is_empty() {
                return self
                    .pads
                    .iter()
                    .map(|pad| {
                        work!(source_pads);
                        ComparedPad {
                            name: &pad.name,
                            midi: pad.note.checked_to_midi(),
                            hits: 0,
                        }
                    })
                    .collect();
            }
            let mut notes = HashMap::new();
            for pad in self.pads {
                work!(source_pads);
                if hits.contains_key(pad.name.as_str()) {
                    notes.insert(pad.name.as_str(), pad.note.checked_to_midi());
                }
            }
            hits.iter()
                .map(|(&name, &hits)| ComparedPad {
                    name,
                    midi: notes.get(name).copied().flatten(),
                    hits,
                })
                .collect()
        })
    }
}

struct Performance<'a> {
    notes: usize,
    hits: BTreeMap<&'a str, usize>,
    used_pads: Shared<Vec<String>>,
    kit: Option<SourceKit<'a>>,
}

impl<'a> Performance<'a> {
    fn collect(part: &'a InstrumentDefinition, old: &'a PresetSource) -> Self {
        let mut notes = 0;
        let mut hits = BTreeMap::<&str, usize>::new();
        for event in &part.events {
            work!(events);
            match &event.kind {
                EventKind::Notes { pitches, .. } => notes += pitches.len(),
                EventKind::Hits { pads, .. } => {
                    notes += pads.len();
                    for pad in pads {
                        *hits.entry(pad).or_default() += 1;
                    }
                }
                EventKind::Rest { .. } | EventKind::Controller(_) => {}
            }
        }
        let used_pads = Shared::new(hits.keys().map(|&name| name.to_owned()).collect());
        let kit = match old {
            PresetSource::Device { .. } => None,
            PresetSource::Kit { pads, .. } => Some(SourceKit {
                pads,
                compared: OnceCell::new(),
            }),
        };
        Self {
            notes,
            hits,
            used_pads,
            kit,
        }
    }
}

fn compare_pads(
    impact: &mut ReplacementImpact,
    source: &[ComparedPad<'_>],
    target: &HashMap<&str, Option<u8>>,
) {
    for &ComparedPad { name, midi, hits } in source {
        work!(pad_comparisons);
        let reason = match target.get(name) {
            None => PadMismatchKind::Missing,
            // A hit with no known source MIDI note can still transfer by name.
            Some(&to_note) if (hits == 0 || midi.is_some()) && to_note != midi => {
                PadMismatchKind::NoteChanged { to_note }
            }
            Some(_) => continue,
        };
        impact.mismatched_pads.push(PadImpact {
            pad: name.to_owned(),
            note: midi,
            reason,
            note_count: hits,
        });
    }
    if !impact.mismatched_pads.is_empty() {
        impact.status = if target.is_empty() {
            ReplacementStatus::Incompatible
        } else {
            ReplacementStatus::NeedsMapping
        };
        let missing_names: Vec<&str> = impact
            .mismatched_pads
            .iter()
            .take(4)
            .map(|m| m.pad.as_str())
            .collect();
        let suffix = if impact.mismatched_pads.len() > 4 {
            format!(" (+{} more)", impact.mismatched_pads.len() - 4)
        } else {
            String::new()
        };
        impact.reason = Some(format!(
            "Kit pads differ: {}{suffix}. Map pads before replacing.",
            missing_names.join(", ")
        ));
    }
}
