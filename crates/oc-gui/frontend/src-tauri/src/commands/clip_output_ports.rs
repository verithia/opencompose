//! Resolve authored output selectors against the current prepared inventory.
use super::clip_scoped::{Base, target};
use crate::state::{
    AppState, AppStateInner,
    clip_document::{Issue, RouteFactsRead},
};
use oc_dsl::{
    address::OutputSelector,
    authored::{MAX_LINE_BYTES, PresetDefinition, PresetId, Shared, routing::PortCatalog},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const MAX_PRESETS: usize = 128;
const MAX_SELECTORS_PER_PRESET: usize = 128;
const MAX_SELECTORS: usize = 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OutputPortsRequest {
    base: Base,
    presets: Vec<PresetRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetRequest {
    slot: usize,
    preset_id: PresetId,
    selectors: Vec<OutputSelector>,
}

#[derive(Serialize)]
pub(crate) struct OutputPortsReply {
    base: Base,
    presets: Vec<PresetPorts>,
}

#[derive(Serialize)]
struct PresetPorts {
    preset_id: PresetId,
    ports: Vec<Port>,
}

#[derive(Serialize)]
struct Port {
    selector: OutputSelector,
    number: u32,
}

struct PresetRead {
    preset: Shared<PresetDefinition>,
    selectors: Vec<OutputSelector>,
}

impl OutputPortsRequest {
    fn validate(&self) -> Result<(), Issue> {
        let mut selectors_left = MAX_SELECTORS;
        let mut name_bytes_left = MAX_LINE_BYTES;
        let mut slots = HashSet::new();
        if self.presets.len() > MAX_PRESETS
            || self.presets.iter().any(|preset| {
                let count = preset.selectors.len();
                if count > MAX_SELECTORS_PER_PRESET
                    || count > selectors_left
                    || !slots.insert(preset.slot)
                {
                    return true;
                }
                selectors_left -= count;
                preset.selectors.iter().any(|selector| {
                    let OutputSelector::Port(name) = selector else {
                        return false;
                    };
                    if name.len() > name_bytes_left {
                        return true;
                    }
                    name_bytes_left -= name.len();
                    false
                })
            })
        {
            return Err(Issue::refusal(
                "clip.limit",
                "Invalid output selector list.",
            ));
        }
        Ok(())
    }

    fn capture(self, inner: &AppStateInner) -> Result<Vec<PresetRead>, Issue> {
        self.base.check(inner)?;
        if Base::capture(inner) != self.base {
            return Err(Issue::refusal(
                "clip.stale",
                "The project changed. Select the clip again.",
            ));
        }
        let project = &inner.authored.as_ref().ok_or_else(target)?.project;
        self.presets
            .into_iter()
            .map(|request| {
                let preset = project
                    .presets
                    .get(request.slot)
                    .filter(|preset| preset.id == request.preset_id)
                    .ok_or_else(target)?
                    .clone();
                Ok(PresetRead {
                    preset,
                    selectors: request.selectors,
                })
            })
            .collect()
    }

    fn read(self, state: &AppState) -> Result<OutputPortsReply, Issue> {
        self.validate()?;
        let base = self.base;
        let (requested, facts) = {
            let inner = state.lock_inner();
            (self.capture(&inner)?, RouteFactsRead::capture(&inner))
        };
        let presets = requested
            .into_iter()
            .map(|request| {
                let preset_id = request.preset.id;
                let catalog = PortCatalog::for_preset(&request.preset, facts.capabilities());
                let ports = request
                    .selectors
                    .into_iter()
                    .filter_map(|selector| {
                        let number = catalog.proven_number(preset_id, &selector)?;
                        Some(Port { selector, number })
                    })
                    .collect();
                PresetPorts { preset_id, ports }
            })
            .collect();
        facts.check(&state.lock_inner())?;
        Ok(OutputPortsReply { base, presets })
    }
}

#[tauri::command]
pub(crate) fn clip_read_output_ports(
    request: OutputPortsRequest,
    state: tauri::State<'_, AppState>,
) -> Result<OutputPortsReply, Issue> {
    request.read(&state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::clip_document::{Candidate, RouteFactsStamp};
    use oc_dsl::authored::{routing::NativeOutputPort, validation::Capabilities};
    use std::sync::Arc;

    #[test]
    fn output_ports_only_return_mappings_from_the_current_qualified_inventory() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let source = "@preset p | source: vst3, plugin: \"instrument\"\n";
        crate::commands::install_clip_project(
            &mut inner,
            directory.path().join("Ports.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        let preset_id = inner.authored.as_ref().unwrap().project.presets[0].id;
        let request = |base, slot, preset_id| OutputPortsRequest {
            base,
            presets: vec![PresetRequest {
                slot,
                preset_id,
                selectors: vec![
                    OutputSelector::Port("Snare".into()),
                    OutputSelector::Output(2),
                    OutputSelector::Port("Unknown".into()),
                ],
            }],
        };
        let base = Base::capture(&inner);
        drop(inner);
        let read = || request(base, 0, preset_id).read(&state).unwrap();
        assert!(read().presets[0].ports.is_empty());
        assert!(request(base, 1, preset_id).read(&state).is_err());
        assert!(request(base, 0, PresetId(0)).read(&state).is_err());
        let mut duplicate = request(base, 0, preset_id);
        duplicate
            .presets
            .extend(request(base, 0, preset_id).presets);
        assert!(duplicate.read(&state).is_err());

        let mut capabilities = Capabilities::default();
        capabilities.native_outputs.insert(
            preset_id,
            vec![
                NativeOutputPort::declared(1, None),
                NativeOutputPort::declared(2, Some("Snare".into())),
            ],
        );
        let mut inner = state.lock_inner();
        let sample_rate = inner.audio.sample_rate;
        RouteFactsStamp::capture(&inner).publish(
            &mut inner,
            sample_rate,
            &Arc::new(capabilities.clone()),
        );
        drop(inner);
        let reply = read();
        assert_eq!(reply.base, base);
        assert_eq!(reply.presets[0].preset_id, preset_id);
        assert_eq!(
            reply.presets[0]
                .ports
                .iter()
                .map(|port| port.number)
                .collect::<Vec<_>>(),
            [2, 2],
        );

        capabilities
            .native_outputs
            .get_mut(&preset_id)
            .unwrap()
            .push(NativeOutputPort::declared(3, Some("Snare".into())));
        let mut inner = state.lock_inner();
        RouteFactsStamp::capture(&inner).publish(&mut inner, sample_rate, &Arc::new(capabilities));
        drop(inner);
        let ambiguous = read();
        assert_eq!(ambiguous.presets[0].ports.len(), 1);
        assert_eq!(
            ambiguous.presets[0].ports[0].selector,
            OutputSelector::Output(2)
        );

        state.lock_inner().audio.sample_rate += 1;
        assert!(read().presets[0].ports.is_empty());
        state.lock_inner().bump_revision();
        assert!(request(base, 0, preset_id).read(&state).is_err());
    }
}
