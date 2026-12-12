//! Typed diagnostic location authority, independent of display messages.
use crate::{
    error::ValidationError,
    source_map::{ByteSpan, ParsedDocument, SourceSubject},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Where a diagnostic points, before source resolution.
pub enum DiagnosticSubject {
    /// A legacy check has not emitted a typed subject. No owner is inferred.
    UnknownSubject,
    Located(SourceSubject),
    /// A genuinely document-wide constraint, rather than a missing mapping.
    Document,
    /// Programmatically constructed ASTs and binary snapshots have no text.
    NoSource,
    /// The check or parser has not supplied this subject's source location.
    Unmapped(SourceSubject),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Resolved diagnostic location.
pub enum DiagnosticLocation {
    UnknownSubject,
    Span(ByteSpan),
    Document,
    NoSource,
    Unmapped(SourceSubject),
}
impl DiagnosticSubject {
    /// Resolve a subject against a parsed document.
    pub fn resolve(self, document: &ParsedDocument) -> DiagnosticLocation {
        match self {
            Self::UnknownSubject => DiagnosticLocation::UnknownSubject,
            Self::Located(subject) => document.span(subject).map_or(
                DiagnosticLocation::Unmapped(subject),
                DiagnosticLocation::Span,
            ),
            Self::Document => DiagnosticLocation::Document,
            Self::NoSource => DiagnosticLocation::NoSource,
            Self::Unmapped(subject) => DiagnosticLocation::Unmapped(subject),
        }
    }
}
#[derive(Debug)]
/// A validation error with its typed subject.
pub struct ValidationDiagnostic {
    pub error: ValidationError,
    pub subject: DiagnosticSubject,
}
impl ValidationDiagnostic {
    /// The one-based line and UTF-16 column of this diagnostic, when mapped.
    pub fn locate(&self, document: &ParsedDocument) -> Option<(u32, u32)> {
        match self.subject.resolve(document) {
            DiagnosticLocation::Span(span) => document
                .utf16_range(span)
                .ok()
                .map(|range| (range.start.line + 1, range.start.character + 1)),
            _ => None,
        }
    }
}

/// Non-fatal validation finding. Warnings carry typed data plus the owning
/// source subject so adapters localize them without matching message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationWarningKind {
    /// A shared `preset(...)` target reaches no instrument inheriting it.
    PresetTargetWithoutInstrument { preset: String, target: String },
    /// A `hold` occurrence yields to another writer in the same scope.
    HoldSuperseded {
        owner: String,
        target: String,
        first: String,
        second: String,
    },
    /// Local preset automation on one use excludes shared preset automation.
    EffectiveOwnershipChanged {
        preset: String,
        owner: String,
        local_target: String,
        excluded_targets: Vec<String>,
    },
}

impl ValidationWarningKind {
    /// Human-readable English diagnostic; adapters use the typed fields.
    pub fn message(&self) -> String {
        match self {
            Self::PresetTargetWithoutInstrument { preset, target } => format!(
                "preset target `{target}` reaches no instrument inheriting preset '{preset}'"
            ),
            Self::HoldSuperseded {
                owner,
                target,
                first,
                second,
            } => format!(
                "hold on `{target}` in {owner} ({first}) yields to another writer ({second}); held values do not contend as a second active writer"
            ),
            Self::EffectiveOwnershipChanged {
                preset,
                owner,
                local_target,
                excluded_targets,
            } => format!(
                "local preset automation `{local_target}` on {owner} excludes all shared preset automation for preset '{preset}' on that use: {}",
                excluded_targets.join(", ")
            ),
        }
    }
}

impl std::fmt::Display for ValidationWarningKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// One typed warning with its source location subject.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationWarning {
    pub warning: ValidationWarningKind,
    pub subject: DiagnosticSubject,
}

impl ValidationWarning {
    /// Message text for adapters that do not yet localize typed fields.
    pub fn message(&self) -> String {
        self.warning.message()
    }
    /// One-based line and UTF-16 column, when mapped.
    pub fn locate(&self, document: &ParsedDocument) -> Option<(u32, u32)> {
        match self.subject.resolve(document) {
            DiagnosticLocation::Span(span) => document
                .utf16_range(span)
                .ok()
                .map(|range| (range.start.line + 1, range.start.character + 1)),
            _ => None,
        }
    }
}

/// Complete validation outcome: errors reject the document, warnings do not.
#[derive(Debug, Default)]
pub struct ValidationReport {
    pub errors: Vec<ValidationError>,
    pub warnings: Vec<ValidationWarning>,
}
