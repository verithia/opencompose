use std::collections::HashMap;

const MAX_WARNINGS: usize = 64;
const MAX_CLASS_CHARS: usize = 128;
const MAX_MESSAGE_CHARS: usize = 320;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportWarningKind {
    Unsupported,
    Approximation,
    MissingDependency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportActivity {
    Active,
    Inactive,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportScope {
    Preset,
    Oscillator,
    VoiceRoute,
    Effect,
    EffectRoute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub struct ImportContext {
    pub kind: ImportWarningKind,
    pub activity: ImportActivity,
    pub scope: ImportScope,
}

/// A deduplicated mapping finding and the number of its occurrences.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ImportWarning {
    pub class: String,
    pub message: String,
    pub count: usize,
    #[serde(flatten)]
    pub context: ImportContext,
}

/// Bounded review of one preset conversion, including the count outside the report.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ImportDiagnostics {
    #[serde(skip)]
    pub(super) asset_slot: usize,
    #[serde(skip)]
    pub(super) asset_failures: [Option<String>; 3],
    #[serde(skip)]
    pub(super) required_assets: [bool; 3],
    warnings: Vec<ImportWarning>,
    omitted: usize,
    #[serde(skip)]
    index: HashMap<(String, ImportContext), usize>,
}

impl ImportDiagnostics {
    /// Capture source failures independently of the bounded advisory list.
    /// The modulation pass can activate a source with zero initial gain.
    pub(super) fn asset_failure(
        &mut self,
        class: impl Into<String>,
        message: String,
        context: ImportContext,
    ) {
        let failure = &mut self.asset_failures[self.asset_slot];
        if failure.is_none() {
            *failure = Some(bounded_text(message.clone(), MAX_MESSAGE_CHARS));
        }
        self.record(class, message, context);
    }

    pub(super) fn missing_source(&mut self, class: impl Into<String>, message: String) {
        self.asset_failure(
            class,
            message,
            ImportContext {
                kind: ImportWarningKind::MissingDependency,
                activity: ImportActivity::Unknown,
                scope: ImportScope::Oscillator,
            },
        );
    }

    /// Record a residual whose activation conditions are unknown.
    pub fn warn(&mut self, class: impl Into<String>, message: impl Into<String>) {
        self.record(
            class,
            message,
            ImportContext {
                kind: ImportWarningKind::Unsupported,
                activity: ImportActivity::Unknown,
                scope: ImportScope::Preset,
            },
        );
    }

    pub fn record(
        &mut self,
        class: impl Into<String>,
        message: impl Into<String>,
        context: ImportContext,
    ) {
        let class = bounded_text(class.into(), MAX_CLASS_CHARS);
        let key = (class, context);
        if let Some(&index) = self.index.get(&key) {
            self.warnings[index].count += 1;
        } else if self.warnings.len() >= MAX_WARNINGS {
            self.omitted += 1;
        } else {
            self.warnings.push(ImportWarning {
                class: key.0.clone(),
                message: bounded_text(message.into(), MAX_MESSAGE_CHARS),
                context,
                count: 1,
            });
            self.index.insert(key, self.warnings.len() - 1);
        }
    }

    pub fn warnings(&self) -> &[ImportWarning] {
        &self.warnings
    }

    pub fn omitted(&self) -> usize {
        self.omitted
    }

    pub fn is_empty(&self) -> bool {
        self.warnings.is_empty()
    }

    pub fn log(&self) {
        for warning in &self.warnings {
            if warning.context.activity != ImportActivity::Inactive {
                log::warn!("Preset import: {}", warning.message);
            }
        }
        if self.omitted != 0 {
            log::warn!("Preset import: {} additional findings", self.omitted);
        }
    }
}

fn bounded_text(mut text: String, max_chars: usize) -> String {
    if let Some((index, _)) = text.char_indices().nth(max_chars) {
        text.truncate(index);
        text.shrink_to_fit();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_diagnostics_bound_examples_and_keep_counts_by_context() {
        let mut diagnostics = ImportDiagnostics::default();
        let context = |activity| ImportContext {
            kind: ImportWarningKind::Unsupported,
            activity,
            scope: ImportScope::VoiceRoute,
        };
        diagnostics.record("target", "first", context(ImportActivity::Active));
        diagnostics.record("target", "inactive", context(ImportActivity::Inactive));
        for index in 0..MAX_WARNINGS {
            diagnostics.warn(format!("other-{index}"), "声".repeat(MAX_MESSAGE_CHARS + 1));
        }
        diagnostics.record("target", "later", context(ImportActivity::Active));
        assert_eq!(diagnostics.warnings().len(), MAX_WARNINGS);
        assert_eq!(diagnostics.omitted(), 2);
        assert_eq!(diagnostics.warnings()[0].message, "first");
        assert_eq!(diagnostics.warnings()[0].count, 2);
        assert_eq!(diagnostics.warnings()[1].count, 1);
        assert_eq!(
            diagnostics.warnings()[2].message.chars().count(),
            MAX_MESSAGE_CHARS
        );
    }
}
