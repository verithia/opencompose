//! Typed addresses, route destinations and route map values.
//!
//! Automation targets, control-link targets, control-source taps and route
//! destinations share one grammar and one spelling. The parser keeps the typed
//! form so mixer controls under the reserved `mix` segment never collide with a
//! same-named plugin parameter, and hosted parameters bind by native id while
//! their label stays display-only.

use serde::{Deserialize, Serialize};

/// One parameter target: built-in schema path or hosted `"Label"#id`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum ParameterIdentity {
    /// Dotted schema path of a built-in parameter, for example `filter.cutoff`.
    SchemaPath(Vec<String>),
    /// Hosted plugin parameter. `label` is display-only; `id` binds.
    Hosted { label: String, id: u32 },
}

impl ParameterIdentity {
    /// Canonical spelling.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::SchemaPath(parts) => parts.join("."),
            Self::Hosted { label, id } => format!("\"{}\"#{id}", quote_label(label)),
        }
    }

    /// Stable identity that ignores a hosted label.
    pub fn canonical_identity(&self) -> String {
        match self {
            Self::SchemaPath(parts) => format!("schema:{}", parts.join(".")),
            Self::Hosted { id, .. } => format!("hosted:{id}"),
        }
    }

    /// Schema path text for a built-in parameter; hosted parameters bind by id.
    pub fn schema_path(&self) -> Option<&[String]> {
        match self {
            Self::SchemaPath(parts) => Some(parts),
            Self::Hosted { .. } => None,
        }
    }

    /// True when this is a hosted parameter.
    pub fn is_hosted(&self) -> bool {
        matches!(self, Self::Hosted { .. })
    }
}

/// Effect selector: one-based position or the effect's declared label.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum EffectSelector {
    Position(usize),
    Label(String),
}

impl EffectSelector {
    /// Canonical spelling.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::Position(index) => format!("fx{index}"),
            Self::Label(label) => format!("fx({})", format_address_name(label)),
        }
    }

    /// Canonical identity before resolving against a chain.
    pub fn canonical_identity(&self) -> String {
        match self {
            Self::Position(index) => format!("pos:{index}"),
            Self::Label(label) => format!("label:{label}"),
        }
    }

    /// Legacy `<effect>` spelling the existing engine helpers understand.
    pub fn legacy_text(&self) -> String {
        match self {
            Self::Position(index) => format!("fx{index}"),
            Self::Label(label) => format!("fx({label})"),
        }
    }
}

/// Output port selector: main, one-based `outN`, or a unique port name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum OutputSelector {
    Main,
    Output(u32),
    Port(String),
}

impl OutputSelector {
    /// Canonical spelling inside `out(...)`.
    pub fn canonical_selector(&self) -> String {
        match self {
            Self::Main => "main".to_string(),
            Self::Output(index) => format!("out{index}"),
            Self::Port(name) => format_output_port_name(name),
        }
    }

    /// Canonical spelling including the `out(...)` wrapper.
    pub fn canonical_text(&self) -> String {
        format!("out({})", self.canonical_selector())
    }

    /// Effective one-based port index when no declaration metadata is needed.
    pub fn default_port_index(&self) -> Option<u32> {
        match self {
            Self::Main => Some(1),
            Self::Output(index) => Some(*index),
            Self::Port(_) => None,
        }
    }
}

/// Mixer control under the reserved `mix` segment.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum MixControl {
    Vol,
    Pan,
    To {
        destination: String,
        /// Optional named route when several routes share a destination.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
}

impl MixControl {
    /// Canonical spelling after `mix.` or the root's mixer slot.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::Vol => "vol".to_string(),
            Self::Pan => "pan".to_string(),
            Self::To { destination, route } => match route {
                Some(route) => format!(
                    "to({}#{})",
                    format_address_name(destination),
                    format_route_name(route)
                ),
                None => format!("to({})", format_address_name(destination)),
            },
        }
    }
}

/// Master control; the graph pan law is not a master control.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum MasterControl {
    Vol,
}

impl MasterControl {
    /// Canonical spelling.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::Vol => "vol".to_string(),
        }
    }
}

/// Typed address shared by automation, control links and route levels.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum Address {
    PresetParameter {
        preset: String,
        parameter: ParameterIdentity,
    },
    PresetOutputEffect {
        preset: String,
        output: OutputSelector,
        effect: EffectSelector,
        parameter: ParameterIdentity,
    },
    ClipParameter {
        clip: String,
        instrument: String,
        parameter: ParameterIdentity,
    },
    ClipEffect {
        clip: String,
        instrument: String,
        effect: EffectSelector,
        parameter: ParameterIdentity,
    },
    ClipMix {
        clip: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instrument: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<OutputSelector>,
        control: MixControl,
    },
    ClipOutputEffect {
        clip: String,
        instrument: String,
        output: OutputSelector,
        effect: EffectSelector,
        parameter: ParameterIdentity,
    },
    BusMix {
        bus: String,
        control: MixControl,
    },
    BusEffect {
        bus: String,
        effect: EffectSelector,
        parameter: ParameterIdentity,
    },
    MasterMix {
        control: MasterControl,
    },
    MasterEffect {
        effect: EffectSelector,
        parameter: ParameterIdentity,
    },
}

