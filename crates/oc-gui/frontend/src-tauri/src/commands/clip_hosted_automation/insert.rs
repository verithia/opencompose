//! Bind the shared host picker to labelled authored output and channel inserts.
use super::{
    Address, AppState, AppStateInner, Candidate, Capture, Control, ControlTarget, Issue,
    LaneTarget, Project, TimeRange, instrument, label, publication, run_blocking, stage_automation,
    unavailable, unique_name,
};
use crate::commands::{clip_scoped::Base, plugin_host::NativeControl};
use oc_dsl::{
    address::{EffectSelector, OutputSelector},
    ast::{self, EffectType},
    authored::{
        BusId, Effect, EffectId, PresetId, lowering::insert_for_inspection, parse_document,
    },
};

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum InsertTarget {
    Clip {
        target: ControlTarget,
        preset_id: PresetId,
        effect_id: EffectId,
    },
    Bus {
        base: Base,
        bus_id: BusId,
        effect_id: EffectId,
    },
    Master {
        base: Base,
        effect_id: EffectId,
    },
}

impl InsertTarget {
    pub(crate) fn base(self) -> Base {
        match self {
            Self::Clip { target, .. } => target.base,
            Self::Bus { base, .. } | Self::Master { base, .. } => base,
        }
    }
}

#[derive(Clone, Copy)]
enum Chain {
    Preset { preset: usize, group: usize },
    Bus(usize),
    Master,
}

impl Chain {
    fn effects(self, project: &Project) -> Option<&[Effect]> {
        match self {
            Self::Preset { preset, group } => {
                Some(&project.presets.get(preset)?.effects.get(group)?.chain)
            }
            Self::Bus(index) => Some(&project.buses.get(index)?.effects),
            Self::Master => Some(&project.master.as_ref()?.effects),
        }
    }

    fn effects_mut(self, project: &mut Project) -> Option<&mut [Effect]> {
        match self {
            Self::Preset { preset, group } => Some(
                &mut project
                    .presets
                    .get_mut(preset)?
                    .make_mut()
                    .effects
                    .get_mut(group)?
                    .chain,
            ),
            Self::Bus(index) => Some(&mut project.buses.get_mut(index)?.make_mut().effects),
            Self::Master => Some(&mut project.master.as_mut()?.effects),
        }
    }
}

enum Owner<'a> {
    Clip { clip: &'a str, part: &'a str },
    Bus(&'a str),
    Master,
}

struct Selection<'a> {
    owner: Owner<'a>,
    chain: Chain,
    index: usize,
    effect: &'a Effect,
    slot_binding: super::listed::InsertBinding<'a>,
}

fn selection(project: &Project, request: InsertTarget) -> Result<Selection<'_>, Issue> {
    let (owner, chain, id) = match request {
        InsertTarget::Clip {
            target,
            preset_id,
            effect_id,
        } => {
            let (clip, instrument, preset) = instrument(project, target)?;
            if preset.id != preset_id
                || (instrument.main_mix.is_none()
                    && matches!(&clip.content, oc_dsl::authored::ClipContent::Instrument(score)
                        if score.outputs.iter().any(|output| output.instrument == instrument.id)))
            {
                return Err(unavailable());
            }
            let mut groups = preset
                .effects
                .iter()
                .enumerate()
                .filter(|(_, group)| group.selector.is_main_port());
            let (group, _) = groups.next().ok_or_else(unavailable)?;
            if groups.next().is_some() {
                return Err(unavailable());
            }
            let preset = project
                .presets
                .iter()
                .position(|preset| preset.id == preset_id)
                .ok_or_else(unavailable)?;
            (
                Owner::Clip {
                    clip: &clip.name,
                    part: &instrument.name,
                },
                Chain::Preset { preset, group },
                effect_id,
            )
        }
        InsertTarget::Bus {
            bus_id, effect_id, ..
        } => {
            let (index, bus) = project
                .buses
                .iter()
                .enumerate()
                .find(|(_, bus)| bus.id == bus_id)
                .ok_or_else(unavailable)?;
            (Owner::Bus(&bus.name), Chain::Bus(index), effect_id)
        }
        InsertTarget::Master { effect_id, .. } => (Owner::Master, Chain::Master, effect_id),
    };
    let (index, effect) = chain
        .effects(project)
        .and_then(|chain| chain.iter().enumerate().find(|(_, effect)| effect.id == id))
        .ok_or_else(unavailable)?;
    let EffectType::Plugin(plugin) = &effect.device else {
        return Err(unavailable());
    };
    let slot_binding = super::listed::InsertBinding::parse(plugin).ok_or_else(unavailable)?;
    Ok(Selection {
        owner,
        chain,
        index,
        effect,
        slot_binding,
    })
}

