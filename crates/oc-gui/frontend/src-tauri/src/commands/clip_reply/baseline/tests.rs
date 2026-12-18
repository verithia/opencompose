use super::*;
use crate::{
    agent_tools::clips,
    commands::install_clip_project,
    project_extent::take_extent_calls,
    state::{
        AppState, TransactionAction, TransactionBaseMode, UndoEdit, UndoScope, WorkspaceChoice,
        clip_document::{Candidate, SourcePatch},
    },
    tool_registry::ToolId,
};
use serde_json::{Value, json};

const SONG: &str = concat!(
    "// 🎼 retiming fixture\n",
    "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
    "@clip melody | length: w\n  - voice | preset: p\n    C4 w\n",
    "@track row\n  clip: melody [0 - 4], name: moving\n",
    "@track other\n  clip: melody [16 - 20], name: retained\n",
);

fn opened() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        install_clip_project(
            &mut inner,
            dir.path().join("Publication.ocp"),
            Candidate::parse(SONG.into()).unwrap(),
            true,
        )
        .unwrap();
    }
    (dir, state)
}

fn move_placement(state: &AppState, start: &str) -> Box<ScopedClipEdit> {
    let dispatched = dispatch_move(state, start, 0);
    dispatched
        .clip_edit
        .unwrap_or_else(|| panic!("{}", dispatched.value))
}

fn comment_clip(state: &AppState, owner: Option<&str>) -> Box<ScopedClipEdit> {
    let mut inner = state.lock_inner();
    let base = DocumentBase::capture(&inner);
    let current = inner.authored.as_ref().unwrap();
    let start = inner.dsl_source.find("    C4 w").unwrap();
    let patch = SourcePatch::new(
        &inner.dsl_source,
        vec![(start..start, "    // review\n".into())],
    )
    .unwrap();
    let candidate = Candidate::parse_edit_in_session(
        patch,
        current,
        &inner.dsl_source,
        |reader, owner| {
            (owner == authored::EditOwner::Clip(0)).then_some((
                authored::IdentityAnchor::Clip(
                    current.project.clips[0].id,
                    reader.project().clips[0].id,
                ),
                None,
            ))
        },
        |_| Ok(None),
    )
    .unwrap();
    let previous = inner
        .commit_clip(
            candidate,
            UndoEdit::new("Comment", UndoScope::Project),
            base.revision,
            owner,
        )
        .unwrap()
        .unwrap();
    ScopedClipEdit::capture(base, previous, &inner).unwrap()
}

fn dispatch_move(
    state: &AppState,
    start: &str,
    destination: usize,
) -> crate::ai::agent_loop::Dispatched {
    let args = {
        let inner = state.lock_inner();
        let rows = &inner.authored.as_ref().unwrap().project.tracks;
        json!({
            "action":"move","track_id":rows[destination].id.0,"placement_id":rows[0].placements[0].id.0,
            "start":start,"expected_revision":inner.revision,"expected_content_epoch":inner.content_epoch,
        })
    };
    clips::dispatch_with_changes(state, ToolId::ClipOperation, &args, "agent", true).unwrap()
}

fn assert_source(reply: &Value, before: &str, after: &str) {
    let patch = &reply["edit_patch"];
    if let Some(edits) = patch["text_edits"].as_array() {
        let prior = before.encode_utf16().collect::<Vec<_>>();
        let mut result = Vec::new();
        let mut at = 0;
        for edit in edits {
            let kept = edit[0].as_u64().unwrap() as usize;
            let removed = edit[1].as_u64().unwrap() as usize;
            result.extend_from_slice(&prior[at..at + kept]);
            result.extend(edit[2].as_str().unwrap().encode_utf16());
            at += kept + removed;
        }
        result.extend_from_slice(&prior[at..]);
        assert_eq!(String::from_utf16(&result).unwrap(), after);
        return;
    }
    let prefix = patch["prefix"].as_u64().unwrap() as usize;
    let suffix = patch["suffix"].as_u64().unwrap() as usize;
    let mut text = before.encode_utf16().collect::<Vec<_>>();
    text.splice(
        prefix..text.len() - suffix,
        reply["dsl_source"].as_str().unwrap().encode_utf16(),
    );
    assert_eq!(String::from_utf16(&text).unwrap(), after);
}

