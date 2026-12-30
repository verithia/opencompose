//! Inspect one authored key receiver using its exact insert and audio configuration.
use super::{Base, SidechainOwner, target};
use crate::{
    commands::{clip_scoped::publication, plugin_host::on_main, shared::project_root},
    state::clip_document::Issue,
};
use oc_dsl::{
    address::{EffectSelector, OutputSelector, RouteDestination},
    ast::EffectType,
    authored::{
        AuthoredRoutes, ClipContent, Effect, EffectId, HostedReceiver, OutputMix, PresetId,
        Project, Route, lowering::insert_for_inspection, routing::PortCatalog,
        validation::Capabilities,
    },
};

pub(super) use oc_dsl::authored::validation::DetectorRouteReceiver as Receiver;

struct Detector<'a> {
    owner: SidechainOwner,
    effect: &'a Effect,
    slot: usize,
    preset: Option<PresetId>,
}

impl Detector<'_> {
    fn is_hosted(&self) -> bool {
        matches!(&self.effect.device, EffectType::Plugin(_))
    }

    fn accepts(&self, route: &Route, catalog: &PortCatalog) -> Option<u32> {
        let RouteDestination::Sidechain {
            owner,
            effect,
            input,
        } = &route.destination
        else {
            return None;
        };
        let same = match (&self.owner, owner) {
            (
                SidechainOwner::Clip {
                    clip,
                    instrument,
                    output: selected,
                },
                SidechainOwner::Clip {
                    clip: other,
                    instrument: part,
                    output,
                },
            ) => {
                clip == other
                    && instrument == part
                    && self.preset.is_some_and(|preset| {
                        catalog.resolve(preset, selected).is_ok_and(|selected| {
                            catalog
                                .resolve(preset, output)
                                .is_ok_and(|other| selected.id == other.id)
                        })
                    })
            }
            (left, right) => left == right,
        };
        let slot = match effect {
            EffectSelector::Label(label) => self.effect.label.as_ref() == Some(label),
            EffectSelector::Position(position) => *position == self.slot + 1,
        };
        (same && slot).then_some(*input)
    }

    fn labels(&self) -> Vec<String> {
        self.effect
            .device
            .device_id()
            .and_then(oc_device_schema::find_device)
            .into_iter()
            .flat_map(|device| device.ports.iter())
            .filter(|port| port.kind == oc_device_schema::PortKind::Audio && !port.sums)
            .take(1)
            .map(|port| port.name.to_owned())
            .collect()
    }
}

fn resolve<'a>(
    project: &'a Project,
    receiver: Receiver,
    catalog: &PortCatalog,
) -> Result<Detector<'a>, Issue> {
    let (owner, chain, id, preset) = match receiver {
        Receiver::Master { effect_id } => (
            SidechainOwner::Master,
            project
                .master
                .as_ref()
                .ok_or_else(target)?
                .effects
                .as_slice(),
            effect_id,
            None,
        ),
        Receiver::Bus { bus_id, effect_id } => {
            let bus = project
                .buses
                .iter()
                .find(|bus| bus.id == bus_id)
                .ok_or_else(target)?;
            (
                SidechainOwner::Bus(bus.name.clone()),
                bus.effects.as_slice(),
                effect_id,
                None,
            )
        }
        Receiver::Clip {
            clip_id,
            instrument_id,
            output_id,
            preset_id,
            effect_id,
        } => {
            let clip = project
                .definitions()
                .find(|clip| clip.id == clip_id)
                .ok_or_else(target)?;
            let ClipContent::Instrument(score) = &clip.content else {
                return Err(target());
            };
            let (part, output) = super::resolve_output(score, instrument_id, output_id)?;
            let part = &score.instruments[part];
            let preset = project
                .presets
                .iter()
                .find(|preset| preset.id == preset_id && preset.name == part.preset)
                .ok_or_else(target)?;
            let selector = output.map_or(OutputSelector::Main, |index| {
                score.outputs[index].selector.clone()
            });
            let port = catalog
                .resolve(preset.id, &selector)
                .map_err(|_| target())?;
            let chain = catalog.chain(preset, &port).ok_or_else(target)?;
            let owner = SidechainOwner::Clip {
                clip: clip.name.clone(),
                instrument: part.name.clone(),
                output: selector,
            };
            (owner, chain, effect_id, Some(preset.id))
        }
    };
    let (slot, effect) = chain
        .iter()
        .enumerate()
        .find(|(_, effect)| effect.id == id)
        .ok_or_else(target)?;
    Ok(Detector {
        owner,
        effect,
        slot,
        preset,
    })
}

