//! Attribute applied tool edits and bind automatic review to their publication.

use serde_json::Value;

use crate::commands::shared::DocumentBase;
use crate::state::AppState;
use crate::tool_registry::is_mutation_tool;

/// The document a call starts from. A batch commit leaves the document as it
/// is, so it describes its base.
fn baseline_project<'a>(
    inner: &'a crate::state::AppStateInner,
    tool: &str,
) -> Option<&'a oc_dsl::ast::Project> {
    if tool == "transaction_commit" {
        return inner.transaction_base_project();
    }
    is_mutation_tool(tool).then_some(&inner.project)
}

/// The document and revision a tool call starts from.
pub(super) struct ChangeBaseline {
    document: ChangeDocument,
    stamp: DocumentBase,
    history_level: usize,
    batch: Option<u64>,
    source: oc_dsl::authored::Shared<String>,
}

enum ChangeDocument {
    Score(Box<oc_dsl::ast::Project>),
    Clip(Box<crate::state::clip_document::ClipDocument>),
}

/// The revision a tool's result reports publishing, read at the JSON boundary.
#[derive(Clone, Copy)]
pub(super) struct PublishedRevision {
    revision: u64,
    epoch: Option<u64>,
}

pub(super) fn published_revision(result: &Value) -> Option<PublishedRevision> {
    Some(PublishedRevision {
        revision: result.get("revision")?.as_u64()?,
        epoch: match result.get("content_epoch") {
            Some(epoch) => Some(epoch.as_u64()?),
            None => None,
        },
    })
}

pub(super) fn changes_baseline(
    state: &AppState,
    tool: &str,
    attach_changes: bool,
) -> Option<ChangeBaseline> {
    if !attach_changes {
        return None;
    }
    // The project and the revision that describes it come from one lock, so a
    // later comparison cannot mix a document with another revision.
    let inner = state.lock_inner();
    let document = if let Some(clip) = &inner.authored {
        let base = match tool {
            "transaction_commit" => inner.transaction_base_clip()?,
            "transaction_rollback" => clip,
            // Clip writes and history steps already return their displaced
            // document. Their adapter describes the edit at publication.
            _ => return None,
        };
        ChangeDocument::Clip(Box::new(base.clone()))
    } else {
        ChangeDocument::Score(Box::new(baseline_project(&inner, tool)?.clone()))
    };
    Some(ChangeBaseline {
        document,
        stamp: DocumentBase::capture(&inner),
        history_level: inner.undo.applied_level(),
        batch: inner.transaction.as_ref().map(|batch| batch.id),
        source: inner.dsl_source.clone(),
    })
}

/// Score review requires exactly one provisional edit and one caller-authored
/// undo step. That proof also covers tools whose receipt has only a revision.
pub(super) fn reviewed_score_write(
    state: &AppState,
    tool: &str,
    caller: &str,
    baseline: Option<&ChangeBaseline>,
    published: Option<PublishedRevision>,
) -> Option<crate::ai::agent_loop::ReviewedWrite> {
    let (baseline, published) = (baseline?, published?);
    if !matches!(&baseline.document, ChangeDocument::Score(_))
        || matches!(
            tool,
            "undo" | "redo" | "transaction_begin" | "transaction_commit" | "transaction_rollback"
        )
    {
        return None;
    }
    let inner = state.lock_inner();
    let batch = inner.transaction.as_ref()?;
    let next_level = baseline.history_level.checked_add(1)?;
    if inner.authored.is_some()
        || inner.revision != published.revision
        || published
            .epoch
            .is_some_and(|epoch| epoch != inner.content_epoch)
        || baseline.stamp.after_provisional_edit() != DocumentBase::capture(&inner)
        || Some(batch.id) != baseline.batch
        || batch.owner != caller
        || inner.undo.applied_level() != next_level
    {
        return None;
    }
    let mut authored = false;
    let author = crate::edit_history::Author::from_caller(caller);
    inner
        .undo
        .for_each_applied_author(baseline.history_level, next_level, |entry| {
            authored = *entry == author;
        })
        .ok()?;
    authored
        .then(|| crate::ai::agent_loop::ReviewedWrite::capture(&inner, caller, &baseline.source))
        .flatten()
}

