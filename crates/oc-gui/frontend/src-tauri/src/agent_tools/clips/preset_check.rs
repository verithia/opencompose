//! Preflight one existing project preset against one clip instrument.

use super::{AppStateInner, Issue, inspect::label};
use crate::{
    ai::agent_loop::wire::MAX_SENT_CHARS,
    commands::clip_instruments::plan::{ProjectView, inspect_existing_replacement},
    state::clip_document::{
        ClipSession,
        selector::{ResolvedRoot, Selector},
    },
};
use oc_dsl::authored::{ClipContent, ClipDefinition, PlacementId, PresetDefinition, Shared};
use serde::Serialize;
use serde_json::{Value, json};

const MAX_PAD_ROWS: usize = 32;

#[cfg(test)]
thread_local! {
    static BEFORE_READ: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

pub(super) struct Preflight {
    project: ProjectView<'static>,
    clip: Shared<ClipDefinition>,
    ordinal: usize,
    current: Shared<PresetDefinition>,
    candidate: Shared<PresetDefinition>,
    placement_id: Option<PlacementId>,
    document_start: u64,
    revision: u64,
    content_epoch: u64,
}

pub(super) fn capture(
    inner: &AppStateInner,
    selector: &str,
    preset: &str,
) -> Result<Preflight, Issue> {
    let document = inner.authored.as_ref().ok_or_else(retry)?;
    let project = &document.project;

    let selected = Selector::parse(selector)?.resolve(document)?;
    let instrument = || {
        Issue::refusal(
            "clip.selector_unsupported",
            "Select one instrument with clip(...).instrument(...) or placement(...).instrument(...).",
        )
    };
    let ordinal = selected
        .instrument_slot()
        .filter(|_| selected.range.is_none())
        .ok_or_else(instrument)?;
    let (definition, placement_id) = match selected.root {
        ResolvedRoot::Clip(slot) => (slot, None),
        ResolvedRoot::Placement {
            row,
            slot,
            id,
            pass: None,
        } => (
            ClipSession::placed_clip_slot(document.session.as_ref(), project, row, slot)
                .ok_or_else(retry)?,
            Some(id),
        ),
        _ => return Err(instrument()),
    };
    let clip = definition.get(project).ok_or_else(retry)?;
    let ClipContent::Instrument(body) = &clip.content else {
        return Err(retry());
    };
    let part = body.instruments.get(ordinal).ok_or_else(retry)?;

    let selected = Selector::parse(preset)?.resolve(document)?;
    let ResolvedRoot::Preset(candidate_slot) = selected.root else {
        return Err(preset_selector());
    };
    if selected.range.is_some() {
        return Err(preset_selector());
    }
    let candidate = project.presets.get(candidate_slot).ok_or_else(retry)?;
    let current = &project.presets[document.named_preset_slot(&part.preset)?];
    Ok(Preflight {
        project: ProjectView::for_candidate(project).into_owned(),
        clip: clip.clone(),
        ordinal,
        current: current.clone(),
        candidate: candidate.clone(),
        placement_id,
        document_start: inner.document_start,
        revision: inner.revision,
        content_epoch: inner.content_epoch,
    })
}

impl Preflight {
    pub(super) fn read(self) -> Result<Value, Issue> {
        #[cfg(test)]
        if let Some(before_read) = BEFORE_READ.take() {
            before_read();
        }

        let Self {
            project,
            clip,
            ordinal,
            current,
            candidate,
            placement_id,
            document_start,
            revision,
            content_epoch,
        } = self;
        let ClipContent::Instrument(body) = &clip.content else {
            return Err(retry());
        };
        let part = body.instruments.get(ordinal).ok_or_else(retry)?;
        let impact = inspect_existing_replacement(&project, &clip, part, &current, &candidate);

        let mut reply = json!({
            "ok": true,
            "document_start": document_start,
            "revision": revision,
            "content_epoch": content_epoch,
            "clip_id": clip.id,
            "instrument_id": part.id,
            "instrument_name": label(&part.name),
            "current_preset_id": current.id,
            "current_preset_name": label(&current.name),
            "preset_id": candidate.id,
            "preset_name": label(&candidate.name),
            "status": impact.status,
            "reason": impact.reason.as_deref().map(label),
            "affected_notes": impact.affected_notes,
            "family_change": impact.family_change,
            "has_aux_outputs": impact.has_aux_outputs,
            "has_aux_effects": impact.has_aux_effects,
            "has_automation": impact.has_automation,
            "has_control_links": impact.has_control_links,
            "has_incoming_sidechains": impact.has_incoming_sidechains,
            "mismatched_pad_count": impact.mismatched_pads.len(),
            "mismatched_pads": [],
            "mismatched_pads_truncated": false,
            "target_pad_count": impact.target_pads.len(),
            "target_pads": [],
            "target_pads_truncated": false,
        });
        if let Some(placement_id) = placement_id {
            reply["placement_id"] = json!(placement_id);
        }

        // Reserve room for the envelope and compare JSON-encoded bytes. Pad
        // names are exact mapping keys, so omit a row if its spelling will not fit.
        let bytes_per_list = (MAX_SENT_CHARS - 256).saturating_sub(reply.to_string().len()) / 2;
        let mismatches = bounded_pads(&impact.mismatched_pads, |pad| &pad.pad, bytes_per_list);
        let targets = bounded_pads(&impact.target_pads, String::as_str, bytes_per_list);
        reply["mismatched_pads_truncated"] =
            json!(mismatches.len() != impact.mismatched_pads.len());
        reply["mismatched_pads"] = Value::Array(mismatches);
        reply["target_pads_truncated"] = json!(targets.len() != impact.target_pads.len());
        reply["target_pads"] = Value::Array(targets);

        Ok(reply)
    }
}

fn bounded_pads<T: Serialize>(
    pads: &[T],
    name: impl Fn(&T) -> &str,
    mut bytes: usize,
) -> Vec<Value> {
    let mut rows = Vec::new();
    for pad in pads.iter().take(MAX_PAD_ROWS) {
        if name(pad).len() > bytes {
            continue;
        }
        let row = json!(pad);
        if let Some(remaining) = bytes.checked_sub(row.to_string().len() + 1) {
            rows.push(row);
            bytes = remaining;
        }
    }
    rows
}

fn retry() -> Issue {
    Issue::refusal("clip.stale", "Read the current document and retry.")
}

fn preset_selector() -> Issue {
    Issue::refusal(
        "clip.selector_unsupported",
        "Select one project preset with preset(name or ID).",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent_tools::clips::dispatch,
        state::{AppState, clip_document::Candidate},
        tool_registry::ToolId,
    };
    use std::fmt::Write;

    const SONG: &str = r#"@kit old
  pad kick | note: C2
  pad snare | note: D2
  pad unused | note: G2
@kit same
  pad kick | note: C2
  pad snare | note: D2
@kit different
  pad bd | note: C2
  pad snare | note: E2
@preset lead | source: builtin, plugin: "builtin.open_synth"
@preset spare | source: builtin, plugin: "builtin.open_synth"
@clip groove
  - drums | preset: old
    @0 kick q
    @1 snare q
    @2 kick q
@clip bound_phrase
  - keys | preset: lead
    @0 C4 q
@clip cutoff | automation: clip(bound_phrase).keys.filter.cutoff
  @0 200Hz
  @1q 300Hz
@track row
  clip: groove [0 - 3], name: verse
@track piano_row
  clip: bound_phrase [0 - 1]
"#;

    fn state(source: &str) -> AppState {
        let candidate = Candidate::parse(source.to_owned()).unwrap();
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            inner.dsl_source = candidate.source;
            inner.authored = Some(candidate.document);
        }
        state
    }

    fn query(state: &AppState, selector: &str, preset: &str) -> Value {
        dispatch(
            state,
            ToolId::ClipQuery,
            &json!({"op": "preset_check", "selector": selector, "preset": preset}),
            "agent",
        )
        .unwrap()
    }

    #[test]
    fn preset_check_shares_statuses_reasons_and_live_ids() {
        let state = state(SONG);
        let work = oc_dsl::probe::scope();

        let drums = "clip(groove).instrument(drums)";
        assert_eq!(query(&state, drums, "preset(old)")["status"], "current");
        let same = query(&state, drums, "preset(same)");
        assert_eq!(same["status"], "compatible");
        assert_eq!(same["mismatched_pad_count"], 0);

        let different = query(&state, drums, "preset(different)");
        assert_eq!(different["status"], "needs_mapping");
        assert_eq!(different["affected_notes"], 3);
        assert_eq!(different["mismatched_pad_count"], 2);
        assert_eq!(different["mismatched_pads_truncated"], false);
        assert_eq!(
            different["mismatched_pads"],
            json!([
                {"pad":"kick", "note":36, "note_count":2, "reason":{"kind":"missing"}},
                {"pad":"snare", "note":38, "note_count":1, "reason":{"kind":"note_changed", "to_note":40}},
            ])
        );
        assert_eq!(different["target_pads"], json!(["bd", "snare"]));
        let by_id = query(
            &state,
            &format!(
                "clip({}).instrument({})",
                different["clip_id"], different["instrument_id"],
            ),
            &format!("preset({})", different["preset_id"]),
        );
        assert_eq!(by_id, different);
        let placed = query(
            &state,
            "placement(verse).instrument(drums)",
            "preset(different)",
        );
        assert!(placed["placement_id"].is_u64());
        assert_eq!(placed["mismatched_pads"], different["mismatched_pads"]);

        let lead = query(&state, drums, "preset(lead)");
        assert_eq!(lead["status"], "incompatible");
        assert_eq!(lead["family_change"], true);
        let bound = query(
            &state,
            "clip(bound_phrase).instrument(keys)",
            "preset(spare)",
        );
        assert_eq!(bound["status"], "bound");
        assert_eq!(bound["has_automation"], true);

        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, SONG);
        assert_eq!(inner.undo.applied_level(), 0);
        assert_eq!(different["revision"], inner.revision);
        assert_eq!(different["content_epoch"], inner.content_epoch);
        assert_eq!(different["document_start"], inner.document_start);
        assert_eq!(work.counts(), oc_dsl::probe::Counts::default());
    }

    #[test]
    fn preset_check_reports_bindings_on_the_candidate_without_affecting_other_choices() {
        let source = format!(
            "{SONG}@clip spare_curve | automation: preset(spare).filter.cutoff\n  @0 200Hz\n  @1q 300Hz\n\
            @control_link spare_control | from: cc(1, 1)\n  -> target: preset(spare).filter.cutoff, formula: linear\n"
        );
        let state = state(&source);
        let work = oc_dsl::probe::scope();
        let keys = "clip(bound_phrase).instrument(keys)";
        let current = query(&state, keys, "preset(lead)");
        assert_eq!(current["status"], "current");
        assert_eq!(current["has_automation"], true);
        assert_eq!(current["has_control_links"], false);

        let candidate = query(&state, keys, "preset(spare)");
        assert_eq!(candidate["status"], "bound");
        assert_eq!(candidate["has_automation"], true);
        assert_eq!(candidate["has_control_links"], true);
        assert_eq!(
            candidate["reason"],
            "Has automation, control links bound to this instrument or preset."
        );
        assert_eq!(work.counts(), oc_dsl::probe::Counts::default());
    }

    #[test]
    fn preset_check_comparison_releases_the_document_and_checks_its_stamp() {
        let state = std::sync::Arc::new(state(SONG));
        let captured = state.clone();
        BEFORE_READ.set(Some(Box::new(move || {
            let mut inner = captured
                .try_lock_inner()
                .expect("preset comparison must release the document");
            inner.content_epoch += 1;
        })));

        let result = query(&state, "clip(groove).instrument(drums)", "preset(same)");
        assert_eq!(result["code"], "clip.stale");
    }

    #[test]
    fn preset_check_refuses_missing_and_non_owner_selectors() {
        let state = state(SONG);
        let drums = "clip(groove).instrument(drums)";
        for (selector, preset, code) in [
            ("clip(groove)", "preset(same)", "clip.selector_unsupported"),
            (
                "placement(verse).pass(1).instrument(drums)",
                "preset(same)",
                "clip.selector_unsupported",
            ),
            (
                "clip(groove).instrument(drums).range(0q,1q)",
                "preset(same)",
                "clip.selector_unsupported",
            ),
            (drums, "clip(groove)", "clip.selector_unsupported"),
            (drums, "preset(missing)", "clip.selector_missing"),
            (
                "clip(groove).instrument(missing)",
                "preset(same)",
                "clip.selector_missing",
            ),
        ] {
            assert_eq!(query(&state, selector, preset)["code"], code);
        }
    }

    #[test]
    fn preset_check_bounds_encoded_pad_lists_and_reports_exact_totals() {
        let mut song = String::new();
        let long_name = "🥁".repeat(2100);
        for (kit, prefix) in [("old", "from"), ("new", "to")] {
            writeln!(&mut song, "@kit {kit}").unwrap();
            writeln!(&mut song, "  pad {} | note: C2", json!(long_name)).unwrap();
            for n in 0..48 {
                let name = format!("{prefix}{n}-{}", "🥁".repeat(45));
                writeln!(&mut song, "  pad {} | note: C2", json!(name)).unwrap();
            }
        }
        song.push_str("@clip groove | length: q\n  - drums | preset: old\n");
        let state = state(&song);

        let reply = query(&state, "clip(groove).instrument(drums)", "preset(new)");
        assert_eq!(reply["status"], "needs_mapping");
        assert_eq!(reply["affected_notes"], 0);
        assert_eq!(reply["mismatched_pad_count"], 48);
        assert_eq!(reply["target_pad_count"], 49);
        assert_eq!(reply["mismatched_pads_truncated"], true);
        assert_eq!(reply["target_pads_truncated"], true);
        assert!(reply.to_string().len() < MAX_SENT_CHARS);
        assert_eq!(
            reply["mismatched_pads"][0]["pad"],
            format!("from0-{}", "🥁".repeat(45))
        );
        assert_eq!(reply["target_pads"][0], format!("to0-{}", "🥁".repeat(45)));
    }
}