impl Address {
    /// Canonical spelling of the whole address.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::PresetParameter { preset, parameter } => format!(
                "preset({}).{}",
                format_address_name(preset),
                parameter.canonical_text()
            ),
            Self::PresetOutputEffect {
                preset,
                output,
                effect,
                parameter,
            } => format!(
                "preset({}).{}.{}.{}",
                format_address_name(preset),
                output.canonical_text(),
                effect.canonical_text(),
                parameter.canonical_text()
            ),
            Self::ClipParameter {
                clip,
                instrument,
                parameter,
            } => format!(
                "clip({}).{}.{}",
                format_address_name(clip),
                format_address_name(instrument),
                parameter.canonical_text()
            ),
            Self::ClipEffect {
                clip,
                instrument,
                effect,
                parameter,
            } => format!(
                "clip({}).{}.{}.{}",
                format_address_name(clip),
                format_address_name(instrument),
                effect.canonical_text(),
                parameter.canonical_text()
            ),
            Self::ClipMix {
                clip,
                instrument,
                output,
                control,
            } => {
                let mut text = format!("clip({})", format_address_name(clip));
                if let Some(instrument) = instrument {
                    text.push('.');
                    text.push_str(&format_address_name(instrument));
                }
                if let Some(output) = output {
                    text.push('.');
                    text.push_str(&output.canonical_text());
                }
                text.push_str(".mix.");
                text.push_str(&control.canonical_text());
                text
            }
            Self::ClipOutputEffect {
                clip,
                instrument,
                output,
                effect,
                parameter,
            } => format!(
                "clip({}).{}.{}.{}.{}",
                format_address_name(clip),
                format_address_name(instrument),
                output.canonical_text(),
                effect.canonical_text(),
                parameter.canonical_text()
            ),
            Self::BusMix { bus, control } => {
                let tail = match control {
                    MixControl::To { .. } => control.canonical_text(),
                    _ => control.canonical_text(),
                };
                format!("bus({}).{}", format_address_name(bus), tail)
            }
            Self::BusEffect {
                bus,
                effect,
                parameter,
            } => format!(
                "bus({}).{}.{}",
                format_address_name(bus),
                effect.canonical_text(),
                parameter.canonical_text()
            ),
            Self::MasterMix { control } => format!("master.{}", control.canonical_text()),
            Self::MasterEffect { effect, parameter } => {
                format!(
                    "master.{}.{}",
                    effect.canonical_text(),
                    parameter.canonical_text()
                )
            }
        }
    }

    /// Preset name when this target lives on a shared preset resource.
    pub fn preset_name(&self) -> Option<&str> {
        match self {
            Self::PresetParameter { preset, .. } | Self::PresetOutputEffect { preset, .. } => {
                Some(preset)
            }
            _ => None,
        }
    }

    /// Clip name when this target belongs to a clip use.
    pub fn clip_name(&self) -> Option<&str> {
        match self {
            Self::ClipParameter { clip, .. }
            | Self::ClipEffect { clip, .. }
            | Self::ClipMix { clip, .. }
            | Self::ClipOutputEffect { clip, .. } => Some(clip),
            _ => None,
        }
    }

    /// True for a local instrument sound parameter on a clip, which is the
    /// domain that owns preset inheritance. Mixer controls stay in the
    /// output domain and never switch preset ownership.
    pub fn is_local_sound_parameter(&self) -> bool {
        matches!(self, Self::ClipParameter { .. })
    }

    /// Target parameter identity when the address names one parameter.
    pub fn parameter_identity(&self) -> Option<&ParameterIdentity> {
        match self {
            Self::PresetParameter { parameter, .. }
            | Self::PresetOutputEffect { parameter, .. }
            | Self::ClipParameter { parameter, .. }
            | Self::ClipEffect { parameter, .. }
            | Self::ClipOutputEffect { parameter, .. }
            | Self::BusEffect { parameter, .. }
            | Self::MasterEffect { parameter, .. } => Some(parameter),
            _ => None,
        }
    }

    /// Effect selector when the address names an effect parameter.
    pub fn effect_selector(&self) -> Option<&EffectSelector> {
        match self {
            Self::PresetOutputEffect { effect, .. }
            | Self::ClipEffect { effect, .. }
            | Self::ClipOutputEffect { effect, .. }
            | Self::BusEffect { effect, .. }
            | Self::MasterEffect { effect, .. } => Some(effect),
            _ => None,
        }
    }

    /// Owner name for a bus or master effect target.
    pub fn bus_name(&self) -> Option<&str> {
        match self {
            Self::BusMix { bus, .. } | Self::BusEffect { bus, .. } => Some(bus),
            _ => None,
        }
    }

    /// Mixer control when the address names one.
    pub fn mix_control(&self) -> Option<&MixControl> {
        match self {
            Self::ClipMix { control, .. } | Self::BusMix { control, .. } => Some(control),
            _ => None,
        }
    }

    /// Stable identity that keeps mixer controls separate from same-named
    /// plugin parameters and ignores hosted display labels.
    pub fn canonical_identity(&self) -> String {
        match self {
            Self::PresetParameter { preset, parameter } => {
                format!("preset:{}|param:{}", preset, parameter.canonical_identity())
            }
            Self::PresetOutputEffect {
                preset,
                output,
                effect,
                parameter,
            } => format!(
                "preset:{}|output:{}|effect:{}|param:{}",
                preset,
                output_identity(output),
                effect.canonical_identity(),
                parameter.canonical_identity()
            ),
            Self::ClipParameter {
                clip,
                instrument,
                parameter,
            } => format!(
                "clip:{}|inst:{}|param:{}",
                clip,
                instrument,
                parameter.canonical_identity()
            ),
            Self::ClipEffect {
                clip,
                instrument,
                effect,
                parameter,
            } => format!(
                "clip:{}|inst:{}|effect:{}|param:{}",
                clip,
                instrument,
                effect.canonical_identity(),
                parameter.canonical_identity()
            ),
            Self::ClipMix {
                clip,
                instrument,
                output,
                control,
            } => format!(
                "clip:{}|inst:{}|output:{}|mix:{}",
                clip,
                instrument.as_deref().unwrap_or(""),
                output
                    .as_ref()
                    .map(output_identity)
                    .unwrap_or_else(|| "main".into()),
                mix_control_identity(control)
            ),
            Self::ClipOutputEffect {
                clip,
                instrument,
                output,
                effect,
                parameter,
            } => format!(
                "clip:{}|inst:{}|output:{}|effect:{}|param:{}",
                clip,
                instrument,
                output_identity(output),
                effect.canonical_identity(),
                parameter.canonical_identity()
            ),
            Self::BusMix { bus, control } => {
                format!("bus:{}|mix:{}", bus, mix_control_identity(control))
            }
            Self::BusEffect {
                bus,
                effect,
                parameter,
            } => format!(
                "bus:{}|effect:{}|param:{}",
                bus,
                effect.canonical_identity(),
                parameter.canonical_identity()
            ),
            Self::MasterMix { control } => format!("master|mix:{}", control.canonical_text()),
            Self::MasterEffect { effect, parameter } => format!(
                "master|effect:{}|param:{}",
                effect.canonical_identity(),
                parameter.canonical_identity()
            ),
        }
    }

    /// Mutable effect selector when this address names an effect parameter.
    pub fn effect_selector_mut(&mut self) -> Option<&mut EffectSelector> {
        match self {
            Self::PresetOutputEffect { effect, .. }
            | Self::ClipEffect { effect, .. }
            | Self::ClipOutputEffect { effect, .. }
            | Self::BusEffect { effect, .. }
            | Self::MasterEffect { effect, .. } => Some(effect),
            _ => None,
        }
    }

    /// Rewrite a positional `fxN` selector after one effect moves from
    /// `from` to `to` (zero-based indices). A labelled selector keeps its
    /// identity unchanged.
    pub fn remap_effect_after_move(&mut self, from: usize, to: usize) {
        let Some(EffectSelector::Position(index)) = self.effect_selector_mut() else {
            return;
        };
        if *index == 0 {
            return;
        }
        let old = *index - 1;
        let new = if old == from {
            to
        } else if from < old && old <= to {
            old - 1
        } else if to <= old && old < from {
            old + 1
        } else {
            old
        };
        *index = new + 1;
    }

    /// Projection `(owner, legacy parameter)` for engine readers that still
    /// consume the old track/param shape. New roots keep a readable projection
    /// while typed consumers read the address itself.
    pub fn control_link_projection(&self) -> (String, String) {
        match self {
            Self::PresetParameter { preset, parameter }
            | Self::PresetOutputEffect {
                preset, parameter, ..
            } => (preset.clone(), parameter.canonical_text()),
            Self::ClipParameter {
                clip,
                instrument,
                parameter,
            } => (
                clip.clone(),
                format!("{}.{}", instrument, parameter.canonical_text()),
            ),
            Self::ClipEffect {
                clip,
                instrument,
                effect,
                parameter,
            } => (
                clip.clone(),
                format!(
                    "{}.{}.{}",
                    instrument,
                    effect.legacy_text(),
                    parameter.canonical_text()
                ),
            ),
            Self::ClipMix {
                clip,
                instrument,
                output,
                control,
            } => {
                let mut param = String::new();
                if let Some(instrument) = instrument {
                    param.push_str(instrument);
                    param.push('.');
                }
                if let Some(output) = output {
                    param.push_str(&output.canonical_text());
                    param.push('.');
                }
                param.push_str("mix.");
                param.push_str(&control.canonical_text());
                (clip.clone(), param)
            }
            Self::ClipOutputEffect {
                clip,
                instrument,
                output,
                effect,
                parameter,
            } => (
                clip.clone(),
                format!(
                    "{}.{}.{}.{}",
                    instrument,
                    output.canonical_text(),
                    effect.legacy_text(),
                    parameter.canonical_text()
                ),
            ),
            Self::BusMix { bus, control } => match control {
                MixControl::Vol => (bus.clone(), "mix.vol".into()),
                MixControl::Pan => (bus.clone(), "mix.pan".into()),
                MixControl::To { destination, .. } => {
                    (bus.clone(), format!("mix.to({destination})"))
                }
            },
            Self::BusEffect {
                bus,
                effect,
                parameter,
            } => (
                bus.clone(),
                format!("{}.{}", effect.legacy_text(), parameter.canonical_text()),
            ),
            Self::MasterMix { control } => (
                "master".into(),
                format!("master.{}", control.canonical_text()),
            ),
            Self::MasterEffect { effect, parameter } => (
                "master".into(),
                format!("{}.{}", effect.legacy_text(), parameter.canonical_text()),
            ),
        }
    }
}

