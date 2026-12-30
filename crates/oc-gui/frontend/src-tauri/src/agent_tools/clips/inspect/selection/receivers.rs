//! Read one arrangement receiver without preparing a new playback graph.
use super::{ClipInput, Issue, Page, QueryArgs, ResolvedRoot, Selector, detail, label};
use crate::state::clip_document::{ClipSession, RouteFactsRead};
use oc_dsl::{
    ast,
    authored::{
        ClipContent, ClipDefinition, PreparedClock,
        lowering::{AutomationRead, AutomationReadOwner, AutomationScoreSlot, PerformanceId},
        preview::{IncomingSource, IncomingTarget, PreviewError},
        routing::PortId,
    },
    position::{PositionContext, parse_position},
    timing::ProjectClock,
    units::Rational,
};
use serde_json::{Value, json};

pub(in crate::agent_tools::clips) enum ReceiverRead<'a> {
    Effective(&'a ast::Project, u32),
    Routes(&'a RouteFactsRead),
}

fn unsupported() -> Issue {
    Issue::refusal(
        "clip.selector_unsupported",
        "Select one bus, master, or an audio placement with an optional instrument. Omit ranges and passes.",
    )
}

fn unavailable() -> Issue {
    Issue::refusal(
        "clip.automation_unavailable",
        "Effective automation needs a matching prepared playback projection.",
    )
}

fn route_issue(error: PreviewError) -> Issue {
    match error {
        PreviewError::Limit => Issue::refusal("clip.selector_limit", error.to_string()),
        PreviewError::NeedsOutputFacts => Issue::refusal("clip.route_facts", error.to_string()),
        _ => Issue::refusal("clip.routes_unavailable", error.to_string()),
    }
}

impl ReceiverRead<'_> {
    pub(super) fn epoch(&self) -> (u32, u64) {
        match self {
            Self::Routes(facts) => facts.read_epoch(),
            Self::Effective(_, rate) => (*rate, 0),
        }
    }

    pub(super) fn read(
        self,
        input: &ClipInput,
        args: &QueryArgs,
        page: &mut Page,
    ) -> Result<(usize, Value), Issue> {
        if args.resolved {
            return Err(Issue::refusal(
                "clip.arguments",
                "Use resolved only with events.",
            ));
        }
        let document = &input.document;
        let project = &document.project;
        let session = document.session.as_ref();
        let target = if args.selector.trim() == "master" {
            IncomingTarget::Master
        } else {
            let resolved = Selector::parse(&args.selector)?.resolve(document)?;
            if resolved.range.is_some() {
                return Err(unsupported());
            }
            match resolved.root {
                ResolvedRoot::Bus(index) => IncomingTarget::Bus(&project.buses[index]),
                ResolvedRoot::Placement {
                    row,
                    slot,
                    id,
                    pass: None,
                } => {
                    let clip = ClipSession::placed_clip_slot(session, project, row, slot)
                        .and_then(|slot| slot.get(project))
                        .ok_or_else(unsupported)?;
                    let instrument = match (&clip.content, resolved.instrument_slot()) {
                        (ClipContent::Instrument(body), Some(index)) => {
                            Some(&body.instruments[index])
                        }
                        (ClipContent::Instrument(_) | ClipContent::Sample(_), None) => None,
                        _ => return Err(unsupported()),
                    };
                    IncomingTarget::Placement {
                        row,
                        slot,
                        placement: id,
                        clip: &clip.name,
                        instrument,
                    }
                }
                _ => return Err(unsupported()),
            }
        };
        let receiver = match target {
            IncomingTarget::Master => json!({"kind":"master"}),
            IncomingTarget::Bus(bus) => json!({"kind":"bus","bus_id":bus.id}),
            IncomingTarget::Placement {
                placement,
                instrument,
                ..
            } => json!({
                "kind":"placement","placement_id":placement,"instrument_id":instrument.map(|part|part.id),
            }),
        };
        match self {
            Self::Routes(facts) => {
                let routes = document
                    .inspection
                    .incoming(project, facts, target)
                    .map_err(route_issue)?;
                let from = page.start(routes.len());
                for (source, route) in &routes[from..] {
                    if page.more {
                        break;
                    }
                    let source = source
                        .resolve(project)
                        .ok_or_else(|| route_issue(PreviewError::Invalid))?;
                    page.push(|| {
                        let identity = match source {
                            IncomingSource::Bus(bus) => json!({"kind":"bus","bus_id":bus.id,"name":label(&bus.name),"muted":bus.muted}),
                            IncomingSource::Placement { track, placement, clip } => json!({
                                "kind":"placement","track_id":track.id,"placement_id":placement.id,"clip_id":clip.id,
                                "track":label(&track.name),"name":placement.name.as_deref().map(label),"clip":label(&clip.name),
                                "muted":track.muted || placement.muted,
                            }),
                        };
                        let mut row = json!({
                            "source":identity,"index":route.index,"instrument_id":route.instrument,
                            "output_id":route.output,"receiver_instrument_id":route.receiver.map(|r|r.instrument),
                            "detector":route.detector,"implicit_master":route.index.is_none(),
                        });
                        if let Some(route) = source.authored_route(route) {
                            row["tap"] = json!(route.tap.unwrap_or_default());
                            row["name"] = json!(route.name.as_deref().map(label));
                            row["level"] = json!(route.level.map(oc_dsl::authored::serialize_level));
                            row["pan"] = json!(route.pan);
                            row = detail(row, "route", route);
                        }
                        row
                    });
                }
                Ok((routes.len(), json!({"receiver":receiver})))
            }
            Self::Effective(score, rate) => {
                let raw = args
                    .at
                    .as_deref()
                    .filter(|at| at.len() <= 256)
                    .ok_or_else(|| {
                        Issue::refusal(
                            "clip.arguments",
                            "Supply one short exact project position with at.",
                        )
                    })?;
                let clock = project.prepared_clock().ok_or_else(unavailable)?;
                let at = parse_position(raw, PositionContext::Project, None)
                    .map_err(|error| Issue::refusal("clip.position", error.to_string()))?;
                let at = clock
                    .project_position(&at)
                    .map_err(|error| Issue::refusal("clip.position", error.to_string()))?;
                let owner = match target {
                    IncomingTarget::Master => AutomationReadOwner::Master,
                    IncomingTarget::Bus(bus) => AutomationReadOwner::Bus(bus.id),
                    IncomingTarget::Placement {
                        placement,
                        instrument: Some(part),
                        ..
                    } => AutomationReadOwner::Performance(PerformanceId {
                        placement,
                        instrument: part.id,
                    }),
                    IncomingTarget::Placement { .. } => {
                        return Err(Issue::refusal(
                            "clip.selector_unsupported",
                            "Select one instrument on an instrument placement for effective_automation.",
                        ));
                    }
                };
                if input.document.playback_gap.is_some() {
                    return Err(unavailable());
                }
                let writes = session
                    .and_then(|session| session.automation_writes(owner))
                    .ok_or_else(unavailable)?;
                let mut count = 0;
                for write in writes
                    .iter()
                    .filter(|write| write.start <= at && at < write.end)
                {
                    count += 1;
                    page.push(|| {
                        let clip = ClipSession::definition_slot(session, project, write.clip)
                            .and_then(|slot| slot.get(project))
                            .map(AsRef::as_ref);
                        let mut row = writer_row(write, clip);
                        match evaluate(score, write, &clock, rate, at) {
                            Some(value) => row["target_value"] = value,
                            None => row["status"] = json!("value_unavailable"),
                        }
                        row
                    });
                }
                Ok((
                    count,
                    json!({"receiver":receiver,"at_q":at.to_string(),"projection":"unsmoothed_authored_target"}),
                ))
            }
        }
    }
}

