//! Exercise saved model turns against the Clip host in two test processes.

use super::*;
use crate::ai::{
    recall::{RecallOutcome, RecallRefusal, RecallRequest, recall_in},
    session_state::{self, StateAuthor},
    sessions::{HistoryAt, PrepareContext, is_compaction_summary},
};
use crate::commands::{
    clip_local::fixture::{WINDOW, passage, transform},
    clip_operation::ClipOperation,
};
use std::process::Command;

const ARRANGE: &str = "Isolate the second pass";
const VERIFY: &str = "Verify the reopened project";
const COMPARE: &str = "Compare the retained audio";
const PHASE: &str = "OC_TEST_CLIP_CONTINUITY_PHASE";
const ROOT: &str = "OC_TEST_CLIP_CONTINUITY_ROOT";
const CORRECTION: &str =
    "Keep the lead dry. Allow movement in the notes and preserve the return level.";
const REWIND: &str = "Mute the two guide placements while I edit the middle placement.";
const GUIDES: &str = "@clip guide | length: 4q\n@track guide_a\n  clip: guide [48 - 52], name: first\n@track guide_b\n  clip: guide [52 - 56], name: middle\n@track guide_c\n  clip: guide [56 - 60], name: last\n";
const HUMAN_RETURN: &str = r##"@track Return | color: "#112233""##;
const RETURN_PLACEMENT: &str = "  clip: line [9:1 - 13:1], name: b // unchanged";
const ORIGINAL: &str = "clip(line).instrument(voice).range(0q,8q)";