fn output_identity(output: &OutputSelector) -> String {
    match output {
        OutputSelector::Main => "port:1".into(),
        OutputSelector::Output(index) => format!("port:{index}"),
        OutputSelector::Port(name) => format!("port-name:{name}"),
    }
}

fn mix_control_identity(control: &MixControl) -> String {
    match control {
        MixControl::Vol => "vol".into(),
        MixControl::Pan => "pan".into(),
        MixControl::To { destination, route } => format!(
            "to:{}{}",
            destination,
            route
                .as_ref()
                .map(|route| format!("#{route}"))
                .unwrap_or_default()
        ),
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.canonical_text())
    }
}

/// The owner side of a sidechain receiver.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum SidechainOwner {
    Bus(String),
    Clip {
        clip: String,
        instrument: String,
        output: OutputSelector,
    },
}

/// One route destination: master, bus main input, or one native aux input.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum RouteDestination {
    Master,
    Bus(String),
    Sidechain {
        owner: SidechainOwner,
        effect: EffectSelector,
        /// One-based auxiliary input number.
        input: u32,
    },
}

impl RouteDestination {
    /// Canonical route destination spelling.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::Master => "master".to_string(),
            Self::Bus(name) => {
                if name == "master" {
                    format!("bus({})", format_address_name(name))
                } else {
                    format_address_name(name)
                }
            }
            Self::Sidechain {
                owner,
                effect,
                input,
            } => {
                let head = match owner {
                    SidechainOwner::Bus(name) => {
                        format!("bus({})", format_address_name(name))
                    }
                    SidechainOwner::Clip {
                        clip,
                        instrument,
                        output,
                    } => format!(
                        "clip({}).{}.{}",
                        format_address_name(clip),
                        format_address_name(instrument),
                        output.canonical_text()
                    ),
                };
                format!("{head}.{}.sidechain{input}", effect.canonical_text())
            }
        }
    }

    /// Stable destination identity; for sidechain this includes the effect and
    /// aux input, not just the owner display.
    pub fn canonical_identity(&self) -> String {
        match self {
            Self::Master => "master".into(),
            Self::Bus(name) => format!("bus:{name}"),
            Self::Sidechain {
                owner,
                effect,
                input,
            } => {
                let owner = match owner {
                    SidechainOwner::Bus(name) => format!("bus:{name}"),
                    SidechainOwner::Clip {
                        clip,
                        instrument,
                        output,
                    } => format!("clip:{clip}|inst:{instrument}|{}", output_identity(output)),
                };
                format!(
                    "{owner}|effect:{}|sidechain:{input}",
                    effect.canonical_identity()
                )
            }
        }
    }
}

impl std::fmt::Display for RouteDestination {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.canonical_text())
    }
}

/// Control-source tap: one clip instrument output.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum ControlTapAddress {
    Clip {
        clip: String,
        instrument: String,
        output: OutputSelector,
    },
}

impl ControlTapAddress {
    /// Canonical spelling.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::Clip {
                clip,
                instrument,
                output,
            } => format!(
                "clip({}).{}.{}",
                format_address_name(clip),
                format_address_name(instrument),
                output.canonical_text()
            ),
        }
    }
}

impl std::fmt::Display for ControlTapAddress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.canonical_text())
    }
}

/// Where a route takes its copy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum RouteTap {
    /// Post output FX, post fader/pan.
    #[default]
    Post,
    /// Post output FX, pre fader/pan.
    Pre,
    /// Pre output FX, pre fader/pan.
    PreFx,
}

impl RouteTap {
    /// DSL keyword.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Pre => "pre",
            Self::PreFx => "pre_fx",
        }
    }

    /// Parse a DSL keyword.
    pub fn from_keyword(keyword: &str) -> Option<Self> {
        match keyword {
            "post" => Some(Self::Post),
            "pre" => Some(Self::Pre),
            "pre_fx" => Some(Self::PreFx),
            _ => None,
        }
    }
}

/// Receiver scope for a sidechain route.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "name")]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum RouteScope {
    /// Every active use of the logical receiver.
    #[default]
    All,
    /// One explicitly named placement.
    Placement(String),
}

/// Route send level in linear gain plus the authored percentage spelling when
/// a round percentage was written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct RouteLevel {
    pub amount: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
}

impl Default for RouteLevel {
    fn default() -> Self {
        Self {
            amount: 1.0,
            percent: None,
        }
    }
}

impl RouteLevel {
    /// True when this is the unity default.
    pub fn is_default(&self) -> bool {
        self.amount.to_bits() == 1.0_f64.to_bits()
    }
}

/// One outgoing route with its map controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct RouteEntry {
    pub destination: RouteDestination,
    #[serde(default)]
    pub level: RouteLevel,
    #[serde(default)]
    pub tap: RouteTap,
    #[serde(default)]
    pub pan: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    #[serde(default)]
    pub scope: RouteScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl RouteEntry {
    /// A plain bus or master route with every map control at its default.
    pub fn plain(destination: RouteDestination) -> Self {
        Self {
            destination,
            level: RouteLevel::default(),
            tap: RouteTap::Post,
            pan: 0.0,
            layout: None,
            scope: RouteScope::All,
            name: None,
        }
    }

    /// True when only destination matters, so the compact spelling is enough.
    pub fn is_plain(&self) -> bool {
        self.level.is_default()
            && self.tap == RouteTap::Post
            && self.pan.to_bits() == 0.0_f64.to_bits()
            && self.layout.is_none()
            && self.scope == RouteScope::All
            && self.name.is_none()
    }

    /// Stable route identity distinct from destination equality.
    pub fn identity(&self) -> String {
        format!(
            "{}|name:{}",
            self.destination.canonical_identity(),
            self.name.as_deref().unwrap_or("")
        )
    }
}