/// The typed facts between `baseline` and the current document. The loop puts
/// them on the saved message row, where they are local-only; the model never
/// reads them.
pub(super) fn tool_changes(
    state: &AppState,
    baseline: Option<&ChangeBaseline>,
    published: Option<PublishedRevision>,
    changes: Option<oc_dsl::change::ChangeSet>,
) -> Option<oc_dsl::change::ChangeSet> {
    let published = published?;
    if baseline.is_none() && changes.is_none() {
        return None;
    }
    let inner = state.lock_inner();
    // A document that moved after the tool reported it is no longer the tool's
    // result, so its edit would be attributed to the wrong caller. A result
    // without a typed revision fails closed instead of skipping the check.
    if inner.revision != published.revision
        || published.epoch.map_or(inner.authored.is_some(), |epoch| {
            epoch != inner.content_epoch
        })
    {
        return None;
    }
    let Some(baseline) = baseline else {
        return changes;
    };
    if published.revision < baseline.stamp.revision
        || DocumentBase::capture(&inner) == baseline.stamp
    {
        return None;
    }
    match &baseline.document {
        ChangeDocument::Score(project) => describe_edit(project, &inner.project),
        ChangeDocument::Clip(clip) => inner.authored.as_ref()?.changes_from(clip),
    }
}

