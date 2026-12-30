//! Typed addresses, route destinations and route map values.
//!
//! Automation targets, control-link targets, control-source taps and route
//! destinations share one grammar. Mixer controls live under the reserved
//! `mix` segment, and hosted parameters bind by native id while their label
//! remains display-only.

use serde::{Deserialize, Serialize};

/// Validated dotted schema path of a built-in parameter.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct SchemaPath(Vec<String>);

impl SchemaPath {
    /// Validate and construct a built-in parameter path that is safe directly
    /// after an instrument selector.
    pub fn new(parts: Vec<String>) -> Result<Self, SchemaPathError> {
        if parts.is_empty() || parts.iter().any(|part| part.is_empty()) {
            return Err(SchemaPathError::Empty);
        }
        let first = parts[0].as_str();
        if first == "mix" || is_fx_position_word(first) {
            return Err(SchemaPathError::ReservedSegment {
                segment: first.to_string(),
            });
        }
        Ok(Self(parts))
    }

    /// Construct a path that follows an effect or root selector, where the
    /// reserved-segment restriction does not apply.
    pub fn after_effect(parts: Vec<String>) -> Result<Self, SchemaPathError> {
        if parts.is_empty() || parts.iter().any(|part| part.is_empty()) {
            return Err(SchemaPathError::Empty);
        }
        Ok(Self(parts))
    }

    /// Path segments.
    pub fn parts(&self) -> &[String] {
        &self.0
    }

    /// Dotted spelling.
    pub fn joined(&self) -> String {
        self.0.join(".")
    }
}

impl TryFrom<Vec<String>> for SchemaPath {
    type Error = SchemaPathError;

    fn try_from(value: Vec<String>) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<SchemaPath> for Vec<String> {
    fn from(value: SchemaPath) -> Self {
        value.0
    }
}

/// Why a schema path could not be constructed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaPathError {
    Empty,
    ReservedSegment { segment: String },
}

impl std::fmt::Display for SchemaPathError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => formatter.write_str("parameter path is empty"),
            Self::ReservedSegment { segment } => write!(
                formatter,
                "parameter path segment `{segment}` collides with a reserved address segment; use the hosted `\"Label\"#<id>` form"
            ),
        }
    }
}

impl std::error::Error for SchemaPathError {}

/// One parameter target: built-in schema path or hosted `"Label"#id`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum ParameterIdentity {
    /// Dotted schema path of a built-in parameter, for example `filter.cutoff`.
    SchemaPath(
        #[serde(deserialize_with = "deserialize_parameter_path")]
        #[cfg_attr(feature = "json-schema", schemars(with = "Vec<String>"))]
        SchemaPath,
    ),
    /// Hosted plugin parameter. `label` is display-only; `id` binds.
    Hosted { label: String, id: u32 },
}

// A parameter in an insert or preset can itself be named "mix". Only
// direct instrument addresses reserve mixer and insert segments.
fn deserialize_parameter_path<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<SchemaPath, D::Error> {
    SchemaPath::after_effect(Vec::<String>::deserialize(d)?).map_err(serde::de::Error::custom)
}

fn deserialize_instrument_parameter<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<ParameterIdentity, D::Error> {
    let value = ParameterIdentity::deserialize(d)?;
    if let ParameterIdentity::SchemaPath(path) = &value {
        SchemaPath::new(path.parts().to_vec()).map_err(serde::de::Error::custom)?;
    }
    Ok(value)
}