/// A parse failure located by byte offset in the address token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressParseError {
    pub byte_offset: usize,
    pub message: String,
}

impl AddressParseError {
    fn new(byte_offset: usize, message: impl Into<String>) -> Self {
        Self {
            byte_offset,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RawSegment {
    Name(String),
    Quoted(String),
    Hosted {
        label: String,
        id: u32,
    },
    Out(OutputSelector),
    Effect(EffectSelector),
    To {
        destination: String,
        route: Option<String>,
    },
}

struct Cursor<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.pos += expected.len_utf8();
            true
        } else {
            false
        }
    }

    fn err<T>(&self, message: impl Into<String>) -> Result<T, AddressParseError> {
        Err(AddressParseError::new(self.pos, message))
    }

    fn expect(&mut self, expected: char, context: &str) -> Result<(), AddressParseError> {
        if self.eat(expected) {
            Ok(())
        } else {
            self.err(format!("expected `{expected}` {context}"))
        }
    }

    fn parse_quoted(&mut self) -> Result<String, AddressParseError> {
        let start = self.pos;
        self.expect('"', "to open a quoted name")?;
        let inner_start = self.pos;
        loop {
            match self.peek() {
                Some('"') => {
                    let value = self.text[inner_start..self.pos].to_string();
                    self.pos += 1;
                    return Ok(value);
                }
                Some('\n' | '\r') | None => {
                    return Err(AddressParseError::new(
                        start,
                        "unterminated quoted name in address",
                    ));
                }
                Some(_) => {
                    self.bump();
                }
            }
        }
    }

    fn parse_word(&mut self) -> Result<String, AddressParseError> {
        let start = self.pos;
        if !matches!(self.peek(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '/') {
            return self.err("expected a name in address");
        }
        self.bump();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-') {
                self.bump();
            } else {
                break;
            }
        }
        Ok(self.text[start..self.pos].to_string())
    }

    fn parse_name_token(&mut self) -> Result<(String, bool), AddressParseError> {
        if self.peek() == Some('"') {
            Ok((self.parse_quoted()?, true))
        } else {
            Ok((self.parse_word()?, false))
        }
    }

    fn parse_digits(&mut self, context: &str) -> Result<u32, AddressParseError> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
        }
        if self.pos == start {
            return self.err(format!("expected a number {context}"));
        }
        let raw = &self.text[start..self.pos];
        raw.parse::<u32>().map_err(|_| {
            AddressParseError::new(start, format!("number `{raw}` is too large {context}"))
        })
    }

    fn parse_parenthesized_name(&mut self, opener: &str) -> Result<String, AddressParseError> {
        // The caller already verified `opener(`.
        self.pos += opener.len();
        self.expect('(', &format!("after `{opener}`"))?;
        let (name, _) = self.parse_name_token()?;
        self.expect(')', &format!("to close `{opener}(...)`"))?;
        Ok(name)
    }

    fn parse_output_selector(&mut self) -> Result<OutputSelector, AddressParseError> {
        // The caller already verified `out(`.
        self.pos += 3;
        self.expect('(', "after `out`")?;
        if self.peek() == Some('"') {
            let name = self.parse_quoted()?;
            self.expect(')', "to close `out(...)`")?;
            return Ok(OutputSelector::Port(name));
        }
        let start = self.pos;
        while matches!(
            self.peek(),
            Some(c) if c != ')' && c != '.' && !c.is_whitespace() && c != ','
        ) {
            self.bump();
        }
        let token = &self.text[start..self.pos];
        if token.is_empty() {
            return Err(AddressParseError::new(
                start,
                "`out(...)` needs `main`, `outN` or a port name",
            ));
        }
        self.expect(')', "to close `out(...)`")?;
        if token == "main" {
            return Ok(OutputSelector::Main);
        }
        if let Some(digits) = token.strip_prefix("out")
            && !digits.is_empty()
            && digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            let index = digits.parse::<u32>().map_err(|_| {
                AddressParseError::new(start, format!("output selector `{token}` is too large"))
            })?;
            if index == 0 {
                return Err(AddressParseError::new(
                    start,
                    "output port numbers are one-based",
                ));
            }
            return Ok(OutputSelector::Output(index));
        }
        if token.bytes().all(|byte| byte.is_ascii_digit()) {
            let index = token.parse::<u32>().map_err(|_| {
                AddressParseError::new(start, format!("output selector `{token}` is too large"))
            })?;
            if index == 0 {
                return Err(AddressParseError::new(
                    start,
                    "output port numbers are one-based",
                ));
            }
            return Ok(OutputSelector::Output(index));
        }
        let valid_name = token
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '/')
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-'));
        if !valid_name {
            return Err(AddressParseError::new(
                start,
                format!("invalid output selector `{token}`"),
            ));
        }
        Ok(OutputSelector::Port(token.to_string()))
    }

    fn parse_fx_selector(&mut self) -> Result<EffectSelector, AddressParseError> {
        // Caller verified this segment starts with `fx`.
        let start = self.pos;
        self.pos += 2;
        if self.eat('(') {
            let (name, _) = self.parse_name_token()?;
            self.expect(')', "to close `fx(...)`")?;
            return Ok(EffectSelector::Label(name));
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
        }
        if self.pos == digits_start {
            self.pos = start;
            return self.err("effect selector needs `fxN` or `fx(<label>)`");
        }
        let raw = &self.text[digits_start..self.pos];
        let index = raw.parse::<usize>().map_err(|_| {
            AddressParseError::new(start, format!("effect selector `fx{raw}` is too large"))
        })?;
        if index == 0 {
            return Err(AddressParseError::new(
                start,
                "effect numbers are one-based",
            ));
        }
        Ok(EffectSelector::Position(index))
    }

    fn parse_to_segment(&mut self) -> Result<(String, Option<String>), AddressParseError> {
        // Caller verified `to(`.
        self.pos += 2;
        self.expect('(', "after `to`")?;
        let (destination, _) = self.parse_name_token()?;
        let route = if self.eat('#') {
            let start = self.pos;
            if self.peek() == Some('"') {
                Some(self.parse_quoted()?)
            } else {
                let word = self.parse_route_name()?;
                if word.is_empty() {
                    return Err(AddressParseError::new(start, "route name is empty"));
                }
                Some(word)
            }
        } else {
            None
        };
        self.expect(')', "to close `to(...)`")?;
        Ok((destination, route))
    }

    fn parse_route_name(&mut self) -> Result<String, AddressParseError> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-'))
        {
            self.bump();
        }
        Ok(self.text[start..self.pos].to_string())
    }
}

