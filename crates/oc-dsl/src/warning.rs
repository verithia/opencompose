//! Non-fatal parse warnings emitted alongside a parsed project.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::source_map::ByteSpan;

/// The rule family that produced a non-fatal parse warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ParseWarningKind {
    /// A unit denominator above the hand-authoring limit of 128.
    UnitDenominator,
    /// A decimal musical coefficient outside the hand-authoring limits.
    DecimalCoefficient,
    /// A lone bare decimal outside the hand-authoring limits.
    BareDecimal,
    /// The first omitted authoring hint and the number it represents.
    Omitted { count: usize },
}

impl ParseWarningKind {
    /// Stable diagnostic code for clients of the authored reader.
    pub fn authored_code(self) -> &'static str {
        match self {
            Self::UnitDenominator => "authored.unit_denominator",
            Self::DecimalCoefficient => "authored.decimal_coefficient",
            Self::BareDecimal => "authored.bare_decimal",
            Self::Omitted { .. } => "authored.omitted_warnings",
        }
    }
}

pub(crate) fn omitted_hint(count: usize) -> String {
    format!("{count} additional authoring warnings omitted.")
}

/// Reserve at least half of the document's diagnostic slots for semantic
/// findings. The last authoring slot holds a summary only on overflow.
pub const MAX_AUTHORING_WARNINGS: usize = crate::authored::MAX_DIAGNOSTICS / 2;

/// Declarations are parsed in dependency order. Retain the earliest hints
/// in source order, breaking ties in emission order, with bounded storage.
#[derive(Default)]
pub(crate) struct AuthoringWarnings {
    first: BTreeMap<(usize, usize), WarningHit>,
    total: usize,
}

impl AuthoringWarnings {
    pub fn total(&self) -> usize {
        self.total
    }

    pub fn record(&mut self, base: usize, mut hit: WarningHit) {
        hit.offset += base;
        self.total += 1;
        let key = (hit.offset, self.total);
        if self.first.len() == MAX_AUTHORING_WARNINGS {
            if self
                .first
                .last_key_value()
                .is_some_and(|(last, _)| key >= *last)
            {
                return;
            }
            self.first.pop_last();
        }
        self.first.insert(key, hit);
    }

    pub fn finish(mut self, source: &str) -> Vec<ParseWarning> {
        if self.total > MAX_AUTHORING_WARNINGS {
            let mut first_omitted = self.first.last_entry().expect("nonempty warning budget");
            first_omitted.get_mut().kind = ParseWarningKind::Omitted {
                count: self.total - (MAX_AUTHORING_WARNINGS - 1),
            };
        }
        finish_strict_warnings(source, self.first.into_values().collect())
    }
}

/// A located authoring warning. `span` covers the position term or duration
/// that carries the authored spelling; `hint` suggests a rewrite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseWarning {
    pub span: ByteSpan,
    pub kind: ParseWarningKind,
    pub hint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WarningHit {
    pub offset: usize,
    pub length: usize,
    pub kind: ParseWarningKind,
    pub hint: Cow<'static, str>,
    /// Generated exact `a/bq` terms may use wide denominators; only a
    /// handwritten edit treats those as an authoring-limit warning.
    pub manual_only: bool,
}

impl WarningHit {
    pub(crate) fn new(
        offset: usize,
        length: usize,
        kind: ParseWarningKind,
        hint: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            offset,
            length,
            kind,
            hint: hint.into(),
            manual_only: false,
        }
    }

    pub(crate) fn manual_only(mut self) -> Self {
        self.manual_only = true;
        self
    }
}

pub(crate) type WarningSink = Rc<RefCell<Vec<WarningHit>>>;

pub(crate) fn record_relative(sink: &WarningSink, base: usize, hits: Vec<WarningHit>) {
    if hits.is_empty() {
        return;
    }
    let mut sink = sink.borrow_mut();
    for mut hit in hits {
        hit.offset = hit.offset.saturating_add(base);
        sink.push(hit);
    }
}

pub(crate) fn take_warnings(sink: &WarningSink) -> Vec<WarningHit> {
    std::mem::take(&mut *sink.borrow_mut())
}

pub(crate) fn finish_warnings(source: &str, hits: Vec<WarningHit>) -> Vec<ParseWarning> {
    finish_warnings_with(source, hits, false)
}

pub(crate) fn finish_strict_warnings(source: &str, hits: Vec<WarningHit>) -> Vec<ParseWarning> {
    finish_warnings_with(source, hits, true)
}

fn finish_warnings_with(
    source: &str,
    hits: Vec<WarningHit>,
    include_manual_only: bool,
) -> Vec<ParseWarning> {
    let mut hits = hits;
    hits.sort_by_key(|hit| hit.offset);
    hits.into_iter()
        .filter(|hit| include_manual_only || !hit.manual_only)
        .filter_map(|hit| {
            let start = hit.offset.min(source.len());
            let end = start.saturating_add(hit.length).min(source.len());
            ByteSpan::checked(source, start, end)
                .ok()
                .map(|span| ParseWarning {
                    span,
                    kind: hit.kind,
                    hint: match hit.kind {
                        ParseWarningKind::Omitted { count } => omitted_hint(count),
                        _ => hit.hint.into_owned(),
                    },
                })
        })
        .collect()
}
