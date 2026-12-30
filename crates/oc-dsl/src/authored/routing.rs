//! One resolution of instrument output endpoints, route receivers and
//! automation receivers.
//!
//! The document may spell the same port as `main`, `outN` or a display name.
//! Validation, preview selection, lowering and automation must agree on the
//! endpoint that spelling denotes. They call this module instead of rebuilding
//! a port table, an effect chain or a receiver scope themselves.
//!
//! A missing native inventory is not a document error. An endpoint that cannot
//! be bound or rendered stays valid and carries [`PortSupport::NeedsFacts`] or
//! [`PortSupport::Unsupported`] for the playback consumer.

use super::validation::Capabilities;
use super::*;
use crate::address::{
    Address, CanonicalOutput, EffectSelector, OutputSelector, OutputSelectorError,
    ParameterIdentity, PortIndex, RouteScope, SidechainOwner, output_canonical,
};
use crate::error::PlaybackGap;
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

pub(crate) fn resolve_effect<'a>(
    chain: &'a [Effect],
    selector: &EffectSelector,
) -> Option<(usize, &'a Effect)> {
    let i = match selector {
        EffectSelector::Position(n) => n.checked_sub(1)?,
        EffectSelector::Label(s) => chain.iter().position(|e| e.label.as_ref() == Some(s))?,
    };
    Some((i, chain.get(i)?))
}

/// Stable identity of one stereo output endpoint.
///
/// `Number` is the 1-based flat stereo pair used by the score's send source.
/// `Alias` exists only while no local inventory can bind a display name. A
/// later resolution with facts maps the same selector to `Number`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PortId {
    Number(u32),
    Alias(String),
}

/// Native identity of an endpoint inside one hosted output bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativePortRef {
    /// Zero-based declared output bus.
    pub bus: u32,
    /// Zero-based stereo pair inside that bus.
    pub pair: u32,
    /// Channel count of the bus.
    pub channels: u32,
    /// Stereo pairs the bus spans.
    pub pairs: u32,
}

/// Whether a playback consumer can render this endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortSupport {
    Ready,
    /// The document names a form the current renderer cannot deliver yet.
    Unsupported(PlaybackGap),
    /// The spelling needs native facts that this process does not have.
    NeedsFacts,
}

/// One declared output endpoint plus optional native facts.
///
/// Ports supplied by a host inventory should fill `native` and `support`.
/// The legacy `number`/`name` fields keep the existing capability tests and
/// devices working while callers migrate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeOutputPort {
    /// 1-based flat stereo endpoint. This is the score send's `output`.
    pub number: u32,
    pub name: Option<String>,
    pub native: Option<NativePortRef>,
    pub support: Option<PortSupport>,
}

impl NativeOutputPort {
    pub fn declared(number: u32, name: Option<String>) -> Self {
        Self {
            number,
            name,
            native: None,
            support: None,
        }
    }

    pub fn hosted(
        number: u32,
        name: Option<String>,
        native: NativePortRef,
        support: PortSupport,
    ) -> Self {
        Self {
            number,
            name,
            native: Some(native),
            support: Some(support),
        }
    }
}

/// A selector after resolution, with the facts a consumer needs for
/// diagnostics and playback admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPort {
    pub id: PortId,
    /// Bound flat endpoint when the selector has one.
    pub number: Option<u32>,
    /// The authored spelling that produced this endpoint.
    pub selector: OutputSelector,
    pub native: Option<NativePortRef>,
    pub support: PortSupport,
}

impl ResolvedPort {
    pub(crate) fn canonical(&self) -> CanonicalOutput {
        match &self.id {
            PortId::Number(number) => CanonicalOutput::Port(*number),
            PortId::Alias(name) => CanonicalOutput::Named(name.clone()),
        }
    }
}

/// One selected output of an instrument after alias and default selection.
#[derive(Debug)]
pub struct ResolvedOutput<'a> {
    pub instrument: InstrumentId,
    pub configuration: Option<OutputConfigurationId>,
    pub selector: OutputSelector,
    pub port: ResolvedPort,
    pub mix: Option<&'a OutputMix>,
    pub main: bool,
}