fn parse_segments(cursor: &mut Cursor<'_>) -> Result<Vec<RawSegment>, AddressParseError> {
    let mut segments = Vec::new();
    while cursor.eat('.') {
        let start = cursor.pos;
        if cursor.peek() == Some('"') {
            let label = cursor.parse_quoted()?;
            if cursor.eat('#') {
                let id = cursor.parse_digits("after `#`")?;
                segments.push(RawSegment::Hosted { label, id });
            } else {
                segments.push(RawSegment::Quoted(label));
            }
            continue;
        }
        let rest = cursor.rest();
        if rest.starts_with("out(") {
            let selector = cursor.parse_output_selector()?;
            segments.push(RawSegment::Out(selector));
            continue;
        }
        if rest.starts_with("fx(") {
            let selector = cursor.parse_fx_selector()?;
            segments.push(RawSegment::Effect(selector));
            continue;
        }
        if let Some(after) = rest.strip_prefix("fx")
            && after.chars().next().is_some_and(|c| c.is_ascii_digit())
        {
            let boundary_ok = after
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .count()
                .checked_add(2)
                .and_then(|len| rest.get(len..))
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('.'));
            if boundary_ok {
                let selector = cursor.parse_fx_selector()?;
                segments.push(RawSegment::Effect(selector));
                continue;
            }
        }
        if rest.starts_with("to(") {
            let (destination, route) = cursor.parse_to_segment()?;
            segments.push(RawSegment::To { destination, route });
            continue;
        }
        let word = cursor
            .parse_word()
            .map_err(|_| AddressParseError::new(start, "expected an address segment after `.`"))?;
        segments.push(RawSegment::Name(word));
    }
    Ok(segments)
}

fn parse_parameter(
    segments: &[RawSegment],
    cursor_pos: usize,
) -> Result<ParameterIdentity, AddressParseError> {
    if segments.is_empty() {
        return Err(AddressParseError::new(
            cursor_pos,
            "address needs a parameter path or hosted `\"Label\"#<id>`",
        ));
    }
    if let [RawSegment::Hosted { label, id }] = segments {
        return Ok(ParameterIdentity::Hosted {
            label: label.clone(),
            id: *id,
        });
    }
    if let Some(index) = segments
        .iter()
        .position(|segment| matches!(segment, RawSegment::Hosted { .. }))
        && segments.len() != 1
    {
        return Err(AddressParseError::new(
            cursor_pos,
            format!(
                "hosted parameter at segment {} must be the final address segment",
                index + 1
            ),
        ));
    }
    let mut parts = Vec::with_capacity(segments.len());
    for segment in segments {
        match segment {
            RawSegment::Name(part) => parts.push(part.clone()),
            RawSegment::Quoted(name) => {
                return Err(AddressParseError::new(
                    cursor_pos,
                    format!(
                        "quoted segment `\"{name}\"` is not a schema path; write a built-in dotted path or hosted `\"Label\"#<id>`"
                    ),
                ));
            }
            RawSegment::Hosted { .. } => unreachable!("handled above"),
            RawSegment::Out(_) | RawSegment::Effect(_) | RawSegment::To { .. } => {
                return Err(AddressParseError::new(
                    cursor_pos,
                    "unexpected reserved segment in parameter path",
                ));
            }
        }
    }
    Ok(ParameterIdentity::SchemaPath(parts))
}

fn parse_mix_control(
    segments: &[RawSegment],
    cursor_pos: usize,
) -> Result<MixControl, AddressParseError> {
    match segments {
        [RawSegment::Name(word)] if word == "vol" => Ok(MixControl::Vol),
        [RawSegment::Name(word)] if word == "pan" => Ok(MixControl::Pan),
        [RawSegment::To { destination, route }] => Ok(MixControl::To {
            destination: destination.clone(),
            route: route.clone(),
        }),
        [] => Err(AddressParseError::new(
            cursor_pos,
            "`mix` needs `vol`, `pan` or `to(<bus>)`",
        )),
        _ => Err(AddressParseError::new(
            cursor_pos,
            "`mix` is a reserved segment: use `vol`, `pan` or `to(<bus>)`; a parameter whose path collides with `mix` uses `\"Label\"#<id>`",
        )),
    }
}

/// Parse one typed address. The input is the whole address token.
pub fn parse_address(input: &str) -> Result<Address, AddressParseError> {
    let mut cursor = Cursor::new(input);
    if cursor.rest().is_empty() {
        return cursor.err("empty address");
    }
    let root = if cursor.rest().starts_with("preset(") {
        let name = cursor.parse_parenthesized_name("preset")?;
        Some((Root::Preset(name), cursor.pos))
    } else if cursor.rest().starts_with("clip(") {
        let name = cursor.parse_parenthesized_name("clip")?;
        Some((Root::Clip(name), cursor.pos))
    } else if cursor.rest().starts_with("bus(") {
        let name = cursor.parse_parenthesized_name("bus")?;
        Some((Root::Bus(name), cursor.pos))
    } else if cursor.rest().starts_with("master")
        && cursor
            .rest()
            .get("master".len()..)
            .and_then(|rest| rest.chars().next())
            .is_none_or(|c| c == '.')
    {
        cursor.pos += "master".len();
        Some((Root::Master, cursor.pos))
    } else {
        None
    };
    let Some((root, root_end)) = root else {
        let example = "preset(p).filter.cutoff, clip(c).lead.mix.vol, bus(hall).vol or master.vol";
        return cursor.err(format!(
            "address root must be `preset(...)`, `clip(...)`, `bus(...)` or `master`, for example {example}"
        ));
    };
    let segments = parse_segments(&mut cursor)?;
    if !cursor.rest().is_empty() {
        return cursor.err(format!(
            "unexpected `{}` after address",
            cursor.rest().chars().take(8).collect::<String>()
        ));
    }
    let target = classify_address(root, segments, root_end)?;
    Ok(target)
}

enum Root {
    Preset(String),
    Clip(String),
    Bus(String),
    Master,
}

