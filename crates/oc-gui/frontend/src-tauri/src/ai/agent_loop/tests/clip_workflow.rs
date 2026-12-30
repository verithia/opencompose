//! Script the provider while exercising the production edit, history,
//! rendering and session boundaries on a disposable clip project.
use super::*;
use crate::{
    agent_tools::clips,
    commands,
    state::{AppState, UndoEdit, UndoScope, clip_document::Candidate},
    tool_registry::{self, ToolId},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

mod continuity;

const SOURCE: &str = include_str!("../../../../../src/ai/clip-example.ocp");

impl Fake {
    pub(super) fn owner(&self) -> String {
        crate::state::panel_batch_owner(Some(&self.session))
    }

    pub(super) fn edit_during_send(&self, source: String) {
        let mut inner = self.clips.as_ref().unwrap().lock_inner();
        let rev = inner.revision;
        inner
            .commit_clip(
                Candidate::parse(source).unwrap(),
                UndoEdit::new("User", UndoScope::Project),
                rev,
                None,
            )
            .unwrap();
    }

    fn clip_fixture() -> Self {
        let mut fake = Self::new(vec![]);
        fake.clips = Some(open(&fake._root.path().join("session.ocp"), true));
        fake
    }

    pub(super) fn call_clips(
        &self,
        state: &AppState,
        tool: &str,
        args: &Value,
    ) -> Result<Dispatched, Value> {
        let failure = |reason: String| json!({"error":reason});
        let definition = tool_registry::panel_tool(tool).map_err(failure)?;
        tool_registry::validate_args(&definition, args).map_err(failure)?;
        let id = ToolId::parse(tool).unwrap();
        // This host dispatches directly. Match the acting identity set by
        // agent_api before a live panel call reaches the same dispatcher.
        let _acting =
            crate::edit_history::act_as(crate::edit_history::Author::from_caller(&self.owner()));
        let mut dispatched = if id == ToolId::TransactionBegin {
            crate::agent_api::transaction_begin(state, None, &self.owner())
                .map_err(failure)?
                .into()
        } else if id == ToolId::TransactionRollback {
            crate::agent_api::transaction_rollback(state, &self.owner())
                .map_err(failure)?
                .into()
        } else if id == ToolId::AuditionRange {
            crate::agent_api::dispatch_audition(state, args, &self.owner(), None)
                .map_err(|error| failure(error.to_string()))?
                .into()
        } else if id == ToolId::RenderRange {
            crate::agent_api::dispatch_render_range(state, args, Default::default())
                .map_err(|error| failure(error.to_string()))?
                .into()
        } else {
            clips::dispatch_with_changes(state, id, args, &self.owner(), true).unwrap()
        };
        crate::project_persist::after_tool(state, tool, &mut dispatched.value);
        Ok(dispatched)
    }
    fn queue(&self, id: &str, tool: &str, args: Value) {
        let mut message = round(&[(id, tool)]);
        message["tool_calls"][0]["function"]["arguments"] = json!(args.to_string());
        self.world().replies.push_back(Ok(message));
    }

    fn edit_clip(&self, id: &str, dsl: &str) {
        self.queue(id, "edit_subtree", json!({"path":"project","new_dsl":dsl}));
    }

    fn render_clip(&self, id: &str) -> PathBuf {
        let path = self._root.path().join(format!("{id}.wav"));
        self.queue(
            id,
            "render_range",
            json!({"path":path,"start":0.0,"end":4.5}),
        );
        path
    }
}

fn open(path: &Path, create: bool) -> AppState {
    let state = AppState::new();
    let source = if create {
        SOURCE.into()
    } else {
        fs::read_to_string(path).unwrap()
    };
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    commands::install_clip_project(
        &mut inner,
        path.into(),
        Candidate::parse(source).unwrap(),
        create,
    )
    .unwrap();
    drop(inner);
    state
}

#[test]
fn panel_warning_cursor_counts_the_candidate_once() {
    let fake = Fake::clip_fixture();
    let mut next =
        String::from("@ocp \"0.1.0\"\n@preset p | source: vst3, plugin: \"instrument\"\n");
    for i in 0..50 {
        next.push_str(&format!(
            "@clip c{i} | length: 257/256q\n  - i | preset: p\n    C4 q\n  - i.Snare\n"
        ));
    }
    next.push_str("@track t\n  clip: c0 [0 - 1]\n");
    fake.edit_clip("edit", &next);
    block_on(fake.run(SessionPermission::Write));
    let reply = &fake.results()[0].1;
    assert_eq!(reply["applied"], true, "{reply}");
    assert!(reply["warning_count"].as_u64().unwrap() >= 50);
    assert_eq!(
        reply["next_warning_offset"],
        reply["warnings"].as_array().unwrap().len()
    );
    assert!(reply["playback_gap"].is_object(), "{reply}");
}

#[test]
fn explicit_transaction_begin_admits_the_next_clip_proposal() {
    let fake = Fake::clip_fixture();
    let next = SOURCE.replace("C4 q", "D4 q");
    fake.queue("begin", "transaction_begin", json!({}));
    fake.edit_clip("edit", &next);
    block_on(fake.run(SessionPermission::Write));
    let results = fake.results();
    assert!(results[0].1["content_epoch"].is_u64(), "{results:?}");
    assert_eq!(results[1].1["applied"], true, "{results:?}");
    let inner = fake.clips.as_ref().unwrap().lock_inner();
    assert_eq!(inner.dsl_source, next);
    assert_eq!(inner.undo.applied_level(), 1);
}

#[test]
fn independent_clip_edits_and_explicit_batches_get_separate_undo_entries() {
    let fake = Fake::clip_fixture();
    let state = fake.clips.as_ref().unwrap();
    let base = state.lock_inner().revision;
    let first = SOURCE.replace("C4", "D4");
    let inside = SOURCE.replace("C4", "E4");
    let batch = SOURCE.replace("C4", "F4");
    let last = SOURCE.replace("C4", "G4");
    fake.edit_clip("first", &first);
    fake.queue("begin", "transaction_begin", json!({ "label": "Pair" }));
    fake.edit_clip("inside", &inside);
    fake.edit_clip("batch", &batch);
    fake.queue("commit", "transaction_commit", json!({}));
    fake.edit_clip("last", &last);

    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    assert_eq!(outcome.journal_entries.len(), 3);
    let results = fake.results();
    for (index, entry) in [0, 4, 5].into_iter().zip(&outcome.journal_entries) {
        assert_eq!(results[index].1["journal_entry"], *entry, "{results:?}");
        assert_eq!(results[index].1["provisional"], false);
    }
    assert_eq!(results[0].1["revision"], base + 1);
    assert_eq!(results[2].1["revision"], base + 1);
    assert_eq!(results[3].1["provisional"], true);
    assert_eq!(results[4].1["revision"], base + 2);
    assert_eq!(results[5].1["revision"], base + 3);
    assert_eq!(
        results[5].1["content_epoch"],
        state.lock_inner().content_epoch
    );
    let mut inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 3);
    assert_eq!(inner.dsl_source, last);
    for expected in [batch.as_str(), first.as_str(), SOURCE] {
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, expected);
    }
}