fn assert_transfer_reply(state: &AppState, before: &PublicationBase, edit: &ScopedClipEdit) {
    let inner = state.lock_inner();
    let after = View {
        authored: inner.authored.as_ref(),
        score: &inner.project,
        source: &inner.dsl_source,
    };
    let bound = PublishedEdits::capture(before.stamp, &edit.previous, &inner)
        .unwrap()
        .bind(
            &edit.previous_view(edit.previous.score_for(before.stamp, &inner).unwrap()),
            &after,
        )
        .unwrap();
    assert_eq!(bound.owner, Some(authored::EditOwner::Tracks(0, 1)));
    take_extent_calls();
    let wire =
        serde_json::to_value(PublicationBase::reply(&inner, Some(before), Some(edit))).unwrap();
    assert_eq!(take_extent_calls(), 0, "the exact edit supplies the extent");
    assert_eq!(
        wire["edit_patch"]["authored"]["tracks"]["changed"],
        json!([0, 1])
    );
    assert_eq!(
        wire["edit_patch"]["text_edits"].as_array().unwrap().len(),
        2
    );
    assert_source(&wire, &before.source, &inner.dsl_source);
}

#[test]
fn agent_transfer_undo_and_redo_keep_both_source_ranges() {
    let (_dir, state) = opened();
    let before = PublicationBase::capture(&state.lock_inner());
    let moved = dispatch_move(&state, "2:1", 1);
    assert_transfer_reply(&state, &before, moved.clip_edit.as_deref().unwrap());
    for tool in [ToolId::Undo, ToolId::Redo] {
        let before = PublicationBase::capture(&state.lock_inner());
        let history = clips::dispatch_with_changes(
            &state,
            tool,
            &json!({"expected_revision":before.stamp.revision}),
            "agent",
            true,
        )
        .unwrap();
        assert_transfer_reply(&state, &before, history.clip_edit.as_deref().unwrap());
    }
}

#[test]
fn review_rewind_keeps_the_transfer_receipt_when_it_restores_the_batch_base() {
    let (_dir, state) = opened();
    state
        .begin_owned_transaction("Edit".into(), "agent".into())
        .unwrap();
    let moved = dispatch_move(&state, "2:1", 1);
    let before = PublicationBase::capture(&state.lock_inner());
    let written = moved.written.unwrap();
    assert!(
        written
            .undo(&mut state.lock_inner(), "other agent")
            .is_err()
    );
    let rewound = written.undo(&mut state.lock_inner(), "agent").unwrap();
    assert_eq!(rewound.document.dsl.as_str(), SONG);
    let edit = rewound.clip_edit.as_deref().unwrap();
    {
        let inner = state.lock_inner();
        let old = edit.previous.authored.as_ref().unwrap();
        let new = inner.authored.as_ref().unwrap();
        assert!(new.local_edit_from(old).is_none());
        assert!(old.local_edit_from(new).is_some());
    }
    assert_transfer_reply(&state, &before, edit);
    assert!(written.undo(&mut state.lock_inner(), "agent").is_err());
}

