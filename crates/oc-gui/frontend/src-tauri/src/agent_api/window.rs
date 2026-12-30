//! Translate a checked musical address into the existing range renderer's
//! isolation/tap inputs. The renderer owns dependency expansion and warming.
use crate::{
    commands::{DocumentBase, RangeFilter, RangeRequest},
    state::{
        AppState,
        clip_document::selector::{ResolvedRoot, Selector},
    },
};
use oc_dsl::timing::ProjectClock;

pub(super) fn resolve(
    state: &AppState,
    selector: Option<&str>,
    range: &mut RangeRequest,
    filter: &mut RangeFilter,
    bus: &mut Option<String>,
) -> Result<(), String> {
    let Some(text) = selector else { return Ok(()) };
    if range.start_s.is_some()
        || range.end_s.is_some()
        || range.start_bar.is_some()
        || range.end_bar.is_some()
        || range.tracks.is_some()
        || filter.is_targeted()
        || filter.exclude_tracks.is_some()
        || bus.is_some()
    {
        return Err("Pass one selector or explicit range and target fields, not both.".into());
    }
    let (selector, tap) = Selector::parse_signal(text).map_err(|issue| issue.message)?;
    if tap.is_some()
        && (filter.dry
            || range.stems
            || !range.capture_buses.is_empty()
            || !range.capture_detectors.is_empty()
            || !range.capture_stages.is_empty())
    {
        return Err(
            "A signal tap is a single output. Omit dry, stems and additional captures.".into(),
        );
    }
    let (document, base) = {
        let inner = state.lock_inner();
        let document = inner
            .authored
            .clone()
            .ok_or("Selectors require a clip project.")?;
        (document, DocumentBase::capture(&inner))
    };
    let target = selector.resolve(&document).map_err(|issue| issue.message)?;
    let span = match target.root {
        ResolvedRoot::Placement { id, .. } => {
            let spans = target.overview().map_err(|issue| issue.message)?;
            let [span] = spans.as_slice() else {
                return Err("Placement does not intersect this window.".into());
            };
            filter.placement_id = Some(id.0);
            filter.instrument_id = target.instrument_id().map(|id| id.0);
            (span.clipped_start, span.clipped_end)
        }
        ResolvedRoot::Form(_) => {
            return Err("Use project.section(name) for a render interval.".into());
        }
        ResolvedRoot::Preset(_) => {
            return Err("A preset has no project time. Audition a placement instead.".into());
        }
        ResolvedRoot::Clip(_) => return Err(
            "Use placement(name) for a project audition. A clip definition has no project time."
                .into(),
        ),
        root => {
            let time = target
                .range
                .ok_or("Specify range(start,end) or section(name) for this render.")?;
            match root {
                ResolvedRoot::Track { row, .. } => range.tracks = Some(vec![row]),
                ResolvedRoot::Bus(index) => *bus = Some(document.project.buses[index].name.clone()),
                ResolvedRoot::Project => {}
                _ => unreachable!(),
            }
            (time.start, time.end)
        }
    };
    let clock = ProjectClock::new(&document.project.properties())?;
    range.start_s = Some(clock.seconds_at_quarter(span.0.to_f64())?);
    range.end_s = Some(clock.seconds_at_quarter(span.1.to_f64())?);
    filter.tap = tap;
    filter.signal_selector = Some(text.to_owned());
    filter.resolved_on = Some(base);
    Ok(())
}