impl ResolvedOutput<'_> {
    pub fn defaults_to_master(&self) -> bool {
        matches!(
            self.mix.map(|m| &m.routes),
            None | Some(AuthoredRoutes::Omitted)
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum OutputSelectionError {
    MissingInstrument(InstrumentId),
    Selector {
        selector: OutputSelector,
        cause: OutputSelectorError,
    },
    MainEntry(OutputSelector),
    Duplicate {
        port: u32,
        first: OutputSelector,
        second: OutputSelector,
    },
}

struct PresetPorts {
    /// The listed ports are the complete native inventory. A selector that is
    /// absent from it is a document error.
    complete: bool,
    index: Arc<PortIndex>,
    ports: BTreeMap<u32, NativeOutputPort>,
    aux_support: PortSupport,
}

impl PresetPorts {
    fn new(preset: &PresetDefinition, caps: &Capabilities) -> Self {
        let (complete, ports) = if let Some(ports) = caps.native_outputs.get(&preset.id) {
            (true, ports.to_vec())
        } else if let Some(ports) = caps.outputs.get(&preset.id) {
            (
                true,
                ports
                    .iter()
                    .map(|port| NativeOutputPort::declared(port.number, port.name.clone()))
                    .collect(),
            )
        } else {
            default_ports(preset)
        };
        let aux_support = default_aux_support(&preset.source);
        let mut index = PortIndex::default();
        let ports = ports
            .into_iter()
            .map(|mut port| {
                if port.support.is_none() {
                    port.support = Some(if port.number == 1 {
                        PortSupport::Ready
                    } else {
                        aux_support
                    });
                }
                index.add(port.number, port.name.as_deref());
                (port.number, port)
            })
            .collect();
        Self {
            complete,
            index: Arc::new(index),
            ports,
            aux_support,
        }
    }
}

/// Port tables for the selected authored presets.
pub struct PortCatalog {
    presets: BTreeMap<PresetId, PresetPorts>,
}

impl PortCatalog {
    pub fn new(project: &Project, caps: &Capabilities) -> Self {
        Self {
            presets: project
                .presets
                .iter()
                .map(|preset| (preset.id, PresetPorts::new(preset, caps)))
                .collect(),
        }
    }

    /// Resolve selectors on a single qualified preset without indexing siblings.
    pub fn for_preset(preset: &PresetDefinition, caps: &Capabilities) -> Self {
        Self {
            presets: [(preset.id, PresetPorts::new(preset, caps))].into(),
        }
    }

    fn complete_entry(&self, preset: PresetId) -> Option<&PresetPorts> {
        self.presets.get(&preset).filter(|entry| entry.complete)
    }

    /// Return a port only when its selector is verified against an inventory.
    pub fn proven_number(&self, preset: PresetId, selector: &OutputSelector) -> Option<u32> {
        // A passive lookup does not need the inventory-wide error diagnostic.
        self.complete_entry(preset)?.index.lookup(selector)
    }

    /// A tap on the lowered score must resolve against the same verified
    /// inventory, including ambiguities on ports outside the selected mix.
    pub(super) fn verified_ports(&self, preset: PresetId) -> Option<&Arc<PortIndex>> {
        Some(&self.complete_entry(preset)?.index)
    }

    /// A unique display name for this flat endpoint, when the inventory binds it.
    pub(super) fn port_alias(&self, preset: PresetId, number: u32) -> Option<&str> {
        let entry = self.complete_entry(preset)?;
        let name = entry.ports.get(&number)?.name.as_deref()?;
        (entry.index.lookup(&OutputSelector::Port(name.into())) == Some(number)).then_some(name)
    }

    /// Resolve one authored selector against the same table every consumer
    /// uses. An incomplete inventory leaves names symbolic instead of guessing.
    pub fn resolve(
        &self,
        preset: PresetId,
        selector: &OutputSelector,
    ) -> Result<ResolvedPort, OutputSelectorError> {
        if let Some(entry) = self.complete_entry(preset) {
            let number = entry
                .index
                .lookup(selector)
                .ok_or_else(|| entry.index.error(selector))?;
            let port = entry.ports.get(&number);
            let support = port
                .and_then(|port| port.support)
                .unwrap_or(if number == 1 {
                    PortSupport::Ready
                } else {
                    entry.aux_support
                });
            return Ok(ResolvedPort {
                id: PortId::Number(number),
                number: Some(number),
                selector: selector.clone(),
                native: port.and_then(|port| port.native),
                support,
            });
        }
        let entry = self.presets.get(&preset);
        match selector {
            OutputSelector::Main => Ok(ResolvedPort {
                id: PortId::Number(1),
                number: Some(1),
                selector: selector.clone(),
                native: None,
                support: PortSupport::Ready,
            }),
            OutputSelector::Output(number) if *number == 0 => {
                Err(OutputSelectorError::UnknownPort {
                    number: 0,
                    available: Vec::new(),
                })
            }
            OutputSelector::Output(number) => Ok(ResolvedPort {
                id: PortId::Number(*number),
                number: Some(*number),
                selector: selector.clone(),
                native: None,
                support: if *number == 1 {
                    PortSupport::Ready
                } else {
                    entry.map_or(PortSupport::NeedsFacts, |entry| entry.aux_support)
                },
            }),
            OutputSelector::Port(name) => Ok(ResolvedPort {
                id: PortId::Alias(name.clone()),
                number: None,
                selector: selector.clone(),
                native: None,
                support: PortSupport::NeedsFacts,
            }),
        }
    }

    pub(crate) fn canonical(
        &self,
        preset: PresetId,
        selector: &OutputSelector,
    ) -> Result<CanonicalOutput, &PortIndex> {
        match self.complete_entry(preset) {
            Some(entry) => entry
                .index
                .lookup(selector)
                .map(CanonicalOutput::Port)
                .ok_or(&entry.index),
            None => Ok(output_canonical(selector)),
        }
    }

    fn may_alias(&self, preset: PresetId, left: &CanonicalOutput, right: &CanonicalOutput) -> bool {
        !self
            .presets
            .get(&preset)
            .is_some_and(|ports| ports.complete)
            && matches!(
                (left, right),
                (CanonicalOutput::Port(_), CanonicalOutput::Named(_))
                    | (CanonicalOutput::Named(_), CanonicalOutput::Port(_))
            )
    }

    pub(crate) fn insert_effect<'a>(
        &self,
        preset: &'a PresetDefinition,
        port: &CanonicalOutput,
        effect: &EffectSelector,
    ) -> Result<(usize, &'a Effect), RouteIssue> {
        if let Some(chain) = self.chain_for(preset, port) {
            return resolve_effect(chain, effect).ok_or(RouteIssue::UnknownRoute);
        }
        if preset.effects.iter().any(|group| {
            self.canonical(preset.id, &group.selector)
                .is_ok_and(|candidate| {
                    self.may_alias(preset.id, port, &candidate)
                        && resolve_effect(&group.chain, effect).is_some()
                })
        }) {
            return Err(RouteIssue::NeedsOutputFacts);
        }
        Err(RouteIssue::UnknownRoute)
    }

    pub(crate) fn selected_output<'a>(
        &self,
        content: &'a InstrumentClip,
        part: &InstrumentDefinition,
        preset: PresetId,
        port: &CanonicalOutput,
    ) -> Result<ResolvedOutput<'a>, RouteIssue> {
        let outputs = self
            .selected_outputs(content, part.id, preset)
            .map_err(|_| RouteIssue::UnknownRoute)?;
        let mut needs_facts = false;
        for output in outputs {
            let candidate = output.port.canonical();
            if &candidate == port {
                return Ok(output);
            }
            // An additional output declaration cannot select the main port.
            if (output.main || *port != CanonicalOutput::Port(1))
                && self.may_alias(preset, port, &candidate)
            {
                needs_facts = true;
            }
        }
        if needs_facts {
            Err(RouteIssue::NeedsOutputFacts)
        } else {
            Err(RouteIssue::UnknownRoute)
        }
    }

    /// Give each active preset insert group one resolved endpoint before
    /// lowering. An unbound alias could otherwise drop an entire chain.
    pub(super) fn unresolved_insert_group<'a>(
        &self,
        preset: &'a PresetDefinition,
    ) -> Option<&'a OutputSelector> {
        let mut seen = BTreeSet::new();
        preset.effects.iter().find_map(|group| {
            self.resolve(preset.id, &group.selector)
                .map_or(Some(&group.selector), |port| {
                    (port.support == PortSupport::NeedsFacts || !seen.insert(port.id))
                        .then_some(&group.selector)
                })
        })
    }

    /// The insert chain addressed by this resolved endpoint.
    pub fn chain<'a>(
        &self,
        preset: &'a PresetDefinition,
        output: &ResolvedPort,
    ) -> Option<&'a [Effect]> {
        self.chain_for(preset, &output.canonical())
    }

    pub(crate) fn chain_for<'a>(
        &self,
        preset: &'a PresetDefinition,
        output: &CanonicalOutput,
    ) -> Option<&'a [Effect]> {
        self.insert_groups(preset, output)
            .next()
            .map(|(_, group)| group.chain.as_slice())
    }

    /// Identify an editable insert group only when the resolved output
    /// addresses exactly one group in the qualified preset.
    pub fn editable_insert_group(
        &self,
        preset: &PresetDefinition,
        output: &ResolvedPort,
    ) -> Option<usize> {
        let port = output.canonical();
        let mut groups = self.insert_groups(preset, &port);
        let (index, _) = groups.next()?;
        groups.next().is_none().then_some(index)
    }

    fn insert_groups<'a>(
        &self,
        preset: &'a PresetDefinition,
        output: &CanonicalOutput,
    ) -> impl Iterator<Item = (usize, &'a OutputEffects)> {
        preset.effects.iter().enumerate().filter(move |(_, group)| {
            self.canonical(preset.id, &group.selector).as_ref().ok() == Some(output)
        })
    }

    /// Resolve which ports an instrument actually selects, including the
    /// implicit main. Duplicate detection follows the resolved endpoint, not
    /// the spelling, so `out2` and `out("Snare")` collide when the inventory
    /// identifies both as port 2.
    pub fn selected_outputs<'a>(
        &self,
        clip: &'a InstrumentClip,
        instrument: InstrumentId,
        preset: PresetId,
    ) -> Result<Vec<ResolvedOutput<'a>>, OutputSelectionError> {
        let declaration = clip
            .instruments
            .iter()
            .find(|entry| entry.id == instrument)
            .ok_or(OutputSelectionError::MissingInstrument(instrument))?;
        let mut selected = Vec::new();
        let mut seen = BTreeMap::new();
        for output in clip.outputs.iter().filter(|o| o.instrument == instrument) {
            let port = self.resolve(preset, &output.selector).map_err(|cause| {
                OutputSelectionError::Selector {
                    selector: output.selector.clone(),
                    cause,
                }
            })?;
            if port.number == Some(1) {
                return Err(OutputSelectionError::MainEntry(output.selector.clone()));
            }
            if let Some(number) = port.number
                && let Some(first) = seen.insert(number, output.selector.clone())
            {
                return Err(OutputSelectionError::Duplicate {
                    port: number,
                    first,
                    second: output.selector.clone(),
                });
            }
            selected.push(ResolvedOutput {
                instrument,
                configuration: Some(output.id),
                selector: output.selector.clone(),
                port,
                mix: Some(&output.mix),
                main: false,
            });
        }
        if selected.is_empty() || declaration.main_mix.is_some() {
            let port = self
                .resolve(preset, &OutputSelector::Main)
                .map_err(|cause| OutputSelectionError::Selector {
                    selector: OutputSelector::Main,
                    cause,
                })?;
            selected.insert(
                0,
                ResolvedOutput {
                    instrument,
                    configuration: None,
                    selector: OutputSelector::Main,
                    port,
                    mix: declaration.main_mix.as_ref(),
                    main: true,
                },
            );
        }
        Ok(selected)
    }
}

