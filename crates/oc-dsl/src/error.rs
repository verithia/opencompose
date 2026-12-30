//! Error types for the OpenCompose DSL

use thiserror::Error;

use crate::address::AddressErrorKind;

/// Errors that occur during parsing
#[derive(Debug, Error)]
pub enum ParseError {
    #[error("Syntax error at line {line}, column {col}: {message}")]
    Syntax {
        line: usize,
        col: usize,
        message: String,
    },

    #[error(
        "Invalid pitch bend '{value}' at line {line}, column {col}. Write an amount with st or ct, including zero (e.g. -2st, 50ct or 0ct)."
    )]
    InvalidBendAmount {
        line: usize,
        col: usize,
        value: String,
    },

    #[error("Unexpected token: expected {expected}, found '{found}'")]
    UnexpectedToken {
        expected: String,
        found: String,
        line: usize,
        col: usize,
    },

    #[error(
        "Invalid control link CC {argument} '{value}' at line {line}, column {col} (valid range {range:?})",
        range = .argument.range()
    )]
    InvalidControlLinkCc {
        line: usize,
        col: usize,
        argument: crate::ast::ControlLinkCcArgument,
        value: String,
    },

    #[error("Unexpected end of input")]
    UnexpectedEOF,

    #[error("Invalid pitch: '{0}'")]
    InvalidPitch(String),

    #[error("Invalid duration: '{0}'")]
    InvalidDuration(String),

    #[error("Invalid dynamics: '{0}'")]
    InvalidDynamics(String),

    #[error("Invalid instrument path: '{0}' (expected category/name)")]
    InvalidInstrumentPath(String),
}

/// Why a route destination cannot bind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteTargetErrorKind {
    UnknownBus,
    UnknownClip,
    UnknownEffect,
    AuxiliaryInputMissing,
    AuxiliaryInputOutOfRange,
    MidiInputMissing,
    AudioKeyInputMissing,
}

/// Authored control an unsupported-control diagnostic names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedControlKind {
    ControlChange { controller: u8 },
    PitchBend,
    ChannelPressure,
    PolyPressure,
}

impl std::fmt::Display for UnsupportedControlKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ControlChange { controller } => write!(formatter, "controller cc{controller}"),
            Self::PitchBend => formatter.write_str("pitch bend"),
            Self::ChannelPressure => formatter.write_str("channel pressure"),
            Self::PolyPressure => formatter.write_str("poly pressure"),
        }
    }
}

/// Why a source cannot accept an authored control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedControlReason {
    /// The source has no MIDI channel input at all.
    NoMidiInput,
    /// The control is pitch bend and the source is not pitched.
    NotPitchedSource,
}

impl std::fmt::Display for UnsupportedControlReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoMidiInput => formatter.write_str("the source has no MIDI input"),
            Self::NotPitchedSource => formatter.write_str("the source is not pitched"),
        }
    }
}

/// Errors that occur during semantic validation
#[derive(Debug, Error)]
pub enum ValidationError {
    #[error("Unknown instrument: '{path}' (in track '{track}')")]
    UnknownInstrument { track: String, path: String },