#[test]
fn plan_evidence_preserves_a_prior_commit_receipt_after_undo() {
    let fake = Fake::clip_fixture();
    fake.edit_clip("edit", &SOURCE.replace("C4", "D4"));
    fake.queue(
        "plan",
        PLAN_UPDATE,
        json!({
            "items":[{"text":"Move the bridge notes", "status":"done", "evidence":{
                "references":[{"kind":"tool_result", "call":"edit"}]
            }}]
        }),
    );
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert_eq!(outcome.journal_entries.len(), 1, "{outcome:?}");
    assert_eq!(fake.results()[1].1["status"], "ok");
    {
        let mut inner = fake.clips.as_ref().unwrap().lock_inner();
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, SOURCE);
    }
    let saved = fake.saved();
    let mut spec = fake.spec(SessionPermission::Write);
    spec.wire.splice(1..1, saved);
    block_on(run_turn(&fake, spec, fake.cancel.clone()));
    let world = fake.world();
    let plan = world
        .sent
        .last()
        .unwrap()
        .iter()
        .find(|row| row["context"] == crate::ai::session_state::CONTEXT_STATE)
        .unwrap();
    assert!(
        plan["content"]
            .as_str()
            .unwrap()
            .contains("Prior host commit receipt")
    );
}

#[test]
fn a_delivered_clip_read_uses_the_turns_current_batch() {
    for steer in [false, true] {
        let fake = Fake::clip_fixture();
        let user = SOURCE.replace("C4 q", "D4 q");
        fake.world().clip_edit_during_send = Some(user.clone());
        let read = ("read", "project_dsl");
        let begin = ("begin", "transaction_begin");
        let calls = if steer {
            fake.world().steer_on_send = Some(1);
            [begin, read]
        } else {
            [read, begin]
        };
        fake.world().replies.push_back(Ok(round(&calls)));
        let fresh = user.replace("tempo: 110", "tempo: 108");
        assert_ne!(fresh, user);
        fake.edit_clip("fresh", &fresh);
        block_on(fake.run(SessionPermission::Write));
        let results = fake.results();
        assert_eq!(results[usize::from(steer)].1["dsl"], user);
        assert_eq!(results[2].1["applied"], true, "{results:?}");
        assert_eq!(fake.world().committed, 1);
        let mut inner = fake.clips.as_ref().unwrap().lock_inner();
        assert_eq!(inner.dsl_source, fresh);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, user);
    }
}

#[test]
fn a_reversed_clip_proposal_keeps_user_edits_and_redo_at_close_or_recovery() {
    for stranded in [false, true] {
        let fake = Fake::clip_fixture();
        let state = fake.clips.as_ref().unwrap();
        let user = SOURCE.replace("C4 q", "D4 q");
        let later = SOURCE.replace("C4 q", "F4 q");
        let proposal = SOURCE.replace("C4 q", "G4 q");
        fake.edit_during_send(user.clone());
        fake.edit_during_send(later.clone());
        let base = {
            let mut inner = state.lock_inner();
            inner.undo_step().unwrap();
            assert!(inner.dirty);
            Document::capture(&inner)
        };
        if stranded {
            let owner = fake.owner();
            state
                .begin_transaction("interrupted".into(), owner.clone())
                .unwrap();
            for text in [&proposal, &user] {
                let expected = Document::capture(&state.lock_inner());
                clips::apply_proposal(state, "project", text, &expected, &owner).unwrap();
            }
            let recovery = commands::recover_panel_batch(state).unwrap().unwrap();
            assert!(recovery.unsaved.is_none());
        } else {
            fake.queue("begin", "transaction_begin", json!({}));
            fake.edit_clip("change", &proposal);
            fake.edit_clip("reverse", &user);
            let outcome = block_on(fake.run(SessionPermission::Write));
            let results = fake.results();
            assert_eq!(results[1].1["applied"], true);
            assert_eq!(results[2].1["applied"], true);
            assert!(outcome.journal_entries.is_empty());
            assert_eq!(fake.world().committed, 1);
        }
        let mut inner = state.lock_inner();
        assert!(inner.transaction.is_none());
        assert_eq!(inner.dsl_source, user);
        assert!(inner.dirty);
        assert_eq!(inner.revision, base.revision);
        assert_ne!(Some(inner.content_epoch), base.epoch);
        assert_eq!(inner.undo.applied_level(), 1);
        assert_eq!(
            fs::read_to_string(inner.file_path.as_ref().unwrap()).unwrap(),
            SOURCE
        );
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, later);
        inner.undo_step().unwrap();
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, SOURCE);
    }
}

#[test]
fn same_reply_reads_cannot_authorize_a_stale_replacement() {
    for read in ["project_get", "project_validate"] {
        let fake = Fake::clip_fixture();
        let user = SOURCE.replace("C4 q", "D4 q");
        fake.world().clip_edit_during_send = Some(user.clone());
        let mut reply = round(&[("read", read), ("stale", "edit_subtree")]);
        if read == "project_validate" {
            reply["tool_calls"][0]["function"]["arguments"] =
                json!(json!({"path":"project", "dsl":SOURCE}).to_string());
        }
        reply["tool_calls"][1]["function"]["arguments"] =
            json!(json!({"path":"project", "new_dsl":SOURCE.replace("C4 q","G4 q")}).to_string());
        fake.world().replies.push_back(Ok(reply));
        fake.queue("refresh", "project_dsl", json!({}));
        let fresh = user.replace("tempo: 110", "tempo: 108");
        fake.edit_clip("fresh", &fresh);
        block_on(fake.run(SessionPermission::Write));
        let results = fake.results();
        assert!(
            results[1].1["error"]
                .as_str()
                .is_some_and(|s| s.contains("Project changed")),
            "{read}: {results:?}"
        );
        assert_eq!(results[2].1["dsl"], user);
        assert_eq!(results[3].1["applied"], true, "{results:?}");
        let mut inner = fake.clips.as_ref().unwrap().lock_inner();
        assert_eq!(inner.dsl_source, fresh);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, user);
    }
}