pub(crate) fn authored_insert(
    inner: &AppStateInner,
    target: InsertTarget,
) -> Result<ast::Effect, Issue> {
    target.base().check(inner)?;
    let doc = inner.authored.as_ref().ok_or_else(unavailable)?;
    insert_for_inspection(selection(&doc.project, target)?.effect)
        .map_err(|error| publication(error.to_string()))
}

pub(crate) async fn publish_insert(
    state: &AppState,
    request: InsertTarget,
    session: u64,
    range: TimeRange,
    parameter: u32,
    capture: NativeControl,
) -> Result<crate::commands::clip_reply::EditReply, Issue> {
    let (project, source) = {
        let inner = state.lock_inner();
        request.base().check(&inner)?;
        if inner.insert_editor_serial != Some(session) {
            return Err(unavailable());
        }
        (
            inner
                .authored
                .as_ref()
                .ok_or_else(unavailable)?
                .project
                .clone(),
            inner.dsl_source.clone(),
        )
    };
    let next = run_blocking(move || {
        Ok(stage_insert(
            project, &source, request, range, parameter, capture,
        ))
    })
    .await
    .map_err(publication)??;
    let mut inner = state.lock_inner();
    if inner.insert_editor_serial != Some(session) {
        return Err(unavailable());
    }
    request.base().publish(
        &mut inner,
        Some(next),
        "create hosted insert automation clip",
    )
}

