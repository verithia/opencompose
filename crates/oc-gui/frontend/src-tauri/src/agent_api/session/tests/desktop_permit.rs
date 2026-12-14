//! Real session admission, dispatch, rollback and publication. Only the
//! webview and IPC delivery are simulated.
use super::*;
use execution::Version;
use permit::Scope;
use std::{cell::RefCell, time::Duration};
use tokio::sync::oneshot::{Receiver, error::TryRecvError};

const DEADLINE: Duration = Duration::from_secs(3);

fn version(rig: &Rig) -> Version {
    Version::of(&rig.state().lock_inner())
}

#[test]
fn desktop_permit_matches_one_nonce_and_never_releases_a_successor() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let slot = &rig.host.desktop;
    let stamp = version(&rig);
    let scope = || Scope::new(slot, rig.state());
    let mut stale = String::new();

    assert!(!scope().ask(stamp, Duration::ZERO, |check| {
        stale = check.reply.into();
        assert!(slot.answer(check.reply, true).is_none());
        true
    }));
    assert!(!scope().ask(stamp, DEADLINE, |_| false));
    assert!(!scope().ask(stamp, DEADLINE, |check| {
        assert!(slot.answer(check.reply, false).is_none());
        assert!(slot.answer(check.reply, true).is_none());
        true
    }));
    let granted = scope();
    let mut answer = None;
    assert!(granted.ask(stamp, DEADLINE, |check| {
        let nonce = check.reply.strip_prefix("terminal-ready-").unwrap();
        assert!(crate::project_data::is_sha256(nonce));
        assert_ne!(stale, check.reply);
        let inner = rig.state().try_lock_inner().unwrap();
        assert_eq!(
            json!(check),
            json!({
                "reply": check.reply, "document_start": inner.document_start,
                "revision":inner.revision, "content_epoch":inner.content_epoch
            })
        );
        assert!(rig.host.control.try_lock().is_ok());
        for bad in ["", "invalid", &stale] {
            assert!(slot.answer(bad, false).is_none());
            assert!(slot.answer(bad, true).is_none());
        }
        assert!(!scope().ask(stamp, DEADLINE, |_| panic!("overlapping grant")));
        answer = slot.answer(check.reply, true);
        assert!(slot.answer(check.reply, false).is_none());
        assert!(slot.answer(check.reply, true).is_none());
        true
    }));
    let mut answer = answer.unwrap();
    assert!(!scope().ask(stamp, DEADLINE, |_| panic!("overlapping grant")));
    assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
    drop(granted);
    assert_eq!(answer.try_recv(), Ok(stamp));

    // The receiver can vanish during a reload. A dropped IPC caller never
    // owns the native scope, and a retry may start after cleanup.
    assert!(!scope().ask(stamp, DEADLINE, |check| {
        drop(slot.answer(check.reply, true).unwrap());
        true
    }));
    assert!(!scope().ask(stamp, DEADLINE, |check| {
        assert!(slot.answer(check.reply, false).is_none());
        true
    }));
}

#[test]
fn desktop_permit_releases_on_unwind_and_failed_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), false, None);
    rig.as_desktop();
    let slot = &rig.host.desktop;
    let stamp = version(&rig);
    let mut reply = None;
    assert!(
        !Scope::new(slot, rig.state()).ask(stamp, DEADLINE, |check| {
            reply = slot.answer(check.reply, true);
            false
        })
    );
    assert_eq!(reply.take().unwrap().try_recv(), Err(TryRecvError::Closed));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let permit = Scope::new(slot, rig.state());
        assert!(permit.ask(stamp, DEADLINE, |check| {
            reply = slot.answer(check.reply, true);
            true
        }));
        panic!("interrupted listener");
    }));
    assert!(result.is_err());
    assert_eq!(reply.unwrap().try_recv(), Ok(stamp));
}

#[test]
fn desktop_permit_cancellation_wakes_preflight_without_starting_a_batch() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let before = version(&rig);
    let slot = &rig.host.desktop;
    let scope = Scope::new(slot, rig.state());
    let request = json!({"action":"invoke","id":"pending","calls":[placement_move(&rig,"2:1")]});
    let result = rig.with_check(request.clone(), &|stamp| {
        scope.ask(stamp, DEADLINE, |check| {
            let cancel = rig.send(json!({"action":"cancel","id":"pending"}));
            assert_eq!(cancel["cancel_requested"], true);
            assert!(slot.answer(check.reply, true).is_none());
            true
        })
    });
    drop(scope);
    assert_eq!(result["code"], "cancelled");
    assert_eq!(rig.send(request), result);
    assert_eq!(version(&rig), before);
    assert!(rig.state().lock_inner().transaction.is_none());
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
}