fn main_port() -> NativeOutputPort {
    NativeOutputPort {
        number: 1,
        name: None,
        native: None,
        support: Some(PortSupport::Ready),
    }
}

/// Facts implied by a source that declares its own ports. Hosted plugins are
/// incomplete here: their port list comes from a loaded instance.
fn default_ports(preset: &PresetDefinition) -> (bool, Vec<NativeOutputPort>) {
    match &preset.source {
        PresetSource::Device { kind, .. } => match kind {
            DeviceKind::Builtin | DeviceKind::Sample | DeviceKind::Soundfont => {
                (true, vec![main_port()])
            }
            _ => (false, Vec::new()),
        },
        PresetSource::Kit { pads, .. } => {
            let mut ports = vec![main_port()];
            for pad in pads {
                let number = ports.len() as u32 + 1;
                ports.push(NativeOutputPort::declared(number, Some(pad.name.clone())));
            }
            (true, ports)
        }
    }
}

fn default_aux_support(source: &PresetSource) -> PortSupport {
    match source {
        PresetSource::Device { kind, .. } => match kind {
            DeviceKind::Clap | DeviceKind::Vst3 | DeviceKind::Vst2 => PortSupport::Ready,
            _ => PortSupport::Unsupported(PlaybackGap::OutputSelector),
        },
        PresetSource::Kit { .. } => PortSupport::Unsupported(PlaybackGap::OutputSelector),
    }
}

