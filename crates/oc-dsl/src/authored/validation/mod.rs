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
            D::Removed { replacement, .. } => ("authored.removed", Syntax, *replacement),
            D::Limit => ("authored.limit", Capacity, "Reduce source size or nesting."),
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