impl ParameterIdentity {
    /// Canonical spelling.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::SchemaPath(path) => path.joined(),
            Self::Hosted { label, id } => format!("\"{}\"#{id}", quote_label(label)),
        }
    }

    /// Schema path text for a built-in parameter; hosted parameters bind by id.
    pub fn schema_path(&self) -> Option<&[String]> {
        match self {
            Self::SchemaPath(path) => Some(path.parts()),
            Self::Hosted { .. } => None,
        }
    }

    /// True when this is a hosted parameter.
    pub fn is_hosted(&self) -> bool {
        matches!(self, Self::Hosted { .. })
    }

    /// Canonical parameter identity for comparisons: built-in paths keep their
    /// dotted spelling and hosted parameters keep only their bound id.
    pub fn canonical_parameter(&self) -> CanonicalParameter {
        match self {
            Self::SchemaPath(path) => CanonicalParameter::Schema(path.joined()),
            Self::Hosted { id, .. } => CanonicalParameter::Hosted(*id),
        }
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

    /// Legacy `<effect>` spelling the existing engine helpers understand.
    pub fn legacy_text(&self) -> String {
        match self {
            Self::Position(index) => format!("fx{index}"),
            Self::Label(label) => format!("fx({label})"),
        }
    }

    /// Canonical selector for comparisons before chain resolution.
    pub fn canonical_effect(&self) -> CanonicalEffect {
        match self {
            Self::Position(index) => CanonicalEffect::Position(*index),
            Self::Label(label) => CanonicalEffect::Label(label.clone()),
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
    /// Parse a selector argument with the same rules as an authored output.
    pub fn parse_argument(argument: &str) -> Result<Self, AddressParseError> {
        let text = format!("out({argument})");
        let mut cursor = Cursor::new(&text);
        let output = cursor.parse_output_selector()?;
        check_trailing(&cursor)?;
        Ok(output)
    }

    /// True for selectors that denote the main output port.
    pub fn is_main_port(&self) -> bool {
        matches!(self, Self::Main | Self::Output(1))
    }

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
}

/// Mixer control under the reserved `mix` segment.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum MixControl {
    Vol,
    Pan,
    To { destination: String },
}

impl MixControl {
    /// Canonical spelling after `mix.`.
    pub fn canonical_text(&self) -> String {
        match self {
            Self::Vol => "vol".to_string(),
            Self::Pan => "pan".to_string(),
            Self::To { destination } => {
                format!("to({})", format_address_name(destination))
            }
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
        #[serde(deserialize_with = "deserialize_instrument_parameter")]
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
                format_instrument_segment(instrument),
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
                    text.push_str(&format_instrument_segment(instrument));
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
                format_instrument_segment(instrument),
                output.canonical_text(),
                effect.canonical_text(),
                parameter.canonical_text()
            ),
            Self::BusMix { bus, control } => {
                format!(
                    "bus({}).{}",
                    format_address_name(bus),
                    control.canonical_text()
                )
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
            | Self::ClipMix { clip, .. }
            | Self::ClipOutputEffect { clip, .. } => Some(clip),
            _ => None,
        }
    }

    /// True for a local instrument sound parameter on a clip, which is the
    /// domain that owns preset inheritance. Mixer controls stay in the output
    /// domain and never switch preset ownership.
    pub fn is_local_sound_parameter(&self) -> bool {
        matches!(self, Self::ClipParameter { .. })
    }

    /// Target parameter identity when the address names one parameter.
    pub fn parameter_identity(&self) -> Option<&ParameterIdentity> {
        match self {
            Self::PresetParameter { parameter, .. }
            | Self::PresetOutputEffect { parameter, .. }
            | Self::ClipParameter { parameter, .. }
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
            | Self::ClipOutputEffect { effect, .. }
            | Self::BusEffect { effect, .. }
            | Self::MasterEffect { effect, .. } => Some(effect),
            _ => None,
        }
    }

    /// Output selector when this address selects a clip or preset output port.
    pub fn output_selector(&self) -> Option<&OutputSelector> {
        match self {
            Self::PresetOutputEffect { output, .. }
            | Self::ClipMix {
                output: Some(output),
                ..
            }
            | Self::ClipOutputEffect { output, .. } => Some(output),
            _ => None,
        }
    }

    /// True when the address selects a non-main output port, which the engine
    /// does not resolve yet.
    pub fn selects_non_main_output(&self) -> bool {
        self.output_selector()
            .is_some_and(|selector| !selector.is_main_port())
    }

    /// Owner bus name for a bus target.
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

    /// Mutable effect selector when this address names an effect parameter.
    pub fn effect_selector_mut(&mut self) -> Option<&mut EffectSelector> {
        match self {
            Self::PresetOutputEffect { effect, .. }
            | Self::ClipOutputEffect { effect, .. }
            | Self::BusEffect { effect, .. }
            | Self::MasterEffect { effect, .. } => Some(effect),
            _ => None,
        }
    }

    /// Rewrite a positional `fxN` selector after one effect moves from `from`
    /// to `to` (zero-based indices). A labelled selector keeps its identity.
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

    /// Typed canonical identity before effect-chain and port-catalog resolution.
    pub fn canonical_target(&self) -> CanonicalTarget {
        self.canonical_target_with_ports(None)
            .expect("unresolved output selector cannot fail without a port catalog")
    }

    /// Typed canonical identity with optional declared output ports.
    pub fn canonical_target_with_ports(
        &self,
        ports: Option<&[OutputPortDeclaration]>,
    ) -> Result<CanonicalTarget, OutputSelectorError> {
        self.canonical_target_using(|selector| match ports {
            Some(ports) => resolve_output_selector(selector, ports).map(CanonicalOutput::Port),
            None => Ok(output_canonical(selector)),
        })
    }

    pub(crate) fn canonical_target_using<E>(
        &self,
        resolve_output: impl Fn(&OutputSelector) -> Result<CanonicalOutput, E>,
    ) -> Result<CanonicalTarget, E> {
        match self {
            Self::PresetParameter { preset, parameter } => Ok(CanonicalTarget {
                owner: CanonicalOwner::Preset(preset.clone()),
                output: CanonicalOutput::Port(1),
                point: CanonicalPoint::InstrumentParameter {
                    parameter: parameter.canonical_parameter(),
                },
            }),
            Self::PresetOutputEffect {
                preset,
                output,
                effect,
                parameter,
            } => Ok(CanonicalTarget {
                owner: CanonicalOwner::Preset(preset.clone()),
                output: resolve_output(output)?,
                point: CanonicalPoint::EffectParameter {
                    effect: effect.canonical_effect(),
                    parameter: parameter.canonical_parameter(),
                },
            }),
            Self::ClipParameter {
                clip,
                instrument,
                parameter,
            } => Ok(CanonicalTarget {
                owner: CanonicalOwner::Clip {
                    clip: clip.clone(),
                    instrument: Some(instrument.clone()),
                },
                output: CanonicalOutput::Port(1),
                point: CanonicalPoint::InstrumentParameter {
                    parameter: parameter.canonical_parameter(),
                },
            }),
            Self::ClipMix {
                clip,
                instrument,
                output,
                control,
            } => {
                let output = match output {
                    Some(output) => resolve_output(output)?,
                    None if instrument.is_some() => resolve_output(&OutputSelector::Main)?,
                    None => CanonicalOutput::Port(1),
                };
                Ok(CanonicalTarget {
                    owner: CanonicalOwner::Clip {
                        clip: clip.clone(),
                        instrument: instrument.clone(),
                    },
                    output,
                    point: CanonicalPoint::Mix(mix_canonical(control)),
                })
            }
            Self::ClipOutputEffect {
                clip,
                instrument,
                output,
                effect,
                parameter,
            } => Ok(CanonicalTarget {
                owner: CanonicalOwner::Clip {
                    clip: clip.clone(),
                    instrument: Some(instrument.clone()),
                },
                output: resolve_output(output)?,
                point: CanonicalPoint::EffectParameter {
                    effect: effect.canonical_effect(),
                    parameter: parameter.canonical_parameter(),
                },
            }),
            Self::BusMix { bus, control } => Ok(CanonicalTarget {
                owner: CanonicalOwner::Bus(bus.clone()),
                output: CanonicalOutput::Port(1),
                point: CanonicalPoint::Mix(mix_canonical(control)),
            }),
            Self::BusEffect {
                bus,
                effect,
                parameter,
            } => Ok(CanonicalTarget {
                owner: CanonicalOwner::Bus(bus.clone()),
                output: CanonicalOutput::Port(1),
                point: CanonicalPoint::EffectParameter {
                    effect: effect.canonical_effect(),
                    parameter: parameter.canonical_parameter(),
                },
            }),
            Self::MasterMix { control } => Ok(CanonicalTarget {
                owner: CanonicalOwner::Master,
                output: CanonicalOutput::Port(1),
                point: CanonicalPoint::MasterMix(control.clone()),
            }),
            Self::MasterEffect { effect, parameter } => Ok(CanonicalTarget {
                owner: CanonicalOwner::Master,
                output: CanonicalOutput::Port(1),
                point: CanonicalPoint::EffectParameter {
                    effect: effect.canonical_effect(),
                    parameter: parameter.canonical_parameter(),
                },
            }),
        }
    }

    /// Projection `(owner, legacy parameter)` for engine readers that still
    /// consume the old track/param shape.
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
                MixControl::To { destination } => (bus.clone(), format!("mix.to({destination})")),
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

fn mix_canonical(control: &MixControl) -> MixCanonical {
    match control {
        MixControl::Vol => MixCanonical::Vol,
        MixControl::Pan => MixCanonical::Pan,
        MixControl::To { destination } => MixCanonical::To(destination.clone()),
    }
}

pub(crate) fn output_canonical(selector: &OutputSelector) -> CanonicalOutput {
    match selector {
        OutputSelector::Main => CanonicalOutput::Port(1),
        OutputSelector::Output(index) => CanonicalOutput::Port(*index),
        OutputSelector::Port(name) => CanonicalOutput::Named(name.clone()),
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.canonical_text())
    }
}

/// Typed canonical identity of one resolved address target.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CanonicalTarget {
    pub owner: CanonicalOwner,
    pub output: CanonicalOutput,
    pub point: CanonicalPoint,
}

impl CanonicalTarget {
    /// True when this target is local instrument sound automation; mixer
    /// controls and shared/preset targets belong to other domains.
    pub fn is_local_sound_parameter(&self) -> bool {
        matches!(
            (&self.owner, &self.point),
            (
                CanonicalOwner::Clip { .. },
                CanonicalPoint::InstrumentParameter { .. }
            ) | (
                CanonicalOwner::Track(_),
                CanonicalPoint::LegacyControlLane { .. }
            )
        )
    }
}

/// Resolved owner of a target.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CanonicalOwner {
    Preset(String),
    Clip {
        clip: String,
        instrument: Option<String>,
    },
    Bus(String),
    Master,
    Track(String),
    Pattern(String),
}

/// Resolved output port identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CanonicalOutput {
    Port(u32),
    Named(String),
}

/// Resolved target point.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CanonicalPoint {
    EffectParameter {
        effect: CanonicalEffect,
        parameter: CanonicalParameter,
    },
    InstrumentParameter {
        parameter: CanonicalParameter,
    },
    Mix(MixCanonical),
    MasterMix(MasterControl),
    LegacyControlLane {
        parameter: String,
    },
}

/// Effect identity before or after chain resolution.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CanonicalEffect {
    Resolved(usize),
    Position(usize),
    Label(String),
}

/// Parameter identity after resolving the receiving device.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CanonicalParameter {
    Schema(String),
    Hosted(u32),
    Controller(u8),
    Legacy(String),
}

