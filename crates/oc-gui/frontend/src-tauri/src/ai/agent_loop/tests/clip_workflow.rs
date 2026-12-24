//! Script the provider while exercising the production edit, history,
//! rendering and session boundaries on a disposable clip project.
use super::*;
use crate::{
    agent_tools::clips,
    commands::{self, RangeRequest},
    state::{AppState, UndoEdit, UndoScope, clip_document::Candidate},
    tool_registry::{self, ToolId},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

const SOURCE: &str = include_str!("../../../../../src/ai/clip-example.ocp");

impl Fake {
    pub(super) fn owner(&self) -> String {
        format!("panel:{}", self.session)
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
        let mut dispatched = if id == ToolId::TransactionBegin {
            crate::agent_api::transaction_begin(state, None, &self.owner())
                .map_err(failure)?
                .into()
        } else if id == ToolId::TransactionRollback {
            crate::agent_api::transaction_rollback(state, &self.owner())
                .map_err(failure)?
                .into()
        } else if id == ToolId::AuditionRange {
            let request = RangeRequest {
                start_s: args["start"].as_f64(),
                end_s: args["end"].as_f64(),
                ..Default::default()
            };
            json!(
                commands::audition_range_for_agent(
                    args["path"].as_str().map(String::from),
                    request,
                    commands::AuditionChannel::Mono,
                    16000,
                    state,
                    false
                )
                .map_err(failure)?
            )
            .into()
        } else if id == ToolId::RenderRange {
            let request = RangeRequest {
                start_s: args["start"].as_f64(),
                end_s: args["end"].as_f64(),
                ..Default::default()
            };
            json!(
                commands::render_range_for_agent(
                    args["path"].as_str().unwrap().into(),
                    request,
                    None,
                    state
                )
                .map_err(failure)?
            )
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
        assert_eq!(fake.world().committed, if steer { 2 } else { 1 });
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
            fake.edit_clip("change", &proposal);
            fake.edit_clip("reverse", &user);
            block_on(fake.run(SessionPermission::Write));
            let results = fake.results();
            assert_eq!(results[0].1["applied"], true);
            assert_eq!(results[1].1["applied"], true);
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
        assert_eq!(fake.world().committed, 1);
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
    assert_eq!(results[1].1["applied"], true);
    assert_eq!(results[2].1["rolled_back"], true);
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
            crate::ai::sessions::dsl_digest(source)
        );
        assert_eq!(rendered["clip_evidence"]["provisional"], index == 3);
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
            crate::ai::sessions::dsl_digest(&dsl)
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
    assert_eq!(results[2].1["clip_evidence"]["provisional"], true);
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