#[test]
fn agent_publications_keep_a_sparse_baseline_through_two_edits_and_close() {
    let (_dir, state) = opened();
    let mut before = PublicationBase::capture(&state.lock_inner());
    state
        .begin_owned_transaction("Edit".into(), "agent".into())
        .unwrap();
    for start in ["2:1", "3:1"] {
        let edit = move_placement(&state, start);
        let inner = state.lock_inner();
        take_extent_calls();
        let reply =
            serde_json::to_value(PublicationBase::reply(&inner, Some(&before), Some(&edit)))
                .unwrap();
        assert_eq!(take_extent_calls(), 0, "the exact edit supplies the extent");
        assert_source(&reply, &before.source, &inner.dsl_source);
        before = PublicationBase::capture(&inner);
    }
    let close = state
        .close_owned_transaction(
            Some("agent"),
            TransactionAction::Commit,
            TransactionBaseMode::Close,
        )
        .unwrap()
        .publication;
    let inner = state.lock_inner();
    let revision = inner.revision;
    let dirty = inner.dirty;
    let tracks = before.score.tracks.as_ptr();
    let reply = before.prepare_close(&inner, close).unwrap();
    drop(inner);
    let reply = serde_json::to_value(reply.finish()).unwrap();
    assert_eq!(reply["dsl_source"], "");
    assert_eq!(reply["transaction_id"], Value::Null);
    assert_eq!(reply["authored"]["project"]["revision"], revision);
    assert_eq!(reply["edit_patch"]["score"]["tracks"]["changed"], json!([]));
    assert_source(&reply, &before.source, &before.source);
    before.finish_close(close, dirty);
    assert_eq!(before.score.tracks.as_ptr(), tracks);
    assert_eq!(before.stamp, DocumentBase::capture(&state.lock_inner()));
}

#[test]
fn a_committed_transaction_moves_the_exact_base_into_the_desktop_reply() {
    let (_dir, state) = opened();
    let (source, stamp) = {
        let inner = state.lock_inner();
        (inner.dsl_source.clone(), DocumentBase::capture(&inner))
    };
    state
        .begin_owned_transaction("Edit".into(), "agent".into())
        .unwrap();
    let tracks = {
        let inner = state.lock_inner();
        let score = inner.transaction_base_project().unwrap();
        assert!(!score.tracks.is_empty());
        score.tracks.as_ptr()
    };
    for start in ["2:1", "3:1"] {
        move_placement(&state, start);
    }
    assert!(
        state
            .close_owned_transaction(
                Some("other"),
                TransactionAction::Commit,
                TransactionBaseMode::RetainBase,
            )
            .is_err()
    );
    take_extent_calls();
    let closed = state
        .close_owned_transaction(
            Some("agent"),
            TransactionAction::Commit,
            TransactionBaseMode::RetainBase,
        )
        .unwrap();
    let base = PublicationBase::from_transaction(closed.base.unwrap());
    assert_eq!(take_extent_calls(), 0);
    assert_eq!(base.stamp, stamp);
    assert_eq!(base.score.tracks.as_ptr(), tracks);
    assert!(authored::Shared::ptr_eq(&source, &base.source));
    let inner = state.lock_inner();
    let reply = serde_json::to_value(PublicationBase::reply(&inner, Some(&base), None)).unwrap();
    assert_eq!(reply["transaction_id"], Value::Null);
    assert_eq!(
        reply["edit_patch"]["base"],
        serde_json::to_value(stamp).unwrap()
    );
    assert_source(&reply, &source, &inner.dsl_source);
}