/// Mixer control identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MixCanonical {
    Vol,
    Pan,
    To(String),
}

/// The owner side of a sidechain receiver.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum SidechainOwner {
    Master,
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
                    SidechainOwner::Master => "master".into(),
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
                        format_instrument_segment(instrument),
                        output.canonical_text()
                    ),
                };
                format!("{head}.{}.sidechain{input}", effect.canonical_text())
            }
        }
    }

    /// Canonical destination identity before effect-chain resolution.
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
                    SidechainOwner::Master => "master".into(),
                    SidechainOwner::Bus(name) => format!("bus:{name}"),
                    SidechainOwner::Clip {
                        clip,
                        instrument,
                        output,
                    } => format!("clip:{clip}|inst:{instrument}|{}", output.canonical_text()),
                };
                format!(
                    "{owner}|effect:{}|sidechain:{input}",
                    effect.canonical_text()
                )
            }
        }
    }
}

/// Canonical identity of one route destination after optional effect-chain resolution.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CanonicalRouteDestination {
    Master,
    Bus(String),
    Sidechain {
        owner: CanonicalSidechainOwner,
        effect: CanonicalEffect,
        input: u32,
    },
}

/// Canonical owner of a sidechain receiver.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CanonicalSidechainOwner {
    Master,
    Bus(String),
    Clip {
        clip: String,
        instrument: String,
        output: OutputSelector,
    },
}

impl RouteDestination {
    /// Typed canonical destination before resolving an effect label or position.
    pub fn canonical_destination(&self) -> CanonicalRouteDestination {
        match self {
            Self::Master => CanonicalRouteDestination::Master,
            Self::Bus(name) => CanonicalRouteDestination::Bus(name.clone()),
            Self::Sidechain {
                owner,
                effect,
                input,
            } => {
                let owner = match owner {
                    SidechainOwner::Master => CanonicalSidechainOwner::Master,
                    SidechainOwner::Bus(name) => CanonicalSidechainOwner::Bus(name.clone()),
                    SidechainOwner::Clip {
                        clip,
                        instrument,
                        output,
                    } => CanonicalSidechainOwner::Clip {
                        clip: clip.clone(),
                        instrument: instrument.clone(),
                        output: output.clone(),
                    },
                };
                CanonicalRouteDestination::Sidechain {
                    owner,
                    effect: effect.canonical_effect(),
                    input: *input,
                }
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
                format_instrument_segment(instrument),
                output.canonical_text()
            ),
        }
    }

    /// Clip name this tap reads.
    pub fn clip_name(&self) -> &str {
        match self {
            Self::Clip { clip, .. } => clip,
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
    /// A plain route to a bus or master destination name.
    pub fn plain_name(name: &str) -> Self {
        Self::plain(if name == "master" {
            RouteDestination::Master
        } else {
            RouteDestination::Bus(name.to_string())
        })
    }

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

    /// Whether the compact level-only spelling is enough.
    pub fn is_compact(&self) -> bool {
        self.tap == RouteTap::Post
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

/// Kinds of semantic address-resolution failure.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AddressErrorKind {
    UnknownPreset,
    UnknownBus,
    UnknownClip,
    UnknownEffect,
    EffectLabelMissing,
    EffectLabelAmbiguous,
    EffectPositionOutOfRange,
    ParameterNotDeclared,
    ParameterInvalid,
    HostedParameterOnBuiltin,
    EmptyParameter,
    OutputSelectorUndefined,
    SidechainInputUnavailable,
    RouteTargetUnknown,
    RouteTargetAmbiguous,
    LegacyControlLinkRowReplaced,
    ClipTargetUnresolved,
}

impl std::fmt::Display for AddressErrorKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::UnknownPreset => "unknown preset",
            Self::UnknownBus => "unknown bus",
            Self::UnknownClip => "unknown clip",
            Self::UnknownEffect => "unknown effect",
            Self::EffectLabelMissing => "unknown effect label",
            Self::EffectLabelAmbiguous => "ambiguous effect label",
            Self::EffectPositionOutOfRange => "effect position out of range",
            Self::ParameterNotDeclared => "parameter not declared",
            Self::ParameterInvalid => "parameter is not automatable",
            Self::HostedParameterOnBuiltin => "hosted parameter on built-in effect",
            Self::EmptyParameter => "empty parameter",
            Self::OutputSelectorUndefined => "output port is not declared",
            Self::SidechainInputUnavailable => "sidechain input unavailable",
            Self::RouteTargetUnknown => "route target not found",
            Self::RouteTargetAmbiguous => "route target is ambiguous",
            Self::LegacyControlLinkRowReplaced => "legacy control-link row is replaced",
            Self::ClipTargetUnresolved => "clip target cannot be resolved yet",
        };
        formatter.write_str(text)
    }
}

/// Kinds of address parse failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum AddressParseErrorKind {
    EmptyAddress,
    UnknownRoot,
    ExpectedName,
    UnterminatedQuote,
    ExpectedSegment,
    UnexpectedText,
    NumberTooLarge,
    ZeroBasedIndex,
    UnsupportedOutputNumber,
    InvalidOutputSelector,
    EffectSelectorSyntax,
    ReservedMixSegment,
    UndefinedClipEffect,
    PresetEffectRequiresOutput,
    ClipNeedsInstrument,
    OutMustFollowInstrument,
    ToBelongsToMix,
    NamedRouteNotDefined,
    BusAddressShape,
    MasterNoPan,
    MasterAddressShape,
    EmptyParameter,
    HostedParameterNotFinal,
    QuotedSchemaSegment,
    ReservedSchemaSegment,
    SidechainSuffixInvalid,
    RouteDestinationShape,
    PresetNotRouteDestination,
    ClipRouteNeedsOutputFx,
    TapAddressShape,
}

impl AddressParseErrorKind {
    fn describe(&self) -> &'static str {
        match self {
            Self::EmptyAddress => "empty address",
            Self::UnknownRoot => "unknown address root",
            Self::ExpectedName => "expected a name",
            Self::UnterminatedQuote => "unterminated quoted name",
            Self::ExpectedSegment => "expected an address segment after `.`",
            Self::UnexpectedText => "unexpected trailing text",
            Self::NumberTooLarge => "number is too large",
            Self::ZeroBasedIndex => "indices are one-based",
            Self::UnsupportedOutputNumber => "output selectors use outN or a port name",
            Self::InvalidOutputSelector => "invalid output selector",
            Self::EffectSelectorSyntax => "effect selector needs fxN or fx(label)",
            Self::ReservedMixSegment => "reserved mixer segment",
            Self::UndefinedClipEffect => {
                "effect parameters after an instrument need an output selector"
            }
            Self::PresetEffectRequiresOutput => {
                "preset effects are addressed through an output selector"
            }
            Self::ClipNeedsInstrument => "clip address needs an instrument",
            Self::OutMustFollowInstrument => "out(<sel>) must follow an instrument",
            Self::ToBelongsToMix => "to(<bus>) belongs under mix",
            Self::NamedRouteNotDefined => "named route targets are not defined",
            Self::BusAddressShape => "bus address shape is invalid",
            Self::MasterNoPan => "master has no pan control",
            Self::MasterAddressShape => "master address shape is invalid",
            Self::EmptyParameter => "parameter path is empty",
            Self::HostedParameterNotFinal => "hosted parameter must be the final segment",
            Self::QuotedSchemaSegment => "quoted segment is not a schema path",
            Self::ReservedSchemaSegment => "schema path collides with a reserved segment",
            Self::SidechainSuffixInvalid => "expected sidechainN",
            Self::RouteDestinationShape => "route destination shape is invalid",
            Self::PresetNotRouteDestination => "preset is not a route destination",
            Self::ClipRouteNeedsOutputFx => "clip route destination needs an output-FX receiver",
            Self::TapAddressShape => "control-source tap shape is invalid",
        }
    }
}

