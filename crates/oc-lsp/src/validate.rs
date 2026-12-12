//! Adapt semantic findings without interpreting diagnostic display text.
use crate::{
    DiagnosticInfo,
    diagnostics::{LocationStatus, mapped_range},
};
use oc_dsl::authored::{
    Document,
    validation::{Finding, Severity},
};
use tower_lsp::lsp_types::DiagnosticSeverity;

pub(crate) fn severity(value: Severity) -> DiagnosticSeverity {
    match value {
        Severity::Warning => DiagnosticSeverity::WARNING,
        Severity::Error => DiagnosticSeverity::ERROR,
    }
}

pub(crate) fn diagnostics(document: &Document, findings: Vec<Finding>) -> Vec<DiagnosticInfo> {
    findings
        .into_iter()
        .map(|f| {
            let (range, location) = f
                .span
                .map(|span| mapped_range(document, span))
                .unwrap_or((Default::default(), LocationStatus::UnknownSubject));
            let related = f
                .related
                .iter()
                .filter_map(|&span| {
                    let (range, location) = mapped_range(document, span);
                    (location == LocationStatus::Located).then_some(range)
                })
                .collect();
            DiagnosticInfo {
                code: f.code(),
                details: serde_json::json!({"kind":f.kind,"owner":f.owner,"entry":f.entry}),
                message: f.to_string(),
                hint: f.hint().into(),
                category: f.category(),
                severity: severity(f.severity()),
                range,
                location,
                related,
                replacement: None,
            }
        })
        .collect()
}
