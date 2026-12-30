//! A bounded projection of the same match used for a local mutation.
use super::super::{ClipInput, target_index_unavailable};
use super::{Page, detail, label};
use crate::{
    commands::clip_local::{QueryArgs, QueryOp, adjacent_points},
    state::clip_document::{
        Issue,
        selector::{ResolvedRoot, Selector},
    },
};
use oc_dsl::authored::{ClipContent, ClipDefinition};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod receivers;
pub(in crate::agent_tools::clips) use receivers::ReceiverRead;

fn add_take_fields(
    row: &mut Value,
    project: &oc_dsl::authored::Project,
    p: &oc_dsl::authored::Placement,
    track_muted: bool,
    clip: &ClipDefinition,
) {
    if p.take_group.is_none() && p.take.is_none() {
        return;
    }
    let duration = |v| oc_dsl::authored::serialize_offset(project, v);
    row["take_group"] = json!(p.take_group);
    row["take"] = json!(p.take);
    row["muted"] = json!(p.muted);
    row["track_muted"] = json!(track_muted);
    row["offset"] = json!(p.offset.map(duration));
    row["trim"] = json!(p.trim.map(oc_dsl::authored::serialize_level));
    row["fade_in"] = json!(p.fades.fade_in.map(duration));
    row["fade_out"] = json!(p.fades.fade_out.map(duration));
    if let ClipContent::Sample(sample) = &clip.content {
        row["source_range_seconds"] = json!(
            sample
                .source_range
                .as_ref()
                .map(|r| [r.start.to_f64(), r.end.to_f64()])
        );
    }
}

fn event_id(def: &ClipDefinition, part: Option<usize>, index: usize) -> Option<u64> {
    match (&def.content, part) {
        (ClipContent::Instrument(body), Some(i)) => {
            Some(body.instruments.get(i)?.events.get(index)?.id.0)
        }
        (ClipContent::Automation(lane), None) => Some(lane.points.get(index)?.id.0),
        _ => None,
    }
}

pub(in crate::agent_tools::clips) fn check_base(
    stamp: super::super::ClipStamp,
    args: &QueryArgs,
) -> Result<(), Issue> {
    let offset = args.offset.unwrap_or(0);
    match (
        args.document_start,
        args.expected_revision,
        args.expected_content_epoch,
    ) {
        (None, None, None) if offset == 0 => {}
        (Some(start), Some(revision), Some(epoch)) => {
            stamp.check_read_base(start, revision.0, epoch)?
        }
        _ => {
            return Err(Issue::refusal(
                "clip.base",
                "Pass document_start, expected_revision and expected_content_epoch together for subsequent pages.",
            ));
        }
    }
    Ok(())
}