/// A parse failure located by byte offset in the address token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressParseError {
    pub byte_offset: usize,
    pub kind: AddressParseErrorKind,
    pub message: String,
}

impl AddressParseError {
    fn new(kind: AddressParseErrorKind, byte_offset: usize, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        let message = if detail.is_empty() {
            kind.describe().to_string()
        } else {
            format!("{}: {detail}", kind.describe())
        };
        Self {
            byte_offset,
            kind,
            message,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SegmentKind {
    Name(String),
    Quoted(String),
    Hosted { label: String, id: u32 },
    Out(OutputSelector),
    Effect(EffectSelector),
    To(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Segment {
    start: usize,
    kind: SegmentKind,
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

    fn err<T>(
        &self,
        kind: AddressParseErrorKind,
        detail: impl Into<String>,
    ) -> Result<T, AddressParseError> {
        Err(AddressParseError::new(kind, self.pos, detail))
    }

    fn expect(
        &mut self,
        expected: char,
        kind: AddressParseErrorKind,
        context: &str,
    ) -> Result<(), AddressParseError> {
        if self.eat(expected) {
            Ok(())
        } else {
            self.err(kind, format!("expected `{expected}` {context}"))
        }
    }

    fn parse_quoted(&mut self) -> Result<String, AddressParseError> {
        let start = self.pos;
        self.expect(
            '"',
            AddressParseErrorKind::ExpectedName,
            "to open a quoted name",
        )?;
        let mut value = String::new();
        loop {
            match self.peek() {
                Some('"') => {
                    self.pos += 1;
                    return Ok(value);
                }
                Some('\n' | '\r') | None => {
                    return Err(AddressParseError::new(
                        AddressParseErrorKind::UnterminatedQuote,
                        start,
                        "",
                    ));
                }
                Some(ch) => {
                    self.bump();
                    if ch == '\\' && matches!(self.peek(), Some('"' | '\\')) {
                        value.push(self.bump().expect("peeked escape"));
                    } else {
                        value.push(ch)
                    }
                }
            }
        }
    }

    fn parse_word(&mut self) -> Result<String, AddressParseError> {
        let start = self.pos;
        if !matches!(self.peek(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '/') {
            return self.err(AddressParseErrorKind::ExpectedName, "");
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
            return self.err(
                AddressParseErrorKind::ExpectedName,
                format!("expected a number {context}"),
            );
        }
        let raw = &self.text[start..self.pos];
        raw.parse::<u32>().map_err(|_| {
            AddressParseError::new(
                AddressParseErrorKind::NumberTooLarge,
                start,
                format!("number `{raw}` is too large {context}"),
            )
        })
    }

    fn parse_parenthesized_name(&mut self, opener: &str) -> Result<String, AddressParseError> {
        self.pos += opener.len();
        self.expect(
            '(',
            AddressParseErrorKind::ExpectedName,
            &format!("after `{opener}`"),
        )?;
        let (name, _) = self.parse_name_token()?;
        self.expect(
            ')',
            AddressParseErrorKind::ExpectedName,
            &format!("to close `{opener}(...)`"),
        )?;
        Ok(name)
    }

    fn parse_output_selector(&mut self) -> Result<OutputSelector, AddressParseError> {
        self.pos += 3;
        self.expect(
            '(',
            AddressParseErrorKind::InvalidOutputSelector,
            "after `out`",
        )?;
        if self.peek() == Some('"') {
            let name = self.parse_quoted()?;
            self.expect(
                ')',
                AddressParseErrorKind::InvalidOutputSelector,
                "to close `out(...)`",
            )?;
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
                AddressParseErrorKind::InvalidOutputSelector,
                start,
                "`out(...)` needs `main`, `outN` or a port name",
            ));
        }
        self.expect(
            ')',
            AddressParseErrorKind::InvalidOutputSelector,
            "to close `out(...)`",
        )?;
        if token == "main" {
            return Ok(OutputSelector::Main);
        }
        if let Some(digits) = token.strip_prefix("out")
            && !digits.is_empty()
            && digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            let index = digits.parse::<u32>().map_err(|_| {
                AddressParseError::new(
                    AddressParseErrorKind::NumberTooLarge,
                    start,
                    format!("output selector `{token}` is too large"),
                )
            })?;
            if index == 0 {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::ZeroBasedIndex,
                    start,
                    "output port numbers are one-based",
                ));
            }
            return Ok(OutputSelector::Output(index));
        }
        if token.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(AddressParseError::new(
                AddressParseErrorKind::UnsupportedOutputNumber,
                start,
                format!("write `out(outN)`, not `out({token})`"),
            ));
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
                AddressParseErrorKind::InvalidOutputSelector,
                start,
                format!("invalid output selector `{token}`"),
            ));
        }
        Ok(OutputSelector::Port(token.to_string()))
    }

    fn parse_fx_selector(&mut self) -> Result<EffectSelector, AddressParseError> {
        let start = self.pos;
        self.pos += 2;
        if self.eat('(') {
            let (name, _) = self.parse_name_token()?;
            self.expect(
                ')',
                AddressParseErrorKind::EffectSelectorSyntax,
                "to close `fx(...)`",
            )?;
            return Ok(EffectSelector::Label(name));
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
        }
        if self.pos == digits_start {
            self.pos = start;
            return self.err(AddressParseErrorKind::EffectSelectorSyntax, "");
        }
        let raw = &self.text[digits_start..self.pos];
        let index = raw.parse::<usize>().map_err(|_| {
            AddressParseError::new(
                AddressParseErrorKind::NumberTooLarge,
                start,
                format!("effect selector `fx{raw}` is too large"),
            )
        })?;
        if index == 0 {
            return Err(AddressParseError::new(
                AddressParseErrorKind::ZeroBasedIndex,
                start,
                "effect numbers are one-based",
            ));
        }
        Ok(EffectSelector::Position(index))
    }

    fn parse_to_segment(&mut self) -> Result<String, AddressParseError> {
        self.pos += 2;
        self.expect('(', AddressParseErrorKind::ExpectedName, "after `to`")?;
        let (destination, _) = self.parse_name_token()?;
        if self.peek() == Some('#') {
            let offset = self.pos;
            return Err(AddressParseError::new(
                AddressParseErrorKind::NamedRouteNotDefined,
                offset,
                "write `to(<bus>)`; named route targets are undefined",
            ));
        }
        self.expect(
            ')',
            AddressParseErrorKind::RouteDestinationShape,
            "to close `to(...)`",
        )?;
        Ok(destination)
    }
}