#[test]
fn transaction_close_keeps_the_begin_scope_when_the_workspace_changes() {
    for action in [TransactionAction::Commit, TransactionAction::Rollback] {
        let (_dir, state) = opened();
        let (source, begin) = {
            let inner = state.lock_inner();
            (inner.dsl_source.clone(), DocumentBase::capture(&inner))
        };
        state
            .begin_owned_transaction("Edit".into(), "agent".into())
            .unwrap();
        move_placement(&state, "2:1");
        let (before_close, batch, provisional) = {
            let mut inner = state.lock_inner();
            crate::commands::workspace::set_choice(&mut inner, WorkspaceChoice::Detached);
            (
                DocumentBase::capture(&inner),
                inner.transaction.as_ref().unwrap().id,
                inner.dsl_source.clone(),
            )
        };
        assert!(!begin.same_document(before_close));
        assert!(
            state
                .close_owned_transaction(Some("other"), action, TransactionBaseMode::RetainBase)
                .is_err()
        );
        assert_eq!(
            DocumentBase::capture(&state.lock_inner()),
            before_close,
            "a refused close leaves the owning batch untouched"
        );
        let closed = state
            .close_owned_transaction(Some("agent"), action, TransactionBaseMode::RetainBase)
            .unwrap();
        assert_eq!(closed.publication.batch, batch);
        assert_eq!(closed.publication.before, before_close);
        let base = PublicationBase::from_transaction(closed.base.unwrap());
        assert_eq!(base.stamp, begin);
        assert!(authored::Shared::ptr_eq(&source, &base.source));
        let inner = state.lock_inner();
        assert!(inner.transaction.is_none());
        assert_eq!(closed.publication.after, DocumentBase::capture(&inner));
        let expected = match action {
            TransactionAction::Commit => &provisional,
            TransactionAction::Rollback => &source,
        };
        assert!(authored::Shared::ptr_eq(expected, &inner.dsl_source));
        let reply =
            serde_json::to_value(PublicationBase::reply(&inner, Some(&base), None)).unwrap();
        assert!(reply["edit_patch"].is_null());
        assert_eq!(reply["dsl_source"], expected.as_str());
    }
}

#[test]
fn a_late_edit_uses_the_last_visible_document_instead_of_an_older_receipt() {
    let (_dir, state) = opened();
    let before = PublicationBase::capture(&state.lock_inner());
    let stale = comment_clip(&state, None);
    assert!(stale.previous.displaced_score().is_none());
    move_placement(&state, "3:1");
    let inner = state.lock_inner();
    let next = PublicationBase::capture_after(&inner, Some(&before), Some(&stale));
    assert!(!authored::Shared::ptr_eq(&before.score, &next.score));
    take_extent_calls();
    let reply =
        serde_json::to_value(PublicationBase::reply(&inner, Some(&before), Some(&stale))).unwrap();
    assert_eq!(take_extent_calls(), 1, "the stale extent must be ignored");
    assert_source(&reply, &before.source, &inner.dsl_source);
}

#[test]
fn a_captured_reply_projects_its_exact_edit_after_another_publication() {
    let (_dir, state) = opened();
    let before = PublicationBase::capture(&state.lock_inner());
    let edit = move_placement(&state, "2:1");
    let inner = state.lock_inner();
    let next = PublicationBase::capture_after(&inner, Some(&before), Some(&edit));
    assert!(!authored::Shared::ptr_eq(&before.score, &next.score));
    let reply = next.prepare(&inner, Some(&before), Some(&edit));
    drop(inner);
    move_placement(&state, "3:1");
    take_extent_calls();
    let wire = serde_json::to_value(reply.finish()).unwrap();
    assert_eq!(take_extent_calls(), 0);
    assert_eq!(
        wire["content_epoch"],
        serde_json::to_value(next.stamp).unwrap()["content_epoch"]
    );
    assert_source(&wire, &before.source, &next.source);
    assert_ne!(next.source, state.lock_inner().dsl_source);
}