pub(in crate::agent_tools::clips) fn read(
    input: &ClipInput,
    args: QueryArgs,
    receiver_read: Option<ReceiverRead<'_>>,
) -> Result<Value, Issue> {
    let offset = args.offset.unwrap_or(0);
    let route_epoch = receiver_read.as_ref().map(ReceiverRead::epoch);
    // Revision fixes source order. Bind the next ordinal to this projection,
    // so a cursor from another range cannot silently skip its first events.
    let cursor = |index: usize| -> Result<String, Issue> {
        let mut digest = Sha256::new();
        serde_json::to_writer(
            &mut digest,
            &(
                "oc.query.v1",
                input.stamp.document_start,
                input.stamp.revision,
                input.stamp.epoch,
                &args.op,
                &args.selector,
                &args.at,
                route_epoch,
                args.resolved,
                index,
            ),
        )
        .map_err(|_| target_index_unavailable())?;
        Ok(format!("{:x}", digest.finalize()))
    };
    if (offset == 0 && args.cursor.is_some())
        || (offset != 0 && args.cursor.as_deref() != Some(cursor(offset)?.as_str()))
    {
        return Err(Issue::refusal(
            "clip.cursor",
            "Repeat the query with its original selector, projection and continuation.",
        ));
    }
    let mut page = Page {
        skip: offset,
        limit: args.limit.unwrap_or(20).clamp(1, 50),
        bytes: 0,
        more: false,
        rows: Vec::new(),
    };
    let finish = |page: Page, matched, details: Option<Value>| -> Result<Value, Issue> {
        let next = page.more.then(|| offset + page.rows.len());
        let mut result = json!({"document_start":input.stamp.document_start,"revision":input.stamp.revision,
            "content_epoch":input.stamp.epoch,"matched":matched,"items":page.rows,"next_offset":next});
        if let Some(next) = next {
            result["next_cursor"] = json!(cursor(next)?);
        }
        if let Some(Value::Object(details)) = details {
            result.as_object_mut().unwrap().extend(details);
        }
        Ok(result)
    };
    if let Some(receiver_read) = receiver_read {
        let (count, details) = receiver_read.read(input, &args, &mut page)?;
        return finish(page, count, Some(details));
    }
    if matches!(args.op, QueryOp::Declaration) {
        if offset != 0 {
            return Err(Issue::refusal(
                "clip.arguments",
                "A declaration query returns one owner.",
            ));
        }
        let read = super::super::targets::read_declaration(
            &input.document,
            &input.source,
            &args.selector,
            (
                input.stamp.document_start,
                input.stamp.revision,
                input.stamp.epoch,
            ),
        )?;
        let mut item = json!({"kind": read.kind, "name": label(read.name)});
        if let Some(id) = read.id {
            item["id"] = json!(id);
            item["path"] = json!(format!("{}:{id}", read.kind));
        }
        let item = detail(item, "dsl", &read.dsl);
        let mut result = json!({
            "document_start": input.stamp.document_start,
            "revision": input.stamp.revision,
            "content_epoch": input.stamp.epoch,
            "matched": 1,
            "items": [item],
            "declaration_base": read.declaration_base,
            "declaration_base_scope": if read.current_revision_only { "current_revision" } else { "owner" },
        });
        if let Some(insert_base) = read.insert_base {
            result["insert_base"] = json!(insert_base);
        }
        return Ok(result);
    }
    let selected = Selector::parse(&args.selector)?.resolve(&input.document)?;
    let project = &input.document.project;
    let missing = target_index_unavailable;
    let mut event_base = None;
    let count = match args.op {
        QueryOp::Declaration
        | QueryOp::PresetCheck
        | QueryOp::PresetLibrary
        | QueryOp::EffectiveAutomation
        | QueryOp::IncomingRoutes => {
            unreachable!("checked on the borrowed document")
        }
        QueryOp::Form => {
            let scope = match selected.root {
                ResolvedRoot::Project if selected.range.is_none() => None,
                ResolvedRoot::Form(owner) => Some(owner),
                _ => {
                    return Err(Issue::refusal(
                        "clip.selector_unsupported",
                        "Use project, header, marker(name) or section(name) for form.",
                    ));
                }
            };
            form(input, scope, &mut page)?
        }
        QueryOp::UnusedClips => {
            if !matches!(selected.root, ResolvedRoot::Project) || selected.range.is_some() {
                return Err(Issue::refusal(
                    "clip.selector_unsupported",
                    "Use the project selector to list unused clip definitions.",
                ));
            }
            unused_clips(input, &mut page)?
        }
        QueryOp::Placements | QueryOp::Overview => {
            let rows = if matches!(args.op, QueryOp::Overview) {
                selected.overview()?
            } else {
                selected.placements()?
            };
            for item in rows.iter().skip(page.start(rows.len())) {
                if page.more {
                    break;
                }
                let clip = item.clip.get(project).ok_or_else(missing)?;
                let track = &project.tracks[item.row];
                let placement = &track.placements[item.slot];
                page.push(|| {
                let mut row = json!({
                    "track_id": item.track, "track": label(&track.name),
                    "placement_id": item.placement, "name": placement.name.as_deref().map(label),
                    "clip_id": clip.id, "clip": label(&clip.name),
                    "start_q": item.start.to_string(), "end_q": item.end.to_string(),
                    "continues_from_left": item.start < item.clipped_start,
                    "continues_to_right": item.clipped_end < item.end,
                    "clipped_start_q": item.clipped_start.to_string(),
                    "clipped_end_q": item.clipped_end.to_string(),
                    "pass": item.pass, "pass_count": item.pass_count
                });
                add_take_fields(&mut row, project, placement, track.muted, clip);
                row
            });
            }
            rows.len()
        }
        QueryOp::Events => {
            let groups = selected.events()?;
            event_base = crate::state::clip_document::selector::event_base(
                &input.document,
                &input.source,
                &args.selector,
                (
                    input.stamp.document_start,
                    input.stamp.revision,
                    input.stamp.epoch,
                ),
                &groups,
            )?;
            let session = input.document.session.as_ref().ok_or_else(missing)?;
            let reader = session.readback(&input.source).ok_or_else(missing)?;
            'groups: for group in &groups {
                let skip = page.start(group.events.len());
                if skip == group.events.len() {
                    continue;
                }
                let live = group.clip.get(project).ok_or_else(missing)?;
                let parsed = group
                    .clip
                    .at_ordinal(reader.project())
                    .ok_or_else(missing)?;
                let uses = input.document.indexed_clip_uses(group.clip);
                for event in &group.events[skip..] {
                    if page.more {
                        break 'groups;
                    }
                    let id = event_id(live, group.instrument_ordinal, event.ordinal)
                        .ok_or_else(missing)?;
                    let parser_id = event_id(parsed, group.instrument_ordinal, event.ordinal)
                        .ok_or_else(missing)?;
                    let line = reader
                        .line_span(parser_id)
                        .and_then(|s| s.text(reader.text()))
                        .ok_or_else(missing)?;
                    page.push(|| {
                    let mut row=json!({"clip_id":live.id,"instrument_id":group.instrument,"uses":uses,"index":event.ordinal});
                    row[if group.instrument.is_some(){"event_id"}else{"point_id"}]=json!(id);
                    if let Some(at)=group.occurrence{
                        row["placement_id"]=json!(at.placement);
                        row["pass"]=json!(at.pass);
                        row["track_id"]=json!(at.track);
                        if args.resolved{
                            row["pass_start_q"]=json!(at.start.to_string());
                            row["pass_end_q"]=json!(at.end.to_string());
                            row["clip_origin_q"]=json!(at.origin.to_string());
                        }
                    }
                    if args.resolved{
                        row["start_q"]=json!(event.source_start.to_string());
                        row["end_q"]=json!(event.source_end.map(|q|q.to_string()));
                        row["written_project_start_q"]=json!(event.written_project_start.map(|q|q.to_string()));
                        row["project_start_q"]=json!(event.project_start.map(|q|q.to_string()));
                            row["project_end_q"]=json!(event.project_end.map(|q|q.to_string()));
                            if let ClipContent::Automation(lane) = &live.content {
                                row["neighbors"] = json!(adjacent_points(lane, event.ordinal));
                            }
                    }
                    detail(row,"dsl",&line)
                });
                }
            }
            groups.iter().map(|group| group.events.len()).sum()
        }
    };
    finish(
        page,
        count,
        event_base.map(|base| json!({"event_base": base})),
    )
}