fn parse_segments(cursor: &mut Cursor<'_>) -> Result<Vec<Segment>, AddressParseError> {
    let mut segments = Vec::new();
    while cursor.eat('.') {
        let start = cursor.pos;
        if cursor.peek() == Some('"') {
            let label = cursor.parse_quoted()?;
            let kind = if cursor.eat('#') {
                let id = cursor.parse_digits("after `#`")?;
                SegmentKind::Hosted { label, id }
            } else {
                SegmentKind::Quoted(label)
            };
            segments.push(Segment { start, kind });
            continue;
        }
        let rest = cursor.rest();
        if rest.starts_with("out(") {
            let selector = cursor.parse_output_selector()?;
            segments.push(Segment {
                start,
                kind: SegmentKind::Out(selector),
            });
            continue;
        }
        if rest.starts_with("fx(") {
            let selector = cursor.parse_fx_selector()?;
            segments.push(Segment {
                start,
                kind: SegmentKind::Effect(selector),
            });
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
                segments.push(Segment {
                    start,
                    kind: SegmentKind::Effect(selector),
                });
                continue;
            }
        }
        if rest.starts_with("to(") {
            let destination = cursor.parse_to_segment()?;
            segments.push(Segment {
                start,
                kind: SegmentKind::To(destination),
            });
            continue;
        }
        // A schema family may have an interior numeric index. Keep root and
        // instrument names on the word grammar and verify the whole key below.
        let word = if !segments.is_empty() && cursor.peek().is_some_and(|c| c.is_ascii_digit()) {
            while cursor.peek().is_some_and(|c| c.is_ascii_digit()) {
                cursor.bump();
            }
            cursor.text[start..cursor.pos].to_owned()
        } else {
            cursor.parse_word().map_err(|_| {
                AddressParseError::new(AddressParseErrorKind::ExpectedSegment, start, "")
            })?
        };
        segments.push(Segment {
            start,
            kind: SegmentKind::Name(word),
        });
    }
    Ok(segments)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParameterContext {
    Instrument,
    AfterSelector,
}

fn parse_parameter(
    segments: &[Segment],
    fallback: usize,
    context: ParameterContext,
) -> Result<ParameterIdentity, AddressParseError> {
    if segments.is_empty() {
        return Err(AddressParseError::new(
            AddressParseErrorKind::EmptyParameter,
            fallback,
            "",
        ));
    }
    if let [segment] = segments
        && let SegmentKind::Hosted { label, id } = &segment.kind
    {
        return Ok(ParameterIdentity::Hosted {
            label: label.clone(),
            id: *id,
        });
    }
    if let Some(segment) = segments
        .iter()
        .find(|segment| matches!(segment.kind, SegmentKind::Hosted { .. }))
    {
        return Err(AddressParseError::new(
            AddressParseErrorKind::HostedParameterNotFinal,
            segment.start,
            "",
        ));
    }
    let mut parts = Vec::with_capacity(segments.len());
    for segment in segments {
        match &segment.kind {
            SegmentKind::Name(part) => parts.push(part.clone()),
            SegmentKind::Quoted(name) => {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::QuotedSchemaSegment,
                    segment.start,
                    format!("write a built-in dotted path or hosted `\"{name}\"#<id>`"),
                ));
            }
            SegmentKind::Hosted { .. } => unreachable!("handled above"),
            SegmentKind::Out(_) | SegmentKind::Effect(_) | SegmentKind::To(_) => {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::ReservedMixSegment,
                    segment.start,
                    "unexpected reserved segment in parameter path",
                ));
            }
        }
    }
    if let Some(i) = parts
        .iter()
        .position(|part| part.starts_with(|c: char| c.is_ascii_digit()))
        && oc_device_schema::synth::find_family(&parts.join(".")).is_none()
    {
        return Err(AddressParseError::new(
            AddressParseErrorKind::ExpectedSegment,
            segments[i].start,
            "expected an indexed schema parameter",
        ));
    }
    let path = match context {
        ParameterContext::Instrument => SchemaPath::new(parts),
        ParameterContext::AfterSelector => SchemaPath::after_effect(parts),
    };
    path.map(ParameterIdentity::SchemaPath).map_err(|error| {
        let kind = match error {
            SchemaPathError::Empty => AddressParseErrorKind::EmptyParameter,
            SchemaPathError::ReservedSegment { .. } => AddressParseErrorKind::ReservedSchemaSegment,
        };
        AddressParseError::new(kind, segments[0].start, error.to_string())
    })
}

fn parse_mix_control(
    segments: &[Segment],
    fallback: usize,
) -> Result<MixControl, AddressParseError> {
    match segments {
        [
            Segment {
                kind: SegmentKind::Name(word),
                ..
            },
        ] if word == "vol" => Ok(MixControl::Vol),
        [
            Segment {
                kind: SegmentKind::Name(word),
                ..
            },
        ] if word == "pan" => Ok(MixControl::Pan),
        [segment] => match &segment.kind {
            SegmentKind::To(destination) => Ok(MixControl::To {
                destination: destination.clone(),
            }),
            _ => Err(AddressParseError::new(
                AddressParseErrorKind::ReservedMixSegment,
                segment.start,
                "use `vol`, `pan` or `to(<bus>)`; a colliding parameter uses `\"Label\"#<id>`",
            )),
        },
        [] => Err(AddressParseError::new(
            AddressParseErrorKind::ReservedMixSegment,
            fallback,
            "`mix` needs `vol`, `pan` or `to(<bus>)`",
        )),
        segments => Err(AddressParseError::new(
            AddressParseErrorKind::ReservedMixSegment,
            segments[0].start,
            "use `vol`, `pan` or `to(<bus>)`; a colliding parameter uses `\"Label\"#<id>`",
        )),
    }
}

fn is_fx_position_word(word: &str) -> bool {
    word.strip_prefix("fx").is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// Read the selector token shared by a port entry and an address.
pub(crate) fn port_selector(input: &str) -> Result<OutputSelector, AddressParseError> {
    let wrapped = format!("out({input})");
    let mut cursor = Cursor::new(&wrapped);
    let result = cursor.parse_output_selector()?;
    check_trailing(&cursor)?;
    Ok(result)
}

/// Read a schema path or a native parameter identity without an owner.
pub(crate) fn parameter_identity(input: &str) -> Result<ParameterIdentity, AddressParseError> {
    let suffix = format!(".{input}");
    let mut cursor = Cursor::new(&suffix);
    let segments = parse_segments(&mut cursor)?;
    check_trailing(&cursor)?;
    parse_parameter(&segments, 0, ParameterContext::AfterSelector)
}

/// Parse one typed address. The input is the whole address token.
pub fn parse_address(input: &str) -> Result<Address, AddressParseError> {
    let mut cursor = Cursor::new(input);
    if cursor.rest().is_empty() {
        return Err(AddressParseError::new(
            AddressParseErrorKind::EmptyAddress,
            0,
            "",
        ));
    }
    if cursor.rest().starts_with("preset(") {
        let preset = cursor.parse_parenthesized_name("preset")?;
        let segments = parse_segments(&mut cursor)?;
        check_trailing(&cursor)?;
        classify_preset(preset, segments)
    } else if cursor.rest().starts_with("clip(") {
        let clip = cursor.parse_parenthesized_name("clip")?;
        let segments = parse_segments(&mut cursor)?;
        check_trailing(&cursor)?;
        classify_clip(clip, &segments)
    } else if cursor.rest().starts_with("bus(") {
        let bus = cursor.parse_parenthesized_name("bus")?;
        let segments = parse_segments(&mut cursor)?;
        check_trailing(&cursor)?;
        classify_bus(bus, &segments)
    } else if cursor.rest().starts_with("master")
        && cursor
            .rest()
            .get("master".len()..)
            .and_then(|rest| rest.chars().next())
            .is_none_or(|c| c == '.')
    {
        cursor.pos += "master".len();
        let segments = parse_segments(&mut cursor)?;
        check_trailing(&cursor)?;
        classify_master(&segments)
    } else {
        Err(AddressParseError::new(
            AddressParseErrorKind::UnknownRoot,
            0,
            "root must be `preset(...)`, `clip(...)`, `bus(...)` or `master`",
        ))
    }
}

fn check_trailing(cursor: &Cursor<'_>) -> Result<(), AddressParseError> {
    if cursor.rest().is_empty() {
        Ok(())
    } else {
        Err(AddressParseError::new(
            AddressParseErrorKind::UnexpectedText,
            cursor.pos,
            format!(
                "unexpected `{}` after address",
                cursor.rest().chars().take(8).collect::<String>()
            ),
        ))
    }
}

fn classify_preset(preset: String, segments: Vec<Segment>) -> Result<Address, AddressParseError> {
    if segments.is_empty() {
        return Err(AddressParseError::new(
            AddressParseErrorKind::EmptyParameter,
            0,
            "preset address needs a parameter path or output effect",
        ));
    }
    if matches!(segments[0].kind, SegmentKind::Out(_)) {
        let mut iter = segments.into_iter();
        let first = iter.next().expect("nonempty");
        let SegmentKind::Out(output) = first.kind else {
            unreachable!();
        };
        let Some(effect_segment) = iter.next() else {
            return Err(AddressParseError::new(
                AddressParseErrorKind::PresetEffectRequiresOutput,
                first.start,
                "write `out(<sel>).fxN.<param>`",
            ));
        };
        let effect = match effect_segment.kind {
            SegmentKind::Effect(effect) => effect,
            _ => {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::PresetEffectRequiresOutput,
                    effect_segment.start,
                    "expected `fxN` or `fx(<label>)` after `out(<sel>)`",
                ));
            }
        };
        let rest: Vec<Segment> = iter.collect();
        let parameter =
            parse_parameter(&rest, effect_segment.start, ParameterContext::AfterSelector)?;
        return Ok(Address::PresetOutputEffect {
            preset,
            output,
            effect,
            parameter,
        });
    }
    if matches!(segments[0].kind, SegmentKind::Effect(_)) {
        return Err(AddressParseError::new(
            AddressParseErrorKind::PresetEffectRequiresOutput,
            segments[0].start,
            "write `preset(p).out(main).fx1.ratio`",
        ));
    }
    let parameter = parse_parameter(
        &segments,
        segments[0].start,
        ParameterContext::AfterSelector,
    )?;
    Ok(Address::PresetParameter { preset, parameter })
}

