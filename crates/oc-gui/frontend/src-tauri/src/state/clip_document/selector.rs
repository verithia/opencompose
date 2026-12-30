//! Resolve explicit authored targets on one checked document. Read and edit
//! adapters consume the same authored ordinals and occurrence coordinates.
use super::{ClipDocument, Issue};
use oc_dsl::{
    authored::{DefinitionSlot, InstrumentId, PlacementId, PreparedClock, TrackId},
    units::Rational,
};

mod base;
pub(crate) use base::event_base;
mod declarations;
mod events;
mod parse;
pub(crate) use parse::PlacementReadback;
mod resolve;
pub(crate) use resolve::marker_index;
#[cfg(test)]
mod tests;

#[derive(Debug)]
pub(crate) struct Selector {
    root: Root,
    pass: Option<u32>,
    instrument: Option<Address>,
    time: Option<TimeRestriction>,
}

#[derive(Debug)]
enum Address {
    Name(String),
    Id(u64),
}

impl Address {
    fn matches(&self, name: Option<&str>, id: u64) -> bool {
        match self {
            Self::Name(value) => name == Some(value.as_str()),
            Self::Id(value) => *value == id,
        }
    }
}

#[derive(Debug)]
enum Root {
    Project,
    Header,
    Marker(String),
    Section(String),
    Clip(Address),
    Track(Address),
    Bus(Address),
    Preset(Address),
    Placement(Address),
}

#[derive(Debug)]
enum TimeRestriction {
    Range {
        start: String,
        end: String,
        mode: MatchMode,
    },
    Section(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MatchMode {
    Onset,
    Overlap,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub start: Rational,
    pub end: Rational,
    pub mode: MatchMode,
}

impl Window {
    fn contains(self, start: Rational) -> bool {
        self.start <= start && start < self.end
    }

    fn intersects(self, start: Rational, end: Rational) -> bool {
        start < self.end && end > self.start
    }

    fn matches(self, start: Rational, end: Option<Rational>) -> bool {
        match (self.mode, end) {
            (MatchMode::Overlap, Some(end)) if end > start => self.intersects(start, end),
            _ => self.contains(start),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ResolvedRoot {
    Form(oc_dsl::authored::FormOwner),
    Bus(usize),
    Preset(usize),
    Project,
    Track {
        row: usize,
        id: TrackId,
    },
    Placement {
        row: usize,
        slot: usize,
        id: PlacementId,
        pass: Option<u32>,
    },
    Clip(DefinitionSlot),
}

pub(crate) struct ResolvedSelector<'a> {
    pub root: ResolvedRoot,
    pub range: Option<Window>,
    document: &'a ClipDocument,
    clock: PreparedClock,
    instrument: Option<(usize, InstrumentId)>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PlacementInterval {
    pub row: usize,
    pub slot: usize,
    pub track: TrackId,
    pub placement: PlacementId,
    pub clip: DefinitionSlot,
    pub start: Rational,
    pub end: Rational,
    pub clipped_start: Rational,
    pub clipped_end: Rational,
    pub pass: Option<u32>,
    pub pass_count: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Occurrence {
    pub track: TrackId,
    pub placement: PlacementId,
    pub pass: u32,
    pub start: Rational,
    pub end: Rational,
    pub origin: Rational,
}

#[derive(Debug)]
pub(crate) struct MatchedEvents {
    pub clip: DefinitionSlot,
    /// Absent for an automation clip's points.
    pub instrument: Option<InstrumentId>,
    pub instrument_ordinal: Option<usize>,
    pub occurrence: Option<Occurrence>,
    pub events: Vec<MatchedEvent>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MatchedEvent {
    pub ordinal: usize,
    /// Clip-relative musical positions in the selected clock context. Look up
    /// the authored position by ordinal to retain its original units.
    pub source_start: Rational,
    pub source_end: Option<Rational>,
    /// Written attack mapped into project time, before clipping at the pass.
    pub written_project_start: Option<Rational>,
    pub project_start: Option<Rational>,
    pub project_end: Option<Rational>,
}

const MAX_WORK: usize = 1_000_000;
const MAX_MATCHES: usize = 65_536;

fn limit() -> Issue {
    Issue::refusal(
        "clip.selector_limit",
        "Selector expands beyond the work limit. Use a narrower target.",
    )
}

fn charge(budget: &mut usize, count: usize) -> Result<(), Issue> {
    *budget = budget.checked_sub(count).ok_or_else(limit)?;
    Ok(())
}

fn timing(error: impl std::fmt::Display) -> Issue {
    Issue::refusal("clip.selector_time", error.to_string())
}