fn classify_address(
    root: Root,
    segments: Vec<RawSegment>,
    root_end: usize,
) -> Result<Address, AddressParseError> {
    match root {
        Root::Preset(preset) => {
            if segments.is_empty() {
                return Err(AddressParseError::new(
                    root_end,
                    "preset address needs a parameter path or output effect",
                ));
            }
            if matches!(segments.first(), Some(RawSegment::Out(_))) {
                let mut iter = segments.into_iter();
                let Some(RawSegment::Out(output)) = iter.next() else {
                    unreachable!();
                };
                let Some(RawSegment::Effect(effect)) = iter.next() else {
                    return Err(AddressParseError::new(
                        root_end,
                        "preset output effects use `out(<sel>).fxN.<param>` or `out(<sel>).fx(<label>).<param>`",
                    ));
                };
                let rest: Vec<RawSegment> = iter.collect();
                let parameter = parse_parameter(&rest, root_end)?;
                return Ok(Address::PresetOutputEffect {
                    preset,
                    output,
                    effect,
                    parameter,
                });
            }
            if matches!(segments.first(), Some(RawSegment::Effect(_))) {
                return Err(AddressParseError::new(
                    root_end,
                    "preset effects are addressed through an output, for example `preset(p).out(main).fx1.ratio`",
                ));
            }
            let parameter = parse_parameter(&segments, root_end)?;
            Ok(Address::PresetParameter { preset, parameter })
        }
        Root::Clip(clip) => {
            let Some(first) = segments.first() else {
                return Err(AddressParseError::new(
                    root_end,
                    "clip address needs an instrument or mixer segment",
                ));
            };
            match first {
                RawSegment::Name(word) if word == "mix" => {
                    let control = parse_mix_control(&segments[1..], root_end)?;
                    if segments.len() > 2 {
                        return Err(AddressParseError::new(
                            root_end,
                            "unexpected segment after the clip mix control",
                        ));
                    }
                    Ok(Address::ClipMix {
                        clip,
                        instrument: None,
                        output: None,
                        control,
                    })
                }
                RawSegment::Name(_) | RawSegment::Quoted(_) => {
                    let instrument = match &segments[0] {
                        RawSegment::Name(name) | RawSegment::Quoted(name) => name.clone(),
                        _ => unreachable!(),
                    };
                    classify_clip_instrument(clip, instrument, &segments[1..], root_end)
                }
                RawSegment::Hosted { .. } => Err(AddressParseError::new(
                    root_end,
                    "clip address needs an instrument before the parameter",
                )),
                RawSegment::Out(_) => Err(AddressParseError::new(
                    root_end,
                    "`out(<sel>)` must follow an instrument in a clip address",
                )),
                RawSegment::Effect(_) => Err(AddressParseError::new(
                    root_end,
                    "effect selector must follow an instrument in a clip address",
                )),
                RawSegment::To { .. } => Err(AddressParseError::new(
                    root_end,
                    "`to(<bus>)` belongs after `mix` in a clip address",
                )),
            }
        }
        Root::Bus(bus) => {
            let Some(first) = segments.first() else {
                return Err(AddressParseError::new(
                    root_end,
                    "bus address needs `vol`, `pan`, `to(<bus>)` or an effect parameter",
                ));
            };
            match first {
                RawSegment::Name(word) if word == "vol" || word == "pan" => {
                    if segments.len() != 1 {
                        return Err(AddressParseError::new(
                            root_end,
                            "unexpected segment after the bus mixer control",
                        ));
                    }
                    let control = if word == "vol" {
                        MixControl::Vol
                    } else {
                        MixControl::Pan
                    };
                    Ok(Address::BusMix { bus, control })
                }
                RawSegment::To { destination, route } => {
                    if segments.len() != 1 {
                        return Err(AddressParseError::new(
                            root_end,
                            "unexpected segment after the bus route target",
                        ));
                    }
                    Ok(Address::BusMix {
                        bus,
                        control: MixControl::To {
                            destination: destination.clone(),
                            route: route.clone(),
                        },
                    })
                }
                RawSegment::Effect(effect) => {
                    let parameter = parse_parameter(&segments[1..], root_end)?;
                    Ok(Address::BusEffect {
                        bus,
                        effect: effect.clone(),
                        parameter,
                    })
                }
                _ => Err(AddressParseError::new(
                    root_end,
                    "bus address needs `vol`, `pan`, `to(<bus>)` or `fxN`/`fx(label).<param>`",
                )),
            }
        }
        Root::Master => {
            let Some(first) = segments.first() else {
                return Err(AddressParseError::new(
                    root_end,
                    "master address needs `vol` or an effect parameter",
                ));
            };
            match first {
                RawSegment::Name(word) if word == "vol" => {
                    if segments.len() != 1 {
                        return Err(AddressParseError::new(
                            root_end,
                            "unexpected segment after `master.vol`",
                        ));
                    }
                    Ok(Address::MasterMix {
                        control: MasterControl::Vol,
                    })
                }
                RawSegment::Name(word) if word == "pan" => Err(AddressParseError::new(
                    root_end,
                    "master has no pan control; it has `master.vol` and effect parameters",
                )),
                RawSegment::Effect(effect) => {
                    let parameter = parse_parameter(&segments[1..], root_end)?;
                    Ok(Address::MasterEffect {
                        effect: effect.clone(),
                        parameter,
                    })
                }
                _ => Err(AddressParseError::new(
                    root_end,
                    "master address needs `vol` or `fxN`/`fx(label).<param>`",
                )),
            }
        }
    }
}

fn classify_clip_instrument(
    clip: String,
    instrument: String,
    segments: &[RawSegment],
    root_end: usize,
) -> Result<Address, AddressParseError> {
    let Some(first) = segments.first() else {
        return Err(AddressParseError::new(
            root_end,
            "clip instrument address needs a parameter or mixer control",
        ));
    };
    match first {
        RawSegment::Name(word) if word == "mix" => {
            let rest = &segments[1..];
            if rest.len() != 1 {
                let control = parse_mix_control(rest, root_end)?;
                return Ok(Address::ClipMix {
                    clip,
                    instrument: Some(instrument),
                    output: None,
                    control,
                });
            }
            let control = parse_mix_control(rest, root_end)?;
            Ok(Address::ClipMix {
                clip,
                instrument: Some(instrument),
                output: None,
                control,
            })
        }
        RawSegment::Out(output) => {
            let next = &segments[1..];
            let Some(first_after) = next.first() else {
                return Err(AddressParseError::new(
                    root_end,
                    "selected output needs `.mix.<control>` or `.fxN.<param>`",
                ));
            };
            match first_after {
                RawSegment::Name(word) if word == "mix" => {
                    let control = parse_mix_control(&next[1..], root_end)?;
                    if next.len() > 2 {
                        return Err(AddressParseError::new(
                            root_end,
                            "unexpected segment after the output mix control",
                        ));
                    }
                    Ok(Address::ClipMix {
                        clip,
                        instrument: Some(instrument),
                        output: Some(output.clone()),
                        control,
                    })
                }
                RawSegment::Effect(effect) => {
                    let parameter = parse_parameter(&next[1..], root_end)?;
                    Ok(Address::ClipOutputEffect {
                        clip,
                        instrument,
                        output: output.clone(),
                        effect: effect.clone(),
                        parameter,
                    })
                }
                _ => Err(AddressParseError::new(
                    root_end,
                    "selected output needs `.mix.<control>` or `.fxN`/`.fx(label).<param>`",
                )),
            }
        }
        RawSegment::Effect(effect) => {
            let parameter = parse_parameter(&segments[1..], root_end)?;
            Ok(Address::ClipEffect {
                clip,
                instrument,
                effect: effect.clone(),
                parameter,
            })
        }
        RawSegment::To { .. } => Err(AddressParseError::new(
            root_end,
            "`to(<bus>)` belongs under `mix`, for example `mix.to(hall)`",
        )),
        RawSegment::Hosted { .. } | RawSegment::Name(_) | RawSegment::Quoted(_) => {
            let parameter = parse_parameter(segments, root_end)?;
            Ok(Address::ClipParameter {
                clip,
                instrument,
                parameter,
            })
        }
    }
}