    #[error(
        "Invalid articulation '{articulation}' for instrument family '{family}' (in track '{track}')"
    )]
    InvalidArticulation {
        track: String,
        family: String,
        articulation: String,
    },

    #[error(
        "Pitch {pitch} is out of range for instrument '{instrument}' (valid range: {low}-{high})"
    )]
    PitchOutOfRange {
        instrument: String,
        pitch: String,
        low: String,
        high: String,
    },

    #[error("Bus routing cycle detected: {cycle}")]
    RoutingCycle { cycle: String },

    #[error("Sidechain key cycle detected: {cycle}")]
    SidechainCycle { cycle: String },

    #[error(
        "Sidechain key '{key}' in {owner} names its own chain; a post-insert key cannot read its own output"
    )]
    SidechainSelfKey { owner: String, key: String },

    #[error("Unknown sidechain key '{key}' (in {owner})")]
    UnknownSidechainKey { owner: String, key: String },

    #[error("Sidechain key '{key}' in {owner} is a bus; a track effect can only key a track")]
    SidechainKeyBusOnTrack { owner: String, key: String },

    #[error("Sidechain key '{key}' in {owner} is ambiguous: both a track and a bus use that name")]
    AmbiguousSidechainKey { owner: String, key: String },

    #[error("Unknown bus reference: '{bus}' (in track '{track}')")]
    UnknownBus { track: String, bus: String },

    #[error("Track '{track}': phrase '{phrase}' time range extends beyond project")]
    TimeRangeOutOfBounds { track: String, phrase: String },

    #[error("Track '{name}' is defined multiple times")]
    DuplicateTrack { name: String },

    #[error("Preset '{name}' is defined multiple times")]
    DuplicatePreset { name: String },

    #[error("Pattern '{name}' is defined multiple times")]
    DuplicatePattern { name: String },

    #[error("Audio clip '{name}' is defined multiple times")]
    DuplicateAudioClip { name: String },

    #[error("Unknown audio clip track reference: '{track}' (in audio clip '{clip}')")]
    UnknownAudioClipTrack { clip: String, track: String },

    #[error("Vocal tune '{name}' is defined multiple times")]
    DuplicateVocalTuneName { name: String },

    #[error("Audio clip '{clip}' already has a vocal tune: '{existing}' (in vocal tune '{tune}')")]
    DuplicateVocalTuneClip {
        tune: String,
        clip: String,
        existing: String,
    },

    #[error("Unknown audio clip reference: '{clip}' (in vocal tune '{tune}')")]
    UnknownVocalTuneClip { tune: String, clip: String },

    #[error("Unknown reference clip: '{reference}' (in vocal tune '{tune}')")]
    UnknownVocalTuneReference { tune: String, reference: String },

    #[error("Unknown track reference: '{track}' (in vocal tune '{tune}')")]
    UnknownVocalTuneTrack { tune: String, track: String },

    #[error("Track '{track}' must own exactly one audio clip for vocal tune '{tune}'")]
    MissingVocalTuneClip { tune: String, track: String },

    #[error("Vocal harmony '{name}' is defined multiple times")]
    DuplicateVocalHarmonyName { name: String },

    #[error(
        "Audio clip '{clip}' already has a vocal harmony: '{existing}' (in vocal harmony '{harmony}')"
    )]
    DuplicateVocalHarmonyClip {
        harmony: String,
        clip: String,
        existing: String,
    },

    #[error("Unknown audio clip reference: '{clip}' (in vocal harmony '{harmony}')")]
    UnknownVocalHarmonyClip { harmony: String, clip: String },

    #[error("Unknown track reference: '{track}' (in vocal harmony '{harmony}')")]
    UnknownVocalHarmonyTrack { harmony: String, track: String },

    #[error("Track '{track}' must own exactly one audio clip for vocal harmony '{harmony}'")]
    MissingVocalHarmonyClip { harmony: String, track: String },

    #[error("Control source '{name}' is defined multiple times")]
    DuplicateControlSource { name: String },

    #[error("Unknown track reference: '{track}' (in control source '{control}')")]
    UnknownControlSourceTrack { control: String, track: String },

    #[error("Unknown control source reference: '{control}' (in track '{track}')")]
    UnknownControlSource { track: String, control: String },

    #[error("Bus '{name}' is defined multiple times")]
    DuplicateBus { name: String },

    #[error("Unknown preset reference: '{preset}' (in {owner})")]
    UnknownPreset { owner: String, preset: String },

    #[error("Unknown pattern reference: '{pattern}' (in track '{track}')")]
    UnknownPattern { track: String, pattern: String },

    #[error("Unknown route reference: '{route}' (in bus '{bus}')")]
    UnknownRoute { bus: String, route: String },

    #[error("Unknown control source '{control_source}' (in control link '{link}')")]
    UnknownControlLinkSource {
        link: String,
        control_source: String,
    },

    #[error("Invalid route target '{target}' in {owner}: {reason}")]
    InvalidRouteTarget {
        owner: String,
        target: String,
        kind: RouteTargetErrorKind,
        reason: String,
    },

    #[error("Unknown {kind} route source '{name}' (in {owner})")]
    UnknownRouteSource {
        owner: String,
        kind: String,
        name: String,
    },

    #[error(
        "Control input refused: {effect} in {owner} does not accept a control signal; its inputs are {ports}"
    )]
    ControlInputRefused {
        owner: String,
        effect: String,
        ports: String,
    },

    #[error("Duplicate {kind} route into '{target}' (in {owner})")]
    DuplicateInputRoute {
        owner: String,
        target: String,
        kind: String,
    },

    #[error("Control route from '{control}' into {owner} would close a loop: {reason}")]
    ControlRouteCycle {
        owner: String,
        control: String,
        reason: String,
    },

    #[error(
        "Control routes close a loop between {cycle}; control is evaluated before its consumer"
    )]
    ControlRouteLoop { cycle: String },

    #[error("Invalid time range in {owner}: end must be after start")]
    InvalidTimeRange { owner: String },

    #[error("Invalid value for {field}: {value}")]
    InvalidValue { field: String, value: String },

    #[error("{control} is not supported by {source_name} in {owner}: {reason}")]
    UnsupportedControl {
        owner: String,
        control: UnsupportedControlKind,
        reason: UnsupportedControlReason,
        source_name: String,
    },

    #[error("Invalid value for {field}: {value} (valid range {min}..={max})")]
    OutOfRange {
        field: String,
        value: f64,
        min: f64,
        max: f64,
    },

    #[error("Effect parameter '{param}' has invalid value for effect type '{effect}'")]
    InvalidEffectParam { effect: String, param: String },

    #[error("Invalid bend in {owner}, point {point} (range ±{range}st). {reason}")]
    InvalidBendPoint {
        owner: String,
        point: usize,
        range: f64,
        reason: crate::controller::ControlValueError,
    },

    #[error("Invalid automation lane '{lane}' in {owner}: {reason}")]
    InvalidAutomationLane {
        owner: String,
        lane: String,
        reason: String,
    },

    #[error("Inactive Dynamic EQ automation lane '{lane}' in {owner}: {kind}")]
    InactiveDynamicEqLane {
        owner: String,
        lane: String,
        kind: crate::automation::DynamicEqLaneError,
    },

    #[error("Invalid automation lane '{lane}' in {owner}: {kind}")]
    InvalidSlotAutomationLane {
        owner: String,
        lane: String,
        kind: crate::automation::SlotLaneError,
    },

    #[error("Invalid address target '{target}' in {owner}: {reason}")]
    InvalidAddress {
        owner: String,
        target: String,
        kind: AddressErrorKind,
        reason: String,
    },

    #[error("Invalid route map on '{destination}' in {owner}: {reason}")]
    InvalidRouteMap {
        owner: String,
        destination: String,
        kind: RouteMapErrorKind,
        reason: String,
    },

    #[error("{owner}: {form} is not playable by the current engine yet: {detail}")]
    NotYetPlayable {
        owner: String,
        path: String,
        form: PlaybackGap,
        detail: String,
    },

    #[error("Duplicate route destination '{destination}' in {owner}: {reason}")]
    DuplicateRouteDestination {
        owner: String,
        destination: String,
        reason: String,
    },

    #[error("Duplicate route name '{name}' in {owner}")]
    DuplicateRouteName { owner: String, name: String },

    #[error(
        "Automation overlap in {owner}: lanes {first} and {second} overlap on '{target}'{aliases}; one target is driven by one lane at a time"
    )]
    AutomationOverlap {
        owner: String,
        path: String,
        target: String,
        first: String,
        second: String,
        aliases: String,
    },
}