fn install(path: &Path, create: bool) -> AppState {
    let state = AppState::new();
    let source = if create {
        passage() + GUIDES
    } else {
        fs::read_to_string(path).unwrap()
    };
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    inner.audio.sample_rate = 48_000;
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

fn fixture(root: &Path, create: bool) -> Fake {
    fs::create_dir_all(root).unwrap();
    let path = root.join("song.ocp");
    let session_file = root.join("session-id");
    let mut fake = Fake::new(Vec::new());
    fake.store = Store::new(root.join("sessions"));
    fake.clips = Some(install(&path, create));
    fake.session = if create {
        let id = fake
            .store
            .create(Some(root), Some(&path), Some("Continuity fixture"), None)
            .unwrap()
            .id;
        fs::write(session_file, &id).unwrap();
        id
    } else {
        fs::read_to_string(session_file).unwrap()
    };
    fake
}

fn tool_call(id: &str, name: &str, args: Value) -> Value {
    let mut reply = round(&[(id, name)]);
    reply["tool_calls"][0]["function"]["arguments"] = json!(args.to_string());
    reply
}

fn receipt(wire: &[Value], id: &str) -> Value {
    let row = wire
        .iter()
        .find(|row| row["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("missing tool result {id}"));
    serde_json::from_str(row["content"].as_str().unwrap()).unwrap()
}

fn checked_turn(
    fake: &mut Fake,
    index: u32,
    text: &str,
    permission: SessionPermission,
    mut model: impl FnMut(&Fake, usize, &[Value]) -> Value + Send + 'static,
) -> TurnOutcome {
    fake.cancel = Cancel::default();
    fake.steering = steering::Steering::default();
    let (path, source, history, facts) = {
        let key = HistoryAt::turn_key(&format!("fixture-{index}"), "continuity");
        fake.world().history_turn = Some(key.clone());
        let inner = fake.clips.as_ref().unwrap().lock_inner();
        (
            inner.file_path.clone().unwrap(),
            inner.dsl_source.clone(),
            HistoryAt::of(&inner).unwrap().for_turn(Some(&key)),
            commands::facts(&inner),
        )
    };
    let prepared = fake
        .store
        .prepare(
            &fake.session,
            &[json!({"role":"user", "content":text})],
            Some(&path),
            PrepareContext {
                snapshot: Some(&source),
                history: Some(&history),
                budget: None,
                facts: &facts,
                provider: "fixture",
                model: "continuity",
                outside: None,
                surface: None,
            },
        )
        .unwrap();
    let mut wire = vec![
        json!({"role":"system","content":"Follow the conversation and inspect the saved project."}),
    ];
    wire.extend(prepared.messages);
    let mut calls = 0;
    let mut deferred: Option<(String, Value)> = None;
    let ask = text.to_owned();
    {
        let mut world = fake.world();
        world.calls.clear();
        world.sent.clear();
        world.offered.clear();
        world.events.clear();
        world.scripted_reply = Some(Box::new(move |fake, wire| {
            assert_eq!(check_pairing(wire), Ok(()));
            // A schema lookup can run before the requested plan change.
            let updated = wire
                .iter()
                .any(|row| row["tool_call_id"] == format!("continuity-{index}"));
            let wanted = match index {
                9 if updated => Some((ARRANGE, StateAuthor::Agent)),
                10..=30 => Some((ARRANGE, StateAuthor::Agent)),
                34 if updated => Some((COMPARE, StateAuthor::Agent)),
                31..=34 => Some((VERIFY, StateAuthor::Person)),
                35..=37 => Some((COMPARE, StateAuthor::Agent)),
                _ => None,
            };
            let goal = session_state::current_state(wire).0;
            assert_eq!(
                goal.as_ref().map(|goal| (goal.text.as_str(), goal.author)),
                wanted,
                "turn {index}"
            );
            let projected: Vec<_> = wire
                .iter()
                .filter(|row| row["context"] == session_state::CONTEXT_STATE)
                .collect();
            assert_eq!(
                projected.len(),
                usize::from(wanted.is_some()),
                "turn {index}"
            );
            if let Some((text, _)) = wanted {
                assert!(projected[0]["content"].as_str().unwrap().contains(text));
            }
            assert_eq!(
                wire.iter().filter(|row| row["content"] == ask).count(),
                1,
                "turn {index} must appear once"
            );
            let offered = fake.world().offered.last().unwrap().clone();
            if let Some((lookup_id, reply)) = deferred.take() {
                let _ = receipt(wire, &lookup_id);
                let name = reply["tool_calls"][0]["function"]["name"].as_str().unwrap();
                assert!(
                    offered.iter().any(|tool| tool == name),
                    "schema missing: {name}"
                );
                return reply;
            }
            calls += 1;
            let reply = model(fake, calls, wire);
            if let Some(name) = reply["tool_calls"][0]["function"]["name"].as_str()
                && !offered.iter().any(|tool| tool == name)
            {
                let lookup_id = format!("continuity-{index}-schema-{calls}");
                let lookup = tool_call(&lookup_id, "lookup_tools", json!({"names":[name]}));
                deferred = Some((lookup_id, reply));
                return lookup;
            }
            reply
        }));
    }
    let spec = TurnSpec {
        wire,
        permission,
        label: format!("Continuity {index}"),
        audio: None,
        scope: fake.session.clone(),
        toolsets: None,
        text_protocol: false,
        context_length: 0,
        max_output: 0,
    };
    let outcome = block_on(run_turn(fake, spec, fake.cancel.clone()));
    fake.world().scripted_reply = None;
    assert_eq!(check_pairing(&fake.saved()), Ok(()));
    outcome
}

fn end_answer(round: usize, wire: &[Value], id: &str) -> Value {
    assert_eq!(round, 2, "unexpected round after {id}");
    let _ = receipt(wire, id);
    json!({"role":"assistant","content":"I checked the saved tool result."})
}

fn current_source(fake: &Fake) -> String {
    fake.clips
        .as_ref()
        .unwrap()
        .lock_inner()
        .dsl_source
        .to_string()
}

fn placement_args(fake: &Fake, row: usize, action: &str) -> Value {
    let inner = fake.clips.as_ref().unwrap().lock_inner();
    let track = &inner.authored.as_ref().unwrap().project.tracks[row];
    let mut args = json!({
        "action":action,
        "placement_id":track.placements[0].id.0,
        "expected_revision":inner.revision,
        "expected_content_epoch":inner.content_epoch,
    });
    if action == "move" {
        args["track_id"] = json!(track.id.0);
        args["start"] = json!("64q");
    }
    args
}

fn human_change(fake: &Fake, row: usize, action: &str) {
    let op: ClipOperation = serde_json::from_value(placement_args(fake, row, action)).unwrap();
    let mut inner = fake.clips.as_ref().unwrap().lock_inner();
    let current = inner.authored.as_ref().unwrap();
    let next = op
        .stage_in_session(
            current.project.clone(),
            current.session.as_ref(),
            &inner.dsl_source,
        )
        .unwrap()
        .into_candidate();
    assert!(next.document.local_edit_from(current).is_some());
    let revision = inner.revision;
    inner
        .commit_clip(
            next,
            UndoEdit::new("Human placement edit", UndoScope::Project),
            revision,
            None,
        )
        .unwrap();
}

fn paired_writes(fake: &mut Fake, dependent: bool) {
    let outcome = checked_turn(
        fake,
        45,
        REWIND,
        SessionPermission::Write,
        move |fake, round, wire| match round {
            1 => tool_call(
                "mute-first",
                "clip_operation",
                placement_args(fake, 2, "mute"),
            ),
            2 => {
                let _ = receipt(wire, "mute-first");
                human_change(
                    fake,
                    if dependent { 2 } else { 3 },
                    if dependent { "move" } else { "mute" },
                );
                tool_call(
                    "mute-last",
                    "clip_operation",
                    placement_args(fake, 4, "mute"),
                )
            }
            _ => end_answer(round - 1, wire, "mute-last"),
        },
    );
    assert!(!outcome.failed, "{outcome:?}");
    assert_eq!(outcome.journal_entries.len(), 2, "{outcome:?}");
}

fn rewind(fake: &Fake, dependent: bool) {
    let state = fake.clips.as_ref().unwrap();
    let view = fake.saved();
    let index = view
        .iter()
        .position(|row| row["content"] == REWIND)
        .unwrap();
    let (source, mark, path) = {
        let inner = state.lock_inner();
        (
            inner.dsl_source.clone(),
            inner.undo.mark(),
            inner.file_path.clone().unwrap(),
        )
    };
    let disk = fs::read(&path).unwrap();
    let outcome = recall_in(
        &Default::default(),
        state,
        &fake.store,
        &fake.session,
        RecallRequest {
            index,
            undo_edits: true,
            confirmed: false,
            token: None,
        },
    )
    .unwrap();
    let inner = state.lock_inner();
    if dependent {
        assert!(matches!(
            outcome,
            RecallOutcome::Refused {
                reason: RecallRefusal::EditsChanged
            }
        ));
        assert_eq!(inner.dsl_source, source);
        assert_eq!(inner.undo.mark(), mark);
        assert_eq!(fs::read(path).unwrap(), disk);
        assert_eq!(fake.saved(), view);
    } else {
        assert!(
            matches!(outcome, RecallOutcome::Recalled { unsaved: None, .. }),
            "{outcome:?}"
        );
        let tracks = &inner.authored.as_ref().unwrap().project.tracks;
        assert_eq!(
            tracks
                .iter()
                .skip(2)
                .map(|row| row.placements[0].muted)
                .collect::<Vec<_>>(),
            [false, true, false]
        );
        assert_eq!(fs::read_to_string(path).unwrap(), inner.dsl_source.as_str());
        assert!(fake.saved().iter().all(|row| row["content"] != REWIND));
    }
}

fn compact(fake: &Fake) {
    let facts = commands::facts(&fake.clips.as_ref().unwrap().lock_inner());
    let result = fake
        .store
        .compact_requested(&fake.session, None, &facts, &|| Ok(()))
        .unwrap();
    assert!(result.tokens_after < result.tokens_before);
    let summary = result
        .messages
        .iter()
        .find(|row| is_compaction_summary(row))
        .unwrap();
    assert!(
        summary["message_meta"]["user_excerpts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| {
                row["text"] == CORRECTION
                    && row["source"]
                        .as_str()
                        .is_some_and(crate::project_data::is_sha256)
            })
    );
    assert_eq!(check_pairing(&result.messages), Ok(()));
}

fn native_reference(fake: &Fake, id: &str) -> String {
    let outcome = receipt(&fake.saved(), id);
    outcome["native_reference"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no retained capture: {}", outcome["error"]))
        .to_owned()
}

fn check_variation(source: &str) {
    let original = passage();
    assert!(source.contains(original.split("@track Keys").next().unwrap()));
    assert!(source.contains(RETURN_PLACEMENT));
    assert_eq!(source.matches("v=68").count(), 128);
    assert_eq!(source.matches("[C4 G4]").count(), 1);
    assert!(!source.contains("[C4 A4]"));
}

fn query_notes(selector: &str) -> Value {
    json!({"op":"events","selector":selector,"limit":2,"resolved":true})
}

fn variation(fake: &mut Fake, turn: u32, grant: bool, text: &str) -> TurnOutcome {
    let read = format!("variation-read-{turn}");
    let edit = format!("variation-edit-{turn}");
    checked_turn(
        fake,
        turn,
        text,
        SessionPermission::Write,
        move |_, round, wire| match round {
            1 => tool_call(&read, "query", query_notes(WINDOW)),
            2 => {
                let page = receipt(wire, &read);
                assert_eq!(page["matched"], 128);
                assert!(
                    page["items"][0]["dsl"]
                        .as_str()
                        .unwrap()
                        .contains("[C4 E4]")
                );
                let mut args = transform(&page);
                if grant {
                    args["make_unique"] = json!(true);
                }
                args["event_base"] = page["event_base"].clone();
                tool_call(&edit, "edit", args)
            }
            3 => {
                let changed = receipt(wire, &edit);
                if grant {
                    assert_eq!(changed["transform"]["changed_events"], 128, "{changed}");
                    let placement = changed["transform"]["placement"].as_u64().unwrap();
                    tool_call(
                        "variation-verify",
                        "query",
                        query_notes(&format!(
                            "placement({placement}).instrument(voice).range(5:1,7:1)"
                        )),
                    )
                } else {
                    assert!(
                        changed.to_string().contains("clip.isolation_required"),
                        "{changed}"
                    );
                    end_answer(2, wire, &edit)
                }
            }
            4 if grant => {
                let verified = receipt(wire, "variation-verify");
                assert_eq!(verified["matched"], 128, "{verified}");
                let chord = verified["items"][0]["dsl"].as_str().unwrap();
                assert!(
                    chord.contains("[C4 G4]") && chord.contains("v=68"),
                    "{chord}"
                );
                end_answer(2, wire, "variation-verify")
            }
            _ => panic!("unexpected variation round {round}"),
        },
    )
}

fn audition_args(start: f64) -> Value {
    json!({"start":start,"end":start+1.0,"channel":"stereo","clip_sample_rate":48000})
}

fn capture_pair(root: &Path, turns: [u32; 2]) -> [String; 2] {
    turns.map(|turn| fs::read_to_string(root.join(format!("capture-{turn}"))).unwrap())
}

fn compare_call(id: &str, wire: &[Value], references: &[String; 2]) -> Value {
    for reference in references {
        assert!(wire.iter().any(|row| row.to_string().contains(reference)));
    }
    tool_call(
        id,
        "audio_compare",
        json!({"reference":references[0],"candidate":references[1],"duration":0.5,"allow_mismatch":false}),
    )
}

fn check_comparison(fake: &Fake, result: &Value, references: &[String; 2], different: bool) {
    let validity = result
        .get("measurement_validity")
        .or_else(|| result.get("measurement_validity_preview"))
        .unwrap();
    for side in ["reference", "candidate"] {
        assert_eq!(validity[side]["sample_rate_hz"], 48_000);
        assert_eq!(validity[side]["source_channels"], 2);
    }
    // Long tool results may retain only validity in the wire. Measure the
    // exact two native captures, independently of the delivered previews.
    let [reference, candidate] = references.each_ref().map(|reference| {
        let path = fake
            .store
            .terminal_render(&fake.session, reference)
            .unwrap();
        oc_engine::analysis::read_wav(&path).unwrap()
    });
    assert_eq!(reference.sample_rate, candidate.sample_rate);
    assert_eq!(reference.frames(), candidate.frames());
    assert!(reference.frames() >= 24_000);
    assert_eq!(reference.channel_count(), 2);
    assert_eq!(candidate.channel_count(), 2);
    let mut peak = 0.0_f64;
    let mut difference = 0.0_f64;
    for (a, b) in reference.channels.iter().zip(&candidate.channels) {
        for (&a, &b) in a[..24_000].iter().zip(&b[..24_000]) {
            peak = peak.max(a.abs());
            difference = difference.max((a - b).abs());
        }
    }
    assert!(peak > 0.001, "comparison must include the original attack");
    if different {
        assert!(
            difference > 0.001,
            "edited audio unexpectedly matches the original"
        );
    } else {
        assert!(
            difference < 0.00001,
            "unchanged audio differs by {difference}"
        );
    }
}

fn expired_comparison(fake: &mut Fake, root: &Path) {
    const ID: &str = "continuity-31";
    const EXPIRED: &str = "Retained native audio expired";
    let pair = capture_pair(root, [7, 29]);
    let surviving = capture_pair(root, [5, 29]);
    let expired = fake.store.terminal_render(&fake.session, &pair[0]).unwrap();
    assert!(expired.starts_with(fake.store.root().canonicalize().unwrap()));
    for reference in surviving {
        assert_ne!(
            expired,
            fake.store
                .terminal_render(&fake.session, &reference)
                .unwrap()
        );
    }
    fs::remove_file(&expired).unwrap();
    assert_eq!(
        fake.store
            .terminal_render(&fake.session, &pair[0])
            .unwrap_err(),
        EXPIRED,
    );
    let state = fake.clips.as_ref().unwrap();
    let (revision, epoch, history) = {
        let inner = state.lock_inner();
        (inner.revision, inner.content_epoch, inner.undo.mark())
    };
    let before = fs::read(root.join("song.ocp")).unwrap();
    let source = current_source(fake);
    let outcome = checked_turn(
        fake,
        31,
        "After reopening, compare the spare capture with the accepted pass.",
        SessionPermission::Write,
        move |_, round, wire| {
            if round == 1 {
                return compare_call(ID, wire, &pair);
            }
            assert_eq!(round, 2);
            let refused = receipt(wire, ID);
            assert_eq!(refused["error"], EXPIRED);
            assert!(refused.get("measurement_validity").is_none());
            json!({"role":"assistant","content":"The spare capture expired. The comparison could not run."})
        },
    );
    assert!(!outcome.failed, "{outcome:?}");
    assert!(outcome.text.contains("expired"), "{outcome:?}");
    assert_eq!(receipt(&fake.saved(), ID)["error"], EXPIRED);
    assert!(outcome.journal_entries.is_empty());
    assert_eq!(current_source(fake), source);
    assert_eq!(fs::read(root.join("song.ocp")).unwrap(), before);
    assert!(!expired.exists());
    let inner = fake.clips.as_ref().unwrap().lock_inner();
    assert_eq!(
        (inner.revision, inner.content_epoch, inner.undo.mark()),
        (revision, epoch, history)
    );
    drop(inner);
    assert_eq!(fake.world().calls.as_slice(), ["audio_compare"]);
}

fn run_phase(root: &Path, phase: &str) {
    let _history = crate::edit_history::journal::test_root(root.join("history"));
    let mut fake = fixture(root, phase == "before");
    let bounds = match phase {
        "before" => 1..=30,
        "after" => 31..=60,
        _ => panic!("unknown continuity phase"),
    };
    if phase == "after" {
        let pid: u32 = fs::read_to_string(root.join("first-pid"))
            .unwrap()
            .parse()
            .unwrap();
        assert_ne!(pid, std::process::id());
        assert!(current_source(&fake).contains(HUMAN_RETURN));
        check_variation(&current_source(&fake));
        assert_eq!(
            fake.clips
                .as_ref()
                .unwrap()
                .lock_inner()
                .undo
                .applied_level(),
            2
        );
    }
    for turn in bounds {
        if matches!(turn, 11 | 15) {
            let grant = turn == 15;
            let before = current_source(&fake);
            let outcome = variation(
                &mut fake,
                turn,
                grant,
                if grant {
                    "You may isolate pass two. Change the chord member and scale its 128 events."
                } else {
                    "Change the second pass only. Keep it shared and do not isolate it."
                },
            );
            assert!(!outcome.failed, "{outcome:?}");
            assert_eq!(outcome.journal_entries.len(), usize::from(grant));
            if grant {
                let state = fake.clips.as_ref().unwrap();
                let mut inner = state.lock_inner();
                let edited = inner.dsl_source.clone();
                check_variation(&edited);
                inner.undo_step().unwrap();
                assert_eq!(inner.dsl_source, before);
                inner.redo_step().unwrap();
                assert_eq!(inner.dsl_source, edited);
            } else {
                assert_eq!(current_source(&fake), before);
            }
            continue;
        }
        if turn == 31 {
            expired_comparison(&mut fake, root);
            continue;
        }
        if turn == 45 {
            paired_writes(&mut fake, false);
            continue;
        }
        if turn == 46 {
            rewind(&fake, false);
        }
        if turn == 38 {
            fake.store.set_goal(&fake.session, None, false).unwrap();
        }
        if turn == 23 {
            let human = current_source(&fake).replacen("@track Return", HUMAN_RETURN, 1);
            fake.edit_during_send(human);
        }
        let text = match turn {
            5 => "Capture the original second pass.".to_owned(),
            6 => "Capture the unchanged opening as a control.".to_owned(),
            7 => "Keep a spare reference from slightly later in the opening.".to_owned(),
            8 => CORRECTION.to_owned(),
            9 => "Revise the goal to isolate the second pass.".to_owned(),
            34 => "Revise the goal to compare the retained audio.".to_owned(),
            12 => "Try A4 in the opening chord, subject to my approval.".to_owned(),
            29 => "Capture the edited second pass at the same time.".to_owned(),
            32 => "Compare the two surviving captures after reopening.".to_owned(),
            41 => "Inspect the project before taking my next instruction.".to_owned(),
            43 => "Mute the first guide. Stop if I cancel before the commit.".to_owned(),
            51 => "Check the original opening chord and velocities.".to_owned(),
            52 => "Find the isolated second pass and check its edited chord.".to_owned(),
            53 => "Check the note immediately after the edited selection.".to_owned(),
            54 => "Capture the final opening as a control.".to_owned(),
            55 => "Compare the final opening with the original opening.".to_owned(),
            56 => "Capture the final edited pass for comparison.".to_owned(),
            57 => "Compare the edited pass with its earlier accepted take.".to_owned(),
            58 => "Check the final clip count, tempo and playback status.".to_owned(),
            59 => "Check the return still uses the original clip, then save.".to_owned(),
            60 => "Reopen the saved project and verify the isolated pass again.".to_owned(),
            _ => format!("Inspect the current authored project at checkpoint {turn}."),
        };
        let before = current_source(&fake);
        let id = format!("continuity-{turn}");
        let retained = match turn {
            32 => Some(capture_pair(root, [5, 29])),
            55 => Some(capture_pair(root, [6, 54])),
            57 => Some(capture_pair(root, [29, 56])),
            _ => None,
        };
        if turn == 60 {
            drop(fake.clips.take());
            fake.clips = Some(install(&root.join("song.ocp"), false));
            assert_eq!(current_source(&fake), before);
            assert!(before.contains(HUMAN_RETURN));
            check_variation(&before);
        }
        if turn == 12 {
            fake.world().decisions.push_back(Some(Decision::default()));
        }
        if turn == 41 {
            fake.world().steer_on_tool = Some("project_dsl".into());
        }
        if turn == 43 {
            fake.world().cancel_on = Some("clip_operation".into());
        }
        let outcome = checked_turn(
            &mut fake,
            turn,
            &text,
            if turn == 12 {
                SessionPermission::RequireApproval
            } else {
                SessionPermission::Write
            },
            move |fake, round, wire| {
                if round == 1 {
                    if turn == 30 {
                        fake.store
                            .set_goal(&fake.session, Some(VERIFY), true)
                            .unwrap();
                    }
                    return match turn {
                        9 | 34 => tool_call(
                            &id,
                            PLAN_UPDATE,
                            json!({"goal": if turn == 9 { ARRANGE } else { COMPARE }}),
                        ),
                        5 | 6 | 7 | 29 | 54 | 56 => tool_call(
                            &id,
                            "audition_range",
                            audition_args(match turn {
                                5 | 29 | 56 => 8.0,
                                7 => 1.5,
                                _ => 0.0,
                            }),
                        ),
                        32 | 55 | 57 => compare_call(&id, wire, retained.as_ref().unwrap()),
                        43 => tool_call(&id, "clip_operation", placement_args(fake, 2, "mute")),
                        12 | 41 => tool_call(&id, "project_dsl", json!({})),
                        51 => tool_call(&id, "query", query_notes(ORIGINAL)),
                        52 | 53 | 60 => tool_call(
                            &id,
                            "query",
                            json!({"op":"placements","selector":"track(Keys).range(5:1,7:1)"}),
                        ),
                        59 => tool_call(
                            &id,
                            "query",
                            json!({"op":"placements","selector":"track(Return)"}),
                        ),
                        _ => tool_call(&id, "project_get", json!({"view":"summary"})),
                    };
                }
                let extra_round = matches!(turn, 12 | 52 | 53 | 60);
                if extra_round && round == 2 {
                    let current = receipt(wire, &id);
                    if turn == 12 {
                        let source = current["dsl"].as_str().unwrap();
                        assert!(source.contains("[C4 E4]"));
                        return tool_call(
                            &format!("{id}-check"),
                            "edit_subtree",
                            json!({"path":"project","new_dsl":source.replace("[C4 E4]", "[C4 A4]")}),
                        );
                    }
                    assert_eq!(current["matched"], 1, "{current}");
                    let item = &current["items"][0];
                    assert_ne!(item["clip"], "line");
                    let clip_id = item["clip_id"].as_u64().unwrap();
                    let window = if turn == 53 { "8q,9q" } else { "0q,8q" };
                    let selector = format!("clip({clip_id}).instrument(voice).range({window})");
                    return tool_call(&format!("{id}-check"), "query", query_notes(&selector));
                }
                let result_id = if extra_round {
                    format!("{id}-check")
                } else {
                    id.clone()
                };
                let result = receipt(wire, &result_id);
                match turn {
                    12 => assert_eq!(result["declined"], true),
                    32 | 55 | 57 => {
                        check_comparison(fake, &result, retained.as_ref().unwrap(), turn == 32)
                    }
                    41 => assert_eq!(
                        wire.iter()
                            .filter(|row| row["content"] == "soften the highs")
                            .count(),
                        1
                    ),
                    51 | 52 | 60 => {
                        assert_eq!(result["matched"], 128);
                        let chord = result["items"][0]["dsl"].as_str().unwrap();
                        if turn == 51 {
                            assert!(
                                chord.contains("[C4 E4]") && chord.contains("v=80"),
                                "{chord}"
                            );
                        } else {
                            assert!(
                                chord.contains("[C4 G4]") && chord.contains("v=68"),
                                "{chord}"
                            );
                        }
                    }
                    53 => {
                        assert_eq!(result["matched"], 1);
                        let note = result["items"][0]["dsl"].as_str().unwrap();
                        assert!(note.contains("G4") && note.contains("v=80"), "{note}");
                    }
                    58 => {
                        assert_eq!(result["clip_count"], 3);
                        assert_eq!(result["tempo"], 120.0);
                        assert!(result["playback_gap"].is_null());
                    }
                    59 => {
                        assert_eq!(result["matched"], 1);
                        assert_eq!(result["items"][0]["clip"], "line");
                        assert_eq!(result["items"][0]["name"], "b");
                    }
                    _ => {}
                }
                end_answer(round - usize::from(extra_round), wire, &result_id)
            },
        );
        if turn == 43 {
            assert!(outcome.stop.as_ref().unwrap().cancelled, "{outcome:?}");
            assert!(outcome.journal_entries.is_empty());
            assert_eq!(current_source(&fake), before);
            assert!(
                fake.clips
                    .as_ref()
                    .unwrap()
                    .lock_inner()
                    .transaction
                    .is_none()
            );
            fake.world().cancel_on = None;
        } else {
            assert!(!outcome.failed, "turn {turn}: {outcome:?}");
        }
        if turn == 12 {
            assert_eq!(current_source(&fake), before);
            assert!(outcome.journal_entries.is_empty());
        }
        if matches!(turn, 5 | 6 | 7 | 29 | 54 | 56) {
            let reference = native_reference(&fake, &format!("continuity-{turn}"));
            fs::write(root.join(format!("capture-{turn}")), reference).unwrap();
        }
        if matches!(turn, 20 | 40) {
            compact(&fake);
        }
        if turn == 59 {
            commands::save_file_inner(None, fake.clips.as_ref().unwrap()).unwrap();
        }
    }
    if phase == "before" {
        let state = fake.clips.as_ref().unwrap();
        commands::save_file_inner(None, state).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("song.ocp")).unwrap(),
            current_source(&fake)
        );
        fs::write(root.join("first-pid"), std::process::id().to_string()).unwrap();
        assert_eq!(fake.store.load(&fake.session).unwrap().meta.turns, 30);
    } else {
        let live = current_source(&fake);
        drop(fake.clips.take());
        fake.clips = Some(install(&root.join("song.ocp"), false));
        assert_eq!(current_source(&fake), live);
        assert!(live.contains(HUMAN_RETURN));
        check_variation(&live);

        let mut conflict = fixture(&root.join("conflict"), true);
        paired_writes(&mut conflict, true);
        rewind(&conflict, true);
    }
}

#[test]
#[ignore = "runs sixty model-loop turns in two processes and renders retained evidence"]
fn sixty_model_turns_reopen_and_rewind() {
    if let Some(phase) = std::env::var_os(PHASE) {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        run_phase(&root, phase.to_str().unwrap());
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let name = format!("{}::sixty_model_turns_reopen_and_rewind", module_path!());
    let (_, name) = name.split_once("::").unwrap();
    for phase in ["before", "after"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--ignored", "--nocapture"])
            .env(PHASE, phase)
            .env(ROOT, data.path())
            .env("OPENCOMPOSE_CONFIG_DIR", data.path().join("config"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed;"),
            "{phase}\n{stdout}\n{stderr}"
        );
    }
}

mod siblings;
