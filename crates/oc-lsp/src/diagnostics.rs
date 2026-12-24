//! Parse and adapt diagnostics from the owning DSL implementation.

use crate::DiagnosticInfo;
use oc_dsl::{
    ParseWarningKind,
    authored::{self, DiagnosticKind, Project},
    source_map::SourceLimits,
};
use serde::Serialize;
use tower_lsp::lsp_types::{DiagnosticSeverity, Position, Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LocationStatus {
    Located,
    UnknownSubject,
    Document,
    InvalidSpan,
}

pub(crate) enum CacheAdmission<'a> {
    Admitted {
        source: &'a str,
        project: Option<Box<Project>>,
    },
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WarningSignature {
    pub kind: ParseWarningKind,
    pub hint: String,
    pub snippet: String,
}

pub(crate) struct DocumentAnalysis<'a> {
    pub cache: CacheAdmission<'a>,
    pub errors: Vec<DiagnosticInfo>,
    pub warnings: Vec<DiagnosticInfo>,
    /// Reader hints before the display budget is shared with semantic findings.
    pub signatures: Vec<WarningSignature>,
}

#[cfg(test)]
pub fn parse_and_diagnose(source: &str) -> (Option<Project>, Vec<DiagnosticInfo>) {
    parse_with_limits(source, SourceLimits::default())
}

#[cfg(test)]
pub(crate) fn parse_with_limits(
    source: &str,
    limits: SourceLimits,
) -> (Option<Project>, Vec<DiagnosticInfo>) {
    let analysis = analyze_with_limits(source, limits, None);
    let project = match analysis.cache {
        CacheAdmission::Admitted { project, .. } => project.map(|project| *project),
        CacheAdmission::Rejected => None,
    };
    let mut diagnostics = analysis.errors;
    diagnostics.extend(analysis.warnings);
    (project, diagnostics)
}

pub(crate) fn analyze_with_limits(
    source: &str,
    limits: SourceLimits,
    previous: Option<oc_dsl::version::ResolvedVersion>,
) -> DocumentAnalysis<'_> {
    match authored::parse_with_limits(source, limits) {
        Ok(document) => {
            let written = document.project.version.as_deref();
            let admitted = if let Some(previous) = previous {
                oc_dsl::version::check_edit(previous.written(), written)
            } else {
                oc_dsl::version::resolve(written).map(drop)
            };
            if let Err(error) = admitted {
                let finding = authored::validation::Finding {
                    kind: authored::validation::FindingKind::Version(error),
                    owner: "@ocp".into(),
                    entry: None,
                    span: document.source.blocks.first().map(|line| line.span),
                    related: Vec::new(),
                };
                return DocumentAnalysis {
                    cache: CacheAdmission::Admitted {
                        source,
                        project: None,
                    },
                    errors: crate::validate::diagnostics(&document, vec![finding]),
                    warnings: Vec::new(),
                    signatures: Vec::new(),
                };
            }
            let report = authored::validation::diagnostics(&document);
            let mut errors = crate::validate::diagnostics(&document, report.findings);
            let signatures = document
                .warnings
                .iter()
                .map(|warning| WarningSignature {
                    kind: warning.kind,
                    hint: warning.hint.clone(),
                    snippet: warning.span.text(source).unwrap_or_default().into(),
                })
                .collect();
            let mut warnings: Vec<_> = report
                .hints
                .iter()
                .map(|warning| {
                    let (range, location) = mapped_range(&document, warning.span);
                    DiagnosticInfo {
                        range,
                        location,
                        code: warning.kind.authored_code(),
                        details: serde_json::json!({}),
                        category: authored::validation::Category::Timing,
                        related: vec![],
                        hint: warning.hint.clone(),
                        message: warning.hint.clone(),
                        severity: DiagnosticSeverity::WARNING,
                        replacement: None,
                    }
                })
                .collect();
            if report.mixed_summary {
                errors.append(&mut warnings);
            }
            DocumentAnalysis {
                cache: CacheAdmission::Admitted {
                    source,
                    project: Some(Box::new(document.project)),
                },
                errors,
                warnings,
                signatures,
            }
        }
        Err(error) => {
            let limited = matches!(error.kind, DiagnosticKind::Limit);
            let cache = if limited {
                CacheAdmission::Rejected
            } else {
                CacheAdmission::Admitted {
                    source,
                    project: None,
                }
            };
            let start = crate::position::location(source, error.span.start());
            let end = crate::position::location(source, error.span.end());
            let (range, location) = match start.zip(end) {
                _ if limited && error.span.start() == error.span.end() => {
                    (Range::default(), LocationStatus::Document)
                }
                Some((a, b)) => (Range::new(a, b), LocationStatus::Located),
                None => (Range::default(), LocationStatus::InvalidSpan),
            };
            let replacement = match &error.kind {
                DiagnosticKind::Removed {
                    spelling,
                    replacement: "mute",
                } if spelling == "muted"
                    && error.span.text(source) == Some("muted")
                    && source[error.span.end()..]
                        .trim_start_matches([' ', '\t'])
                        .chars()
                        .next()
                        .is_none_or(|ch| matches!(ch, ',' | '\r' | '\n' | '#')) =>
                {
                    Some("mute")
                }
                _ => None,
            };
            DocumentAnalysis {
                cache,
                errors: vec![DiagnosticInfo {
                    range,
                    location,
                    code: error.code(),
                    details: serde_json::json!({"kind":error.kind,"subject":error.subject}),
                    category: error.category(),
                    related: vec![],
                    hint: error.hint().into(),
                    message: error.kind.to_string(),
                    severity: crate::validate::severity(error.severity()),
                    replacement,
                }],
                warnings: vec![],
                signatures: vec![],
            }
        }
    }
}
pub(crate) fn mapped_range(
    document: &authored::Document,
    span: oc_dsl::source_map::ByteSpan,
) -> (Range, LocationStatus) {
    match document.source.utf16_range(span) {
        Ok(r) => (
            Range::new(
                Position::new(r.start.line, r.start.character),
                Position::new(r.end.line, r.end.character),
            ),
            LocationStatus::Located,
        ),
        Err(_) => (Range::default(), LocationStatus::InvalidSpan),
    }
}

pub(crate) fn fixes(
    uri: &tower_lsp::lsp_types::Url,
    doc: &crate::DocumentState,
    requested: &[tower_lsp::lsp_types::Diagnostic],
) -> tower_lsp::lsp_types::CodeActionResponse {
    use tower_lsp::lsp_types::*;
    doc.errors
        .iter()
        .filter_map(|info| {
            let text = info.replacement?;
            let diagnostic = crate::protocol_diagnostic(info, Some(uri));
            if !requested.iter().any(|d| {
                d.range == diagnostic.range
                    && d.code == diagnostic.code
                    && d.source == diagnostic.source
            }) {
                return None;
            }
            Some(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Replace with {text}"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![diagnostic]),
                edit: Some(WorkspaceEdit {
                    changes: Some(
                        [(uri.clone(), vec![TextEdit::new(info.range, text.into())])].into(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            }))
        })
        .collect()
}