/// Why a route map value is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteMapErrorKind {
    LevelOutOfRange,
    PanOutOfRange,
    EmptyLayout,
    EmptyPlacement,
    PlacementNotSidechain,
    EmptyName,
}

/// Audio form kept in text/formatting but not honored by the current engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaybackGap {
    OverlappingKey,
    WheelOwnership,
    BendRange,
    PitchRamp,
    AutomationWindow,
    ClipMix,
    ParameterValue,
    LfoSettings,
    LfoPhase,
    LfoRandom,
    LfoRetrigger,
    LfoClock,
    LfoHold,
    LfoOffset,
    PlacementProcessing,
    ClipSource,
    VocalSourceWindow,
    ClipExpression,
    ControllerEvent,
    SustainAutomation,
    SwingWindow,
    SwingPerformance,
    SidechainSend,
    SendPreFxTap,
    SendRouteLayout,
    SendMasterDestination,
    SidechainRoute,
    BusRouteLevel,
    BusRouteTap,
    BusRoutePan,
    BusRouteLayout,
    BusRouteScope,
    TypedAutomationLane,
    ClipControlTap,
    DeclaredControlSourceLink,
    ControlLinkAmount,
    UnsupportedControlLinkTarget,
    OutputSelector,
    EffectLabelProjection,
}