fn invoke(rig: &Rig, id: &str, calls: Vec<Value>, cancel: bool) -> Value {
    let before = version(rig);
    let permit = Scope::new(&rig.host.desktop, rig.state());
    let answer = RefCell::new(None::<Receiver<Version>>);
    let pending = || {
        assert_eq!(
            answer.borrow_mut().as_mut().unwrap().try_recv(),
            Err(TryRecvError::Empty)
        )
    };
    let request = json!({"action":"invoke","id":id,"binding":rig.binding,"calls":calls});
    let result = rig
        .client(
            &|tool, args, owner| {
                pending();
                let result = rig.dispatch(tool, args, owner)?;
                if cancel {
                    let reply = rig.send(json!({"action":"cancel","id":id}));
                    assert_eq!(reply["cancel_requested"], true);
                }
                pending();
                Ok(result)
            },
            &|stamp| {
                assert_eq!(stamp, before);
                permit.ask(stamp, DEADLINE, |check| {
                    answer.replace(rig.host.desktop.answer(check.reply, true));
                    true
                })
            },
            &|_| {
                pending();
                false // A lost publication still requires the committed stamp.
            },
        )
        .handle(request.to_string().as_bytes());
    pending();
    drop(permit);
    let released = answer.into_inner().unwrap().try_recv().unwrap();
    assert_eq!(released, version(rig));
    assert!(rig.state().lock_inner().transaction.is_none());
    assert_eq!(
        rig.with_check(request, &|_| panic!("receipt replay requested admission")),
        result
    );
    result
}

#[test]
fn desktop_permit_survives_commit_inverse_noop_history_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let read = rig.with_check(
        json!({"action":"invoke","id":"read","calls":[{"tool":"project_dsl","args":{}}]}),
        &|_| panic!("read requested admission"),
    );
    assert_eq!(read["ok"], true);
    let seed = invoke(&rig, "seed", vec![placement_move(&rig, "2:1")], false);
    assert_eq!(seed["changed"], true);
    assert_eq!(seed["ui_synced"], false);
    let base = version(&rig);
    let away = placement_move(&rig, "4:1");
    let back = placement_move(&rig, "2:1");
    assert_eq!(
        invoke(&rig, "noop", vec![back.clone()], false)["changed"],
        false
    );
    assert_eq!(version(&rig), base);
    let inverse = invoke(&rig, "inverse", vec![away, back], false);
    assert_eq!(inverse["revision"], seed["revision"]);
    assert_ne!(version(&rig), base);
    let undo = json!({"tool":"undo","args":{"expected_revision":rig.revision()}});
    assert_eq!(invoke(&rig, "undo", vec![undo], false)["changed"], true);
    assert_eq!(rig.source(), CLIPS);
    let restored = version(&rig);
    let away = placement_move(&rig, "4:1");
    let mut invalid = away.clone();
    invalid["args"]["placement_id"] = json!(999);
    assert_eq!(
        invoke(&rig, "failed", vec![away.clone(), invalid], false)["ok"],
        false
    );
    assert_eq!(version(&rig), restored);
    assert_eq!(
        invoke(&rig, "cancel", vec![away], true)["code"],
        "cancelled"
    );
    assert_eq!(version(&rig), restored);
    assert_eq!(rig.source(), CLIPS);
    let redo = json!({"tool":"redo","args":{"expected_revision":rig.revision()}});
    assert_eq!(invoke(&rig, "redo", vec![redo], false)["changed"], true);
}

#[test]
fn desktop_permit_never_releases_a_foreign_provisional_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let before = version(&rig);
    let permit = Scope::new(&rig.host.desktop, rig.state());
    let answer = RefCell::new(None);
    let other = edit(CLIPS, &CLIPS.replace("C4 q", "B4 q"), rig.revision());
    let request = json!({"action":"invoke","id":"competing","calls":[placement_move(&rig,"2:1")]});
    let result = rig.with_check(request, &|stamp| {
        permit.ask(stamp, DEADLINE, |check| {
            answer.replace(rig.host.desktop.answer(check.reply, true));
            rig.state()
                .begin_transaction("External".into(), "http".into())
                .unwrap();
            let response = rig
                .dispatch(ToolId::ProjectEdit, &other["args"], "http")
                .unwrap();
            assert_ne!(response["ok"], false);
            true
        })
    });
    assert_eq!(result["code"], "busy");
    assert_ne!(rig.source(), CLIPS);
    assert_ne!(
        json!(before)["content_epoch"],
        rig.state().lock_inner().content_epoch
    );
    drop(permit);
    assert_eq!(answer.into_inner().unwrap().try_recv(), Ok(before));
    rig.state()
        .rollback_owned_transaction(Some("http"))
        .unwrap();
    assert_eq!(rig.source(), CLIPS);
}
