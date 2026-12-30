//! Authored clip documents. This API accepts only the clip grammar.
//! The score adapter in the crate root remains a separate entry point.
//! A source tree owns syntax provenance. Canonical output reads the typed
//! project, so source text cannot override edits.

use crate::{
    address::{
        Address, ControlTapAddress, ParameterIdentity, RouteDestination, RouteScope, RouteTap,
    },
    ast::{
        ControllerKind, CreateFrom, Curve, Dynamics, EffectType, ExportSettings, KeyPoint,
        KeySignature, LaneMode, LinkFormula, Pitch, SwingSubdivision, TempoPoint, TimeSigPoint,
        TimeSignature, VocalSnapPolicy, VocalTarget, VocalVibratoMode,
    },
    position::Position,
    units::{ExactDecimal, Rational},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub use crate::address::OutputSelector;

macro_rules! identities {
    ($($name:ident),+) => {$(
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
        #[serde(try_from="u64")]
        pub struct $name(pub u64);
        impl TryFrom<u64> for $name{
            type Error=&'static str;
            fn try_from(id:u64)->Result<Self,Self::Error>{
                (id!=0).then_some(Self(id)).ok_or("zero object identity")
            }
        }
    )+}
}

identities!(
    TrackId,
    ClipId,
    PlacementId,
    GroupId,
    InstrumentId,
    OutputConfigurationId,
    PresetId,
    BusId,
    EffectId,
    PointId,
    EventId
);

// Keep the session wire shape tied to the public fields. Cross-reference
// checks require the entire project, including definitions later in the file.
macro_rules! project_fields {
    ($(pub $field:ident: $ty:ty,)+) => {
        #[derive(Default,Debug,Serialize)]
        pub struct Project {
            $(pub $field:$ty,)+
            #[serde(skip_serializing_if="LengthSpellings::is_empty")]
            pub length_spellings:LengthSpellings,
            /// Largest identity allocated on this editor lineage, including retired objects.
            #[serde(skip_serializing_if="identity::is_zero")]
            pub identity_high_water: u64,
        }

        impl Clone for Project {
            fn clone(&self)->Self{
                crate::probe::record(crate::probe::Stage::ProjectClone);
                Self { $($field:self.$field.clone(),)+ length_spellings:self.length_spellings.clone(), identity_high_water:self.identity_high_water }
            }
        }

        // Spellings preserve bounded syntax. The exact numeric fields carry
        // timing semantics, including after edits leave unused spellings.
        impl PartialEq for Project {
            fn eq(&self,other:&Self)->bool { true $(&& self.$field==other.$field)+ }
        }

        impl<'de> Deserialize<'de> for Project {
            fn deserialize<D:serde::Deserializer<'de>>(d:D)->Result<Self,D::Error>{
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Wire { $($field:$ty,)+ #[serde(default)] length_spellings:LengthSpellings, #[serde(default)] identity_high_water:u64, }
                let wire=Wire::deserialize(d)?;
                let project=Project { $($field:wire.$field,)+ length_spellings:wire.length_spellings, identity_high_water:wire.identity_high_water, };
                project.check_session().map_err(serde::de::Error::custom)?;
                Ok(project)
            }
        }
    }
}
project_fields! {
    pub revision: u64,
    pub version: Option<String>,
    pub name: Option<String>,
    pub clock: ProjectClockSpec,
    pub export: Option<ExportSettings>,
    pub sections: Vec<Section>,
    pub markers: Vec<Marker>,
    pub clips: Vec<Shared<ClipDefinition>>,
    pub tracks: Vec<Shared<TrackRow>>,
    pub placement_groups: Vec<PlacementGroup>,
    pub presets: Vec<Shared<PresetDefinition>>,
    pub buses: Vec<Shared<Bus>>,
    pub master: Option<Master>,
    pub controls: ControlDefinitions,
}

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectClockSpec {
    pub tempo: Option<f64>,
    pub time_signature: Option<TimeSignature>,
    pub key: Option<KeySignature>,
    pub swing: Option<f64>,
    pub swing_subdivision: Option<SwingSubdivision>,
    pub tempo_map: Vec<TempoPoint>,
    pub time_sig_map: Vec<TimeSigPoint>,
    pub key_map: Vec<KeyPoint>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    pub name: String,
    pub pass: ProjectRange,
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marker {
    pub name: String,
    pub position: Position,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectRange {
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackRow {
    pub id: TrackId,
    pub name: String,
    pub color: Option<String>,
    pub muted: bool,
    pub placements: Vec<Placement>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    pub id: PlacementId,
    pub name: Option<String>,
    pub content: PlacedContent,
    pub pass: ProjectRange,
    pub offset: Option<ClipOffset>,
    pub loop_length: Option<PlaybackLength>,
    pub fades: BoundaryFades,
    pub trim: Option<Level>,
    pub take_group: Option<String>,
    pub take: Option<u32>,
    pub stereo_offset: Option<ExactDecimal>,
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PlacedContent {
    Shared(ClipReference),
    Inline(Shared<ClipDefinition>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipReference {
    pub name: String,
    /// An unresolved symbol stays editable until project validation.
    pub id: Option<ClipId>,
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ClipOffset {
    Quarters(Rational),
    Seconds(ExactDecimal),
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PlaybackLength {
    Quarters(Rational),
    Seconds(ExactDecimal),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryFades {
    pub fade_in: Option<ClipOffset>,
    pub fade_out: Option<ClipOffset>,
    pub fade_in_curve: Option<Bezier>,
    pub fade_out_curve: Option<Bezier>,
    pub crossfade: Option<ClipOffset>,
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bezier(pub [f64; 4]);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementGroup {
    pub id: GroupId,
    pub name: String,
    pub members: Vec<PlacementId>,
    pub linked_operations: BTreeSet<GroupOperation>,
}

#[derive(Copy, Eq, PartialOrd, Ord, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum GroupOperation {
    Selection,
    Move,
    Duplicate,
    Range,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipDefinition {
    pub id: ClipId,
    pub name: String,
    pub color: Option<String>,
    pub authored_length: Option<Rational>,
    pub content: ClipContent,
}

impl Clone for ClipDefinition {
    fn clone(&self) -> Self {
        crate::probe::record(crate::probe::Stage::DefinitionCopy);
        Self {
            id: self.id,
            name: self.name.clone(),
            color: self.color.clone(),
            authored_length: self.authored_length,
            content: self.content.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ClipContent {
    Instrument(InstrumentClip),
    Sample(Box<SampleClip>),
    Automation(Box<AutomationClip>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentClip {
    pub step: StepMode,
    pub instruments: Vec<InstrumentDefinition>,
    pub outputs: Vec<ExplicitOutputConfiguration>,
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum StepMode {
    Follow,
    Fixed(Rational),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentDefinition {
    pub id: InstrumentId,
    pub name: String,
    pub preset: String,
    pub midi_channel: Option<MidiChannel>,
    pub transpose: Option<Interval>,
    /// Declaration order is also the tie-breaker for simultaneous controllers and notes.
    pub events: Vec<InstrumentEvent>,
    pub main_mix: Option<OutputMix>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8")]
#[serde(deny_unknown_fields)]
pub struct MidiChannel(u8);

impl TryFrom<u8> for MidiChannel {
    type Error = &'static str;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        crate::midi::is_channel(value)
            .then_some(Self(value))
            .ok_or("invalid public MIDI channel")
    }
}
impl MidiChannel {
    pub fn get(self) -> u8 {
        self.0
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Interval {
    pub semitones: f64,
    pub cents: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentEvent {
    pub id: EventId,
    pub position: Option<Position>,
    pub channel: Option<MidiChannel>,
    pub kind: EventKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum EventKind {
    Notes {
        pitches: Vec<Pitch>,
        performance: Performance,
    },
    Hits {
        pads: Vec<String>,
        performance: Performance,
    },
    Rest {
        duration: Option<Rational>,
    },
    Controller(ControllerKind),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Performance {
    pub duration: Option<Rational>,
    pub dynamics: Option<Dynamics>,
    pub velocity: Option<u8>,
    pub articulation: Option<String>,
    pub bend: Option<Value>,
    pub expression: Vec<Expression>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expression {
    pub parameter: String,
    pub from: Value,
    pub to: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExplicitOutputConfiguration {
    pub id: OutputConfigurationId,
    pub instrument: InstrumentId,
    pub selector: OutputSelector,
    pub mix: OutputMix,
}

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputMix {
    pub gain: Option<Level>,
    pub pan: Option<f64>,
    pub routes: AuthoredRoutes,
}

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum AuthoredRoutes {
    #[default]
    Omitted,
    Explicit(Vec<Route>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub destination: RouteDestination,
    pub level: Option<Level>,
    pub pan: Option<f64>,
    pub tap: Option<RouteTap>,
    pub scope: Option<RouteScope>,
    pub layout: Option<String>,
    pub name: Option<String>,
}

impl AuthoredRoutes {
    /// An omitted route list sends to Master, while an explicit empty list
    /// disconnects the output.
    pub fn effective(&self) -> &[Route] {
        const MASTER: [Route; 1] = [Route {
            destination: RouteDestination::Master,
            level: None,
            pan: None,
            tap: None,
            scope: None,
            layout: None,
            name: None,
        }];
        match self {
            Self::Omitted => &MASTER,
            Self::Explicit(routes) => routes,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Level {
    Db(f64),
    Percent(f64),
    Silence,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleClip {
    /// Preserve the gain of a stereo print even if both channels happen to match.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stereo_balance: bool,
    pub sample: String,
    pub source_range: Option<SourceRange>,
    pub mix: OutputMix,
    pub gain: Option<Level>,
    pub gain_envelope: Vec<GainPoint>,
    pub speed: Option<f64>,
    pub stretch: Option<f64>,
    pub reverse: Option<bool>,
    pub invert: Option<bool>,
    pub warp: Vec<WarpPoint>,
    pub pitch: Option<Interval>,
    pub keep_pitch: Option<bool>,
    pub tempo_follow: Option<bool>,
    pub source_tempo: Option<f64>,
    pub formant: Option<f64>,
    pub preserve_formants: Option<bool>,
    pub bypass_processing: Option<bool>,
    pub tune: Option<Tune>,
    pub harmonies: Vec<Harmony>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SourceRange {
    pub start: ExactDecimal,
    pub end: ExactDecimal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GainPoint {
    pub at: ExactDecimal,
    pub level: Level,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WarpPoint {
    pub source: ExactDecimal,
    pub destination: ExactDecimal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tune {
    pub scale: Option<Scale>,
    pub snap: Option<VocalSnapPolicy>,
    pub reference: Option<String>,
    pub cap: Option<f64>,
    pub window: Option<f64>,
    pub max_move: Option<ExactDecimal>,
    pub settings: TuneSettings,
    pub notes: Vec<TuneNote>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Scale {
    Inherit,
    Key(KeySignature),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TuneSettings {
    pub amount: Option<f64>,
    pub retune: Option<ExactDecimal>,
    pub formant: Option<f64>,
    pub vibrato: Option<VocalVibratoMode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TuneNote {
    pub at: ExactDecimal,
    pub target: Option<VocalTarget>,
    pub settings: TuneSettings,
    pub start: Option<ExactDecimal>,
    pub length: Option<f64>,
    pub bypass: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Harmony {
    pub interval: i32,
    pub vol: Option<Level>,
    pub pan: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationClip {
    pub target: Address,
    /// A captured hosted control stays bound to its original native class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver: Option<HostedReceiver>,
    /// Convert interpolated numeric input to the effect parameter's native unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_mapping: Option<crate::ast::AutomationValueMapping>,
    pub step: StepMode,
    pub smoothing: Option<ExactDecimal>,
    pub hold: bool,
    pub mode: Option<LaneMode>,
    pub lfo: Option<Lfo>,
    pub amount: Option<Value>,
    pub points: Vec<AutomationPoint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lfo {
    pub speed: LfoSpeed,
    /// Degrees are canonical. Converting authored cycles is exact.
    pub phase_degrees: Option<ExactDecimal>,
    pub clock: Option<LfoClock>,
    pub retrigger: Option<LfoRetrigger>,
    pub random: Option<LfoRandom>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LfoSpeed {
    Hertz(f64),
    Period(Rational),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LfoClock {
    Free,
    Transport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LfoRetrigger {
    Off,
    Note,
    Transport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LfoRandom {
    Fixed { seed: u64 },
    Occurrence { seed: u64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationPoint {
    pub id: PointId,
    pub position: Option<Position>,
    pub value: Value,
    pub curve: Option<Curve>,
    pub curvature: Option<f64>,
    pub tension: Option<f64>,
    pub bezier: Option<Bezier>,
}

impl AutomationPoint {
    /// Resolve an authored shape without accepting the score's compact wire
    /// variant or conflicting curve controls in the authored point.
    pub fn playback_curve(&self) -> Result<Curve, &'static str> {
        match (self.curve, self.bezier) {
            (Some(Curve::Bezier(_)), _) => Err("use the authored Bézier field"),
            (None, Some(Bezier(handles))) if self.tension.is_none() && self.curvature.is_none() => {
                Ok(Curve::Bezier(crate::ast::AutomationBezier::try_from(
                    handles,
                )?))
            }
            (_, Some(_)) => Err("Bézier coordinates cannot be combined with another shape"),
            (curve, None) => Ok(curve.unwrap_or_default()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Value {
    Number(f64),
    Level(Level),
    Hertz(f64),
    Kilohertz(f64),
    Seconds(#[serde(with = "crate::units::automation_decimal")] ExactDecimal),
    Semitones(f64),
    Cents(f64),
    TruePeak(f64),
    Bool(bool),
    Symbol(String),
    Text(String),
    Ratio(f64, f64),
    Band {
        gain: Level,
        frequency: BandFrequency,
    },
    Array(Vec<f64>),
}

impl Value {
    /// Convert numeric spellings before either validation or score lowering.
    /// No strings or arrays are cloned while checking scalar controls.
    fn scalar(&self) -> Option<crate::ast::ParamValue> {
        use crate::ast::ParamValue;
        Some(match self {
            Self::Number(n) => ParamValue::Number(*n),
            Self::Level(Level::Db(n)) | Self::TruePeak(n) => ParamValue::Db(*n),
            Self::Level(Level::Percent(n)) => ParamValue::Percentage(*n),
            Self::Hertz(n) => ParamValue::Frequency(*n),
            Self::Kilohertz(n) => ParamValue::Frequency(*n * 1000.0),
            Self::Ratio(a, b) if *b > 0.0 => ParamValue::Number(a / b),
            _ => return None,
        })
    }
}

/// Band parameters contain a scalar frequency, never another parameter tree.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum BandFrequency {
    Hertz(f64),
    Kilohertz(f64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetDefinition {
    pub id: PresetId,
    pub name: String,
    pub source: PresetSource,
    pub create_from: Option<CreateFrom>,
    pub state: Option<String>,
    pub bend_range: Option<f64>,
    pub params: Vec<(ParameterIdentity, Value)>,
    pub effects: Vec<OutputEffects>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PresetSource {
    Device {
        kind: DeviceKind,
        plugin: Option<String>,
        program: Option<u8>,
        file: Option<String>,
        root_note: Option<Pitch>,
    },
    Kit {
        max_voices: Option<u32>,
        pads: Vec<Pad>,
        layers: Vec<Layer>,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum DeviceKind {
    Builtin,
    Soundfont,
    Sample,
    Clap,
    Vst3,
    Vst2,
    Au,
    Lv2,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pad {
    pub name: String,
    pub note: Pitch,
    pub gain: Option<Level>,
    pub decay: Option<ExactDecimal>,
    pub one_shot: Option<bool>,
    pub choke: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub pad: String,
    pub low: u8,
    pub high: u8,
    pub sample: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputEffects {
    pub selector: OutputSelector,
    pub chain: Vec<Effect>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    pub id: EffectId,
    pub label: Option<String>,
    pub device: EffectType,
    pub attributes: Vec<(ParameterIdentity, Value)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bus {
    pub id: BusId,
    pub name: String,
    pub muted: bool,
    pub mix: OutputMix,
    pub effects: Vec<Effect>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Master {
    pub gain: Option<Level>,
    pub loudness: Option<f64>,
    pub effects: Vec<Effect>,
}

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlDefinitions {
    pub sources: Vec<ControlSource>,
    pub links: Vec<ControlLink>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlSource {
    pub name: String,
    pub from: ControlTapAddress,
    pub attack: Option<ExactDecimal>,
    pub release: Option<ExactDecimal>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlLink {
    pub name: String,
    pub from: LinkSource,
    pub targets: Vec<LinkTarget>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkTarget {
    pub target: Address,
    pub formula: LinkFormula,
    pub amount: Option<Value>,
    pub smoothing: Option<ExactDecimal>,
}

mod lengths;
mod shared;
pub use shared::Shared;
mod mapping;
pub use lengths::LengthSpellings;
mod resolve;
pub use resolve::*;
mod clock_edit;
mod read;
mod syntax;
pub use clock_edit::ClockEdit;
pub use read::{
    DeclarationOwner, EditSession, FormOwner, IsolationReadback, LoweredShorthand,
    MaterializedClip, OwnedEditSession, ShorthandScope, lower_shorthand, parse,
    parse_automation_value, parse_bytes, parse_document, parse_event_line, parse_with_limits,
    scan_source,
};
pub use syntax::{Diagnostic, DiagnosticKind, Document, Line, SourceTree, SyntaxSubject};
mod write;
pub use write::{
    format_preserving_comments, level as serialize_level,
    project_time as serialize_project_position, serialize, serialize_and_reopen,
    serialize_automation_point, serialize_bus, serialize_checked, serialize_clip, serialize_marker,
    serialize_offset, serialize_placement, serialize_placement_groups, serialize_preset,
    serialize_preset_params, serialize_section_header, serialize_track, serialize_track_header,
    splice_project_clock, with_serialized_document, with_serialized_edit_session,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LinkSource {
    Declared(String),
    MidiCc {
        controller: u8,
        channel: MidiChannel,
    },
}
mod rename;
pub use rename::{
    DefinitionSlot, EffectChain, EffectOrder, InsertEditError, InsertGuard, InsertPlan, RenameError,
};

mod identity;
pub use identity::{
    IdentityAnchor, IdentityError, reconcile as reconcile_identity, reconcile_local,
    reconcile_local_checked, reconcile_with_anchor as reconcile_identity_with_anchor,
};
mod equality;
mod session;
pub use session::{EditOwner, SessionProof, track_move_slots};

impl DeviceKind {
    fn token(self) -> &'static str {
        match self {
            DeviceKind::Builtin => "builtin",
            DeviceKind::Sample => "sample",
            DeviceKind::Soundfont => "soundfont",
            DeviceKind::Vst3 => "vst3",
            DeviceKind::Vst2 => "vst2",
            DeviceKind::Clap => "clap",
            DeviceKind::Au => "au",
            DeviceKind::Lv2 => "lv2",
        }
    }
}
mod hosted_receiver;
pub use hosted_receiver::{
    HostedReceiver, Vst3ClassSelector, listed_instrument_selector, main_effects,
    parse_vst3_class_selector,
};
mod synth_control;
mod window;
pub use window::{PlacementPass, PlacementSpan, PreparedClock, WindowError};
pub mod lowering;
pub mod ops;
pub mod preview;
pub mod routing;
pub mod validation;
/// Combined source warning and semantic diagnostic budget per document.
pub const MAX_DIAGNOSTICS: usize = 4096;
pub use validation::validate;

/// Resolve a declared OpenSynth key for receiver comparisons. Aliases and
/// equivalent family indices share a key. Keep the original spelling in
/// authored data. Unknown keys and other devices need their own resolution.
pub fn synth_receiver_key(key: &str) -> Option<String> {
    let mut key = key.to_owned();
    synth_control::bind(&mut key).then_some(key)
}

fn valid_pan(value: f64) -> bool {
    oc_device_schema::clip_controls::PAN.accepts(value)
}

#[cfg(all(test, feature = "perf-tests"))]
mod perf;

pub use crate::warning::MAX_AUTHORING_WARNINGS;
mod bounds;
pub use bounds::{MAX_EDGES, MAX_GROUPS, MAX_LINE_BYTES};
