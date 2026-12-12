//! Adapt authored semantic checks without interpreting their display text.
use crate::{DiagnosticInfo, diagnostics::LocationStatus};
use oc_dsl::authored::{Document, Project};
use tower_lsp::lsp_types::DiagnosticSeverity;
pub fn validate_project(project: &Project) -> Result<(), oc_dsl::authored::lowering::LowerError> {
    project.schedule().map(|_| ())
}

pub(crate) fn diagnostics(document: &Document) -> Vec<DiagnosticInfo> {
    validate_project(&document.project)
        .err()
        .into_iter()
        .map(|e| DiagnosticInfo {
            code: "authored.schedule",
            message: e.to_string(),
            severity: DiagnosticSeverity::ERROR,
            range: Default::default(),
            location: LocationStatus::UnknownSubject,
            replacement: None,
        })
        .collect()
}