fn form(
    input: &ClipInput,
    scope: Option<oc_dsl::authored::FormOwner>,
    page: &mut Page,
) -> Result<usize, Issue> {
    use oc_dsl::authored::FormOwner::{Header, Marker, Section};
    let reader = input
        .document
        .session
        .as_ref()
        .and_then(|s| s.readback(&input.source))
        .ok_or_else(target_index_unavailable)?;
    let project = reader.project();
    let header = usize::from(reader.form_range(Header).is_some());
    let sections = project.sections.len();
    let count = if scope.is_some() {
        1
    } else {
        header + sections + project.markers.len()
    };
    for i in page.start(count)..count {
        if page.more {
            break;
        }
        let owner = scope.unwrap_or_else(|| {
            if i < header {
                Header
            } else if i < header + sections {
                Section(i - header)
            } else {
                Marker(i - header - sections)
            }
        });
        let range = reader
            .form_range(owner)
            .ok_or_else(|| Issue::refusal("clip.missing", "No matching form declaration."))?;
        page.push(|| {
            let (kind, name) = match owner {
                Header => ("header", None),
                Section(n) => ("section", Some(&project.sections[n].name)),
                Marker(n) => ("marker", Some(&project.markers[n].name)),
            };
            let selector = match name {
                None => kind.to_string(),
                Some(n) => format!("{kind}({})", json!(n)),
            };
            let mut row = json!({"kind":kind,"selector":selector});
            if row.to_string().len() > super::IDENTITY_BYTES - 32 {
                row = json!({"kind":kind,"oversized":true});
            }
            detail(row, "dsl", &&reader.text()[range])
        });
    }
    Ok(count)
}

