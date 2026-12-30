//! Compare saved decisions at a common cut using real clip edits and history.

use super::*;
use crate::ai::sessions::Fork;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Trial {
    Accept,
    Decline,
    Cancel,
    Discard,
}

#[test]
fn forked_trials_replay_only_their_own_real_dispatch_results() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let _history = crate::edit_history::journal::test_root(root.join("history"));
    let mut parent = fixture(root, true);
    let brief = "Inspect the lead before trying guide changes.";
    let outcome = checked_turn(
        &mut parent,
        1,
        brief,
        SessionPermission::Write,
        |_, round, wire| match round {
            1 => tool_call("lead", "query", query_notes(WINDOW)),
            _ => end_answer(round, wire, "lead"),
        },
    );
    assert!(!outcome.failed, "{outcome:?}");
    let checkpoint = parent.saved();
    let original = current_source(&parent);
    let fork = |session: &str, through, target: &Path| {
        parent
            .store
            .create(
                Some(root),
                Some(target),
                None,
                Some(Fork {
                    parent: session,
                    through: Some(through),
                }),
            )
            .unwrap()
            .id
    };
    for (idx, trial) in [Trial::Accept, Trial::Decline, Trial::Cancel, Trial::Discard]
        .into_iter()
        .enumerate()
    {
        let path = root.join(format!("guide-{idx}.ocp"));
        fs::write(&path, &original).unwrap();
        let mut child = Fake::new(Vec::new());
        child.store = Store::new(parent.store.root());
        child.session = fork(&parent.session, checkpoint.len(), &path);
        child.clips = Some(install(&path, false));
        assert_eq!(child.saved(), checkpoint);
        let permission = match trial {
            Trial::Decline => {
                child.world().decisions.push_back(Some(Decision::default()));
                SessionPermission::RequireApproval
            }
            Trial::Cancel => {
                child.world().cancel_on = Some("clip_operation".into());
                SessionPermission::Write
            }
            _ => SessionPermission::Write,
        };
        let id = format!("guide-change-{idx}");
        let call_id = id.clone();
        let ask = format!("Mute the first guide for trial {idx}.");
        let outcome = checked_turn(
            &mut child,
            idx as u32 + 2,
            &ask,
            permission,
            move |fake, round, wire| {
                if round == 1 {
                    assert_eq!(receipt(wire, "lead")["matched"], 128);
                    assert!(
                        !wire
                            .iter()
                            .any(|row| row.to_string().contains("guide-change-"))
                    );
                    tool_call(&call_id, "clip_operation", placement_args(fake, 2, "mute"))
                } else {
                    end_answer(round, wire, &call_id)
                }
            },
        );
        let committed = matches!(trial, Trial::Accept | Trial::Discard);
        assert_eq!(
            outcome.journal_entries.len(),
            usize::from(committed),
            "{outcome:?}"
        );
        let actual = child.saved();
        let answer = receipt(&actual, &id);
        match trial {
            Trial::Decline => assert_eq!(answer["declined"], true, "{answer}"),
            Trial::Cancel => {
                assert!(outcome.stop.as_ref().is_some_and(|s| s.cancelled));
                assert_eq!(answer["rolled_back"], true, "{answer}");
            }
            _ => assert!(!outcome.failed, "{outcome:?}"),
        }
        let state = child.clips.as_ref().unwrap();
        assert_eq!(
            state.lock_inner().authored.as_ref().unwrap().project.tracks[2].placements[0].muted,
            committed
        );
        let index = actual.iter().position(|m| m["content"] == ask).unwrap();
        let before = fork(&child.session, index + 1, &path);
        let earlier = child.store.view(&before).unwrap();
        assert_eq!(earlier, actual[..=index]);
        assert_eq!(check_pairing(&earlier), Ok(()));
        assert!(
            !earlier
                .iter()
                .any(|row| row.to_string().contains("guide-change-"))
        );
        let reopened = Store::new(parent.store.root());
        assert_eq!(reopened.view(&child.session).unwrap(), actual);
        if trial == Trial::Discard {
            let result = recall_in(
                &Default::default(),
                state,
                &child.store,
                &child.session,
                RecallRequest {
                    index,
                    undo_edits: true,
                    confirmed: false,
                    token: None,
                },
            )
            .unwrap();
            assert!(
                matches!(result, RecallOutcome::Recalled { unsaved: None, .. }),
                "{result:?}"
            );
            // The project rebinding notice precedes the trial's user message.
            // Rewind must keep that notice and remove the entire trial.
            assert_eq!(reopened.view(&child.session).unwrap(), actual[..index]);
        }
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(saved, current_source(&child));
        if trial == Trial::Accept {
            assert_ne!(saved, original);
            let reopened = install(&path, false);
            let inner = reopened.lock_inner();
            assert!(inner.authored.as_ref().unwrap().project.tracks[2].placements[0].muted);
        } else {
            assert_eq!(saved, original);
        }
        assert_eq!(parent.saved(), checkpoint);
        assert_eq!(fs::read_to_string(root.join("song.ocp")).unwrap(), original);
    }
}