#[test]
fn rollback_cannot_authorize_a_same_reply_overwrite_of_an_unseen_edit() {
    let fake = Fake::clip_fixture();
    let user = SOURCE.replace("C4 q", "D4 q");
    fake.world().clip_edit_during_send = Some(user.clone());
    fake.world().decisions.push_back(Some(Decision {
        approved: true,
        ..Decision::default()
    }));
    let mut reply = round(&[
        ("inspect", "project_get"),
        ("open", "transaction_begin"),
        ("rollback", "transaction_rollback"),
        ("stale", "edit_subtree"),
    ]);
    reply["tool_calls"][3]["function"]["arguments"] =
        json!(json!({"path":"project", "new_dsl":SOURCE.replace("C4 q","G4 q")}).to_string());
    fake.world().replies.push_back(Ok(reply));
    block_on(fake.run(SessionPermission::Write));
    let results = fake.results();
    assert_eq!(results[1].1["active"], true);
    assert_eq!(results[2].1["rolled_back"], true);
    assert!(
        results[3].1["error"]
            .as_str()
            .is_some_and(|s| s.contains("Project changed"))
    );
    assert_eq!(fake.world().asked.len(), 1);
    let inner = fake.clips.as_ref().unwrap().lock_inner();
    assert_eq!(inner.dsl_source, user);
    assert_eq!(inner.undo.applied_level(), 1);
    assert!(inner.transaction.is_none());
    assert_eq!(
        fs::read_to_string(inner.file_path.as_ref().unwrap()).unwrap(),
        SOURCE
    );
}

#[test]
fn steering_after_an_empty_batch_does_not_adopt_an_unseen_edit() {
    for explicit in [true, false] {
        let fake = Fake::clip_fixture();
        let user = SOURCE.replace("C4 q", "D4 q");
        fake.world().clip_edit_during_send = Some(user.clone());
        fake.world().steer_on_send = Some(1);
        if explicit {
            fake.queue("open", "transaction_begin", json!({}));
        } else {
            let rev = fake.clips.as_ref().unwrap().lock_inner().revision;
            fake.queue("stale-op", "clip_operation", json!({"action":"move","track_id":1,"placement_id":2,"start":"3:1","expected_revision":rev}));
        }
        fake.edit_clip("stale", &SOURCE.replace("C4 q", "G4 q"));
        block_on(fake.run(SessionPermission::Write));
        let results = fake.results();
        assert_eq!(fake.world().committed, usize::from(explicit));
        assert!(
            results[1].1["error"]
                .as_str()
                .is_some_and(|s| s.contains("Project changed"))
        );
        let inner = fake.clips.as_ref().unwrap().lock_inner();
        assert_eq!(inner.dsl_source, user);
        assert_eq!(inner.undo.applied_level(), 1);
        assert_eq!(
            fs::read_to_string(inner.file_path.as_ref().unwrap()).unwrap(),
            SOURCE
        );
    }
}

#[test]
fn a_rollback_after_steering_keeps_earlier_committed_edits_in_the_transcript() {
    let fake = Fake::clip_fixture();
    let retained = SOURCE.replace("C4 q", "D4 q");
    fake.world().steer_on_send = Some(1);
    fake.world().decisions.push_back(Some(Decision {
        approved: true,
        ..Decision::default()
    }));
    fake.edit_clip("first", &retained);
    fake.queue("begin", "transaction_begin", json!({}));
    fake.edit_clip("second", &SOURCE.replace("C4 q", "E4 q"));
    fake.queue("rollback", "transaction_rollback", json!({}));
    fake.world()
        .replies
        .push_back(Ok(json!({"role":"assistant","content":""})));
    let outcome = block_on(fake.run(SessionPermission::Write));
    let stop = outcome.stop.unwrap();
    assert_eq!(stop.edits, 1);
    assert!(stop.committed);
    let results = fake.results();
    assert_eq!(results[2].1["applied"], true);
    assert_eq!(results[3].1["rolled_back"], true);
    assert!(fake.saved().iter().any(|m| {
        m["content"]
            .as_str()
            .is_some_and(|s| s.contains("rolled back the current batch"))
    }));
    let inner = fake.clips.as_ref().unwrap().lock_inner();
    assert_eq!(inner.dsl_source, retained);
    assert_eq!(inner.undo.applied_level(), 1);
    assert_eq!(
        fs::read_to_string(inner.file_path.as_ref().unwrap()).unwrap(),
        retained
    );
}

#[test]
fn correction_renders_the_working_mix_and_reopens_the_evidence() {
    let mut fake = Fake::clip_fixture();
    let before = fake.render_clip("before");
    fake.edit_clip("invalid", "@clip ???");
    let corrected = SOURCE.replace("C4 q", "D4 q");
    fake.edit_clip("corrected", &corrected);
    let after = fake.render_clip("after");
    let outcome = block_on(fake.run(SessionPermission::Autoreview));
    assert!(!outcome.failed, "{outcome:?}");
    let world = fake.world();
    assert_eq!(world.committed, 1);
    let preview = world
        .events
        .iter()
        .position(|event| matches!(event,TurnEvent::Preview{call_id,..} if call_id=="corrected"))
        .unwrap();
    let result=world.events.iter().position(|event|matches!(event,TurnEvent::Message{message} if message["tool_call_id"]=="corrected")).unwrap();
    assert!(preview < result);
    drop(world);
    let results = fake.results();
    assert_eq!(results.len(), 4, "{results:?}");
    assert_eq!(results[1].1["valid"], false);
    assert_eq!(
        results[1].1["errors"],
        json!(["authored.expected: Line 1, column 7 — expected a name"])
    );
    assert_eq!(results[2].1["applied"], true, "{results:?}");
    for (index, path, source) in [(0, &before, SOURCE), (3, &after, corrected.as_str())] {
        let rendered = &results[index].1;
        assert_eq!(rendered["path"], json!(path), "{rendered}");
        assert_eq!(
            rendered["clip_evidence"]["dsl_sha"],
            crate::project_data::content_sha256_bytes(source.as_bytes()).unwrap()
        );
        assert_eq!(rendered["clip_evidence"]["provisional"], false);
        assert_eq!(
            rendered["clip_evidence"]["output_sha256"],
            crate::project_data::content_sha256(path).unwrap()
        );
        assert_eq!(rendered["frames"], 198450);
        assert!(rendered["pre_encode"]["peak_dbfs"].is_number());
        assert_eq!(rendered["pre_encode"]["clipped"], false);
    }
    assert_ne!(fs::read(&before).unwrap(), fs::read(&after).unwrap());
    drop(fake.clips.take());
    let state = open(&fake._root.path().join("session.ocp"), false);
    let mut inner = state.lock_inner();
    assert_eq!(inner.dsl_source, corrected);
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SOURCE);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, corrected);
    let store = Store::new(fake._root.path().join("sessions"));
    assert_eq!(store.view(&fake.session).unwrap(), fake.saved());
}