impl std::fmt::Display for PlaybackGap {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::ControllerEvent => "ordered instrument controller event",
            Self::SustainAutomation => {
                "channel controls combined with discrete or unqualified instrument automation"
            }
            Self::SwingWindow => "swing across a slipped clip or its playback boundary",
            Self::SwingPerformance => {
                "swing that displaces a note with articulation or ordered controllers"
            }
            Self::ClipExpression => "instrument expression",
            Self::ClipSource => "clip source",
            Self::VocalSourceWindow => {
                "vocal processing requires one untrimmed source window per take and at most one harmony"
            }
            Self::PlacementProcessing => "placement processing",
            Self::LfoSettings => "automation LFO settings",
            Self::LfoPhase => "automation LFO phase",
            Self::LfoRandom => "automation LFO random policy",
            Self::LfoRetrigger => "automation LFO retrigger",
            Self::LfoClock => "automation LFO clock",
            Self::LfoHold => "held automation LFO",
            Self::LfoOffset => "automation LFO offset",
            Self::ParameterValue => "parameter value",
            Self::ClipMix => "clip output mix",
            Self::OverlappingKey => {
                "independent releases for overlapping notes on the same MIDI key"
            }
            Self::WheelOwnership => "independent pitch wheels on the same MIDI channel",
            Self::BendRange => "pitch interval outside the receiver range",
            Self::PitchRamp => "continuous instrument pitch ramp",
            Self::AutomationWindow => "automation window",
            Self::SidechainSend => "sidechain send route",
            Self::SendPreFxTap => "send tap `pre_fx`",
            Self::SendRouteLayout => "send layout conversion",
            Self::SendMasterDestination => "send to master",
            Self::SidechainRoute => "sidechain route destination",
            Self::BusRouteLevel => "bus route level",
            Self::BusRouteTap => "bus route tap",
            Self::BusRoutePan => "bus route pan",
            Self::BusRouteLayout => "bus route layout",
            Self::BusRouteScope => "bus route receiver scope",
            Self::TypedAutomationLane => "typed automation lane address",
            Self::ClipControlTap => "clip output control-source tap",
            Self::DeclaredControlSourceLink => "control link from declared control source",
            Self::ControlLinkAmount => "control-link amount",
            Self::UnsupportedControlLinkTarget => "unsupported control-link target address",
            Self::OutputSelector => "non-main output selector",
            Self::EffectLabelProjection => "effect label containing the projection delimiter",
        };
        formatter.write_str(text)
    }
}
