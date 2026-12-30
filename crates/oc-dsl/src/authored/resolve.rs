//! Context-free queries leave the document's omissions intact.
use super::*;
use crate::address::{OutputPortDeclaration, OutputSelectorError, PortIndex};
use crate::units::UnitError;

#[derive(Debug, PartialEq)]
pub enum Extent {
    Musical(Rational),
    Seconds(Rational),
    /// Original media duration is required.
    Media,
    /// An elapsed position, tempo-follow or warp needs a playback clock.
    PlacementDependent,
}

impl ClipDefinition {
    pub fn extent(&self) -> Result<Extent, UnitError> {
        if let Some(length) = self.authored_length {
            return Ok(Extent::Musical(length));
        }
        self.content_extent()
    }
    pub(super) fn content_extent(&self) -> Result<Extent, UnitError> {
        let mut latest = Rational::zero();
        match &self.content {
            ClipContent::Sample(sample) => {
                if sample.tempo_follow == Some(true) || !sample.warp.is_empty() {
                    return Ok(Extent::PlacementDependent);
                }
                let Some(range) = &sample.source_range else {
                    return Ok(Extent::Media);
                };
                let duration = range.end.checked_sub(range.start)?.to_rational()?;
                if sample.bypass_processing == Some(true) {
                    return Ok(Extent::Seconds(duration));
                }
                let speed = Rational::parse_decimal(&sample.speed.unwrap_or(1.0).to_string())?;
                let stretch = Rational::parse_decimal(&sample.stretch.unwrap_or(1.0).to_string())?;
                return Ok(Extent::Seconds(
                    duration.checked_mul(stretch)?.checked_div(speed)?,
                ));
            }
            ClipContent::Instrument(clip) => return clip.visit_event_ends(|_, _, _| {}),
            ClipContent::Automation(clip) => {
                let mut cursor = Rational::zero();
                for point in &clip.points {
                    let Some(start) = local_start(point.position.as_ref(), cursor) else {
                        return Ok(Extent::PlacementDependent);
                    };
                    latest = latest.max(start);
                    cursor = advance(clip.step, start, start)?;
                }
            }
        }
        Ok(Extent::Musical(latest))
    }
}

impl InstrumentClip {
    /// Visit each duration-bearing event's end in clip-local quarters, with
    /// its instrument and event indices, and return the inferred extent.
    /// A dependent extent or error may leave the visitor with a partial scan.
    pub fn visit_event_ends(
        &self,
        mut visit: impl FnMut(usize, usize, Rational),
    ) -> Result<Extent, UnitError> {
        let mut latest = Rational::zero();
        for (part, instrument) in self.instruments.iter().enumerate() {
            let mut cursor = Rational::zero();
            for (index, event) in instrument.events.iter().enumerate() {
                let Some(start) = local_start(event.position.as_ref(), cursor) else {
                    return Ok(Extent::PlacementDependent);
                };
                let Some(duration) = event.duration() else {
                    cursor = advance(self.step, start, start)?;
                    continue;
                };
                let end = start.checked_add(duration)?;
                latest = latest.max(end);
                visit(part, index, end);
                cursor = advance(self.step, start, end)?;
            }
        }
        Ok(Extent::Musical(latest))
    }
}

impl AutomationClip {
    /// Locate an inserted anchor on the selected placement's first pass.
    /// Source validation checks the result on all passes and linked placements.
    pub fn insertion_index(
        &self,
        project: &Project,
        placement: &Placement,
        position: &Position,
    ) -> Result<usize, window::WindowError> {
        let clock = window::Clock::new(&project.properties())?;
        let (start, _, _) = clock.span(placement)?;
        let origin = clock.origin(start, placement.offset)?;
        self.insertion_index_at_origin(&clock, origin, position)
    }

    /// Locate an inserted anchor in the source editor's clock at project zero.
    pub fn source_insertion_index(
        &self,
        project: &Project,
        position: &Position,
    ) -> Result<usize, window::WindowError> {
        let clock = window::Clock::new(&project.properties())?;
        self.insertion_index_at_origin(&clock, Rational::zero(), position)
    }

    /// Locate a new point at the origin of an already resolved placement pass.
    pub fn insertion_index_in_pass(
        &self,
        clock: &window::PreparedClock,
        origin: Rational,
        position: &Position,
    ) -> Result<usize, window::WindowError> {
        self.insertion_index_at_origin(&clock.0, origin, position)
    }

    fn insertion_index_at_origin(
        &self,
        clock: &window::Clock,
        origin: Rational,
        position: &Position,
    ) -> Result<usize, window::WindowError> {
        let target = clock.local(origin, position)?;
        let mut cursor = origin;
        for (index, point) in self.points.iter().enumerate() {
            let at = match &point.position {
                Some(position) => clock.local(origin, position)?,
                None => cursor,
            };
            if at >= target {
                return Ok(index);
            }
            cursor = advance(self.step, at, at)?;
        }
        Ok(self.points.len())
    }

