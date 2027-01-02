//! Diagnostics for strict authored documents. Syntax failures stop the reader
//! and authoring precision warnings remain on `Document::warnings`.
use super::*;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize)]
pub enum Category {
    Syntax,
    Timing,
    Reference,
    Performance,
    Output,
    Automation,
    Routing,
    Capacity,
}

struct Rule {
    code: &'static str,
    category: Category,
    severity: Severity,
    hint: &'static str,
}

impl Rule {
    const fn error(code: &'static str, category: Category, hint: &'static str) -> Self {
        Self {
            code,
            category,
            severity: Severity::Error,
            hint,
        }
    }
}

macro_rules! metadata {
    () => {
        pub fn code(&self) -> &'static str {
            self.rule().code
        }
        pub fn category(&self) -> Category {
            self.rule().category
        }
        pub fn severity(&self) -> Severity {
            self.rule().severity
        }
    };
}

impl Diagnostic {
    metadata!();

    pub fn hint(&self) -> &str {
        match &self.kind {
            DiagnosticKind::Position(message) => message,
            _ => self.rule().hint,
        }
    }

    fn rule(&self) -> Rule {
        use Category::*;
        use DiagnosticKind as D;
        let (code, category, hint) = match &self.kind {
            D::Version(_) => (
                "authored.version",
                Syntax,
                "Use a single leading @ocp declaration.",
            ),
            D::Removed { replacement, .. } => ("authored.removed", Syntax, *replacement),
            D::Limit => ("authored.limit", Capacity, "Reduce source size or nesting."),
            D::InvalidUtf8 => (
                "authored.invalid_utf8",
                Syntax,
                "Save the document as valid UTF-8.",
            ),
            D::InvalidUtf16 => (
                "authored.invalid_utf16",
                Syntax,
                "Use an ordered UTF-16 range on character boundaries in the previous document.",
            ),
            D::Indentation => (
                "authored.indentation",
                Syntax,
                "Align entries at the same depth.",
            ),
            D::Delimiter => (
                "authored.delimiter",
                Syntax,
                "Close quotes and balance delimiters.",
            ),
            D::Expected(what) => ("authored.expected", Syntax, *what),
            D::Unknown(_) => (
                "authored.unknown",
                Syntax,
                "Check the field spelling and its owner.",
            ),
            D::Duplicate(_) => (
                "authored.duplicate",
                Reference,
                "Use a unique name or remove the duplicate declaration.",
            ),
            D::Unresolved(_) => (
                "authored.unresolved",
                Reference,
                "Declare the referenced owner.",
            ),
            D::Position(_) => (
                "authored.position",
                Timing,
                "Use a valid position or duration in this clock domain.",
            ),
            D::Address(_) => (
                "authored.address",
                Reference,
                "Use a qualified address and one-based selectors.",
            ),
            D::Channel => (
                "authored.channel",
                Performance,
                "Use a MIDI channel from 1 to 16.",
            ),
            D::Controller => (
                "authored.controller",
                Performance,
                "Check the controller arguments and use st or ct for musical bends.",
            ),
            D::CcArgument(_) => (
                "authored.cc_argument",
                Performance,
                "Use a controller from 0 to 127 and channel from 1 to 16.",
            ),
            D::Loop => (
                "authored.loop",
                Timing,
                "Use one positive loop duration or repetition count.",
            ),
            D::MissingRange => (
                "authored.missing_range",
                Timing,
                "Supply a placement range such as [0 - 4].",
            ),
            D::Range => ("authored.range", Timing, "End the range after its start."),
            D::Step => (
                "authored.step",
                Timing,
                "Specify follow or a positive musical step.",
            ),
            D::LfoSpeed => (
                "authored.lfo_speed",
                Automation,
                "Specify one positive rate in Hz or a musical period.",
            ),
            D::LfoPhase => (
                "authored.lfo_phase",
                Automation,
                "Specify phase in deg or cycles.",
            ),
            D::LfoRandom => (
                "authored.lfo_random",
                Automation,
                "Pair fixed or occurrence with an explicit integer seed.",
            ),
            D::MainEntry => (
                "authored.main_entry",
                Output,
                "Put main mix fields on the instrument declaration.",
            ),
            D::OutputEntry => (
                "authored.output_entry",
                Output,
                "Put events on the instrument declaration.",
            ),
            D::MissingExtent => (
                "authored.missing_extent",
                Timing,
                "Give the clip a positive length.",
            ),
        };
        Rule::error(code, category, hint)
    }
}