/// Identity of one use of an instrument. A definition use supports structural
/// validation of unplaced clips; a placement use is the runtime performance
/// boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UseId {
    Definition {
        clip: ClipId,
        instrument: InstrumentId,
    },
    Placement {
        placement: PlacementId,
        instrument: InstrumentId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverExpansion {
    /// One definition-level receiver for an unscoped address; a scoped address
    /// names its placement.
    Structural,
    /// Every matching placement use, with its own mute state.
    Uses,
    /// Resolve only one checked placement slot.
    Placement { row: usize, slot: usize },
}

#[derive(Debug, Clone, Copy)]
pub struct DetectorRequest<'a> {
    pub owner: &'a SidechainOwner,
    pub effect: &'a EffectSelector,
    pub input: u32,
    pub scope: Option<&'a RouteScope>,
    pub layout: Option<&'a str>,
    pub expansion: ReceiverExpansion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteIssue {
    UnknownRoute,
    NeedsOutputFacts,
    UnknownPlacement(String),
    SidechainInput { available: u32 },
    UnsupportedTarget,
}

/// One resolved detector input. The receiver is an effect selectable by its
/// resolved insert chain and endpoint, not by a second pass over the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectorReceiver {
    Master {
        effect: EffectId,
        slot: usize,
        input: u32,
        support: PortSupport,
    },
    Bus {
        bus: BusId,
        effect: EffectId,
        slot: usize,
        input: u32,
        support: PortSupport,
    },
    Clip {
        use_id: UseId,
        clip: ClipId,
        instrument: InstrumentId,
        port: Arc<ResolvedPort>,
        effect: EffectId,
        slot: usize,
        input: u32,
        active: bool,
        support: PortSupport,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationReceiver {
    pub use_id: UseId,
    pub clip: ClipId,
    pub instrument: InstrumentId,
    pub port: Arc<ResolvedPort>,
    pub effect: EffectId,
    pub slot: usize,
    pub parameter: ParameterIdentity,
    pub active: bool,
}

#[derive(Debug, Clone, Copy)]
struct UseEntry {
    id: UseId,
    active: bool,
}

type PlacementSlot = (usize, usize);

/// Resolve receivers against one document and one port catalog.
pub struct OutputLookup<'a> {
    clips: BTreeMap<&'a str, &'a ClipDefinition>,
    presets: BTreeMap<&'a str, &'a PresetDefinition>,
    buses: BTreeMap<&'a str, &'a Bus>,
    master: Option<&'a Master>,
    tracks: &'a [Shared<TrackRow>],
    names: OnceLock<BTreeMap<String, PlacementSlot>>,
    placements: OnceLock<BTreeMap<ClipId, Vec<PlacementSlot>>>,
    catalog: &'a PortCatalog,
    caps: &'a Capabilities,
}

impl<'a> OutputLookup<'a> {
    pub fn new(project: &'a Project, catalog: &'a PortCatalog, caps: &'a Capabilities) -> Self {
        let clips: BTreeMap<_, _> = project
            .definitions()
            .map(|clip| (clip.name.as_str(), clip))
            .collect();
        Self {
            clips,
            presets: project
                .presets
                .iter()
                .map(|p| (p.name.as_str(), &**p))
                .collect(),
            buses: project
                .buses
                .iter()
                .map(|b| (b.name.as_str(), &**b))
                .collect(),
            master: project.master.as_ref(),
            tracks: &project.tracks,
            names: OnceLock::new(),
            placements: OnceLock::new(),
            catalog,
            caps,
        }
    }

    pub(super) fn catalog(&self) -> &PortCatalog {
        self.catalog
    }

    fn placement_entries(&self) -> impl Iterator<Item = (PlacementSlot, &'a Placement)> {
        self.tracks.iter().enumerate().flat_map(|(row_index, row)| {
            row.placements
                .iter()
                .enumerate()
                .map(move |(slot, placement)| ((row_index, slot), placement))
        })
    }

    fn placement_at(&self, (row, slot): PlacementSlot) -> (bool, &'a Placement) {
        let row = &self.tracks[row];
        let placement = &row.placements[slot];
        (!row.muted && !placement.muted, placement)
    }

    fn placement_names(&self) -> &BTreeMap<String, PlacementSlot> {
        self.names.get_or_init(|| {
            let mut names = BTreeMap::new();
            for (slot, placement) in self.placement_entries() {
                if let Some(name) = &placement.name {
                    names.insert(name.clone(), slot);
                }
            }
            names
        })
    }

    pub(super) fn has_placement_name(&self, name: &str) -> bool {
        self.placement_names().contains_key(name)
    }

    fn clip(&self, name: &str) -> Option<&'a ClipDefinition> {
        self.clips.get(name).copied()
    }

    fn preset(&self, name: &str) -> Option<&'a PresetDefinition> {
        self.presets.get(name).copied()
    }

    fn instrument_preset(&self, clip: &str, instrument: &str) -> Option<&'a PresetDefinition> {
        let ClipContent::Instrument(content) = &self.clip(clip)?.content else {
            return None;
        };
        let part = content
            .instruments
            .iter()
            .find(|part| part.name == instrument)?;
        self.preset(&part.preset)
    }

    pub(super) fn accepts_automation_receiver(&self, lane: &AutomationClip) -> bool {
        if let Address::ClipParameter {
            clip,
            instrument,
            parameter: ParameterIdentity::SchemaPath(path),
        } = &lane.target
            && let [key] = path.parts()
            && key.starts_with(crate::automation::NAMED_INSERT_AUTOMATION_PREFIX)
        {
            return lane.receiver.is_none()
                && self
                    .instrument_preset(clip, instrument)
                    .and_then(|preset| listed_instrument_selector(&preset.source))
                    .and_then(|selector| {
                        crate::automation::named_insert_automation_parameter(key, &selector)
                    })
                    .is_some_and(|name| !name.trim().is_empty());
        }
        if lane.receiver.is_none() {
            return true;
        }
        let plugin = |effect: &Effect| match &effect.device {
            EffectType::Plugin(selector) => HostedReceiver::parse(selector),
            _ => None,
        };
        let insert = |chain: &[Effect], selector: &EffectSelector| {
            plugin(resolve_effect(chain, selector)?.1)
        };
        let current = match &lane.target {
            Address::ClipParameter {
                clip, instrument, ..
            } => self
                .instrument_preset(clip, instrument)
                .and_then(|preset| HostedReceiver::for_source(&preset.source)),
            Address::ClipOutputEffect {
                clip,
                instrument,
                output,
                effect,
                ..
            } => {
                let Some(preset) = self.instrument_preset(clip, instrument) else {
                    return false;
                };
                let Ok(port) = self.catalog.canonical(preset.id, output) else {
                    return false;
                };
                match self.catalog.insert_effect(preset, &port, effect) {
                    Ok((_, effect)) => plugin(effect),
                    // The regular target resolver reports that port facts
                    // are missing. A receiver change is not yet established.
                    Err(RouteIssue::NeedsOutputFacts) => return true,
                    Err(_) => None,
                }
            }
            Address::BusEffect { bus, effect, .. } => self
                .buses
                .get(bus.as_str())
                .and_then(|bus| insert(&bus.effects, effect)),
            Address::MasterEffect { effect, .. } => self
                .master
                .and_then(|master| insert(&master.effects, effect)),
            _ => None,
        };
        lane.accepts_receiver(current)
    }

    fn uses_for(
        &self,
        definition: &'a ClipDefinition,
        instrument: InstrumentId,
        scope: Option<&RouteScope>,
        expansion: ReceiverExpansion,
    ) -> Result<Vec<UseEntry>, RouteIssue> {
        if let Some(RouteScope::Placement(name)) = scope {
            let slot = *self
                .placement_names()
                .get(name.as_str())
                .ok_or_else(|| RouteIssue::UnknownPlacement(name.clone()))?;
            let (active, placement) = self.placement_at(slot);
            let owner = match &placement.content {
                PlacedContent::Inline(clip) => Some(clip.id),
                PlacedContent::Shared(reference) => reference.id,
            };
            if owner != Some(definition.id) {
                return Err(RouteIssue::UnknownRoute);
            }
            if let ReceiverExpansion::Placement { row, slot: wanted } = expansion
                && slot != (row, wanted)
            {
                return Ok(Vec::new());
            }
            return Ok(vec![UseEntry {
                id: UseId::Placement {
                    placement: placement.id,
                    instrument,
                },
                active,
            }]);
        }
        let definition_use = UseEntry {
            id: UseId::Definition {
                clip: definition.id,
                instrument,
            },
            active: true,
        };
        let uses = match expansion {
            ReceiverExpansion::Structural => vec![definition_use],
            ReceiverExpansion::Placement { row, slot } => {
                let track = self.tracks.get(row).ok_or(RouteIssue::UnknownRoute)?;
                let placement = track.placements.get(slot).ok_or(RouteIssue::UnknownRoute)?;
                let id = match &placement.content {
                    PlacedContent::Inline(clip) => Some(clip.id),
                    PlacedContent::Shared(reference) => reference.id,
                };
                if id != Some(definition.id) {
                    return Ok(Vec::new());
                }
                vec![UseEntry {
                    id: UseId::Placement {
                        placement: placement.id,
                        instrument,
                    },
                    active: !track.muted && !placement.muted,
                }]
            }
            ReceiverExpansion::Uses => self
                .placements
                .get_or_init(|| {
                    let mut placements = BTreeMap::<_, Vec<_>>::new();
                    for (slot, placement) in self.placement_entries() {
                        let clip = match &placement.content {
                            PlacedContent::Inline(clip) => Some(clip.id),
                            PlacedContent::Shared(reference) => reference.id,
                        };
                        if let Some(clip) = clip {
                            placements.entry(clip).or_default().push(slot);
                        }
                    }
                    placements
                })
                .get(&definition.id)
                .into_iter()
                .flatten()
                .map(|&slot| {
                    let (active, placement) = self.placement_at(slot);
                    UseEntry {
                        id: UseId::Placement {
                            placement: placement.id,
                            instrument,
                        },
                        active,
                    }
                })
                .collect(),
        };
        Ok(uses)
    }

    fn detector_support(
        &self,
        effect: &Effect,
        input: u32,
        base: PortSupport,
    ) -> Result<PortSupport, RouteIssue> {
        let available = crate::validator::sidechain_inputs(&effect.device)
            .map(|count| count as u32)
            .or_else(|| self.caps.sidechain_inputs.get(&effect.id).copied());
        if input == 0 || available.is_some_and(|count| input > count) {
            return Err(RouteIssue::SidechainInput {
                available: available.unwrap_or_default(),
            });
        }
        // Hosted insert preparation verifies the selected input against
        // the live device even when validation has no scanned inventory.
        let hosted =
            matches!(&effect.device, EffectType::Plugin(id) if HostedReceiver::parse(id).is_some());
        if !hosted && (input != 1 || effect.device.device_id().is_none()) {
            return Ok(PortSupport::Unsupported(PlaybackGap::SidechainSend));
        }
        Ok(base)
    }

    fn channel_detector_support(
        &self,
        effect: &Effect,
        request: &DetectorRequest<'_>,
    ) -> Result<PortSupport, RouteIssue> {
        let support = self.detector_support(effect, request.input, PortSupport::Ready)?;
        if request.layout.is_some() {
            return Ok(PortSupport::Unsupported(PlaybackGap::SendRouteLayout));
        }
        if matches!(request.scope, Some(RouteScope::Placement(_))) {
            return Ok(PortSupport::Unsupported(PlaybackGap::BusRouteScope));
        }
        Ok(support)
    }

    /// Resolve every receiver a detector route names. A placement scope
    /// narrows a clip receiver to that placement's output insert. A channel
    /// receiver rejects placement scope so it cannot widen to all placements.
    pub fn detectors(
        &self,
        request: DetectorRequest<'_>,
    ) -> Result<Vec<DetectorReceiver>, RouteIssue> {
        match request.owner {
            SidechainOwner::Master => {
                let master = self.master.ok_or(RouteIssue::UnknownRoute)?;
                let (slot, effect) = resolve_effect(&master.effects, request.effect)
                    .ok_or(RouteIssue::UnknownRoute)?;
                Ok(vec![DetectorReceiver::Master {
                    effect: effect.id,
                    slot,
                    input: request.input,
                    support: self.channel_detector_support(effect, &request)?,
                }])
            }
            SidechainOwner::Bus(name) => {
                let bus = self
                    .buses
                    .get(name.as_str())
                    .ok_or(RouteIssue::UnknownRoute)?;
                let (slot, effect) =
                    resolve_effect(&bus.effects, request.effect).ok_or(RouteIssue::UnknownRoute)?;
                Ok(vec![DetectorReceiver::Bus {
                    bus: bus.id,
                    effect: effect.id,
                    slot,
                    input: request.input,
                    support: self.channel_detector_support(effect, &request)?,
                }])
            }
            SidechainOwner::Clip {
                clip,
                instrument,
                output,
            } => {
                let definition = self.clip(clip).ok_or(RouteIssue::UnknownRoute)?;
                let ClipContent::Instrument(content) = &definition.content else {
                    return Err(RouteIssue::UnknownRoute);
                };
                let part = content
                    .instruments
                    .iter()
                    .find(|part| &part.name == instrument)
                    .ok_or(RouteIssue::UnknownRoute)?;
                let preset = self.preset(&part.preset).ok_or(RouteIssue::UnknownRoute)?;
                let uses = self.uses_for(definition, part.id, request.scope, request.expansion)?;
                if uses.is_empty()
                    && matches!(request.expansion, ReceiverExpansion::Placement { .. })
                {
                    return Ok(Vec::new());
                }
                let port = self
                    .catalog
                    .canonical(preset.id, output)
                    .map_err(|_| RouteIssue::UnknownRoute)?;
                let effect = self.catalog.insert_effect(preset, &port, request.effect);
                let selected = self
                    .catalog
                    .selected_output(content, part, preset.id, &port);
                let (selected, (slot, effect)) = bind_output_effect(selected, effect)?;
                let mut support =
                    self.detector_support(effect, request.input, selected.port.support)?;
                if request.layout.is_some() {
                    support = PortSupport::Unsupported(PlaybackGap::SendRouteLayout);
                }
                // Placement fan-out shares selector text and native facts.
                let port = Arc::new(selected.port.clone());
                Ok(uses
                    .into_iter()
                    .map(|entry| DetectorReceiver::Clip {
                        use_id: entry.id,
                        clip: definition.id,
                        instrument: part.id,
                        port: Arc::clone(&port),
                        effect: effect.id,
                        slot,
                        input: request.input,
                        active: entry.active,
                        support,
                    })
                    .collect())
            }
        }
    }

    /// Resolve automation on one clip output insert. Port aliases and numbers
    /// use the same catalog as route receivers, so both forms name the same
    /// effect slot.
    pub fn clip_output_effect_receivers(
        &self,
        target: &Address,
        expansion: ReceiverExpansion,
    ) -> Result<Vec<AutomationReceiver>, RouteIssue> {
        let Address::ClipOutputEffect {
            clip,
            instrument,
            output,
            effect,
            parameter,
        } = target
        else {
            return Err(RouteIssue::UnsupportedTarget);
        };
        let definition = self.clip(clip).ok_or(RouteIssue::UnknownRoute)?;
        let ClipContent::Instrument(content) = &definition.content else {
            return Err(RouteIssue::UnknownRoute);
        };
        let part = content
            .instruments
            .iter()
            .find(|part| &part.name == instrument)
            .ok_or(RouteIssue::UnknownRoute)?;
        let preset = self.preset(&part.preset).ok_or(RouteIssue::UnknownRoute)?;
        let port = self
            .catalog
            .canonical(preset.id, output)
            .map_err(|_| RouteIssue::UnknownRoute)?;
        let selected = self
            .catalog
            .selected_output(content, part, preset.id, &port);
        let effect = self.catalog.insert_effect(preset, &port, effect);
        let (selected, (slot, effect)) = bind_output_effect(selected, effect)?;
        let uses = self.uses_for(definition, part.id, None, expansion)?;
        let port = Arc::new(selected.port.clone());
        Ok(uses
            .into_iter()
            .map(|entry| AutomationReceiver {
                use_id: entry.id,
                clip: definition.id,
                instrument: part.id,
                port: Arc::clone(&port),
                effect: effect.id,
                slot,
                parameter: parameter.clone(),
                active: entry.active,
            })
            .collect())
    }
}