fn stage_insert(
    mut project: Project,
    source: &str,
    request: InsertTarget,
    range: TimeRange,
    parameter: u32,
    control: NativeControl,
) -> Result<Candidate, Issue> {
    let chosen = selection(&project, request)?;
    let (parameter_identity, receiver) = chosen.slot_binding.parameter(parameter, &control)?;
    let name = label(parameter, &control.label);
    let chain = chosen.chain;
    let index = chosen.index;
    let effect_label = chosen.effect.label.clone().unwrap_or_else(|| {
        unique_name(
            &format!("hosted_fx_{}", chosen.effect.id.0),
            chain
                .effects(&project)
                .into_iter()
                .flatten()
                .filter_map(|effect| effect.label.as_deref()),
        )
    });
    let effect = EffectSelector::Label(effect_label.clone());
    let (channel, address) = match chosen.owner {
        Owner::Clip { clip, part } => (
            part,
            Address::ClipOutputEffect {
                clip: clip.to_owned(),
                instrument: part.to_owned(),
                output: OutputSelector::Main,
                effect,
                parameter: parameter_identity,
            },
        ),
        Owner::Bus(bus) => (
            bus,
            Address::BusEffect {
                bus: bus.to_owned(),
                effect,
                parameter: parameter_identity,
            },
        ),
        Owner::Master => (
            "Master",
            Address::MasterEffect {
                effect,
                parameter: parameter_identity,
            },
        ),
    };
    let binding = LaneTarget {
        name: format!("{channel} · {effect_label}"),
        address,
        receiver,
    };
    let mut patched = source.to_owned();
    if chosen.effect.label.is_none() {
        let document = parse_document(source)?;
        let original = chain
            .effects(&document.project)
            .and_then(|effects| effects.get(index))
            .ok_or_else(unavailable)?;
        let span = document
            .lines
            .get(original.id.0 as usize - 1)
            .ok_or_else(unavailable)?;
        let start = span.start();
        if !source[start..].starts_with("- ") {
            return Err(unavailable());
        }
        patched.insert_str(start + 2, &format!("{effect_label} | "));
        let effect = chain
            .effects_mut(&mut project)
            .and_then(|effects| effects.get_mut(index))
            .ok_or_else(unavailable)?;
        effect.label = Some(effect_label);
    }
    stage_automation(
        project,
        &patched,
        binding,
        range,
        Capture {
            control: Control {
                id: parameter,
                label: name,
            },
            value: control.value,
            stepped: control.stepped,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::position::Position;

    const SONG: &str = r#"// This source remains in place
@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - trim | gain: factor=1
    - plugin("clap:org.opencompose.cutoff"): // Keep this comment
@clip melody
  - keys | preset: keys
    C4 q
@track music
  clip: melody [1:1 - 2:1]
"#;

    #[test]
    fn hosted_capture_labels_the_insert_and_remains_bound_after_a_reorder() {
        let project = oc_dsl::authored::parse(SONG).unwrap();
        let preset = &project.presets[0];
        let definition = &project.clips[0];
        let oc_dsl::authored::ClipContent::Instrument(score) = &definition.content else {
            panic!()
        };
        let state = AppState::new();
        let effect_id = preset.effects[0].chain[1].id;
        let request = InsertTarget::Clip {
            target: ControlTarget {
                base: Base::capture(&state.lock_inner()),
                placement_id: project.tracks[0].placements[0].id,
                clip_id: definition.id,
                instrument_id: score.instruments[0].id,
            },
            preset_id: preset.id,
            effect_id,
        };
        let control = NativeControl {
            key: oc_dsl::automation::clap_automation_key("org.opencompose.cutoff", 51, "Cutoff"),
            label: "Cutoff".into(),
            stepped: true,
            value: 0.25,
        };
        let next = stage_insert(
            project,
            SONG,
            request,
            TimeRange {
                start: Position::new(1, 1, 0),
                end: Position::new(2, 1, 0),
            },
            51,
            control,
        )
        .unwrap();
        let selected = format!("hosted_fx_{}", effect_id.0);
        assert!(next.source.contains(&format!(
            "- {selected} | plugin(\"clap:org.opencompose.cutoff\"): // Keep this comment"
        )));
        assert!(
            next.source
                .contains(&format!("fx({selected}).\"Cutoff\"#51"))
        );
        assert!(next.document.playback_gap.is_none());
        assert!(
            next.score
                .buses
                .iter()
                .flat_map(|bus| &bus.automation)
                .any(|lane| lane.param.starts_with("fx2.native_clap_"))
        );
        let replaced = Candidate::parse(next.source.replace(
            "plugin(\"clap:org.opencompose.cutoff\")",
            "plugin(\"clap:org.opencompose.other\")",
        ))
        .unwrap();
        assert_eq!(replaced.document.dormant_hosted_automation.len(), 1);
        assert!(
            replaced
                .score
                .buses
                .iter()
                .all(|bus| bus.automation.is_empty())
        );
        let mut authored = next.document.project;
        authored.presets[0].make_mut().effects[0].chain.swap(0, 1);
        let lowered = authored.lower().unwrap();
        assert!(
            lowered
                .buses
                .iter()
                .flat_map(|bus| &bus.automation)
                .any(|lane| lane.param.starts_with("fx1.native_clap_"))
        );
    }

    #[test]
    fn authored_bus_and_master_capture_pins_the_exact_labelled_insert() {
        let source = format!(
            r#"{SONG}@bus Room
  effects:
    - plugin("clap:org.opencompose.room"): // Bus insert
@master
  effects:
    - plugin("clap:org.opencompose.master"): // Master insert
"#
        );
        let state = AppState::new();
        let base = Base::capture(&state.lock_inner());
        for on_master in [false, true] {
            let project = oc_dsl::authored::parse(&source).unwrap();
            let (request, effect_id, plugin, owner) = if on_master {
                let effect_id = project.master.as_ref().unwrap().effects[0].id;
                (
                    InsertTarget::Master { base, effect_id },
                    effect_id,
                    "org.opencompose.master",
                    "master",
                )
            } else {
                let bus = &project.buses[0];
                let effect_id = bus.effects[0].id;
                (
                    InsertTarget::Bus {
                        base,
                        bus_id: bus.id,
                        effect_id,
                    },
                    effect_id,
                    "org.opencompose.room",
                    "bus(Room)",
                )
            };
            let control = NativeControl {
                key: oc_dsl::automation::clap_automation_key(plugin, 51, "Cutoff"),
                label: "Cutoff".into(),
                stepped: false,
                value: 0.25,
            };
            let next = stage_insert(
                project,
                &source,
                request,
                TimeRange {
                    start: Position::new(1, 1, 0),
                    end: Position::new(2, 1, 0),
                },
                51,
                control,
            )
            .unwrap();
            assert!(next.source.contains("// Bus insert"));
            assert!(next.source.contains("// Master insert"));
            assert!(next.source.contains(&format!(
                "{owner}.fx(hosted_fx_{}).\"Cutoff\"#51",
                effect_id.0
            )));
            assert!(next.document.playback_gap.is_none());
            let check = |score: &ast::Project| {
                if on_master {
                    assert!(score.buses.iter().all(|bus| bus.automation.is_empty()));
                    score.master.as_ref().unwrap().automation.len()
                } else {
                    assert!(score.master.as_ref().unwrap().automation.is_empty());
                    score
                        .buses
                        .iter()
                        .filter(|bus| !bus.automation.is_empty())
                        .count()
                }
            };
            assert_eq!(check(&next.score), 1);
            let changed = Candidate::parse(next.source.replacen(
                plugin,
                "org.opencompose.replacement",
                1,
            ))
            .unwrap();
            assert_eq!(check(&changed.score), 0);
            assert_eq!(changed.document.dormant_hosted_automation.len(), 1);
        }
    }
}