    /// Resolve a fixed-step point without baking any placement's tempo into
    /// its source. An elapsed predecessor makes that impossible in general.
    pub fn musical_anchor(&self, index: usize) -> Option<Rational> {
        let points = self.points.get(..=index)?;
        let start = points
            .iter()
            .rposition(|p| p.position.is_some())
            .unwrap_or(0);
        let mut cursor = Rational::zero();
        for point in &points[start..index] {
            let at = local_start(point.position.as_ref(), cursor)?;
            cursor = advance(self.step, at, at).ok()?;
        }
        local_start(points[index].position.as_ref(), cursor)
    }
}

impl InstrumentEvent {
    /// Written gate in quarter notes, including the implicit default. Controllers have no gate.
    pub fn duration(&self) -> Option<Rational> {
        let q = match &self.kind {
            EventKind::Notes { performance, .. } | EventKind::Hits { performance, .. } => {
                performance.duration
            }
            EventKind::Rest { duration } => *duration,
            EventKind::Controller(_) => return None,
        };
        Some(q.unwrap_or(Rational::from_i128(1)))
    }
}

fn local_start(position: Option<&Position>, cursor: Rational) -> Option<Rational> {
    match position {
        None => Some(cursor),
        Some(pos) => pos
            .exact()
            .filter(|e| e.time.is_zero() && !e.anchored)
            .map(|e| e.musical),
    }
}
pub(super) fn advance(
    step: StepMode,
    start: Rational,
    end: Rational,
) -> Result<Rational, UnitError> {
    match step {
        StepMode::Follow => Ok(end),
        StepMode::Fixed(length) => start.checked_add(length),
    }
}

#[derive(Debug, PartialEq)]
pub struct SelectedOutput<'a> {
    pub port: u32,
    /// Absent for the implicit unity main.
    pub mix: Option<&'a OutputMix>,
}

impl SelectedOutput<'_> {
    pub fn defaults_to_master(&self) -> bool {
        matches!(
            self.mix.map(|m| &m.routes),
            None | Some(AuthoredRoutes::Omitted)
        )
    }
}

#[derive(Debug, PartialEq)]
pub enum OutputError {
    MissingInstrument(InstrumentId),
    Selector(OutputSelectorError),
    MainEntry(OutputSelector),
    Duplicate {
        port: u32,
        first: OutputSelector,
        second: OutputSelector,
    },
}

impl InstrumentClip {
    /// Only an instrument's declarations select ports. Preset insert chains
    /// contribute no routing edges, even when they target another output.
    pub fn selected_outputs(
        &self,
        id: InstrumentId,
        ports: &[OutputPortDeclaration],
    ) -> Result<Vec<SelectedOutput<'_>>, OutputError> {
        let declaration = self
            .instruments
            .iter()
            .find(|d| d.id == id)
            .ok_or(OutputError::MissingInstrument(id))?;
        let index = PortIndex::new(ports);
        let resolve = |selector| {
            index
                .lookup(selector)
                .ok_or_else(|| OutputError::Selector(index.error(selector)))
        };
        let mut selected = Vec::new();
        let mut seen = std::collections::HashMap::new();
        for output in self.outputs.iter().filter(|o| o.instrument == id) {
            let port = resolve(&output.selector)?;
            if port == 1 {
                return Err(OutputError::MainEntry(output.selector.clone()));
            }
            if let Some(first) = seen.insert(port, output.selector.clone()) {
                return Err(OutputError::Duplicate {
                    port,
                    first,
                    second: output.selector.clone(),
                });
            }
            selected.push(SelectedOutput {
                port,
                mix: Some(&output.mix),
            });
        }
        if selected.is_empty() || declaration.main_mix.is_some() {
            selected.insert(
                0,
                SelectedOutput {
                    port: resolve(&OutputSelector::Main)?,
                    mix: declaration.main_mix.as_ref(),
                },
            );
        }
        Ok(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn midi_channels_are_checked_on_json_input() {
        for input in [0, 1, 16, 17] {
            let channel = serde_json::from_str::<MidiChannel>(&input.to_string());
            assert_eq!(
                channel.ok().map(MidiChannel::get),
                crate::midi::is_channel(input).then_some(input)
            );
        }
    }
    #[test]
    fn row_json_refuses_sound_and_preview_state() {
        for field in ["preset", "effects", "routes", "solo"] {
            let mut row =
                serde_json::json!({"id":1,"name":"A","color":null,"muted":false,"placements":[]});
            assert!(serde_json::from_value::<TrackRow>(row.clone()).is_ok());
            row[field] = serde_json::Value::Null;
            assert!(serde_json::from_value::<TrackRow>(row).is_err());
        }
    }
}