#[test]
fn failed_tool_cannot_publish_dirty_user_source_or_leave_history() {
    let fake = Fake::clip_fixture();
    let state = fake.clips.as_ref().unwrap();
    let user = SOURCE.replace("C4 q", "G4 q");
    let revision = {
        let mut inner = state.lock_inner();
        let rev = inner.revision;
        inner
            .commit_clip(
                Candidate::parse(user.clone()).unwrap(),
                UndoEdit::new("User", UndoScope::Project),
                rev,
                None,
            )
            .unwrap();
        inner.revision
    };
    fake.queue("invalid","clip_operation",json!({"action":"move","placement_id":999,"track_id":999,"start":"3:1","expected_revision":revision}));
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed);
    assert_eq!(fake.results()[0].1["ok"], false, "{:?}", fake.results());
    let inner = state.lock_inner();
    assert!(inner.transaction.is_none());
    assert_eq!(inner.dsl_source, user);
    assert_eq!(inner.revision, revision);
    assert_eq!(inner.undo.applied_level(), 1);
    assert_eq!(
        fs::read_to_string(inner.file_path.as_ref().unwrap()).unwrap(),
        SOURCE
    );
}

#[test]
fn declined_clip_proposal_leaves_the_document_and_project_file_alone() {
    let fake = Fake::clip_fixture();
    fake.edit_clip("propose", &SOURCE.replace("C4 q", "D4 q"));
    fake.world().decisions.push_back(Some(Decision::default()));
    block_on(fake.run(SessionPermission::RequireApproval));
    assert_eq!(fake.results()[0].1["declined"], true);
    assert_eq!(fake.world().committed, 0);
    let inner = fake.clips.as_ref().unwrap().lock_inner();
    assert_eq!(inner.undo.applied_level(), 0);
    assert_eq!(inner.dsl_source, SOURCE);
}

#[test]
fn steering_can_rewind_to_the_edit_visible_at_the_instruction_after_reopen() {
    use crate::ai::recall::{RecallOutcome, RecallRequest, RecallToken, recall_in};
    let mut fake = Fake::clip_fixture();
    let second = SOURCE.replace("C4 q", "D4 q");
    let third = SOURCE.replace("C4 q", "E4 q");
    fake.edit_clip("first", &second);
    fake.queue("inspect", "project_get", json!({}));
    fake.world().steer_on_tool = Some("project_get".into());
    fake.edit_clip("next", &third);
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    assert_eq!(fake.world().committed, 2);
    let index = fake
        .saved()
        .iter()
        .position(|message| message["content"] == "soften the highs")
        .unwrap();
    drop(fake.clips.take());
    let state = open(&fake._root.path().join("session.ocp"), false);
    let token = {
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, third);
        RecallToken {
            applied: inner.undo.applied_level(),
            newest: inner.undo.mark().at,
        }
    };
    let request = RecallRequest {
        index,
        undo_edits: true,
        confirmed: true,
        token: Some(token),
    };
    let result = recall_in(
        &Default::default(),
        &state,
        &fake.store,
        &fake.session,
        request,
    )
    .unwrap();
    assert!(
        matches!(result, RecallOutcome::Recalled { unsaved: None, .. }),
        "{result:?}"
    );
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, second);
    assert_eq!(inner.undo.applied_level(), 1);
}

#[test]
fn discovered_sample_pitch_and_crop_distinguish_renderable_audio_from_authored_source() {
    use crate::samples::local::{Catalogue, LocalQuery, LocalSearchArgs, copy_into_project};
    let fake = Fake::clip_fixture();
    let root = fake._root.path();
    let sounds = root.join("sounds");
    fs::create_dir(&sounds).unwrap();
    let samples: Vec<_> = (0..44100)
        .flat_map(|i| {
            // The first 100 ms identify the beginning of the full source.
            let hz = if i < 4410 { 220.0 } else { 880.0 };
            let value = (std::f32::consts::TAU * hz * i as f32 / 44100.0).sin() * 0.3;
            [value, value]
        })
        .collect();
    fs::write(
        sounds.join("soft-kick.wav"),
        oc_engine::wav::pcm_wav_bytes(&samples, 44100, 2).unwrap(),
    )
    .unwrap();
    let catalog = Catalogue::build(&[sounds], &crate::local_content::sample_files);
    let query = LocalQuery::from_args(&LocalSearchArgs {
        query: "kick".into(),
        ..Default::default()
    })
    .unwrap();
    let found = catalog.search(&query);
    let copy = copy_into_project(Path::new(&found.items[0].path), root).unwrap();
    let path = copy
        .path
        .strip_prefix(root)
        .unwrap_or(&copy.path)
        .display()
        .to_string();
    copy.keep();
    let source = format!(
        "@ocp \"0.1.0\"\n@project\n  tempo: 120\n@clip hit | sample: \"{path}\", pitch: -2st\n@track row\n  clip: hit [0 - 1]\n"
    );
    let cropped = source.replace("pitch: -2st", "pitch: -2st, source_range: [0.1s - 0.4s]");
    let unsupported = cropped.replace("pitch: -2st", "pitch: -2st, tempo_follow: true");
    let state = fake.clips.as_ref().unwrap();
    fake.edit_clip("pitch", &source);
    let full = fake.render_clip("pitched");
    fake.edit_clip("crop", &cropped);
    let selected = fake.render_clip("selected");
    fake.edit_clip("follow", &unsupported);
    let unavailable = fake.render_clip("unavailable");
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    let results = fake.results();
    for index in [0, 2, 4] {
        assert_eq!(results[index].1["applied"], true, "{results:?}");
    }
    for (index, path, dsl) in [(1, full, source), (3, selected, cropped)] {
        let rendered = &results[index].1;
        assert_eq!(rendered["path"], json!(path), "{results:?}");
        assert!(rendered["pre_encode"]["peak_dbfs"].is_number());
        assert_eq!(
            rendered["clip_evidence"]["dsl_sha"],
            crate::project_data::content_sha256_bytes(dsl.as_bytes()).unwrap()
        );
        let mut reader = hound::WavReader::open(path).unwrap();
        let rate = reader.spec().sample_rate as usize;
        let audio = oc_engine::wav::read_stereo_window(&mut reader, 0..rate / 2).unwrap();
        // Down two semitones, 220 and 880 Hz become about 196 and 784 Hz.
        // The crop starts on the second tone and exhausts it after 300 ms,
        // before the half-second placement ends.
        let at_ms = |ms: usize| rate * ms / 1000 * 2;
        let start = &audio[at_ms(25)..at_ms(85)];
        let cycles = start
            .windows(3)
            .step_by(2)
            .filter(|w| w[0] <= 0.0 && w[2] > 0.0)
            .count();
        assert!(audio[at_ms(240)..at_ms(270)].iter().any(|s| s.abs() > 0.01));
        let tail = &audio[at_ms(380)..at_ms(460)];
        if index == 1 {
            assert!((9..=15).contains(&cycles), "{cycles}");
            assert!(tail.iter().any(|s| s.abs() > 0.01));
        } else {
            assert!((44..=50).contains(&cycles), "{cycles}");
            assert!(tail.iter().all(|s| s.abs() < 0.001));
        }
    }
    assert!(results[5].1["error"].is_string(), "{results:?}");
    assert!(!unavailable.exists());
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, unsupported);
    assert!(inner.require_playback().is_err());
}