#[derive(Clone)]
pub(super) struct Ports {
    effect: EffectId,
    pub(super) labels: Vec<String>,
    native: Option<NativeProof>,
}

use crate::commands::fx::detector_inventory::NativeProof;

fn changed() -> Issue {
    Issue::refusal(
        "clip.detector_stale",
        "The plug-in input inventory changed. Inspect the detector again.",
    )
}

pub(super) fn admit(
    ports: Option<&Ports>,
    sample_rate: u32,
) -> Result<Option<oc_host::PluginInventoryPermit>, Issue> {
    let Some(proof) = ports.and_then(|ports| ports.native.as_ref()) else {
        return Ok(None);
    };
    proof.admit(sample_rate).map_err(|_| changed())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PortsRequest {
    pub(super) base: Base,
    pub(super) receiver: Receiver,
}

pub(super) fn inspect<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    base: Base,
    receiver: Receiver,
) -> Result<Ports, Issue> {
    on_main(app, move |state| {
        Ok((|| {
            let (id, effect, root, sample_rate, proof, facts) = {
                let inner = state.lock_inner();
                base.check(&inner)?;
                let doc = inner.authored.as_ref().ok_or_else(target)?;
                let facts = super::RouteFactsRead::capture(&inner);
                let catalog = PortCatalog::new(&doc.project, facts.capabilities());
                let detector = resolve(&doc.project, receiver, &catalog)?;
                let id = detector.effect.id;
                let EffectType::Plugin(selector) = &detector.effect.device else {
                    return Ok(Ports {
                        effect: id,
                        labels: detector.labels(),
                        native: None,
                    });
                };
                if HostedReceiver::parse(selector).is_none() {
                    return Ok(Ports {
                        effect: id,
                        labels: vec![],
                        native: None,
                    });
                }
                let mut effect = insert_for_inspection(detector.effect)
                    .map_err(|error| publication(error.to_string()))?;
                // Probe the actual inventory even if an older saved port disappeared.
                effect.params.retain(|(name, _)| name != "sidechain_input");
                (
                    id,
                    effect,
                    project_root(&inner),
                    inner.audio.sample_rate,
                    NativeProof::current(inner.audio.sample_rate),
                    facts,
                )
            };
            let labels = oc_engine::dsp::inspect_insert(&effect, sample_rate, root.as_deref())
                .map_err(publication)?
                .sidechain_input_labels();
            let ports = Ports {
                effect: id,
                labels,
                native: Some(proof),
            };
            let inner = state.lock_inner();
            base.check(&inner)?;
            facts.check(&inner)?;
            let _permit = admit(Some(&ports), inner.audio.sample_rate)?;
            Ok(ports)
        })())
    })
    .map_err(publication)?
}