// Known missing selections or effects are errors even if a separate part of
// the same address cannot be checked without native facts.
fn bind_output_effect<'a>(
    selected: Result<ResolvedOutput<'a>, RouteIssue>,
    effect: Result<(usize, &'a Effect), RouteIssue>,
) -> Result<(ResolvedOutput<'a>, (usize, &'a Effect)), RouteIssue> {
    match (selected, effect) {
        (Err(RouteIssue::UnknownRoute), _) | (_, Err(RouteIssue::UnknownRoute)) => {
            Err(RouteIssue::UnknownRoute)
        }
        (selected, effect) => Ok((selected?, effect?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structural_receivers_index_placements_only_for_named_scopes() {
        let project = parse("@preset p | source: builtin\n@clip c\n  - d | preset: p\n    @0 C4 q\n@track playing\n  clip: c [0 - 1], name: first\n@track quiet | mute\n  clip: c [2 - 3], name: second\n")
        .unwrap();
        let caps = Capabilities::default();
        let catalog = PortCatalog::new(&project, &caps);
        let lookup = OutputLookup::new(&project, &catalog, &caps);
        let clip = &project.clips[0];
        let ClipContent::Instrument(content) = &clip.content else {
            panic!()
        };
        let instrument = content.instruments[0].id;

        let structural = lookup
            .uses_for(clip, instrument, None, ReceiverExpansion::Structural)
            .unwrap();
        assert_eq!(structural.len(), 1);
        assert_eq!(
            structural[0].id,
            UseId::Definition {
                clip: clip.id,
                instrument
            }
        );
        assert!(lookup.names.get().is_none());
        assert!(lookup.placements.get().is_none());

        let scope = RouteScope::Placement("second".into());
        let named = lookup
            .uses_for(
                clip,
                instrument,
                Some(&scope),
                ReceiverExpansion::Structural,
            )
            .unwrap();
        assert_eq!(named.len(), 1);
        assert_eq!(
            named[0].id,
            UseId::Placement {
                placement: project.tracks[1].placements[0].id,
                instrument,
            }
        );
        assert!(!named[0].active);
        assert!(lookup.names.get().is_some());
        assert!(lookup.placements.get().is_none());

        let expanded = lookup
            .uses_for(clip, instrument, None, ReceiverExpansion::Uses)
            .unwrap();
        assert_eq!(expanded.len(), 2);
        assert!(expanded[0].active);
        assert_eq!(expanded[1].id, named[0].id);
        assert!(!expanded[1].active);
        assert!(lookup.placements.get().is_some());
    }
}