fn classify_clip(clip: String, segments: &[Segment]) -> Result<Address, AddressParseError> {
    let Some(first) = segments.first() else {
        return Err(AddressParseError::new(
            AddressParseErrorKind::ClipNeedsInstrument,
            0,
            "",
        ));
    };
    match &first.kind {
        SegmentKind::Name(word) if word == "mix" => {
            let control = parse_mix_control(&segments[1..], first.start)?;
            Ok(Address::ClipMix {
                clip,
                instrument: None,
                output: None,
                control,
            })
        }
        SegmentKind::Name(_) | SegmentKind::Quoted(_) => {
            let instrument = match &first.kind {
                SegmentKind::Name(name) | SegmentKind::Quoted(name) => name.clone(),
                _ => unreachable!(),
            };
            classify_clip_instrument(clip, instrument, &segments[1..])
        }
        SegmentKind::Hosted { .. } => Err(AddressParseError::new(
            AddressParseErrorKind::ClipNeedsInstrument,
            first.start,
            "clip address needs an instrument before the parameter",
        )),
        SegmentKind::Out(_) => Err(AddressParseError::new(
            AddressParseErrorKind::OutMustFollowInstrument,
            first.start,
            "",
        )),
        SegmentKind::Effect(_) => Err(AddressParseError::new(
            AddressParseErrorKind::UndefinedClipEffect,
            first.start,
            "",
        )),
        SegmentKind::To(_) => Err(AddressParseError::new(
            AddressParseErrorKind::ToBelongsToMix,
            first.start,
            "",
        )),
    }
}

fn classify_clip_instrument(
    clip: String,
    instrument: String,
    segments: &[Segment],
) -> Result<Address, AddressParseError> {
    let Some(first) = segments.first() else {
        return Err(AddressParseError::new(
            AddressParseErrorKind::EmptyParameter,
            0,
            "clip instrument address needs a parameter or mixer control",
        ));
    };
    match &first.kind {
        SegmentKind::Name(word) if word == "mix" => {
            let control = parse_mix_control(&segments[1..], first.start)?;
            Ok(Address::ClipMix {
                clip,
                instrument: Some(instrument),
                output: None,
                control,
            })
        }
        SegmentKind::Out(output) => {
            let next = &segments[1..];
            let Some(after) = next.first() else {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::OutMustFollowInstrument,
                    first.start,
                    "selected output needs `.mix.<control>` or `.fxN.<param>`",
                ));
            };
            match &after.kind {
                SegmentKind::Name(word) if word == "mix" => {
                    let control = parse_mix_control(&next[1..], after.start)?;
                    Ok(Address::ClipMix {
                        clip,
                        instrument: Some(instrument),
                        output: Some(output.clone()),
                        control,
                    })
                }
                SegmentKind::Effect(effect) => {
                    let parameter =
                        parse_parameter(&next[1..], after.start, ParameterContext::AfterSelector)?;
                    Ok(Address::ClipOutputEffect {
                        clip,
                        instrument,
                        output: output.clone(),
                        effect: effect.clone(),
                        parameter,
                    })
                }
                _ => Err(AddressParseError::new(
                    AddressParseErrorKind::RouteDestinationShape,
                    after.start,
                    "selected output needs `.mix.<control>` or `.fxN`/`.fx(label).<param>`",
                )),
            }
        }
        SegmentKind::Effect(_) => Err(AddressParseError::new(
            AddressParseErrorKind::UndefinedClipEffect,
            first.start,
            "write `clip(c).<inst>.out(<sel>).fxN.<param>`",
        )),
        SegmentKind::To(_) => Err(AddressParseError::new(
            AddressParseErrorKind::ToBelongsToMix,
            first.start,
            "write `mix.to(<bus>)`",
        )),
        SegmentKind::Hosted { .. } | SegmentKind::Name(_) | SegmentKind::Quoted(_) => {
            let parameter = parse_parameter(segments, first.start, ParameterContext::Instrument)?;
            Ok(Address::ClipParameter {
                clip,
                instrument,
                parameter,
            })
        }
    }
}

fn classify_bus(bus: String, segments: &[Segment]) -> Result<Address, AddressParseError> {
    let Some(first) = segments.first() else {
        return Err(AddressParseError::new(
            AddressParseErrorKind::BusAddressShape,
            0,
            "bus address needs `vol`, `pan`, `to(<bus>)` or an effect parameter",
        ));
    };
    match &first.kind {
        SegmentKind::Name(word) if word == "vol" || word == "pan" => {
            if segments.len() != 1 {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::BusAddressShape,
                    segments[1].start,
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
        SegmentKind::To(destination) => {
            if segments.len() != 1 {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::BusAddressShape,
                    segments[1].start,
                    "unexpected segment after the bus route target",
                ));
            }
            Ok(Address::BusMix {
                bus,
                control: MixControl::To {
                    destination: destination.clone(),
                },
            })
        }
        SegmentKind::Effect(effect) => {
            let parameter =
                parse_parameter(&segments[1..], first.start, ParameterContext::AfterSelector)?;
            Ok(Address::BusEffect {
                bus,
                effect: effect.clone(),
                parameter,
            })
        }
        _ => Err(AddressParseError::new(
            AddressParseErrorKind::BusAddressShape,
            first.start,
            "bus address needs `vol`, `pan`, `to(<bus>)` or `fxN`/`fx(label).<param>`",
        )),
    }
}