#[test]
fn autoreview_checks_and_can_undo_a_clip_write_at_the_same_revision() {
    for intervening_edit in [false, true] {
        let fake = Fake::clip_fixture();
        let state = fake.clips.as_ref().unwrap();
        let (before, placement) = {
            let inner = state.lock_inner();
            let placement = inner.authored.as_ref().unwrap().project.tracks[0].placements[0].id;
            (Document::capture(&inner), placement)
        };
        fake.queue(
            "reviewed",
            "clip_operation",
            json!({
                "action": "mute",
                "placement_id": placement.0,
                "expected_revision": before.revision,
                "expected_content_epoch": before.epoch,
            }),
        );
        let newer = SOURCE.replace("C4 q", "E4 q");
        {
            let mut world = fake.world();
            world.clip_review_error = true;
            world.clip_edit_during_review = intervening_edit.then(|| newer.clone());
        }

        let outcome = block_on(fake.run(SessionPermission::Autoreview));
        assert!(!outcome.failed, "{outcome:?}");
        let reviewed = fake.world().clip_reviewed.clone();
        assert_eq!(reviewed.len(), 1);
        assert_eq!(reviewed[0].revision, before.revision);
        assert_ne!(reviewed[0].epoch, before.epoch);
        assert_ne!(reviewed[0].dsl, before.dsl);
        let result = &fake.results()[0].1;
        assert_eq!(result["errors"], json!(["bad"]));

        let inner = state.lock_inner();
        if intervening_edit {
            assert!(result.get("undone").is_none());
            assert_eq!(inner.dsl_source, newer);
            assert_eq!(inner.undo.applied_level(), 1);
        } else {
            assert_eq!(result["undone"], true);
            assert_eq!(inner.dsl_source, SOURCE);
            assert_eq!(inner.undo.applied_level(), 0);
        }
    }
}