#[test]
fn a_retained_score_stays_in_place_and_late_replies_use_proven_views() {
    let (_dir, state) = opened();
    let (before, mut other_source, tracks) = {
        let inner = state.lock_inner();
        (
            PublicationBase::capture(&inner),
            PublicationBase::capture(&inner),
            inner.project.tracks.as_ptr(),
        )
    };
    other_source.source = before.source.as_str().to_owned().into();
    let edit = comment_clip(&state, None);
    let mut inner = state.lock_inner();
    assert!(edit.previous.displaced_score().is_none());
    assert_eq!(inner.project.tracks.as_ptr(), tracks);
    let next = PublicationBase::capture_after(&inner, Some(&before), Some(&edit));
    assert!(authored::Shared::ptr_eq(&before.score, &next.score));
    let from_other_source =
        PublicationBase::capture_after(&inner, Some(&other_source), Some(&edit));
    assert!(!authored::Shared::ptr_eq(
        &other_source.score,
        &from_other_source.score,
    ));
    let prepared = next.prepare(&inner, Some(&before), Some(&edit));
    let wire = serde_json::to_value(EditReply::published(
        edit.base,
        Some(&edit.previous),
        &inner,
    ))
    .unwrap();
    assert_source(&wire, &before.source, &next.source);
    assert_eq!(wire["edit_patch"]["score"]["tracks"]["changed"], json!([]));

    for undo in [true, false] {
        let base = DocumentBase::capture(&inner);
        let (_, previous) = if undo {
            inner.undo_with_previous().unwrap()
        } else {
            inner.redo_with_previous().unwrap()
        };
        assert!(previous.displaced_score().is_none());
        assert!(std::ptr::eq(
            previous.score_for(base, &inner).unwrap(),
            &inner.project
        ));
        assert_eq!(inner.project.tracks.as_ptr(), tracks);
        assert_eq!(
            inner.dsl_source.as_str(),
            if undo { SONG } else { next.source.as_str() }
        );
    }
    drop(inner);
    move_placement(&state, "2:1");

    let wire = serde_json::to_value(prepared.finish()).unwrap();
    assert_source(&wire, &before.source, &next.source);
    assert_eq!(wire["edit_patch"]["score"]["tracks"]["changed"], json!([]));
    let inner = state.lock_inner();
    assert!(edit.previous.score_for(edit.base, &inner).is_none());
    let reply = serde_json::to_value(EditReply::published(
        edit.base,
        Some(&edit.previous),
        &inner,
    ))
    .unwrap();
    assert!(reply["edit_patch"].is_null());
    assert_eq!(
        reply["project"],
        serde_json::to_value(&inner.project).unwrap()
    );
    assert_eq!(reply["dsl_source"], inner.dsl_source.as_str());
}

#[test]
fn a_source_edit_restores_the_published_score_during_a_mixer_touch() {
    use crate::commands::mixer::{begin_mixer_touch_inner, update_mixer_touch_inner};

    let (_dir, state) = opened();
    let (before, tracks, original_volume) = {
        let mut inner = state.lock_inner();
        let original_volume = inner.project.tracks[0].mix.volume_db;
        assert_eq!(original_volume, 0.0);
        begin_mixer_touch_inner(&mut inner, "track:0").unwrap();
        update_mixer_touch_inner(&mut inner, "track:0", Some(-8.0), None).unwrap();
        assert_eq!(inner.project.tracks[0].mix.volume_db, -8.0);
        let published = &inner.mixer_touch.as_ref().unwrap().old_project;
        (
            PublicationBase::capture(&inner),
            published.tracks.as_ptr(),
            original_volume,
        )
    };
    take_extent_calls();
    let edit = comment_clip(&state, None);
    let mut inner = state.lock_inner();
    assert!(edit.previous.displaced_score().is_none());
    assert!(std::ptr::eq(
        edit.previous.score_for(edit.base, &inner).unwrap(),
        &inner.project
    ));
    assert_eq!(inner.project.tracks[0].mix.volume_db, original_volume);
    assert_eq!(inner.project.tracks.as_ptr(), tracks);
    assert!(inner.mixer_touch.is_none());
    let next = PublicationBase::capture_after(&inner, Some(&before), Some(&edit));
    assert!(authored::Shared::ptr_eq(&before.score, &next.score));
    assert_eq!(next.score.tracks[0].mix.volume_db, original_volume);
    assert_eq!(
        take_extent_calls(),
        1,
        "canceling the touch refreshes the graph"
    );

    begin_mixer_touch_inner(&mut inner, "track:0").unwrap();
    update_mixer_touch_inner(&mut inner, "track:0", Some(-9.0), None).unwrap();
    let during_touch = PublicationBase::capture_after(&inner, Some(&before), Some(&edit));
    assert!(!authored::Shared::ptr_eq(
        &before.score,
        &during_touch.score
    ));
    assert_eq!(during_touch.score.tracks[0].mix.volume_db, original_volume);
    assert_eq!(inner.project.tracks[0].mix.volume_db, -9.0);

    inner.undo_step().unwrap();
    assert_eq!(inner.project.tracks[0].mix.volume_db, original_volume);
    inner.redo_step().unwrap();
    assert_eq!(inner.project.tracks[0].mix.volume_db, original_volume);
}