fn classify_master(segments: &[Segment]) -> Result<Address, AddressParseError> {
    let Some(first) = segments.first() else {
        return Err(AddressParseError::new(
            AddressParseErrorKind::MasterAddressShape,
            0,
            "master address needs `vol` or an effect parameter",
        ));
    };
    match &first.kind {
        SegmentKind::Name(word) if word == "vol" => {
            if segments.len() != 1 {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::MasterAddressShape,
                    segments[1].start,
                    "unexpected segment after `master.vol`",
                ));
            }
            Ok(Address::MasterMix {
                control: MasterControl::Vol,
            })
        }
        SegmentKind::Name(word) if word == "pan" => Err(AddressParseError::new(
            AddressParseErrorKind::MasterNoPan,
            first.start,
            "write `master.vol` or an effect parameter",
        )),
        SegmentKind::Effect(effect) => {
            let parameter =
                parse_parameter(&segments[1..], first.start, ParameterContext::AfterSelector)?;
            Ok(Address::MasterEffect {
                effect: effect.clone(),
                parameter,
            })
        }
        _ => Err(AddressParseError::new(
            AddressParseErrorKind::MasterAddressShape,
            first.start,
            "master address needs `vol` or `fxN`/`fx(label).<param>`",
        )),
    }
}

/// Parse a route destination. Bare bus names are shorthand for `bus(name)`.
pub fn parse_route_destination(input: &str) -> Result<RouteDestination, AddressParseError> {
    let mut cursor = Cursor::new(input);
    if cursor.rest().is_empty() {
        return Err(AddressParseError::new(
            AddressParseErrorKind::EmptyAddress,
            0,
            "empty route destination",
        ));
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
        return cursor.err(
            AddressParseErrorKind::UnexpectedText,
            format!(
                "unexpected `{}` after route destination",
                cursor.rest().chars().take(8).collect::<String>()
            ),
        );
    }
    match root {
        DestRoot::Master if segments.is_empty() => Ok(RouteDestination::Master),
        DestRoot::Master => parse_channel_sidechain(SidechainOwner::Master, &segments, root_end),
        DestRoot::Preset(preset) => Err(AddressParseError::new(
            AddressParseErrorKind::PresetNotRouteDestination,
            root_end.saturating_sub(preset.len()),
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
    segments: &[Segment],
    root_end: usize,
) -> Result<RouteDestination, AddressParseError> {
    if segments.is_empty() {
        return Ok(RouteDestination::Bus(bus));
    }
    parse_channel_sidechain(SidechainOwner::Bus(bus), segments, root_end)
}

fn parse_channel_sidechain(
    owner: SidechainOwner,
    segments: &[Segment],
    root_end: usize,
) -> Result<RouteDestination, AddressParseError> {
    match segments {
        [
            Segment {
                kind: SegmentKind::Effect(effect),
                ..
            },
            suffix,
        ] => {
            let input = match &suffix.kind {
                SegmentKind::Name(text) => parse_sidechain_suffix(text, suffix.start),
                _ => {
                    return Err(AddressParseError::new(
                        AddressParseErrorKind::SidechainSuffixInvalid,
                        suffix.start,
                        "expected `.sidechainN` after the effect selector",
                    ));
                }
            }?;
            Ok(RouteDestination::Sidechain {
                owner,
                effect: effect.clone(),
                input,
            })
        }
        [first, ..] => Err(AddressParseError::new(
            AddressParseErrorKind::RouteDestinationShape,
            first.start,
            "address a sidechain as `<channel>.fxN.sidechainN` or `<channel>.fx(<label>).sidechainN`",
        )),
        [] => Err(AddressParseError::new(
            AddressParseErrorKind::RouteDestinationShape,
            root_end,
            "",
        )),
    }
}

fn parse_clip_sidechain(
    clip: String,
    segments: &[Segment],
    root_end: usize,
) -> Result<RouteDestination, AddressParseError> {
    match segments {
        [
            Segment {
                kind: SegmentKind::Name(instrument) | SegmentKind::Quoted(instrument),
                ..
            },
            Segment {
                kind: SegmentKind::Out(output),
                ..
            },
            Segment {
                kind: SegmentKind::Effect(effect),
                ..
            },
            suffix,
        ] => {
            let SegmentKind::Name(suffix_text) = &suffix.kind else {
                return Err(AddressParseError::new(
                    AddressParseErrorKind::SidechainSuffixInvalid,
                    suffix.start,
                    "expected `.sidechainN` after the effect selector",
                ));
            };
            let input = parse_sidechain_suffix(suffix_text, suffix.start)?;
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
        [first, ..] => Err(AddressParseError::new(
            AddressParseErrorKind::ClipRouteNeedsOutputFx,
            first.start,
            format!(
                "clip `{clip}` route destinations address one output-FX auxiliary input: `clip(c).<inst>.out(<sel>).fx(<label>).sidechainN`"
            ),
        )),
        [] => Err(AddressParseError::new(
            AddressParseErrorKind::ClipRouteNeedsOutputFx,
            root_end,
            "",
        )),
    }
}

fn parse_sidechain_suffix(suffix: &str, offset: usize) -> Result<u32, AddressParseError> {
    let Some(digits) = suffix.strip_prefix("sidechain") else {
        return Err(AddressParseError::new(
            AddressParseErrorKind::SidechainSuffixInvalid,
            offset,
            format!("expected `.sidechainN`, found `{suffix}`"),
        ));
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(AddressParseError::new(
            AddressParseErrorKind::SidechainSuffixInvalid,
            offset,
            format!("`{suffix}` is not a one-based sidechain input; write `sidechain1`"),
        ));
    }
    let input = digits.parse::<u32>().map_err(|_| {
        AddressParseError::new(
            AddressParseErrorKind::NumberTooLarge,
            offset,
            format!("sidechain input `{suffix}` is too large"),
        )
    })?;
    if input == 0 {
        return Err(AddressParseError::new(
            AddressParseErrorKind::ZeroBasedIndex,
            offset,
            "sidechain inputs are one-based",
        ));
    }
    Ok(input)
}

/// Parse a control-source tap address.
pub fn parse_tap_address(input: &str) -> Result<ControlTapAddress, AddressParseError> {
    let mut cursor = Cursor::new(input);
    if cursor.rest().is_empty() {
        return Err(AddressParseError::new(
            AddressParseErrorKind::EmptyAddress,
            0,
            "empty control-source tap",
        ));
    }
    if !cursor.rest().starts_with("clip(") {
        return Err(AddressParseError::new(
            AddressParseErrorKind::TapAddressShape,
            0,
            "control-source tap address must be `clip(<clip>).<inst>.out(<sel>)`",
        ));
    }
    let clip = cursor.parse_parenthesized_name("clip")?;
    let root_end = cursor.pos;
    let segments = parse_segments(&mut cursor)?;
    if !cursor.rest().is_empty() {
        return cursor.err(
            AddressParseErrorKind::TapAddressShape,
            "unexpected text after control-source tap",
        );
    }
    match segments.as_slice() {
        [
            Segment {
                kind: SegmentKind::Name(instrument) | SegmentKind::Quoted(instrument),
                ..
            },
        ] => Ok(ControlTapAddress::Clip {
            clip,
            instrument: instrument.clone(),
            output: OutputSelector::Main,
        }),
        [
            Segment {
                kind: SegmentKind::Name(instrument) | SegmentKind::Quoted(instrument),
                ..
            },
            Segment {
                kind: SegmentKind::Out(output),
                ..
            },
        ] => Ok(ControlTapAddress::Clip {
            clip,
            instrument: instrument.clone(),
            output: output.clone(),
        }),
        _ => Err(AddressParseError::new(
            AddressParseErrorKind::TapAddressShape,
            root_end,
            "control-source tap address is `clip(<clip>).<inst>` or `clip(<clip>).<inst>.out(<sel>)`",
        )),
    }
}

/// Format a name with quoting only when the address grammar needs it.
pub fn format_address_name(name: &str) -> String {
    let mut chars = name.chars();
    let bare = !name.contains("//")
        && chars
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

// A bare mix names the sample fader. A bare fxN selects an insert.
fn format_instrument_segment(name: &str) -> String {
    if name == "mix" || is_fx_position_word(name) {
        format!("\"{}\"", quote_label(name))
    } else {
        format_address_name(name)
    }
}

fn format_output_port_name(name: &str) -> String {
    if name == "main" || is_fx_like_port_name(name) {
        format!("\"{}\"", quote_label(name))
    } else {
        format_address_name(name)
    }
}

fn is_fx_like_port_name(name: &str) -> bool {
    name.strip_prefix("out").is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn quote_label(label: &str) -> String {
    label.replace('\\', "\\\\").replace('"', "\\\"")
}

/// One declared output port used to resolve selector aliases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputPortDeclaration {
    pub number: u32,
    pub name: Option<String>,
}

/// Index repeated selectors once per declared inventory. Missing and
/// ambiguous selectors defer diagnostic allocation to the reporting owner.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct PortIndex {
    ordered: Vec<(u32, Option<std::sync::Arc<str>>)>,
    numbers: std::collections::HashSet<u32>,
    names: std::collections::HashMap<std::sync::Arc<str>, Option<u32>>,
}

impl PortIndex {
    pub fn new(ports: &[OutputPortDeclaration]) -> Self {
        let mut index = Self::default();
        for port in ports {
            index.add(port.number, port.name.as_deref());
        }
        index
    }

    pub fn add(&mut self, number: u32, name: Option<&str>) {
        let name = name.map(std::sync::Arc::<str>::from);
        self.ordered.push((number, name.clone()));
        if number != 0 {
            self.numbers.insert(number);
            if let Some(name) = name {
                self.names
                    .entry(name)
                    .and_modify(|n| *n = None)
                    .or_insert(Some(number));
            }
        }
    }

    pub fn lookup(&self, selector: &OutputSelector) -> Option<u32> {
        let number = match selector {
            OutputSelector::Port(name) => return self.names.get(name.as_str()).copied().flatten(),
            OutputSelector::Output(n) => *n,
            OutputSelector::Main => 1,
        };
        self.numbers.contains(&number).then_some(number)
    }

    pub fn entries(&self) -> &[(u32, Option<std::sync::Arc<str>>)] {
        &self.ordered
    }

    pub fn error(&self, selector: &OutputSelector) -> OutputSelectorError {
        resolve_ports(
            selector,
            self.ordered.iter().map(|(n, name)| (*n, name.as_deref())),
        )
        .expect_err("unresolved port")
    }
}

/// Resolve `main`, `outN` or a unique display name against a complete port
/// inventory. Main is port 1 only when that port exists.
pub fn resolve_output_selector(
    selector: &OutputSelector,
    ports: &[OutputPortDeclaration],
) -> Result<u32, OutputSelectorError> {
    resolve_ports(
        selector,
        ports.iter().map(|p| (p.number, p.name.as_deref())),
    )
}

fn resolve_ports<'a>(
    selector: &OutputSelector,
    ports: impl Iterator<Item = (u32, Option<&'a str>)> + Clone,
) -> Result<u32, OutputSelectorError> {
    match output_canonical(selector) {
        CanonicalOutput::Port(number) => {
            if number == 0 || !ports.clone().any(|(n, _)| n == number) {
                Err(OutputSelectorError::UnknownPort {
                    number,
                    available: ports.map(|(n, _)| n).collect(),
                })
            } else {
                Ok(number)
            }
        }
        CanonicalOutput::Named(name) => {
            let mut matches: Vec<u32> = ports
                .clone()
                .filter(|(n, label)| *n != 0 && *label == Some(name.as_str()))
                .map(|(n, _)| n)
                .collect();
            matches.sort_unstable();
            match matches.as_slice() {
                [number] => Ok(*number),
                [] => Err(OutputSelectorError::UnknownName {
                    name,
                    available: ports
                        .filter_map(|(_, label)| label.map(str::to_owned))
                        .collect(),
                }),
                _ => Err(OutputSelectorError::DuplicateName {
                    name,
                    ports: matches,
                }),
            }
        }
    }
}

/// Why an output selector did not resolve to one declared port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
        assert_ne!(fader.canonical_target(), parameter.canonical_target());
        let hosted = parse_address("clip(c).lead.\"mix.vol\"#41").unwrap();
        assert_ne!(fader.canonical_target(), hosted.canonical_target());
        let error = parse_address("clip(c).lead.mix.wobble").unwrap_err();
        assert_eq!(error.kind, AddressParseErrorKind::ReservedMixSegment);
        assert_eq!(error.byte_offset, "clip(c).lead.mix.".len());
    }

    #[test]
    fn hosted_identity_ignores_display_label() {
        let a = parse_address("preset(p).\"Cutoff\"#41").unwrap();
        let b = parse_address("preset(p).\"Frequency\"#41").unwrap();
        assert_ne!(a, b);
        assert_eq!(a.canonical_target(), b.canonical_target());
    }

    #[test]
    fn undefined_forms_are_refused_with_located_kinds() {
        assert_eq!(
            parse_address("clip(c).lead.out(2).mix.vol")
                .unwrap_err()
                .kind,
            AddressParseErrorKind::UnsupportedOutputNumber
        );
        assert_eq!(
            parse_address("clip(c).lead.fx(duck).ratio")
                .unwrap_err()
                .kind,
            AddressParseErrorKind::UndefinedClipEffect
        );
        assert_eq!(
            parse_address("bus(b).to(hall#lead)").unwrap_err().kind,
            AddressParseErrorKind::NamedRouteNotDefined
        );
        let err = SchemaPath::new(vec!["mix".into(), "vol".into()]).unwrap_err();
        assert!(matches!(err, SchemaPathError::ReservedSegment { .. }));
    }

    #[test]
    fn canonical_target_resolves_main_aliases_and_selector_aliases_with_ports() {
        let plain = parse_address("clip(c).lead.mix.vol").unwrap();
        let main = parse_address("clip(c).lead.out(main).mix.vol").unwrap();
        let out1 = parse_address("clip(c).lead.out(out1).mix.vol").unwrap();
        assert_eq!(plain.canonical_target(), main.canonical_target());
        assert_eq!(plain.canonical_target(), out1.canonical_target());

        let ports = vec![
            OutputPortDeclaration {
                number: 1,
                name: None,
            },
            OutputPortDeclaration {
                number: 2,
                name: Some("kick".into()),
            },
        ];
        let named = parse_address("clip(c).kit.out(kick).mix.vol").unwrap();
        let numeric = parse_address("clip(c).kit.out(out2).mix.vol").unwrap();
        assert_eq!(
            named.canonical_target_with_ports(Some(&ports)).unwrap(),
            numeric.canonical_target_with_ports(Some(&ports)).unwrap()
        );
        assert!(named.selects_non_main_output());
        assert!(numeric.selects_non_main_output());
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
        assert_eq!(
            parse_route_destination("bus(b).fx1.sidechain0")
                .unwrap_err()
                .kind,
            AddressParseErrorKind::ZeroBasedIndex
        );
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