fn writer_row(write: &AutomationRead, clip: Option<&ClipDefinition>) -> Value {
    let target = clip.and_then(|clip| match &clip.content {
        ClipContent::Automation(lane) => Some(label(&lane.target.canonical_text())),
        _ => None,
    });
    let output = match &write.output {
        Some(PortId::Number(number)) => json!({"number":number}),
        Some(PortId::Alias(alias)) => json!({"name":label(alias)}),
        None => Value::Null,
    };
    json!({
        "clip_id":write.clip,"placement_id":write.placement,"target":target,"output":output,
        "start_q":write.start.to_string(),"end_q":write.end.to_string(),
    })
}

fn evaluate(
    score: &ast::Project,
    write: &AutomationRead,
    clock: &PreparedClock,
    rate: u32,
    at: Rational,
) -> Option<Value> {
    let clock = clock.project_clock();
    let at = at.to_f64();
    let (lane, effects, track) = match write.slot {
        AutomationScoreSlot::Track { owner, index, gain } => {
            let track = score.tracks.get(owner)?;
            if gain {
                return gain_value(
                    track.gain_automation.get(index)?,
                    track.mix.volume_db,
                    clock,
                    rate,
                    at,
                );
            }
            (
                track.clips.iter().as_slice().get(index)?.as_automation()?,
                track.effects.as_slice(),
                Some(track),
            )
        }
        AutomationScoreSlot::Bus { owner, index, gain } => {
            let bus = score.buses.get(owner)?;
            if gain {
                return gain_value(
                    bus.gain_automation.get(index)?,
                    bus.volume_db,
                    clock,
                    rate,
                    at,
                );
            }
            (bus.automation.get(index)?, bus.effects.as_slice(), None)
        }
        AutomationScoreSlot::Master { index, gain } => {
            let master = score.master.as_ref()?;
            if gain {
                return gain_value(
                    master.gain_automation.get(index)?,
                    master.volume_db,
                    clock,
                    rate,
                    at,
                );
            }
            (
                master.automation.get(index)?,
                master.effects.as_slice(),
                None,
            )
        }
    };
    use oc_dsl::automation as curves;
    let (value, domain) = if let Some((selector, key)) = lane.effect_lane() {
        let index = curves::resolve_effect(effects, selector).ok()?;
        let effect = effects.get(index)?;
        let device = oc_engine::dsp::device_for_effect(&effect.effect_type);
        let domain = if matches!(effect.effect_type, ast::EffectType::Plugin(_)) {
            "normalized"
        } else {
            "device"
        };
        (
            curves::value_at(lane, clock, rate, at, |value| {
                oc_engine::automation::effect_curve_point_value(lane, key, value, device)
            }),
            domain,
        )
    } else if let Some(name) = curves::decode_plugin_automation_param(&lane.param) {
        let normalization = oc_engine::automation::patch_normalization(score, track?);
        (
            curves::value_at(lane, clock, rate, at, |value| {
                oc_engine::automation::patch_point_value(normalization, &name, value)
                    .ok_or_else(|| "Expected a numeric patch point".into())
            }),
            "normalized",
        )
    } else if curves::is_pitch_bend_lane(&lane.param) {
        (
            curves::value_at(lane, clock, rate, at, |value| match value {
                ast::ParamValue::Cents(value) => Ok(*value),
                _ => Err("Expected cents".into()),
            }),
            "cents",
        )
    } else {
        return None;
    };
    let value = value.ok()??;
    Some(json!({"value":value,"domain":domain,"smoothing_ms":lane.smoothing_ms}))
}

fn gain_value(
    clip: &ast::GainAutomation,
    base_db: f64,
    clock: &ProjectClock,
    rate: u32,
    at: f64,
) -> Option<Value> {
    let sample = clock.sample_at_quarter(at, rate).ok()?;
    let curve = oc_dsl::gain_automation::compile_segments(clip, clock, rate).ok()?;
    let relative = curve.envelope_value(sample as f64)?;
    let value = relative * 10.0_f64.powf(base_db / 20.0);
    Some(json!({"value":value,"domain":"linear_gain","smoothing_ms":0}))
}