use crate::{
    address::{CanonicalOutput, OutputPortDeclaration, OutputSelectorError, PortIndex},
    source_map::{ByteSpan, SourceLimits},
};
use std::collections::{BTreeMap, HashMap, HashSet};

mod report;
use report::{Check, Report, Site};
mod check;
mod placement;
pub use placement::{PlacementValidation, ScopedCanonicalEdit, diagnostics_for_placement_edits};
mod routes;
pub use routes::{
    BusRouteEditError, BusRouteOption, BusRouteTarget, DetectorRouteOption, DetectorRouteReceiver,
    OutputRouteOptions, RouteRefusal,
};
mod targets;
mod timing;
mod values;
pub use values::{ValueDomain, ValueSubject};

/// Optional facts from the caller's loaded resources. An absent entry means
/// unknown capability. An explicitly empty inventory declares no matches.
/// Offline validation never queries a host or infers song end from sections.
#[derive(Debug, Default, Clone)]
pub struct Capabilities {
    /// Optional tighter budget for validation expansion and retained findings.
    pub max_expansion_bytes: Option<usize>,
    pub song_end: Option<Rational>,
    pub outputs: BTreeMap<PresetId, Vec<OutputPortDeclaration>>,
    /// Full native facts for an endpoint: bus/pair identity and whether this
    /// renderer can deliver it. Takes precedence over `outputs` while callers
    /// migrate; a missing entry falls back to `outputs`, then to the source's
    /// own declared ports.
    pub native_outputs: BTreeMap<PresetId, Vec<crate::authored::routing::NativeOutputPort>>,
    pub hosted_parameters: BTreeMap<Device, BTreeSet<u32>>,
    pub sidechain_inputs: BTreeMap<EffectId, u32>,
}

