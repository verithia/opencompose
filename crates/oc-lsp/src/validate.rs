//! Adapt the DSL owner's validation result for language-server consumers.

use oc_dsl::{ast::Project, error::ValidationError};
use serde::{Deserialize, Serialize};

/// The validator's result in the shape the language server publishes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub errors: Vec<ValidationMessage>,
    pub warnings: Vec<ValidationMessage>,
    pub hints: Vec<ValidationMessage>,
}

/// One diagnostic with the AST path it applies to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationMessage {
    /// AST owner when supplied by the validator; otherwise the entire project.
    pub path: String,
    pub message: String,
    pub suggestion: Option<String>,
}

/// Validate a project through the DSL owner and report each error at its AST
/// path. Warnings and hints stay empty until the validator supplies them.
pub fn validate_project(project: &Project) -> ValidationReport {
    let errors: Vec<_> = oc_dsl::validate(project)
        .err()
        .unwrap_or_default()
        .into_iter()
        .map(|error| ValidationMessage {
            path: validation_path(&error),
            message: error.to_string(),
            suggestion: None,
        })
        .collect();
    ValidationReport {
        valid: errors.is_empty(),
        errors,
        warnings: Vec::new(),
        hints: Vec::new(),
    }
}

pub(crate) fn validation_path(error: &ValidationError) -> String {
    match error {
        ValidationError::TimeRangeOutOfBounds { track, phrase } => {
            format!("track:{track}.phrase:{phrase}")
        }
        ValidationError::DuplicateTrack { name } => format!("track:{name}"),
        ValidationError::DuplicatePreset { name } => format!("preset:{name}"),
        ValidationError::UnknownBus { track, .. } => format!("track:{track}.mix"),
        ValidationError::UnknownPreset { owner, .. } => owner.clone(),
        ValidationError::UnknownRoute { bus, .. } => format!("bus:{bus}"),
        ValidationError::UnknownControlLinkSource { link, .. } => format!("control_link:{link}"),
        ValidationError::InvalidValue { field, .. } => field.clone(),
        ValidationError::AutomationOverlap { path, .. } => path.clone(),
        ValidationError::NotYetPlayable { path, .. } => path.clone(),
        _ => "project".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_errors_keep_the_resolved_owner_path_and_location() {
        let source = "@project\n@bus hall\n  effects:\n    - gain: factor=1\n  automation: bus(hall).fx1.factor [1:1 - 3:1] {1:1=1}\n  automation: bus(hall).fx1.factor [2:1 - 4:1] {2:1=0.5}\n";
        let document =
            oc_dsl::parse_document(source, oc_dsl::source_map::SourceLimits::default()).unwrap();
        let diagnostics = document.validation_diagnostics();
        let overlap = diagnostics
            .iter()
            .find(|diagnostic| {
                matches!(diagnostic.error, ValidationError::AutomationOverlap { .. })
            })
            .unwrap_or_else(|| {
                panic!(
                    "missing overlap: {:?}",
                    diagnostics
                        .iter()
                        .map(|diagnostic| &diagnostic.error)
                        .collect::<Vec<_>>()
                )
            });
        assert_eq!(validation_path(&overlap.error), "bus:hall");
        assert_eq!(overlap.locate(&document), Some((5, 15)), "{overlap:?}");
        let report = validate_project(document.project());
        assert!(!report.valid);
        assert!(
            report
                .errors
                .iter()
                .any(|message| message.path == "bus:hall")
        );
    }

    #[test]
    fn not_yet_playable_errors_keep_their_owner_path() {
        let source = "@project\n@track t | instrument: synth/lead\n  mix: | send(hall: {tap: pre_fx})\n@bus hall\n";
        let document =
            oc_dsl::parse_document(source, oc_dsl::source_map::SourceLimits::default()).unwrap();
        let diagnostic = document
            .validation_diagnostics()
            .into_iter()
            .find(|diagnostic| {
                matches!(
                    diagnostic.error,
                    ValidationError::NotYetPlayable {
                        form: oc_dsl::error::PlaybackGap::SendPreFxTap,
                        ..
                    }
                )
            })
            .unwrap();
        assert_eq!(validation_path(&diagnostic.error), "track:t.mix");
        assert_eq!(diagnostic.locate(&document), Some((3, 22)));
    }
}