/// Parse a route destination. Bare bus names are shorthand for `bus(name)`.
pub fn parse_route_destination(input: &str) -> Result<RouteDestination, AddressParseError> {
    let mut cursor = Cursor::new(input);
    if cursor.rest().is_empty() {
        return cursor.err("empty route destination");
    }
    enum DestRoot {
        Master,
        Bus(String),
        Bare { name: String, quoted: bool },
        Clip(String),
        Preset(String),
    }
    let root = if cursor.rest().starts_with("bus(") {
        let name = cursor.parse_parenthesized_name("bus")?;
        DestRoot::Bus(name)
    } else if cursor.rest().starts_with("clip(") {
        let name = cursor.parse_parenthesized_name("clip")?;
        DestRoot::Clip(name)
    } else if cursor.rest().starts_with("preset(") {
        let name = cursor.parse_parenthesized_name("preset")?;
        DestRoot::Preset(name)
    } else if cursor.rest().starts_with("master")
        && cursor
            .rest()
            .get("master".len()..)
            .and_then(|rest| rest.chars().next())
            .is_none_or(|c| c == '.')
    {
        cursor.pos += "master".len();
        DestRoot::Master
    } else {
        let (name, quoted) = cursor.parse_name_token()?;
        DestRoot::Bare { name, quoted }
    };
    let root_end = cursor.pos;
    let segments = parse_segments(&mut cursor)?;
    if !cursor.rest().is_empty() {
        return cursor.err(format!(
            "unexpected `{}` after route destination",
            cursor.rest().chars().take(8).collect::<String>()
        ));
    }
    match root {
        DestRoot::Master => {
            if !segments.is_empty() {
                return Err(AddressParseError::new(
                    root_end,
                    "master route destination takes no trailing segments",
                ));
            }
            Ok(RouteDestination::Master)
        }
        DestRoot::Preset(preset) => Err(AddressParseError::new(
            root_end,
            format!(
                "preset `{preset}` is a shared resource, not a route destination; address a bus or clip output"
            ),
        )),
        DestRoot::Bus(bus) => parse_bus_sidechain(bus, &segments, root_end),
        DestRoot::Bare { name, quoted } => {
            if !quoted && name == "master" && segments.is_empty() {
                return Ok(RouteDestination::Master);
            }
            parse_bus_sidechain(name, &segments, root_end)
        }
        DestRoot::Clip(clip) => parse_clip_sidechain(clip, &segments, root_end),
    }
}

fn parse_bus_sidechain(
    bus: String,
    segments: &[RawSegment],
    root_end: usize,
) -> Result<RouteDestination, AddressParseError> {
    if segments.is_empty() {
        return Ok(RouteDestination::Bus(bus));
    }
    match segments {
        [RawSegment::Effect(effect), RawSegment::Name(suffix)] => {
            let input = parse_sidechain_suffix(suffix, root_end)?;
            Ok(RouteDestination::Sidechain {
                owner: SidechainOwner::Bus(bus),
                effect: effect.clone(),
                input,
            })
        }
        _ => Err(AddressParseError::new(
            root_end,
            "a sidechain route destination is `<bus>.fxN.sidechainN` or `<bus>.fx(<label>).sidechainN`",
        )),
    }
}

fn parse_clip_sidechain(
    clip: String,
    segments: &[RawSegment],
    root_end: usize,
) -> Result<RouteDestination, AddressParseError> {
    match segments {
        [
            RawSegment::Name(instrument) | RawSegment::Quoted(instrument),
            RawSegment::Out(output),
            RawSegment::Effect(effect),
            RawSegment::Name(suffix),
        ] => {
            let input = parse_sidechain_suffix(suffix, root_end)?;
            Ok(RouteDestination::Sidechain {
                owner: SidechainOwner::Clip {
                    clip,
                    instrument: instrument.clone(),
                    output: output.clone(),
                },
                effect: effect.clone(),
                input,
            })
        }
        _ => Err(AddressParseError::new(
            root_end,
            format!(
                "clip `{clip}` route destinations address one output-FX auxiliary input: `clip(c).<inst>.out(<sel>).fx(<label>).sidechainN`"
            ),
        )),
    }
}

fn parse_sidechain_suffix(suffix: &str, root_end: usize) -> Result<u32, AddressParseError> {
    let Some(digits) = suffix.strip_prefix("sidechain") else {
        return Err(AddressParseError::new(
            root_end,
            format!("expected `.sidechainN` after the effect selector, found `{suffix}`"),
        ));
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(AddressParseError::new(
            root_end,
            format!("`{suffix}` is not a one-based sidechain input; write `sidechain1`"),
        ));
    }
    let input = digits.parse::<u32>().map_err(|_| {
        AddressParseError::new(root_end, format!("sidechain input `{suffix}` is too large"))
    })?;
    if input == 0 {
        return Err(AddressParseError::new(
            root_end,
            "sidechain inputs are one-based",
        ));
    }
    Ok(input)
}

/// Parse a control-source tap address.
pub fn parse_tap_address(input: &str) -> Result<ControlTapAddress, AddressParseError> {
    let mut cursor = Cursor::new(input);
    if cursor.rest().is_empty() {
        return cursor.err("empty control-source tap");
    }
    if !cursor.rest().starts_with("clip(") {
        return cursor.err("control-source tap address must be `clip(<clip>).<inst>.out(<sel>)`");
    }
    let clip = cursor.parse_parenthesized_name("clip")?;
    let root_end = cursor.pos;
    let segments = parse_segments(&mut cursor)?;
    if !cursor.rest().is_empty() {
        return cursor.err("unexpected text after control-source tap");
    }
    match segments.as_slice() {
        [RawSegment::Name(instrument) | RawSegment::Quoted(instrument)] => {
            Ok(ControlTapAddress::Clip {
                clip,
                instrument: instrument.clone(),
                output: OutputSelector::Main,
            })
        }
        [
            RawSegment::Name(instrument) | RawSegment::Quoted(instrument),
            RawSegment::Out(output),
        ] => Ok(ControlTapAddress::Clip {
            clip,
            instrument: instrument.clone(),
            output: output.clone(),
        }),
        _ => Err(AddressParseError::new(
            root_end,
            "control-source tap address is `clip(<clip>).<inst>` or `clip(<clip>).<inst>.out(<sel>)`",
        )),
    }
}

/// Format a name with quoting only when the address grammar needs it.
pub fn format_address_name(name: &str) -> String {
    let mut chars = name.chars();
    let bare = chars
        .next()
        .map(|c| c.is_ascii_alphabetic() || c == '_' || c == '/')
        .unwrap_or(false)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-'));
    if bare {
        name.to_string()
    } else {
        format!("\"{}\"", quote_label(name))
    }
}

fn format_output_port_name(name: &str) -> String {
    let bare = !name.is_empty()
        && name != "main"
        && !is_reserved_out_selector(name)
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '/')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-'));
    if bare {
        name.to_string()
    } else {
        format!("\"{}\"", quote_label(name))
    }
}