impl Capabilities {
    /// No caller facts: the capabilities that source validation assumes.
    pub fn is_unknown(&self) -> bool {
        let Self {
            max_expansion_bytes,
            song_end,
            outputs,
            native_outputs,
            hosted_parameters,
            sidechain_inputs,
        } = self;
        max_expansion_bytes.is_none()
            && song_end.is_none()
            && outputs.is_empty()
            && native_outputs.is_empty()
            && hosted_parameters.is_empty()
            && sidechain_inputs.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Device {
    Preset(PresetId),
    Effect(EffectId),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Writer {
    pub clip: String,
    pub placement: PlacementId,
    pub name: Option<String>,
    pub track: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum DependencyKind {
    Main,
    Sidechain,
    Control,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dependency {
    pub from: String,
    pub to: String,
    pub kind: DependencyKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
pub enum FindingKind {
    #[error(transparent)]
    Version(crate::version::VersionError),
    #[error("diagnostic or validation capacity exceeded")]
    Limit,
    #[error("duplicate {namespace} '{name}'")]
    DuplicateName {
        namespace: &'static str,
        name: String,
    },
    #[error("unknown clip '{clip}'")]
    MissingClip { clip: String },
    #[error("unknown preset '{preset}'")]
    MissingPreset { preset: String },
    #[error("unknown pad '{pad}' in preset '{preset}'")]
    UnknownPad {
        preset: String,
        pad: String,
        available: Vec<String>,
    },
    #[error("pitched notes and pad hits share one instrument")]
    MixedEvents,
    #[error("transpose exceeds the MIDI pitch range")]
    Transpose,
    #[error("the clip has no positive extent")]
    MissingExtent,
    #[error("explicit clip length ends before retained content")]
    ShortLength,
    #[error("invalid placement or placement outside the song")]
    PlacementRange {
        placement: PlacementId,
        song_end: Option<Rational>,
    },
    #[error("invalid local event or point position")]
    LocalPosition,
    #[error("invalid output on '{preset}': {cause}")]
    InvalidOutput {
        preset: String,
        selector: OutputSelector,
        cause: OutputSelectorError,
    },
    #[error("'{preset}' output {port} is selected by both {first:?} and {second:?}")]
    DuplicateOutput {
        preset: String,
        port: u32,
        first: OutputSelector,
        second: OutputSelector,
    },
    #[error("unresolved control or automation target '{target}'")]
    UnknownTarget { target: Address },
    #[error("'{target}' can change processing latency and cannot be automated")]
    StaticEffectParameter { target: Address },
    #[error("automation for '{target}' is inactive because its plug-in receiver changed")]
    HostedReceiverChanged { target: Address },
    #[error("'{target}' has no supported insert receiver for this parameter ID")]
    UnsupportedHostedInsertParameter { target: Address },
    #[error("'{target}' requires a held envelope without an LFO or value mapping")]
    HostedInsertEnvelope { target: Address },
    #[error("output {} needs the loaded device's port names", selector.canonical_text())]
    OutputFacts { selector: OutputSelector },
    #[error("inactive Dynamic EQ automation target '{target}': {kind}")]
    InactiveDynamicEq {
        target: Address,
        kind: crate::automation::DynamicEqLaneError,
    },
    #[error("invalid automation mapping: {reason}")]
    InvalidMapping { reason: String },
    #[error("{subject} expects {expected}")]
    InvalidValue {
        domain: ValueDomain,
        subject: ValueSubject,
        expected: String,
    },
    #[error("OpenSynth {control} has no playback effect")]
    UnsupportedSynthControl { control: String },
    #[error(
        "OpenSynth parameter '{parameter}' selects {waveform}, which needs source data for this oscillator"
    )]
    MissingSynthSource {
        parameter: String,
        waveform: &'static str,
    },
    #[error("OpenSynth fxmod.{slot} {detail}")]
    IncompatibleSynthFxMod { slot: usize, detail: String },
    #[error("effect '{effect}' parameter '{parameter}' expects {expected}")]
    InvalidEffectValue {
        effect: String,
        parameter: String,
        expected: String,
    },
    #[error("duplicate parameter {parameter:?} on {device:?}")]
    DuplicateParameter {
        device: Device,
        parameter: ParameterIdentity,
    },
    #[error("missing hosted parameter {id} on {device:?}")]
    MissingParameter {
        device: Device,
        id: u32,
        label: String,
    },
    #[error("no instrument inherits '{target}'")]
    PresetUnused { target: Address },
    #[error("overlapping writers {first:?} and {second:?} on '{target}'")]
    AutomationOverlap {
        target: Address,
        first: Writer,
        second: Writer,
    },
    #[error("overlapping placements on track '{track}': placement:{first} and placement:{second}", first = first.0, second = second.0)]
    PlacementOverlap {
        track: String,
        first: PlacementId,
        second: PlacementId,
    },
    #[error("held value from {first:?} yields to {second:?} on '{target}'")]
    HoldSuperseded {
        target: Address,
        first: Writer,
        second: Writer,
    },
    #[error("unresolved route '{destination}'")]
    UnknownRoute { destination: RouteDestination },
    #[error("duplicate send to '{destination}'")]
    DuplicateRoute { destination: RouteDestination },
    #[error("unavailable sidechain '{destination}'")]
    SidechainInput {
        destination: RouteDestination,
        available: u32,
    },
    #[error("unknown control source or tap '{source_name}'")]
    UnknownSource { source_name: String },
    #[error("routing cycle: {cycle:?}")]
    RoutingCycle { cycle: Vec<Dependency> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{owner}: {kind}")]
pub struct Finding {
    pub kind: FindingKind,
    pub owner: String,
    pub entry: Option<String>,
    pub span: Option<ByteSpan>,
    pub related: Vec<ByteSpan>,
}
impl Finding {
    metadata!();
    pub fn hint(&self) -> &'static str {
        self.rule().hint
    }

    fn rule(&self) -> Rule {
        use Category::*;
        use FindingKind::*;
        let (code, category, hint) = match &self.kind {
            Version(_) => (
                "authored.version",
                Syntax,
                "Open the document in a build that supports its declared version.",
            ),
            Limit => (
                "authored.limit",
                Capacity,
                "Reduce the number of diagnostics or graph dependencies.",
            ),
            DuplicateName { .. } => (
                "authored.duplicate_name",
                Reference,
                "Choose a unique name in this namespace.",
            ),
            MissingClip { .. } => (
                "authored.missing_clip",
                Reference,
                "Reference a shared clip defined in this project.",
            ),
            MissingPreset { .. } => (
                "authored.missing_preset",
                Reference,
                "Declare a preset or kit with this name.",
            ),
            UnknownPad { .. } => (
                "authored.unknown_pad",
                Performance,
                "Use a pad declared by this kit.",
            ),
            MixedEvents => (
                "authored.mixed_events",
                Performance,
                "Use separate instruments for notes and hits.",
            ),
            Transpose => (
                "authored.transpose",
                Performance,
                "Keep the transposed pitches within C-1 to G9.",
            ),
            MissingExtent => (
                "authored.missing_extent",
                Timing,
                "Give the clip a positive length.",
            ),
            ShortLength => (
                "authored.short_length",
                Timing,
                "Increase length to include all retained content.",
            ),
            PlacementRange { .. } => (
                "authored.placement_range",
                Timing,
                "Keep the positive pass and total loop inside the song.",
            ),
            LocalPosition => (
                "authored.local_position",
                Timing,
                "Use nonnegative local positions and increasing point times.",
            ),
            InvalidOutput { .. } => (
                "authored.invalid_output",
                Output,
                "Choose a declared port number or a unique port name.",
            ),
            DuplicateOutput { .. } => (
                "authored.duplicate_output",
                Output,
                "Configure each resolved output once and put main on the instrument.",
            ),
            OutputFacts { .. } => (
                "authored.output_facts",
                Output,
                "Load the device to verify its selected output and insert chain.",
            ),
            UnknownTarget { .. } => (
                "authored.unknown_target",
                Automation,
                "Select one existing parameter, output or send.",
            ),
            StaticEffectParameter { .. } => (
                "authored.static_effect_parameter",
                Automation,
                "Set this parameter on the effect so the mixer can prepare delay compensation.",
            ),
            HostedReceiverChanged { .. } => (
                "authored.hosted_receiver_changed",
                Automation,
                "Restore the original plug-in or capture a control from the current one.",
            ),
            UnsupportedHostedInsertParameter { .. } => (
                "authored.unsupported_hosted_insert_parameter",
                Automation,
                "Use an explicit VST2 insert and a valid index, or a canonical VST3 or CLAP insert selector.",
            ),
            HostedInsertEnvelope { .. } => (
                "authored.hosted_insert_envelope",
                Automation,
                "Add hold and use a normalized envelope without an LFO or value mapping.",
            ),
            InactiveDynamicEq { .. } => (
                "authored.inactive_dynamic_eq",
                Automation,
                "Choose a control that can affect the band over the automation range.",
            ),
            InvalidMapping { .. } => (
                "authored.invalid_mapping",
                Automation,
                "Use bare numeric inputs and map them into the range of a continuous effect parameter.",
            ),
            InvalidEffectValue { .. } => (
                "authored.invalid_value",
                Automation,
                "Use the effect control's unit and inclusive range.",
            ),
            UnsupportedSynthControl { .. } => (
                "authored.synth_no_effect",
                Performance,
                "Choose a working OpenSynth control or option from the device catalog.",
            ),
            MissingSynthSource { .. } => (
                "authored.synth_missing_source",
                Performance,
                "Set osc.<slot>.granular.sample or osc.<slot>.spectral.sample, load a patch with source data, or choose a standalone waveform.",
            ),
            IncompatibleSynthFxMod { .. } => (
                "authored.synth_fxmod_target",
                Performance,
                "fxmod.N.fx_index is 0-based (0 targets fx.1) and fxmod.N.parameter must match a control supported by that slot's FX module.",
            ),
            InvalidValue { domain, .. } => ("authored.invalid_value", Automation, domain.hint()),
            DuplicateParameter { .. } => (
                "authored.duplicate",
                Reference,
                "Assign each parameter only once per device.",
            ),
            MissingParameter { .. } => (
                "authored.missing_parameter",
                Automation,
                "Select an available native parameter ID.",
            ),
            PresetUnused { .. } => (
                "authored.preset_unused",
                Automation,
                "Place an instrument that inherits this preset automation.",
            ),
            AutomationOverlap { .. } => (
                "authored.automation_overlap",
                Automation,
                "Separate or mute the overlapping writers.",
            ),
            PlacementOverlap { .. } => (
                "authored.placement_overlap",
                Timing,
                "Separate, trim, or mute one of the overlapping placements on this track row.",
            ),
            HoldSuperseded { .. } => (
                "authored.hold_superseded",
                Automation,
                "Remove hold if the saved value should return before the next writer.",
            ),
            UnknownRoute { .. } => (
                "authored.unknown_route",
                Routing,
                "Choose a declared bus or a sidechain receiver in scope.",
            ),
            DuplicateRoute { .. } => (
                "authored.duplicate_route",
                Routing,
                "Give parallel sends distinct names.",
            ),
            SidechainInput { .. } => (
                "authored.sidechain_input",
                Routing,
                "Choose an auxiliary input supported by this effect.",
            ),
            UnknownSource { .. } => (
                "authored.unknown_source",
                Routing,
                "Declare the source and select an instrument output.",
            ),
            RoutingCycle { .. } => (
                "authored.routing_cycle",
                Routing,
                "Break one of the listed dependencies.",
            ),
        };
        let mut rule = Rule::error(code, category, hint);
        if matches!(
            self.kind,
            ShortLength
                | PresetUnused { .. }
                | PlacementOverlap { .. }
                | HoldSuperseded { .. }
                | HostedReceiverChanged { .. }
                | OutputFacts { .. }
                | UnsupportedSynthControl { .. }
                | MissingSynthSource { .. }
                | IncompatibleSynthFxMod { .. }
        ) {
            rule.severity = Severity::Warning;
        }
        rule
    }
}

/// A combined, bounded view for CLI and editor publication.
pub struct Diagnostics<'a> {
    pub hints: std::borrow::Cow<'a, [crate::ParseWarning]>,
    pub findings: Vec<Finding>,
    /// The sole hint also reports an omitted semantic warning, so editors
    /// should display it even when they normally suppress existing hints.
    pub mixed_summary: bool,
}

/// Collect the document's precision hints and semantic findings for display.
/// Use a shorter precision prefix when canonical spelling introduces more
/// hints than will fit alongside a valid document's semantic warnings.
pub fn diagnostics<'a>(document: &'a Document<'_>) -> Diagnostics<'a> {
    combine_diagnostics(&document.warnings, validate(document))
}

fn combine_diagnostics(
    hints: &[crate::ParseWarning],
    mut findings: Vec<Finding>,
) -> Diagnostics<'_> {
    use crate::ParseWarningKind::Omitted;
    use std::borrow::Cow;

    let free = MAX_DIAGNOSTICS - findings.len();
    // The validator has already located any forged over-budget vector.
    if hints.len() <= free || hints.len() > MAX_DIAGNOSTICS {
        return Diagnostics {
            hints: Cow::Borrowed(if hints.len() <= free { hints } else { &[] }),
            findings,
            mixed_summary: false,
        };
    }

    // Only an all-warning report can consume every slot alongside hints.
    // In that case one summary accounts for both kinds of omitted warnings.
    let keep = free.saturating_sub(1);
    let mut retained = hints[..=keep].to_vec();
    let count = hints[keep..].iter().fold(0usize, |total, hint| {
        total.saturating_add(match hint.kind {
            Omitted { count } => count,
            _ => 1,
        })
    });
    let summary = &mut retained[keep];
    summary.kind = Omitted { count };
    summary.hint = if free == 0 {
        let omitted = findings.pop().expect("full report");
        debug_assert_eq!(omitted.severity(), Severity::Warning);
        let noun = if count == 1 { "warning" } else { "warnings" };
        format!("{count} authoring {noun} and 1 semantic warning omitted.")
    } else {
        crate::warning::omitted_hint(count)
    };
    Diagnostics {
        hints: Cow::Owned(retained),
        findings,
        mixed_summary: free == 0,
    }
}

/// Validate semantic rules. Use [`diagnostics`] to display precision hints
/// alongside these findings within a single document budget.
pub fn validate(document: &Document<'_>) -> Vec<Finding> {
    validate_with(document, &Capabilities::default())
}

pub fn validate_with(document: &Document<'_>, caps: &Capabilities) -> Vec<Finding> {
    run(&document.project, caps, Some(document)).0
}
impl Project {
    /// Edited and deserialized projects have identities but no source spans.
    pub fn validate(&self) -> Vec<Finding> {
        self.validate_with(&Capabilities::default())
    }
    pub fn validate_with(&self, caps: &Capabilities) -> Vec<Finding> {
        run(self, caps, None).0
    }
}

/// Coarse receiver ownership for preview admission. A retained clip is
/// treated as a whole receiver even when only one of its outputs is audible.
#[derive(Default)]
pub(super) struct ControlReceivers {
    pub clips: HashSet<ClipId>,
    pub buses: HashSet<BusId>,
    pub master: bool,
    pub unresolved: bool,
}

pub(super) fn preview_receivers(
    project: &Project,
    caps: &Capabilities,
) -> (Vec<Finding>, ControlReceivers) {
    let mut report = Report::new(None, caps);
    report.control_receivers = Some(ControlReceivers::default());
    let result = check(project, caps, &mut report);
    let receivers = report
        .control_receivers
        .take()
        .expect("preview receiver collection");
    (report.finish(result.map(|_| ())), receivers)
}

type Key<'a> = (&'a str, &'a str);

struct Context<'a> {
    project: &'a Project,
    caps: &'a Capabilities,
    presets: HashMap<&'a str, &'a PresetDefinition>,
    clips: HashMap<&'a str, &'a ClipDefinition>,
    entries: HashMap<Key<'a>, &'a InstrumentDefinition>,
    pad_notes: HashMap<PresetId, HashMap<&'a str, &'a Pitch>>,
    buses: HashMap<&'a str, &'a Bus>,
    ports: routing::PortCatalog,
    active: HashSet<ClipId>,
    automation_lanes: Vec<(&'a ClipDefinition, &'a AutomationClip)>,
    automation_placements: Vec<targets::AutomationPlacement<'a>>,
    local: HashSet<Key<'a>>,
    mixes: HashMap<(InstrumentId, CanonicalOutput), Option<&'a OutputMix>>,
}

impl<'a> Context<'a> {
    fn new(project: &'a Project, caps: &'a Capabilities) -> Self {
        Self {
            project,
            caps,
            presets: project
                .presets
                .iter()
                .map(|p| (p.name.as_str(), &**p))
                .collect(),
            clips: project
                .definitions()
                .map(|c| (c.name.as_str(), c))
                .collect(),
            buses: project
                .buses
                .iter()
                .map(|b| (b.name.as_str(), &**b))
                .collect(),
            ports: routing::PortCatalog::new(project, caps),
            automation_lanes: Vec::new(),
            automation_placements: Vec::new(),
            active: HashSet::new(),
            local: HashSet::new(),
            entries: HashMap::new(),
            pad_notes: HashMap::new(),
            mixes: HashMap::new(),
        }
    }
}

fn run(
    project: &Project,
    caps: &Capabilities,
    document: Option<&Document>,
) -> (Vec<Finding>, bool) {
    let mut report = Report::new(document, caps);
    let result = check_document(project, caps, document, &mut report);
    let needs_output_facts = result == Ok(true);
    (report.finish(result.map(|_| ())), needs_output_facts)
}

fn check_document(
    project: &Project,
    caps: &Capabilities,
    document: Option<&Document<'_>>,
    report: &mut Report<'_>,
) -> Check<bool> {
    if let Some(warning) = document.and_then(|d| d.warnings.get(MAX_DIAGNOSTICS)) {
        return Err(Some(warning.span));
    }
    check(project, caps, report)
}

fn check(project: &Project, caps: &Capabilities, report: &mut Report) -> Check<bool> {
    crate::probe::record(crate::probe::Stage::Validation);
    if let Err(error) = crate::version::resolve(project.version.as_deref()) {
        report.issue(report.version_site(), FindingKind::Version(error))?;
        return Ok(false);
    }
    let mut context = Context::new(project, caps);
    context
        .check(report)
        .and_then(|()| context.automation(report))
        .and_then(|()| context.routes(report))
}