#[test]
fn a_clip_batch_returns_to_the_published_score_when_it_begins_during_a_touch() {
    use crate::commands::mixer::{begin_mixer_touch_inner, update_mixer_touch_inner};

    for undo_to_base in [false, true] {
        let (_dir, state) = opened();
        {
            let mut inner = state.lock_inner();
            begin_mixer_touch_inner(&mut inner, "track:0").unwrap();
            update_mixer_touch_inner(&mut inner, "track:0", Some(-8.0), None).unwrap();
        }
        state
            .begin_owned_transaction("Comment".into(), "agent".into())
            .unwrap();
        let _ = comment_clip(&state, Some("agent"));
        {
            let mut inner = state.lock_inner();
            assert!(inner.mixer_touch.is_none());
            assert_eq!(inner.project.tracks[0].mix.volume_db, 0.0);
            if undo_to_base {
                inner.undo_step().unwrap();
                assert_eq!(inner.dsl_source, SONG);
                assert_eq!(inner.project.tracks[0].mix.volume_db, 0.0);
            } else {
                begin_mixer_touch_inner(&mut inner, "track:0").unwrap();
                update_mixer_touch_inner(&mut inner, "track:0", Some(-6.0), None).unwrap();
            }
        }
        let action = if undo_to_base {
            TransactionAction::Commit
        } else {
            TransactionAction::Rollback
        };
        let closed = state
            .close_owned_transaction(Some("agent"), action, TransactionBaseMode::RetainBase)
            .unwrap();
        assert_eq!(closed.base.unwrap().project.tracks[0].mix.volume_db, 0.0);
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, SONG);
        assert_eq!(inner.project.tracks[0].mix.volume_db, 0.0);
        assert!(inner.mixer_touch.is_none());
        assert_eq!(inner.undo.applied_level(), 0);
    }
}

#[test]
fn a_terminal_edit_reuses_the_exact_patch_only_after_its_own_commit() {
    let (_dir, state) = opened();
    let base = DocumentBase::capture(&state.lock_inner());
    state
        .begin_owned_transaction("Edit".into(), "agent".into())
        .unwrap();
    let edit = move_placement(&state, "2:1");
    let (reply, stale) = {
        let inner = state.lock_inner();
        assert!(
            edit.stage_commit(DocumentBase::capture(&inner), &inner)
                .is_none()
        );
        let stage = || edit.stage_commit(base, &inner).unwrap();
        (stage(), stage())
    };
    let committed = state
        .close_owned_transaction(
            Some("agent"),
            TransactionAction::Commit,
            TransactionBaseMode::Close,
        )
        .unwrap()
        .publication;
    {
        let inner = state.lock_inner();
        take_extent_calls();
        let wire = serde_json::to_value(reply.finish(&inner, committed).unwrap()).unwrap();
        assert_eq!(take_extent_calls(), 0);
        assert_eq!(
            wire["edit_patch"]["base"],
            serde_json::to_value(base).unwrap()
        );
        assert_eq!(wire["revision"], inner.revision);
        assert_source(&wire, SONG, &inner.dsl_source);
    }
    move_placement(&state, "3:1");
    assert!(stale.finish(&state.lock_inner(), committed).is_none());
}