/// The typed facts of the mutation from `before` to `after`, described from
/// the patch's subtree changes with the meter `after` has. `None` when nothing
/// changed. Every tool row that edits the project describes itself here.
pub(crate) fn describe_edit(
    before: &oc_dsl::ast::Project,
    after: &oc_dsl::ast::Project,
) -> Option<oc_dsl::change::ChangeSet> {
    let patch = oc_dsl::diff::diff(before, after).ok()??;
    let inverse = oc_dsl::diff::invert_patch(before, after, &patch);
    Some(oc_dsl::change::describe(
        &patch,
        &inverse,
        &after.properties,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_api::{
        tempo_map_set_request,
        tests::{PRODUCER_PROJECT, panel_state},
    };
    use crate::commands;
    use crate::tool_registry::ToolId;
    use serde_json::json;

    #[test]
    fn a_mutating_tool_result_carries_typed_changes_and_a_read_only_one_does_not() {
        let state = panel_state(PRODUCER_PROJECT);
        let baseline = changes_baseline(&state, "project_set_tempo", true).unwrap();
        let unchanged = published_revision(&json!({"revision":0,"content_epoch":0}));
        assert!(tool_changes(&state, Some(&baseline), unchanged, None).is_none());
        {
            let mut inner = state.lock_inner();
            let old = inner.project.clone();
            inner.project.properties.tempo = 132.0;
            crate::commands::shared::resync_with_undo(
                &mut inner,
                old,
                crate::state::UndoEdit::new("tempo", crate::state::UndoScope::Transport),
            )
            .unwrap();
        }
        let changed = json!({"revision": 1});
        let published = published_revision(&changed);
        let changes = tool_changes(&state, Some(&baseline), published, None).unwrap();
        assert_eq!(
            serde_json::to_value(changes).unwrap()["changes"],
            json!([{"kind": "tempo", "from": 120.0, "to": 132.0}])
        );

        // A document that moved after the tool answered is not the tool's
        // edit, so its facts are not attributed to that row.
        let stale = json!({"revision": 0});
        let published = published_revision(&stale);
        assert!(tool_changes(&state, Some(&baseline), published, None).is_none());

        // A result without the typed revision fails closed instead of skipping
        // the comparison.
        let untyped = json!({});
        let published = published_revision(&untyped);
        assert!(tool_changes(&state, Some(&baseline), published, None).is_none());
        assert!(tool_changes(&state, None, None, None).is_none());
        assert!(changes_baseline(&state, "tracks_list", true).is_none());
        assert!(changes_baseline(&state, "project_set_tempo", true).is_some());
        // Only the panel path takes the baseline, so an external adapter's
        // result can never carry the facts.
        assert!(changes_baseline(&state, "project_set_tempo", false).is_none());

        // A batch commit leaves the document as it is; its base is what the
        // commit's typed facts compare against.
        state
            .begin_transaction("turn".into(), crate::state::panel_batch_owner(Some("s1")))
            .unwrap();
        let base = changes_baseline(&state, "transaction_commit", true).unwrap();
        let ChangeDocument::Score(base) = base.document else {
            panic!("a score batch needs a score baseline");
        };
        assert_eq!(base.properties.tempo, 132.0);
        state.rollback_transaction().unwrap();
    }

    #[test]
    fn clip_tool_facts_use_the_displaced_document_and_follow_provisional_undo() {
        use crate::agent_tools::clips;
        use crate::state::clip_document::Candidate;
        use oc_dsl::change::Change;

        let state = AppState::new();
        let dir = tempfile::tempdir().unwrap();
        let owner = crate::state::panel_batch_owner(Some("clip"));
        let (revision, epoch, placement) = {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            let source = concat!(
                "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
                "@clip c\n  - v | preset: p\n    C4 q\n",
                "@track keys\n  clip: c [0 - 1]\n",
            );
            commands::install_clip_project(
                &mut inner,
                dir.path().join("Agent.ocp"),
                Candidate::parse(source.into()).unwrap(),
                true,
            )
            .unwrap();
            inner
                .begin_transaction("Turn".into(), owner.clone())
                .unwrap();
            let placement = inner.authored.as_ref().unwrap().project.tracks[0].placements[0].id;
            (inner.revision, inner.content_epoch, placement.0)
        };
        assert!(changes_baseline(&state, "clip_operation", true).is_none());
        assert!(changes_baseline(&state, "undo", true).is_none());

        let edited = clips::dispatch_with_changes(
            &state,
            ToolId::ClipOperation,
            &json!({
                "action":"mute","placement_id":placement,
                "expected_revision":revision,"expected_content_epoch":epoch,
            }),
            &owner,
            true,
        )
        .unwrap();
        assert_eq!(edited.value["ok"], true, "{}", edited.value);
        let written = published_revision(&edited.value);
        let expected = [Change::ClipsEdited {
            track: "keys".into(),
            span: None,
        }];
        let facts = tool_changes(&state, None, written, edited.changes.clone()).unwrap();
        assert_eq!(facts.changes.as_slice(), expected);
        assert_eq!(state.lock_inner().clip_batch_changes(), Some(facts));

        let undone = clips::dispatch_with_changes(
            &state,
            ToolId::Undo,
            &json!({"expected_revision":revision}),
            &owner,
            true,
        )
        .unwrap();
        assert_eq!(undone.value["ok"], true, "{}", undone.value);
        assert_eq!(undone.value["revision"], revision);
        assert!(tool_changes(&state, None, written, edited.changes).is_none());
        let facts = tool_changes(
            &state,
            None,
            published_revision(&undone.value),
            undone.changes,
        )
        .unwrap();
        assert_eq!(facts.changes.as_slice(), expected);
        assert!(state.lock_inner().clip_batch_changes().is_none());
    }

    #[test]
    fn score_review_binds_a_revision_only_tool_to_one_provisional_edit() {
        let state = panel_state(PRODUCER_PROJECT);
        let owner = crate::state::panel_batch_owner(Some("review"));
        let before = {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            inner
                .begin_transaction("Review".into(), owner.clone())
                .unwrap();
            inner.dsl_source.clone()
        };
        let _acting = crate::edit_history::act_as(crate::edit_history::Author::from_caller(&owner));
        let tool = "tempo_map_set";
        let reviewed = |baseline: &ChangeBaseline, receipt: &Value| {
            reviewed_score_write(
                &state,
                tool,
                &owner,
                Some(baseline),
                published_revision(receipt),
            )
        };
        for intervening_edit in [false, true] {
            let baseline = changes_baseline(&state, tool, true).unwrap();
            let revision_only = json!({"revision": baseline.stamp.revision});
            assert!(reviewed(&baseline, &revision_only).is_none());

            let receipt = tempo_map_set_request(
                &state,
                &json!({"points": [{"bar": 9, "beat": 1, "bpm": 90.0}]}),
            )
            .unwrap();
            assert_eq!(receipt["revision"], revision_only["revision"]);
            assert!(receipt.get("content_epoch").is_none());
            let written = reviewed(&baseline, &receipt).unwrap();
            let wrong_epoch = json!({
                "revision": receipt["revision"],
                "content_epoch": state.lock_inner().content_epoch.wrapping_add(1),
            });
            assert!(reviewed(&baseline, &wrong_epoch).is_none());
            assert!(
                reviewed_score_write(
                    &state,
                    tool,
                    "different-caller",
                    Some(&baseline),
                    published_revision(&receipt),
                )
                .is_none()
            );

            if intervening_edit {
                // Another transition can leave both the revision and history
                // level untouched. The old receipt cannot review or undo it.
                state.lock_inner().bump_revision();
                assert!(reviewed(&baseline, &receipt).is_none());
                assert!(written.undo(&mut state.lock_inner(), &owner).is_err());
            } else {
                let restored = written.undo(&mut state.lock_inner(), &owner).unwrap();
                assert_eq!(restored.document.dsl, before);
            }
        }
    }
}