fn is_reserved_out_selector(name: &str) -> bool {
    match name.strip_prefix("out") {
        Some(digits) => !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()),
        None => false,
    }
}

fn format_route_name(name: &str) -> String {
    format_address_name(name)
}

fn quote_label(label: &str) -> String {
    label.replace('"', "'")
}

impl RouteEntry {
    /// Whether only destination and level are set (the compact route spelling).
    pub fn is_compact(&self) -> bool {
        self.tap == RouteTap::Post
            && self.pan.to_bits() == 0.0_f64.to_bits()
            && self.layout.is_none()
            && self.scope == RouteScope::All
            && self.name.is_none()
    }
}

/// One declared output port used to resolve selector aliases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputPortDeclaration {
    pub number: u32,
    pub name: Option<String>,
}

/// Resolve `main`, `outN` or a unique display name to one port number.
pub fn resolve_output_selector(
    selector: &OutputSelector,
    ports: &[OutputPortDeclaration],
) -> Result<u32, OutputSelectorError> {
    let max_number = ports
        .iter()
        .map(|port| port.number)
        .max()
        .unwrap_or(1)
        .max(1);
    match selector {
        OutputSelector::Main => Ok(1),
        OutputSelector::Output(number) => {
            if *number == 0 || *number > max_number {
                Err(OutputSelectorError::UnknownPort {
                    number: *number,
                    available: ports.iter().map(|port| port.number).collect(),
                })
            } else {
                Ok(*number)
            }
        }
        OutputSelector::Port(name) => {
            let mut matches: Vec<u32> = ports
                .iter()
                .filter(|port| port.name.as_deref() == Some(name.as_str()))
                .map(|port| port.number)
                .collect();
            matches.sort_unstable();
            match matches.as_slice() {
                [number] => Ok(*number),
                [] => Err(OutputSelectorError::UnknownName {
                    name: name.clone(),
                    available: ports.iter().filter_map(|port| port.name.clone()).collect(),
                }),
                numbers => Err(OutputSelectorError::DuplicateName {
                    name: name.clone(),
                    ports: numbers.to_vec(),
                }),
            }
        }
    }
}

/// Why an output selector did not resolve to one declared port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputSelectorError {
    UnknownPort {
        number: u32,
        available: Vec<u32>,
    },
    UnknownName {
        name: String,
        available: Vec<String>,
    },
    DuplicateName {
        name: String,
        ports: Vec<u32>,
    },
}

impl std::fmt::Display for OutputSelectorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownPort { number, available } => write!(
                formatter,
                "output port out{number} is not declared; available numeric ports: {}",
                if available.is_empty() {
                    "none".to_string()
                } else {
                    available
                        .iter()
                        .map(|port| format!("out{port}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ),
            Self::UnknownName { name, available } => write!(
                formatter,
                "unknown output port '{name}'; available names: {}",
                if available.is_empty() {
                    "none".to_string()
                } else {
                    available.join(", ")
                }
            ),
            Self::DuplicateName { name, ports } => write!(
                formatter,
                "output port display name '{name}' is shared by {} ports ({}); duplicate display names require the numeric outN selector",
                ports.len(),
                ports
                    .iter()
                    .map(|port| format!("out{port}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_addresses_round_trip_and_keep_hosted_label_separate_from_id() {
        let cases = [
            "preset(p).filter.cutoff",
            "preset(p).\"Cutoff\"#41",
            "preset(p).out(main).fx(duck).ratio",
            "clip(c).lead.filter.cutoff",
            "clip(c).lead.\"Cutoff\"#41",
            "clip(c).lead.mix.vol",
            "clip(c).lead.mix.pan",
            "clip(c).lead.mix.to(hall)",
            "clip(c).kit.out(kick).mix.vol",
            "clip(c).kit.out(kick).fx(duck).ratio",
            "clip(c).mix.vol",
            "bus(b).vol",
            "bus(b).pan",
            "bus(b).to(master)",
            "bus(b).fx(duck).ratio",
            "master.vol",
            "master.fx1.mix",
        ];
        for text in cases {
            let parsed = parse_address(text).unwrap_or_else(|error| panic!("{text}: {error:?}"));
            assert_eq!(parsed.canonical_text(), text);
            assert_eq!(parse_address(&parsed.canonical_text()).unwrap(), parsed);
        }
    }

    #[test]
    fn reserved_mix_segment_never_binds_to_a_same_named_parameter() {
        let fader = parse_address("clip(c).lead.mix.vol").unwrap();
        let parameter = parse_address("clip(c).lead.vol").unwrap();
        assert_ne!(fader.canonical_identity(), parameter.canonical_identity());
        let hosted = parse_address("clip(c).lead.\"mix.vol\"#41").unwrap();
        assert_ne!(fader.canonical_identity(), hosted.canonical_identity());
        let error = parse_address("clip(c).lead.mix.wobble").unwrap_err();
        assert!(error.message.contains("reserved segment"));
    }

    #[test]
    fn hosted_identity_ignores_display_label() {
        let a = parse_address("preset(p).\"Cutoff\"#41").unwrap();
        let b = parse_address("preset(p).\"Frequency\"#41").unwrap();
        assert_ne!(a, b);
        assert_eq!(a.canonical_identity(), b.canonical_identity());
    }

    #[test]
    fn route_destinations_parse_shorthand_and_sidechain_receivers() {
        for (text, expected) in [
            ("master", RouteDestination::Master),
            ("glue", RouteDestination::Bus("glue".into())),
            ("bus(glue)", RouteDestination::Bus("glue".into())),
        ] {
            assert_eq!(parse_route_destination(text).unwrap(), expected, "{text}");
        }
        let side = parse_route_destination("glue.fx(duck).sidechain1").unwrap();
        assert_eq!(side.canonical_text(), "bus(glue).fx(duck).sidechain1");
        assert_eq!(
            parse_route_destination("bus(glue).fx1.sidechain1").unwrap(),
            parse_route_destination("glue.fx1.sidechain1").unwrap()
        );
        let clip = parse_route_destination("clip(c).kit.out(kick).fx(duck).sidechain1").unwrap();
        assert_eq!(
            clip.canonical_text(),
            "clip(c).kit.out(kick).fx(duck).sidechain1"
        );
        assert!(parse_route_destination("preset(p)").is_err());
        assert!(parse_route_destination("bus(b).fx1.sidechain0").is_err());
    }

    #[test]
    fn unicode_malformed_addresses_fail_without_panicking() {
        for input in [
            "clip(😀",
            "clip(c).\u{1f3b9}.mix.vol",
            "preset(\"unterminated)",
            "bus(b).\"Label\"#",
            "master.",
            "clip(c).lead.out(😀).mix.vol",
        ] {
            let error = parse_address(input).unwrap_err();
            assert!(error.byte_offset <= input.len());
        }
        assert!(parse_address("clip(c).🎹.filter.cutoff").is_err());
        assert!(parse_address("clip(\"🎹\").lead.filter.cutoff").is_ok());
    }
}