pub(super) fn destination(
    project: &Project,
    receiver: Receiver,
    input: u32,
    label: Option<&str>,
    ports: Option<&Ports>,
    caps: &Capabilities,
) -> Result<RouteDestination, Issue> {
    let catalog = PortCatalog::new(project, caps);
    let detector = resolve(project, receiver, &catalog)?;
    let count = if detector.is_hosted() {
        ports
            .filter(|ports| ports.effect == detector.effect.id && ports.native.is_some())
            .map_or(0, |ports| ports.labels.len())
    } else {
        detector.labels().len()
    };
    if input == 0 || input as usize > count {
        return Err(Issue::refusal(
            "clip.detector_input",
            "The effect does not declare this sidechain input.",
        ));
    }
    if let Some(label) = label
        && ports
            .filter(|ports| ports.effect == detector.effect.id)
            .and_then(|ports| ports.labels.get(input as usize - 1))
            .is_none_or(|current| current != label)
    {
        return Err(changed());
    }
    Ok(RouteDestination::Sidechain {
        owner: detector.owner,
        effect: detector.effect.label.clone().map_or(
            EffectSelector::Position(detector.slot + 1),
            EffectSelector::Label,
        ),
        input,
    })
}

fn routes(mix: &OutputMix) -> &[Route] {
    match &mix.routes {
        AuthoredRoutes::Omitted => &[],
        AuthoredRoutes::Explicit(routes) => routes,
    }
}

fn has_other_input(
    project: &Project,
    detector: &Detector<'_>,
    input: u32,
    catalog: &PortCatalog,
) -> bool {
    let conflicts = |mix: &OutputMix| {
        routes(mix)
            .iter()
            .filter_map(|route| detector.accepts(route, catalog))
            .any(|port| port != input)
    };
    project.buses.iter().any(|bus| conflicts(&bus.mix))
        || project.definitions().any(|clip| match &clip.content {
            ClipContent::Instrument(score) => {
                score
                    .instruments
                    .iter()
                    .filter_map(|part| part.main_mix.as_ref())
                    .any(conflicts)
                    || score.outputs.iter().any(|output| conflicts(&output.mix))
            }
            ClipContent::Sample(sample) => conflicts(&sample.mix),
            ClipContent::Automation(_) => false,
        })
}

pub(super) fn validate(
    project: &Project,
    receiver: Receiver,
    input: u32,
    ports: Option<&Ports>,
    capabilities: &mut Capabilities,
) -> Result<(), Issue> {
    let catalog = PortCatalog::new(project, capabilities);
    let detector = resolve(project, receiver, &catalog)?;
    if detector.is_hosted() {
        let ports = ports.ok_or_else(changed)?;
        if has_other_input(project, &detector, input, &catalog) {
            return Err(Issue::refusal(
                "clip.detector_input_conflict",
                "This insert already receives a key on another input. Remove that send before changing ports.",
            ));
        }
        capabilities.sidechain_inputs.insert(
            detector.effect.id,
            ports.labels.len().try_into().map_err(|_| changed())?,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_detector_proof_cannot_add_a_second_port_to_one_hosted_slot() {
        let project = oc_dsl::authored::parse(
            r#"
@bus room
  effects:
    - duck | plugin("clap:org.opencompose.ducker"):
@bus key | routes: [bus(room).fx1.sidechain1]
"#,
        )
        .unwrap();
        let bus = &project.buses[0];
        let receiver = Receiver::Bus {
            bus_id: bus.id,
            effect_id: bus.effects[0].id,
        };
        let proof = Ports {
            effect: bus.effects[0].id,
            labels: vec!["Key".into(), "Aux".into()],
            native: Some(NativeProof {
                sample_rate: 48_000,
                inventory: None,
            }),
        };
        let caps = Capabilities::default();
        assert!(destination(&project, receiver, 2, None, None, &caps).is_err());
        assert!(destination(&project, receiver, 2, Some("Aux"), Some(&proof), &caps).is_ok());
        assert!(destination(&project, receiver, 2, Some("Key"), Some(&proof), &caps).is_err());
        assert!(destination(&project, receiver, 3, None, Some(&proof), &caps).is_err());
        assert_eq!(
            validate(&project, receiver, 2, Some(&proof), &mut caps.clone())
                .unwrap_err()
                .code,
            "clip.detector_input_conflict"
        );
        assert!(admit(Some(&proof), 44_100).is_err());
    }
}