fn unused_clips(input: &ClipInput, page: &mut Page) -> Result<usize, Issue> {
    let document = &input.document;
    let project = &document.project;
    let mut count = 0;
    let mut add = |id: u64, name: &str, kind: Option<&str>| {
        count += 1;
        page.push(
            || json!({"clip_id":id,"clip":label(name),"clip_kind":kind,"affected_placements":0}),
        );
    };
    if project.clips.is_empty() {
        return Ok(0);
    }
    if let Some(session) = document
        .session
        .as_ref()
        .filter(|session| session.clip_user_rows(0).is_some())
    {
        for (slot, definition) in project.clips.iter().enumerate() {
            // Any referencing row means the definition is used, including a
            // muted placement or one outside the current arrangement view.
            if session
                .clip_user_rows(slot)
                .ok_or_else(target_index_unavailable)?
                == 0
            {
                let kind = match definition.content {
                    ClipContent::Instrument(_) => "instrument",
                    ClipContent::Sample(_) => "sample",
                    ClipContent::Automation(_) => "automation",
                };
                add(definition.id.0, &definition.name, Some(kind));
            }
        }
    } else {
        // The cached inspection walk already counts every placement once.
        for row in document.inspection_targets().rows() {
            if row.kind == "clip" && row.affected_placements == Some(0) {
                add(row.id, &row.name, row.clip_kind);
            }
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        state::{AppState, clip_document::Candidate},
        tool_registry::ToolId,
    };

    #[test]
    fn incoming_route_continuations_reuse_the_checked_receiver_scan() {
        use crate::state::clip_document::inspection::ROUTE_WALKS;
        let state = AppState::new();
        let source =
            "@bus receiver\n@bus first | routes: [receiver]\n@bus second | routes: [receiver]\n";
        let candidate = Candidate::parse(source.into()).unwrap();
        {
            let mut inner = state.lock_inner();
            inner.dsl_source = candidate.source;
            inner.authored = Some(candidate.document);
        }
        let query = |args: Value| {
            crate::agent_tools::clips::dispatch(&state, ToolId::ClipQuery, &args, "agent").unwrap()
        };
        let before = ROUTE_WALKS.get();
        let page = query(json!({"op":"incoming_routes", "selector":"bus(receiver)", "limit":1}));
        assert_eq!(page["matched"], 2, "{page}");
        let next = query(
            json!({"op":"incoming_routes", "selector":"bus(receiver)", "limit":1,
            "cursor":page["next_cursor"],"offset":page["next_offset"],"document_start":page["document_start"],
            "expected_revision":page["revision"],"expected_content_epoch":page["content_epoch"]}),
        );
        assert_eq!(next["matched"], 2, "{next}");
        assert_ne!(
            page["items"][0]["source"]["bus_id"],
            next["items"][0]["source"]["bus_id"]
        );
        assert_eq!(ROUTE_WALKS.get(), before + 1);
    }

    #[test]
    fn unused_clip_pages_count_muted_references_and_keep_definition_order() {
        let state = AppState::new();
        let candidate = Candidate::parse(
            "@clip spare_z | length: q\n@clip used | length: q\n@clip spare_a | length: q\n@clip inline | length: q\n\n@track row | mute\n  clip: used [0q - 1q], mute\n  clip: inline [2q - 3q]\n"
            .into(),
        )
        .unwrap();
        {
            let mut inner = state.lock_inner();
            inner.dsl_source = candidate.source;
            inner.authored = Some(candidate.document);
        }
        let query = |args: Value| {
            crate::agent_tools::clips::dispatch(&state, ToolId::ClipQuery, &args, "agent")
        };
        let first = query(json!({"op":"unused_clips","selector":"project","limit":1})).unwrap();
        assert_eq!(first["matched"], 2);
        assert_eq!(first["items"][0]["clip"], "spare_z");
        assert!(first["items"][0]["clip_id"].is_u64());
        assert_eq!(first["items"][0]["affected_placements"], 0);
        let next = json!({"op":"unused_clips","selector":"project","limit":1,
            "cursor":first["next_cursor"],"offset":first["next_offset"],"document_start":first["document_start"],
            "expected_revision":first["revision"],"expected_content_epoch":first["content_epoch"]});
        let second = query(next.clone()).unwrap();
        assert_eq!(second["matched"], 2);
        assert_eq!(second["items"][0]["clip"], "spare_a");
        assert!(second["next_offset"].is_null());
        let mut stale = next;
        stale["expected_content_epoch"] = json!(first["content_epoch"].as_u64().unwrap() + 1);
        assert_eq!(query(stale).unwrap()["code"], "clip.stale");
        assert_eq!(
            query(json!({"op":"unused_clips","selector":"project.range(0q,1q)"})).unwrap()["code"],
            "clip.selector_unsupported"
        );
    }
}