#[test]
fn approved_clip_proposal_and_review_reuse_the_checked_source() {
    let fake = Fake::clip_fixture();
    let state = fake.clips.as_ref().unwrap();
    let owner = fake.owner();
    let before = Document::capture(&state.lock_inner());
    let replacement = SOURCE.replace("C4 q", "D4 q");
    let prepared = clips::prepare_proposal(state, "project", &replacement, &before, &owner)
        .unwrap_or_else(|issue| panic!("{}", issue.message));
    let expected = {
        let mut inner = state.lock_inner();
        inner
            .begin_transaction("approval".into(), owner.clone())
            .unwrap();
        Document::capture(&inner)
    };

    let work = oc_dsl::probe::scope();
    let applied = prepared.apply(state, &expected).unwrap();
    assert_eq!(applied.document.dsl, replacement);
    assert!(
        commands::reviewed_edit_errors(state, &before.dsl, &applied.document, &owner)
            .unwrap()
            .is_empty()
    );
    assert_eq!(work.counts().parses, 0);
    assert_eq!(work.counts().lowerings, 0);
    drop(work);

    let mut stale = applied.document.clone();
    stale.epoch = stale.epoch.map(|epoch| epoch ^ 1);
    let work = oc_dsl::probe::scope();
    assert!(
        commands::reviewed_edit_errors(state, &before.dsl, &stale, &owner)
            .unwrap()
            .is_empty()
    );
    if oc_dsl::probe::ENABLED {
        assert!(work.counts().parses > 0);
    }
    drop(work);

    let mut detached = applied.document;
    detached.dsl = "@invalid_declaration".into();
    assert!(
        !commands::reviewed_edit_errors(state, &before.dsl, &detached, &owner)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_replaced_batch_cannot_apply_an_approved_clip_proposal() {
    let fake = Fake::clip_fixture();
    let state = fake.clips.as_ref().unwrap();
    let owner = fake.owner();
    let before = {
        let mut inner = state.lock_inner();
        inner
            .begin_transaction("first".into(), owner.clone())
            .unwrap();
        Document::capture(&inner)
    };
    let prepared = clips::prepare_proposal(
        state,
        "project",
        &SOURCE.replace("C4 q", "D4 q"),
        &before,
        &owner,
    )
    .unwrap_or_else(|issue| panic!("{}", issue.message));
    let replacement_batch = {
        let mut inner = state.lock_inner();
        inner.commit_transaction().unwrap();
        inner.begin_transaction("second".into(), owner).unwrap();
        Document::capture(&inner)
    };
    assert_ne!(before.transaction_id, replacement_batch.transaction_id);
    assert_eq!(before.revision, replacement_batch.revision);
    assert_eq!(before.epoch, replacement_batch.epoch);
    assert_eq!(before.dsl, replacement_batch.dsl);
    assert!(prepared.apply(state, &replacement_batch).is_err());
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, SOURCE);
    assert_eq!(inner.undo.applied_level(), 0);
}

#[test]
fn a_move_during_approval_survives_the_pending_agent_replacement() {
    let fake = Fake::clip_fixture();
    let state = fake.clips.as_ref().unwrap();
    let inner = state.lock_inner();
    let row = &inner.authored.as_ref().unwrap().project.tracks[0];
    let args = json!({"action":"move","track_id":row.id.0,"placement_id":row.placements[0].id.0,"start":"3:1","expected_revision":inner.revision});
    let expected = Document {
        dsl: inner.dsl_source.clone(),
        revision: inner.revision,
        epoch: Some(inner.content_epoch),
        transaction_id: None,
        track_count: 1,
    };
    drop(inner);
    let prepared = clips::prepare_proposal(
        state,
        "project",
        &SOURCE.replace("C4", "G4"),
        &expected,
        &fake.owner(),
    )
    .unwrap_or_else(|issue| panic!("{}", issue.message));
    assert_eq!(prepared.original_text(), SOURCE);
    let answer = clips::dispatch(state, ToolId::ClipOperation, &args, "desktop").unwrap();
    let mut inner = state.lock_inner();
    assert_eq!(answer["ok"], true, "{answer}");
    let moved = inner.dsl_source.clone();
    assert_ne!(moved, SOURCE);
    assert_eq!(prepared.original_text(), SOURCE);
    inner
        .begin_transaction("approval".into(), fake.owner())
        .unwrap();
    let mut pending = expected;
    pending.transaction_id = inner.transaction.as_ref().map(|tx| tx.id);
    drop(inner);
    assert!(prepared.apply(state, &pending).is_err());
    let mut inner = state.lock_inner();
    inner.commit_transaction().unwrap();
    assert_eq!(inner.dsl_source, moved);
    assert_eq!(inner.undo.applied_level(), 1);
}

#[test]
fn cancellation_keeps_committed_clip_edits_and_stops_the_next_edit() {
    let fake = Fake::clip_fixture();
    let first = SOURCE.replace("C4", "D4");
    fake.edit_clip("first", &first);
    fake.world().cancel_on = Some("project_get".into());
    fake.queue("inspect", "project_get", json!({}));
    fake.edit_clip("later", &SOURCE.replace("C4", "G4"));
    block_on(fake.run(SessionPermission::Write));
    let inner = fake.clips.as_ref().unwrap().lock_inner();
    assert_eq!(inner.dsl_source, first);
    assert_eq!(inner.undo.applied_level(), 1);
    assert!(inner.transaction.is_none());
    assert_eq!(
        fs::read_to_string(inner.file_path.as_ref().unwrap()).unwrap(),
        first
    );
}

#[test]
fn cancellation_discards_a_provisional_clip_write_or_an_uncommitted_explicit_batch() {
    for explicit in [false, true] {
        let fake = Fake::clip_fixture();
        let state = fake.clips.as_ref().unwrap();
        let (revision, placement) = {
            let inner = state.lock_inner();
            (
                inner.revision,
                inner.authored.as_ref().unwrap().project.tracks[0].placements[0].id,
            )
        };
        let kept = SOURCE.replace("C4", "D4");
        fake.edit_clip("keep", &kept);
        if explicit {
            fake.queue("begin", "transaction_begin", json!({}));
            fake.edit_clip("pending", &SOURCE.replace("C4", "F4"));
            fake.world().cancel_on = Some("project_get".into());
            fake.queue("inspect", "project_get", json!({}));
        } else {
            fake.world().cancel_on = Some("clip_operation".into());
            fake.queue("pending", "clip_operation", json!({
                "action": "mute", "placement_id": placement.0, "expected_revision": revision + 1,
            }));
        }

        let outcome = block_on(fake.run(SessionPermission::Write));
        let stop = outcome.stop.unwrap();
        assert!(stop.cancelled && stop.committed, "{stop:?}");
        assert_eq!(stop.edits, 1);
        assert_eq!(outcome.journal_entries.len(), 1);
        if !explicit {
            assert_eq!(fake.results()[1].1["rolled_back"], true);
        }
        let inner = state.lock_inner();
        assert!(inner.transaction.is_none());
        assert_eq!(inner.dsl_source, kept);
        assert_eq!(inner.undo.applied_level(), 1);
        assert_eq!(
            fs::read_to_string(inner.file_path.as_ref().unwrap()).unwrap(),
            kept
        );
    }
}

#[test]
fn before_and_after_auditions_reopen_with_distinct_bounded_audio_and_full_rate_sources() {
    let fake = Fake::clip_fixture();
    let mut paths = vec![];
    for name in ["before", "after"] {
        let path = fake._root.path().join(format!("{name}.wav"));
        if name == "after" {
            fake.edit_clip("edit", &SOURCE.replace("C4", "G4"));
        }
        fake.queue(
            name,
            "audition_range",
            json!({"path":path,"start":0.0,"end":1.0}),
        );
        paths.push(path);
    }
    let mut spec = fake.spec(SessionPermission::Write);
    spec.audio = Some(AudioShape {
        channels: 1,
        sample_rate: 16000,
    });
    let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert!(!outcome.failed, "{outcome:?}");
    let results = fake.results();
    assert_eq!(
        results[0].1["clip_evidence"]["provisional"], false,
        "{results:?}"
    );
    assert_eq!(results[2].1["clip_evidence"]["provisional"], false);
    for path in paths {
        fs::remove_file(path).unwrap();
    }
    let store = Store::new(fake._root.path().join("sessions"));
    let mut sources = vec![];
    for row in store
        .view(&fake.session)
        .unwrap()
        .iter()
        .filter(|row| row["context"] == "audition")
    {
        let path = row["source_render"].as_str().unwrap();
        assert!(Path::new(path).is_file());
        assert!(row["media"].is_array());
        sources.push(path.to_owned());
    }
    assert_eq!(sources.len(), 2);
    assert_ne!(sources[0], sources[1]);
}

#[test]
fn identical_audio_at_distinct_taps_keeps_each_address_on_native_reads() {
    let fake = Fake::clip_fixture();
    // With one insert these taps must yield the same audio, even though
    // adding another insert later would change just the post-FX signal.
    fake.edit_during_send(SOURCE.replace(
        "builtin.open_synth\"",
        "builtin.test_tone\"\n  effects:\n    - gain: factor=0.5",
    ));
    let probes = [
        ("insert", "track(Keys).tap(fx1).range(0s,0.25s)"),
        ("output", "track(Keys).tap(post_fx).range(0s,0.25s)"),
    ];
    for (id, selector) in probes {
        fake.queue(id, "audition_range", json!({"selector":selector}));
    }
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    let results = fake.results();
    let [(a, left), (b, right)] = probes.map(|(id, selector)| {
        let (_, receipt) = results.iter().find(|(key, _)| key == id).unwrap();
        assert_eq!(receipt["clock"]["signal_selector"], selector);
        let reference = receipt["native_reference"].as_str().unwrap();
        let page = fake
            .store
            .terminal_native_audio(
                &fake.session,
                reference,
                100,
                512,
                fake.cancel.flag().as_ref(),
            )
            .unwrap()
            .into_artifact()
            .unwrap();
        assert_eq!(page["clock"], receipt["clock"]);
        (
            reference,
            page["audio"]["base64"].as_str().unwrap().to_owned(),
        )
    });
    assert_eq!(left, right);
    assert_ne!(a, b);
}

#[test]
fn loop_native_auditions_keep_revision_and_channels_for_explicit_analysis() {
    let fake = Fake::clip_fixture();
    fake.clips.as_ref().unwrap().lock_inner().audio.sample_rate = 48_000;
    let request = json!({"start":0.0,"end":1.0,"channel":"stereo","clip_sample_rate":48000});
    fake.queue("before", "audition_range", request.clone());
    fake.edit_clip("edit", &SOURCE.replace("C4", "G4"));
    let output = fake._root.path().join("candidate.wav");
    let mut explicit = request;
    explicit["path"] = json!(output);
    fake.queue("after", "audition_range", explicit);
    let mut spec = fake.spec(SessionPermission::Write);
    spec.audio = Some(AudioShape {
        channels: 1,
        sample_rate: 16_000,
    });
    let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert!(!outcome.failed, "{outcome:?}");
    assert!(
        fake.world()
            .calls
            .iter()
            .all(|tool| !tool.starts_with("audio_"))
    );

    let receipts = fake.results();
    let (_, before) = receipts.iter().find(|(id, _)| id == "before").unwrap();
    let (_, after) = receipts.iter().find(|(id, _)| id == "after").unwrap();
    for receipt in [before, after] {
        assert_eq!(receipt["native_reference_unavailable"], false, "{receipt}");
        assert_eq!(
            receipt["native_format"],
            json!({"sample_rate":48000,"channels":2,"frames":48000,"encoding":"float32"})
        );
        assert_eq!(receipt["inline_audio_format"]["sample_rate"], 16_000);
        assert_eq!(receipt["inline_audio_format"]["channels"], 1);
        for field in [
            "source_render",
            "source_render_sha256",
            "stereo_evidence",
            "measurement_validity",
        ] {
            assert!(receipt[field].is_null(), "unexpected {field}: {receipt}");
        }
    }
    assert!(before["path"].is_null());
    assert_eq!(after["path"], json!(output));
    assert!(
        before["clock"]["revision"].as_u64().unwrap()
            < after["clock"]["revision"].as_u64().unwrap()
    );
    let parent = before["native_reference"].as_str().unwrap();
    let candidate = after["native_reference"].as_str().unwrap();
    assert_ne!(parent, candidate);
    let exported_hash = crate::project_data::content_sha256(&output).unwrap();
    assert_eq!(after["clip_evidence"]["output_sha256"], exported_hash);
    let native = fake
        .store
        .terminal_render(&fake.session, candidate)
        .unwrap();
    assert_ne!(
        crate::project_data::content_sha256(&native).unwrap(),
        exported_hash
    );

    let sent = fake.world().sent.clone();
    for (id, reference) in [("before", parent), ("after", candidate)] {
        assert!(sent.iter().flatten().any(|row| {
            row["tool_call_id"] == id && row["content"].as_str().unwrap().contains(reference)
        }));
        let row = sent
            .iter()
            .flatten()
            .find(|row| row["native_reference"] == reference)
            .unwrap();
        let listening =
            oc_engine::analysis::read_wav(row["media"][0]["path"].as_str().unwrap()).unwrap();
        assert_eq!(listening.sample_rate, 16_000);
        assert_eq!(listening.channel_count(), 1);
    }

    let analyze = json!({"path":parent,"stereo_evidence":{"duration":0.5}});
    let comparison = json!({"reference":parent,"candidate":candidate,"duration":0.5});
    let foreign = fake
        .store
        .create(None, None, Some("Other session"), None)
        .unwrap();
    for (tool, args) in [("audio_analyze", &analyze), ("audio_compare", &comparison)] {
        let refusal = host::dispatch_native_analysis(
            &fake.store,
            &foreign.id,
            tool,
            args,
            fake.cancel.flag().as_ref(),
        )
        .unwrap()
        .err()
        .unwrap();
        assert!(
            refusal.contains("unavailable in this conversation"),
            "{refusal}"
        );
        fake.queue(tool, tool, args.clone());
    }
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    let results = fake.results();
    let (_, analysis) = results
        .iter()
        .find(|(id, _)| id == "audio_analyze")
        .unwrap();
    let stereo = analysis
        .get("stereo_evidence")
        .or_else(|| analysis.get("stereo_evidence_preview"))
        .unwrap();
    assert_eq!(stereo["source"]["sample_rate_hz"], 48_000);
    assert_eq!(stereo["source"]["source_channels"], 2);
    let (_, comparison) = results
        .iter()
        .find(|(id, _)| id == "audio_compare")
        .unwrap();
    let validity = comparison
        .get("measurement_validity")
        .or_else(|| comparison.get("measurement_validity_preview"))
        .unwrap();
    for side in ["reference", "candidate"] {
        assert_eq!(validity[side]["sample_rate_hz"], 48_000);
        assert_eq!(validity[side]["source_channels"], 2);
    }
    for report in [analysis, comparison] {
        assert!(!report.to_string().contains("audition-renders"));
    }
}

#[test]
fn loop_native_audition_handoffs_are_kept_for_text_only_models() {
    let fake = Fake::clip_fixture();
    fake.queue("listen", "audition_range", json!({"start":0.0,"end":0.5}));
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    let results = fake.results();
    let reference = results[0].1["native_reference"].as_str().unwrap();
    assert_eq!(fake.world().calls, ["audition_range"]);
    let saved = fake.saved();
    assert!(saved.iter().any(|row| row["native_reference"] == reference));
    assert!(
        saved
            .iter()
            .all(|row| row["media"].is_null() && row["input_audio"].is_null())
    );
}

#[test]
fn bulk_note_changes_obey_panel_approval_and_share_one_journal_entry() {
    use crate::commands::clip_local::fixture::{WINDOW, passage, transform};
    for (permission, approved) in [
        (SessionPermission::Write, true),
        (SessionPermission::Autoreview, true),
        (SessionPermission::RequireApproval, true),
        (SessionPermission::RequireApproval, false),
    ] {
        let mut fake = Fake::new(vec![]);
        let path = fake._root.path().join("session.ocp");
        let original = passage();
        fs::write(&path, &original).unwrap();
        fake.clips = Some(open(&path, false));
        let state = fake.clips.as_ref().unwrap();
        let query = json!({"op":"events","selector":WINDOW,"limit":2});
        let page = fake.call_clips(state, "query", &query).unwrap().value;
        let mut change = transform(&page);
        change["make_unique"] = json!(true);
        change["event_base"] = page["event_base"].clone();
        change["changes"] = json!([{"op":"transpose","semitones":2},{"op":"invert_pitch","axis":63},{"op":"velocity_ramp","from":32,"to":120}]);
        fake.queue("read", "query", query);
        fake.queue("schema", "lookup_tools", json!({"names":["edit"]}));
        fake.queue("phrase", "edit", change);
        if matches!(permission, SessionPermission::RequireApproval) {
            fake.world().decisions.push_back(Some(Decision {
                approved,
                ..Decision::default()
            }));
        }
        let outcome = block_on(fake.run(permission));
        let results = fake.results();
        assert_eq!(
            outcome.journal_entries.len(),
            usize::from(approved),
            "{results:?}"
        );
        let inner = state.lock_inner();
        if approved {
            assert!(inner.dsl_source.contains("[E4 C4] 1q v=32"));
            assert!(inner.dsl_source.contains("D4 1/16q v=120"));
            assert!(
                inner
                    .dsl_source
                    .starts_with(original.split("@track").next().unwrap())
            );
        } else {
            assert_eq!(results[2].1["declined"], true, "{results:?}");
            assert_eq!(inner.dsl_source, original);
            assert_eq!(fs::read_to_string(path).unwrap(), original);
        }
    }
}

#[test]
fn local_edit_keeps_unrelated_material_off_the_provider_wire() {
    use crate::commands::clip_local::fixture::{WINDOW, passage, transform};
    let complete = wire::offered_tool_tokens(None, true, true);
    for window in [32_768, 65_536] {
        for variant in ["small", "unrelated", "shared"] {
            let mut fake = Fake::new(vec![]);
            fake.world().context_length = window;
            let path = fake._root.path().join("session.ocp");
            let mut source = passage();
            if variant == "unrelated" {
                source.push_str("@clip unrelated_material\n  - voice | preset: keys\n");
                for index in 0..1280 {
                    source.push_str(&format!("    @{index}q G3 q v=42\n"));
                }
            } else if variant == "shared" {
                for index in 0..24 {
                    source.push_str(&format!(
                        "@track other{index}\n  clip: line [13:1 - 17:1]\n"
                    ));
                }
            }
            fs::write(&path, &source).unwrap();
            fake.clips = Some(open(&path, false));
            let state = fake.clips.as_ref().unwrap();
            // Precompute the scripted provider's reply on the same base.
            // The loop still has to deliver the live query before the edit.
            let query = json!({"op":"events","selector":WINDOW,"limit":2,"resolved":true});
            let page = fake.call_clips(state, "query", &query).unwrap().value;
            let mut change = transform(&page);
            change["make_unique"] = json!(true);
            change["event_base"] = page["event_base"].clone();
            fake.queue("page", "query", query);
            fake.queue("change", "edit", change);
            let work = oc_dsl::probe::scope();
            let outcome = block_on(fake.run(SessionPermission::Write));
            eprintln!(
                "local work {variant} window={window} parsed={} passes={} receivers={} {:?}",
                work.parsed_bytes(),
                work.work(oc_dsl::probe::Stage::ScheduledPass),
                work.work(oc_dsl::probe::Stage::AutomationTargets),
                work.counts()
            );
            if oc_dsl::probe::ENABLED {
                let counts = work.counts();
                assert_eq!(
                    (
                        counts.validations,
                        counts.identity_walks,
                        counts.document_indexes,
                        counts.renders
                    ),
                    (0, 0, 0, 0)
                );
                assert!(work.parsed_bytes() > 0);
                if variant == "unrelated" {
                    assert!(work.parsed_bytes() < source.len());
                }
            }
            drop(work);
            assert!(!outcome.failed, "{outcome:?}");
            let results = fake.results();
            assert_eq!(results[0].1["matched"], 128, "{results:?}");
            assert_eq!(outcome.journal_entries.len(), 1, "{results:?}");
            assert_eq!(state.lock_inner().dsl_source.matches("v=68").count(), 128);
            let world = fake.world();
            assert_eq!(world.sent.len(), 3);
            let fixed = world.schema_tokens[0];
            assert!(fixed < complete);
            assert_eq!(world.schema_tokens, [fixed; 3]);
            for names in &world.offered {
                for required in [
                    "query",
                    "edit",
                    "edit_subtree",
                    "audition_range",
                    "lookup_tools",
                ] {
                    assert!(names.iter().any(|name| name == required));
                }
            }
            let budget = wire::TokenBudget::new(window, fixed).unwrap();
            let mut estimates = Vec::new();
            for wire in &world.sent {
                let text = serde_json::to_string(wire).unwrap();
                assert!(!text.contains("unrelated_material"));
                assert!(!text.contains("other23"));
                estimates.push(crate::ai::sessions::estimate_tokens(wire));
            }
            let input = world
                .sent
                .iter()
                .map(|wire| budget.measure(wire))
                .collect::<Vec<_>>();
            eprintln!(
                "local edit {variant} window={window} bytes={} conversation_estimates={estimates:?} full_tools={complete} tool_estimate={fixed} input_estimates={input:?}",
                source.len()
            );
        }
    }
}

#[test]
fn lookup_loads_the_requested_schema_only_for_this_turn() {
    let fake = Fake::clip_fixture();
    fake.world().text_protocol = false;
    fake.queue("lookup", "lookup_tools", json!({"names":["project_get"]}));
    fake.queue("use", "project_get", json!({"view":"summary"}));
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    assert!(outcome.journal_entries.is_empty());
    let records = fake.results();
    assert_eq!(records[0].1, json!({"loaded":["project_get"]}));
    assert!(records[1].1["error"].is_null(), "{records:?}");
    let next = block_on(fake.run(SessionPermission::Write));
    assert!(!next.failed, "{next:?}");
    let world = fake.world();
    let visible = world
        .offered
        .iter()
        .map(|list| list.iter().any(|name| name == "project_get"))
        .collect::<Vec<_>>();
    assert_eq!(visible, [false, true, true, false]);
    assert!(world.schema_tokens[1] > world.schema_tokens[0]);
    assert_eq!(world.schema_tokens[0], world.schema_tokens[3]);
}

#[test]
fn lookup_never_grants_a_disabled_tool_or_executes_a_requested_write() {
    let fake = Fake::clip_fixture();
    let old = fake.clips.as_ref().unwrap().lock_inner().dsl_source.clone();
    fake.queue(
        "mix",
        "lookup_tools",
        json!({"names":["project_get","sample_pull"]}),
    );
    fake.queue(
        "allowed",
        "lookup_tools",
        json!({"names":["clip_operation"]}),
    );
    let mut spec = fake.spec(SessionPermission::Write);
    spec.toolsets = Some(vec!["dsl-edit".to_string()]);
    let out = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert!(out.journal_entries.is_empty());
    let results = fake.results();
    assert!(results[0].1["error"].is_string(), "{results:?}");
    assert!(
        results[1].1["tools"][0]["inputSchema"].is_object(),
        "{results:?}"
    );
    assert_eq!(fake.clips.as_ref().unwrap().lock_inner().dsl_source, old);
    let world = fake.world();
    for offered in &world.offered {
        assert!(
            offered
                .iter()
                .all(|name| name != "project_get" && name != "sample_pull")
        );
    }
    assert!(
        world
            .offered
            .last()
            .unwrap()
            .iter()
            .any(|name| name == "clip_operation")
    );
}
