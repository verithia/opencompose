//! Bounded reads of the authored document. Borrow the installed tree for
//! one stamped read. Never clone a definition to inspect one of its rows.
use super::{AppStateInner, ClipDocument, Issue};
use crate::agent_tools::project_query::{GetArgs, View};
use crate::ai::agent_loop::wire::MAX_SENT_CHARS;
use crate::state::clip_document::inspection::TargetIndex;
use oc_dsl::authored::{
    AuthoredRoutes, Bus, ClipContent, ClipId, ExplicitOutputConfiguration, InstrumentDefinition,
    OutputMix, OutputSelector, PlacedContent, Project,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

// Leave room for the stamped envelope inside the panel's 8,000-character
// inline reply. Count encoded bytes, including escapes, rather than glyphs.
const ROW_BYTES: usize = MAX_SENT_CHARS - 1000;

pub(super) fn label(name: &str) -> String {
    let mut chars = name.chars();
    let mut text: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

#[cfg(test)]
thread_local! {
    static BEFORE_SEARCH: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

pub(super) fn search<'a>(
    targets: impl FnOnce() -> Result<&'a TargetIndex, Issue>,
    args: crate::agent_tools::search::SearchArgs,
    revision: u64,
    epoch: u64,
) -> Result<Value, Issue> {
    #[cfg(test)]
    if let Some(change) = BEFORE_SEARCH.take() {
        change();
    }

    let kinds = args
        .kinds
        .as_ref()
        .map(|kinds| {
            kinds
                .iter()
                .map(|kind| {
                    kind.clip_name().ok_or_else(|| {
                        Issue::refusal("clip.search", "Choose a clip project search kind.")
                    })
                })
                .collect::<Result<HashSet<_>, _>>()
        })
        .transpose()?;
    if args.query.is_empty() || args.query.chars().count() > oc_dsl::search::MAX_QUERY_CHARS {
        return Err(Issue::refusal("clip.search", "Use a short search query."));
    }
    let key = args.query.to_lowercase();
    let limit = args
        .limit
        .map_or(oc_dsl::search::DEFAULT_LIMIT, |n| n as usize)
        .clamp(1, oc_dsl::search::MAX_LIMIT);
    let mut hits = Vec::new();
    let mut remaining = MAX_SENT_CHARS - 512;
    let mut truncated = false;
    for target in targets()?.rows() {
        if kinds
            .as_ref()
            .is_some_and(|kinds| !kinds.contains(target.kind))
        {
            continue;
        }
        let path = format!("{}:{}", target.kind, target.id);
        if !target.name.to_lowercase().contains(&key) && !path.contains(&key) {
            continue;
        }
        if hits.len() == limit {
            truncated = true;
            break;
        }
        let hit = json!({"kind":target.kind,"id":target.id,"path":path,"name":label(&target.name),
            "affected_placements":target.affected_placements});
        let Some(headroom) = remaining.checked_sub(hit.to_string().len() + 1) else {
            truncated = true;
            break;
        };
        remaining = headroom;
        hits.push(hit);
    }
    Ok(
        json!({"content_epoch":epoch,"revision":revision,"results":hits,
        "count":hits.len(),"truncated":truncated}),
    )
}

fn summary(doc: &ClipDocument) -> Value {
    let p = &doc.project;
    let mut clips = 0;
    let mut instruments = 0;
    let mut events = 0;
    let mut samples = 0;
    let mut lanes = 0;
    let mut points = 0;
    for clip in p.definitions() {
        clips += 1;
        match &clip.content {
            ClipContent::Instrument(body) => {
                instruments += body.instruments.len();
                events += body
                    .instruments
                    .iter()
                    .map(|i| i.events.len())
                    .sum::<usize>();
            }
            ClipContent::Sample(_) => samples += 1,
            ClipContent::Automation(lane) => {
                lanes += 1;
                points += lane.points.len();
            }
        }
    }
    let gap = doc.playback_gap.as_ref().map(|g| json!({
        "code":g.code, "form":g.form, "owner":g.owner.as_deref().map(label), "message":label(&g.message)
    }));
    json!({"name":p.name.as_deref().map(label), "tempo":p.clock.tempo,
        "time_signature":p.clock.time_signature, "playback_gap":gap,
        "clip_count":clips, "shared_clip_count":p.clips.len(),
        "placement_count":p.tracks.iter().map(|t| t.placements.len()).sum::<usize>(),
        "preset_count":p.presets.len(), "bus_count":p.buses.len(),
        "instrument_count":instruments, "event_count":events, "sample_count":samples,
        "automation_count":lanes, "point_count":points})
}

struct Page {
    skip: usize,
    limit: usize,
    bytes: usize,
    more: bool,
    rows: Vec<Value>,
}

impl Page {
    // Jump over a slice in constant time, including earlier groups.
    fn start(&mut self, len: usize) -> usize {
        let start = self.skip.min(len);
        self.skip -= start;
        start
    }

    // Delay formatting until after the offset and filter. Once the next
    // row cannot fit, never skip ahead to a smaller row.
    fn push(&mut self, build: impl FnOnce() -> Value) {
        if self.more {
            return;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        if self.rows.len() == self.limit {
            self.more = true;
            return;
        }
        let row = build();
        let bytes = row.to_string().len() + 1;
        if !self.rows.is_empty() && self.bytes + bytes > ROW_BYTES {
            self.more = true;
            return;
        }
        self.bytes += bytes;
        self.rows.push(row);
    }
}

// Position spellings, chords, routes and automation values can individually
// exceed the entire page. Return their identity and an explicit omission so
// the caller can still advance and extract the exact owner.
fn detail(mut row: Value, field: &str, data: &impl serde::Serialize) -> Value {
    let mut bytes = [0u8; ROW_BYTES - 1600];
    if serde_json::to_writer(&mut bytes[..], data).is_err() {
        row["oversized"] = json!(true);
        return row;
    }
    exact(row, field, data)
}

// Compound timings can exceed the integer range of a JSON Value. Convert
// bounded data directly so a wide rational neither panics nor rounds to f64.
fn exact(mut row: Value, field: &str, data: &impl serde::Serialize) -> Value {
    match serde_json::to_value(data) {
        Ok(value) => row[field] = value,
        Err(_) => row["oversized"] = json!(true),
    }
    row
}

pub(super) fn read(
    inner: &AppStateInner,
    doc: &ClipDocument,
    view: View,
    args: &GetArgs,
    targets: Option<&TargetIndex>,
) -> Result<Value, Issue> {
    let p = &doc.project;
    let mut reply = if view == View::Summary {
        summary(doc)
    } else {
        let offset = args.offset.unwrap_or(0) as usize;
        let mut page = Page {
            skip: offset,
            limit: args.limit.unwrap_or(20) as usize,
            bytes: 0,
            more: false,
            rows: vec![],
        };
        if let Some(index) = targets {
            target_page(index, &mut page);
        } else {
            collect(p, view, args.owner_id, &mut page);
        }
        let count = page.rows.len();
        json!({"owner_id":args.owner_id, "offset":offset, "count":count, "items":page.rows,
            "next_offset":page.more.then_some(offset + count)})
    };
    reply["view"] = json!(view);
    reply["workspace"] = json!("clips");
    reply["dirty"] = json!(inner.dirty);
    reply["track_count"] = json!(p.tracks.len());
    reply["revision"] = json!(inner.revision);
    reply["content_epoch"] = json!(inner.content_epoch);
    if reply.to_string().len() > MAX_SENT_CHARS {
        return Err(Issue::refusal(
            "clip.page_size",
            "Extract the individual owner instead.",
        ));
    }
    Ok(reply)
}

fn target_page(index: &TargetIndex, page: &mut Page) {
    let targets = index.rows();
    let start = page.start(targets.len());
    for row in &targets[start..] {
        page.push(|| {
            let owner = row.parent.map(|(kind, id)| {
                if kind == "master" {
                    kind.to_owned()
                } else {
                    format!("{kind}:{id}")
                }
            });
            json!({"kind":row.kind,"id":row.id,"path":format!("{}:{}",row.kind,row.id),
                "name":label(&row.name),"owner":owner,
                "affected_placements":row.affected_placements,"clip_kind":row.clip_kind})
        });
        if page.more {
            return;
        }
    }
}

fn collect(p: &Project, view: View, owner: Option<u64>, page: &mut Page) {
    let include = |id| owner.is_none_or(|wanted| wanted == id);
    if view == View::Placements {
        for track in p.tracks.iter().filter(|t| include(t.id.0)) {
            for item in &track.placements[page.start(track.placements.len())..] {
                page.push(|| {
                    let (clip, shared) = match &item.content {
                        PlacedContent::Inline(c) => (Some(c.id),false),
                        PlacedContent::Shared(r) => (r.id,true),
                    };
                    let row = json!({"id":item.id,"path":format!("placement:{}",item.id.0),
                        "track_id":track.id,"clip_id":clip,"shared":shared,"name":item.name.as_deref().map(label),
                        "muted":item.muted,"track_muted":track.muted});
                    let row = exact(row, "offset", &item.offset);
                    let row = exact(row, "loop_length", &item.loop_length);
                    detail(row, "pass", &item.pass)
                });
                if page.more {
                    return;
                }
            }
        }
        return;
    }
    let mixes = matches!(view, View::Outputs | View::Routes);
    let presets: HashMap<_, _> = if view == View::Instruments {
        p.presets.iter().map(|p| (p.name.as_str(), p.id)).collect()
    } else {
        HashMap::new()
    };
    for clip in p.definitions() {
        let id = clip.id;
        if page.more {
            return;
        }
        match &clip.content {
            ClipContent::Instrument(body) => {
                if view == View::Events {
                    for part in body.instruments.iter().filter(|i| include(i.id.0)) {
                        for (index, event) in part
                            .events
                            .iter()
                            .enumerate()
                            .skip(page.start(part.events.len()))
                        {
                            page.push(|| detail(json!({"id":event.id,"clip_id":id,"instrument_id":part.id,"index":index}), "event", event));
                            if page.more {
                                return;
                            }
                        }
                    }
                } else if mixes || (view == View::Instruments && include(id.0)) {
                    let extra: HashSet<_> = body.outputs.iter().map(|out| out.instrument).collect();
                    for part in &body.instruments {
                        let main = part.main_mix.is_some() || !extra.contains(&part.id);
                        if view == View::Instruments {
                            page.push(|| {
                                let row = json!({"id":part.id,"path":format!("instrument:{}",part.id.0),
                                    "name":label(&part.name),"clip_id":id,"preset_id":presets.get(part.preset.as_str()),
                                    "preset":label(&part.preset),"main_selected":main,"event_count":part.events.len(),
                                    "channel":part.midi_channel,"transpose":part.transpose});
                                exact(row, "step", &body.step)
                            });
                        } else if main && include(part.id.0) {
                            output(page, view, Output::Main(id, part));
                        }
                        if page.more {
                            return;
                        }
                    }
                    if mixes {
                        for out in body.outputs.iter().filter(|o| include(o.instrument.0)) {
                            output(page, view, Output::Extra(id, out));
                            if page.more {
                                return;
                            }
                        }
                    }
                }
            }
            ClipContent::Sample(sample) if mixes && include(id.0) => {
                output(page, view, Output::Sample(id, &sample.mix));
            }
            ClipContent::Automation(lane) if view == View::Automation => {
                page.push(|| {
                    let row = json!({"clip_id":id, "path":format!("clip:{}",id.0),
                        "target":label(&lane.target.canonical_text()),"hold":lane.hold,
                        "mode":lane.mode,"lfo":lane.lfo.is_some(),"point_count":lane.points.len()});
                    exact(row, "step", &lane.step)
                });
            }
            ClipContent::Automation(lane) if view == View::Points && include(id.0) => {
                for (index, point) in lane
                    .points
                    .iter()
                    .enumerate()
                    .skip(page.start(lane.points.len()))
                {
                    page.push(|| {
                        detail(
                            json!({"clip_id":id,"id":point.id,"index":index}),
                            "point",
                            point,
                        )
                    });
                    if page.more {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
    if mixes {
        for bus in p.buses.iter().filter(|b| include(b.id.0)) {
            output(page, view, Output::Bus(bus));
            if page.more {
                return;
            }
        }
    }
}

enum Output<'a> {
    Main(ClipId, &'a InstrumentDefinition),
    Extra(ClipId, &'a ExplicitOutputConfiguration),
    Sample(ClipId, &'a OutputMix),
    Bus(&'a Bus),
}

fn output(page: &mut Page, view: View, output: Output<'_>) {
    let (kind, id, clip_id, extra, mix) = match output {
        Output::Main(clip, part) => (
            "instrument",
            part.id.0,
            Some(clip),
            None,
            part.main_mix.as_ref(),
        ),
        Output::Extra(clip, out) => (
            "instrument",
            out.instrument.0,
            Some(clip),
            Some(out),
            Some(&out.mix),
        ),
        Output::Sample(clip, mix) => ("clip", clip.0, Some(clip), None, Some(mix)),
        Output::Bus(bus) => ("bus", bus.id.0, None, None, Some(&bus.mix)),
    };
    // Extra ports are siblings of the instrument in the clip. Labels can
    // coincide after abbreviation, so join routes by their authored output ID.
    let base = || {
        let main = OutputSelector::Main;
        let selector = extra.map_or(&main, |out| &out.selector);
        json!({"owner":format!("{kind}:{id}"), "owner_id":id, "clip_id":clip_id,
            "output_id":extra.map(|out| out.id), "port":label(&selector.canonical_selector())})
    };
    let routes = match mix.map(|m| &m.routes) {
        Some(AuthoredRoutes::Explicit(routes)) => Some(routes),
        _ => None,
    };
    if view == View::Outputs {
        page.push(|| {
            let mut row = base();
            row["gain"] = json!(mix.and_then(|m| m.gain));
            row["pan"] = json!(mix.and_then(|m| m.pan));
            row["routing"] = json!(match routes {
                None => "master",
                Some(r) if r.is_empty() => "disconnected",
                Some(_) => "explicit",
            });
            row["route_count"] = json!(routes.map_or(1, Vec::len));
            row
        });
    } else if let Some(routes) = routes {
        for (index, route) in routes.iter().enumerate().skip(page.start(routes.len())) {
            page.push(|| {
                let mut row = base();
                row["index"] = json!(index);
                detail(row, "route", route)
            });
            if page.more {
                return;
            }
        }
    } else {
        page.push(|| {
            let mut row = base();
            row["implicit_master"] = json!(true);
            row
        });
    }
}

#[cfg(test)]
mod tests;
