//! Non-fatal parse warnings emitted alongside a parsed project.

use std::cell::RefCell;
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
    pub hint: &'static str,
    /// Generated exact `a/bq` terms may use wide denominators; only a
    /// handwritten edit treats those as an authoring-limit warning.
    pub manual_only: bool,
}

impl WarningHit {
    pub(crate) fn new(
        offset: usize,
        length: usize,
        kind: ParseWarningKind,
        hint: &'static str,
    ) -> Self {
        Self {
            offset,
            length,
            kind,
            hint,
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
                    hint: hit.hint.to_string(),
                })
        })
        .collect()
}
