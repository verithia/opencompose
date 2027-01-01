//! A loopback connection exercises production policy, document commands,
//! receipt persistence and cancellation. Only webview ownership is simulated.
use super::*;
use crate::state;
use crate::{
    ai::sessions::{MessageKind, SessionPermission, message_kind},
    edit_history::Author,
    tool_registry::ToolId,
};
use std::{
    fs,
    io::Write,
    net::{TcpListener, TcpStream},
    sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    },
};
use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};

mod blind_listening;
mod desktop_permit;
mod form;
mod local_edits;
mod midi;
mod native_archive;
mod placement_transport;
mod recent;
mod recovery;
mod trials;

const CLIPS: &str = include_str!("../../../../src/ai/clip-example.ocp");
const SCORE: &str = "@ocp \"0.1.0\"\n@project \"Score\"\n  tempo: 120\n";
struct Rig {
    host: Host,
    app: tauri::AppHandle<MockRuntime>,
    binding: Binding,
    events: AtomicUsize,
}

impl Rig {
    fn new(dir: &std::path::Path, clips: bool, session: Option<String>) -> Self {
        Self::with_project(dir, clips, session, "Two voices Ω.ocp")
    }

    fn with_project(
        dir: &std::path::Path,
        clips: bool,
        session: Option<String>,
        file: &str,
    ) -> Self {
        let workspace = dir.canonicalize().unwrap();
        let project = workspace.join(file);
        if !project.exists() {
            fs::write(&project, if clips { CLIPS } else { SCORE }).unwrap();
        }
        let app = mock_builder()
            .manage(AppState::new())
            .manage(Requests::default())
            .build(mock_context(noop_assets()))
            .unwrap();
        let state = app.state::<AppState>();
        let launch = Launch {
            workspace,
            project,
            title: session.is_none().then(|| "Sketch".to_string()),
            session,
            clips,
            allow_edits: true,
            proof: make_token().unwrap(),
        };
        let host = Host::open(&state, Store::new(dir.join("sessions")), Some(launch)).unwrap();
        let binding = Binding::current(&host.id, &state.lock_inner()).unwrap();
        Self {
            host,
            app: app.handle().clone(),
            binding,
            events: AtomicUsize::new(0),
        }
    }

    fn as_desktop(&mut self) {
        self.host.proof = None;
        self.host.control.get_mut().unwrap().attached = None;
        self.send(json!({"action":"attach"}));
    }

    fn state(&self) -> &AppState {
        self.app.state::<AppState>().inner()
    }
    fn source(&self) -> String {
        self.state().lock_inner().dsl_source.to_string()
    }
    fn revision(&self) -> u64 {
        self.state().lock_inner().revision
    }

    fn send(&self, body: Value) -> Value {
        self.with_check(body, &|_| true)
    }

    fn with_check(&self, mut body: Value, ready: &dyn Fn(permit::Preflight) -> bool) -> Value {
        if body.get("binding").is_none()
            && !matches!(body["action"].as_str(), Some("discover" | "ready"))
        {
            body["binding"] = json!(self.binding);
        }
        self.client(
            &|id, args, owner| self.dispatch(id, args, owner),
            ready,
            &|event| {
                let event = json!(event);
                assert_eq!(event["snapshot"]["revision"], self.revision());
                assert_eq!(event["replaces_document"], false);
                self.events.fetch_add(1, Ordering::SeqCst);
                true
            },
        )
        .handle(body.to_string().as_bytes())
    }

    fn dispatch(
        &self,
        id: ToolId,
        args: &Value,
        owner: &str,
    ) -> std::result::Result<crate::ai::agent_loop::Dispatched, DispatchFailure> {
        let state = self.state();
        if let Some(reply) =
            crate::agent_tools::clips::dispatch_with_changes(state, id, args, owner, false)
        {
            return Ok(reply);
        }
        if let Some(reply) = super::super::dispatch_skill(id, args) {
            return reply
                .map(Into::into)
                .map_err(|error| DispatchFailure::tool("dispatch", None, error));
        }
        use crate::agent_tools::project_mutation::{Request, execute};
        let request =
            Request::decode(id, args).map_err(|_| DispatchFailure::Protocol(Error::InvalidArgs))?;
        execute(self.app.state(), request)
            .map(Into::into)
            .map_err(|error| DispatchFailure::tool("dispatch", None, error))
    }

    fn client<'a>(
        &'a self,
        dispatch: &'a dyn Fn(
            ToolId,
            &Value,
            &str,
        ) -> std::result::Result<
            crate::ai::agent_loop::Dispatched,
            DispatchFailure,
        >,
        ready: &'a dyn Fn(permit::Preflight) -> bool,
        notify: &'a dyn Fn(&DesktopProjectNotification) -> bool,
    ) -> Client<'a> {
        Client {
            host: &self.host,
            state: self.state(),
            requests: self.app.state::<Requests>().inner(),
            dispatch,
            ready: ReadyFn::Bool(ready),
            notify,
            release_ui: &|| {},
            emit_activity: &|_| {},
        }
    }

    fn client_full<'a>(
        &'a self,
        dispatch: &'a dyn Fn(
            ToolId,
            &Value,
            &str,
        ) -> std::result::Result<
            crate::ai::agent_loop::Dispatched,
            DispatchFailure,
        >,
        ready: &'a dyn Fn(permit::Preflight) -> permit::AskOutcome,
        notify: &'a dyn Fn(&DesktopProjectNotification) -> bool,
        release_ui: &'a dyn Fn(),
        emit_activity: &'a dyn Fn(Value),
    ) -> Client<'a> {
        Client {
            host: &self.host,
            state: self.state(),
            requests: self.app.state::<Requests>().inner(),
            dispatch,
            ready: ReadyFn::Outcome(ready),
            notify,
            release_ui,
            emit_activity,
        }
    }

    fn call(&self, id: &str, tool: &str, args: Value) -> Value {
        self.send(json!({"action":"invoke","id":id,"calls":[{"tool":tool,"args":args}]}))
    }
}

fn edit(source: &str, target: &str, revision: u64) -> Value {
    json!({"tool":"project.edit","args":{"path":"project","expected_revision":revision,"expected_dsl":source,"dsl":target}})
}

#[test]
fn publication_retries_at_the_exact_destination_without_another_undo() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let next = CLIPS.replace("C4 q", "F4 q");
    assert_eq!(
        rig.send(
            json!({"action":"invoke","id":"write","calls":[edit(CLIPS,&next,rig.revision())]})
        )["ok"],
        true
    );
    let original = &rig.binding.project;
    let moved = dir.path().join("holding.ocp");
    let revision = rig.revision();
    let undo = json!({"action":"invoke","id":"undo-to-retry","binding":rig.binding,
        "calls":[{"tool":"undo","args":{"expected_revision":revision}}]});
    let partial = rig
        .client(
            &|id, args, owner| {
                let reply = rig.dispatch(id, args, owner);
                fs::rename(original, &moved).unwrap();
                reply
            },
            &|_| true,
            &|_| true,
        )
        .handle(undo.to_string().as_bytes());
    assert_eq!(partial["outcome"]["applied"]["state"], "done");
    assert_eq!(partial["outcome"]["journaled"]["state"], "done");
    assert_eq!(partial["outcome"]["persisted"]["code"], "save_failed");
    assert_eq!(fs::read_to_string(&moved).unwrap(), next);
    fs::rename(&moved, original).unwrap();
    let settled = rig.send(undo);
    assert_eq!(settled["ok"], true, "{settled}");
    assert_eq!(settled["outcome"]["persisted"]["state"], "done");
    assert_eq!(fs::read_to_string(original).unwrap(), CLIPS);
    assert_eq!(rig.revision(), revision + 1);
}

#[test]
fn standalone_publishes_the_missing_header_in_the_receipt_and_file() {
    let dir = tempfile::tempdir().unwrap();
    let source = CLIPS.split_once('\n').unwrap().1;
    fs::write(dir.path().join("headerless.ocp"), source).unwrap();
    let rig = Rig::with_project(dir.path(), true, None, "headerless.ocp");
    assert_eq!(rig.source(), source);
    let revision = rig.revision();
    let next = source.replace("First pass", "Saved");
    let request =
        json!({"action":"invoke","id":"first-save","calls":[edit(source,&next,revision)]});
    receipt::FAIL_ACK.set(true);
    let first = rig.send(request.clone());
    assert_eq!(first["outcome"]["persisted"]["state"], "done", "{first}");
    assert_eq!(
        first["outcome"]["acknowledged"]["state"], "failed",
        "{first}"
    );
    let stamped = format!("@ocp \"{}\"\n{next}", oc_dsl::DSL_VERSION);
    assert_eq!(rig.source(), stamped);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), stamped);
    assert_eq!(
        first["content_epoch"],
        rig.state().lock_inner().content_epoch
    );
    assert_eq!(rig.revision(), revision + 1);

    let session = rig.binding.session.clone();
    drop(rig);
    let reopened = Rig::with_project(dir.path(), true, Some(session), "headerless.ocp");
    let settled = reopened.send(request);
    assert_eq!(settled["ok"], true, "{settled}");
    assert_eq!(settled["outcome"]["persisted"]["state"], "done");
    assert_eq!(reopened.source(), stamped);
    assert_eq!(reopened.state().lock_inner().undo.applied_level(), 1);
}

#[test]
fn near_transport_limit_source_supports_a_small_subtree_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let comment = format!("// {}\n", "\"".repeat(65_500));
    let mut source = comment.repeat(64);
    source.push_str(CLIPS);
    fs::write(dir.path().join("large.ocp"), &source).unwrap();
    let rig = Rig::with_project(dir.path(), true, None, "large.ocp");
    let inspection = rig.call("targets", "project_get", json!({}));
    let clip = inspection["result"]["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["kind"] == "clip")
        .unwrap();
    let subtree = rig.call(
        "declaration",
        "project_extract",
        json!({"path":clip["path"]}),
    );
    let text = subtree["result"]["dsl_text"]
        .as_str()
        .unwrap()
        .replace("C4 q", "F4 q");
    let args = json!({
        "path":clip["path"], "expected_revision":rig.revision(),
        "base":subtree["result"]["base"], "dsl":text,
    });
    assert!(args.to_string().len() < 1024);
    let mut legacy = args.clone();
    legacy.as_object_mut().unwrap().remove("base");
    legacy["expected_dsl"] = json!(source);
    assert_eq!(
        rig.call("legacy", "project_edit", legacy)["code"],
        "too_large"
    );
    let edited = rig.call("delta", "project_edit", args);
    assert_eq!(edited["ok"], true, "{edited}");
    assert!(rig.source().contains("F4 q"));
}

#[test]
fn oversized_clip_inspection_refuses_before_enumerating_targets() {
    use crate::agent_tools::clips::WALKS;
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    rig.state()
        .lock_inner()
        .authored
        .as_mut()
        .unwrap()
        .project
        .name = Some("\"".repeat(MAX_RESULT_BYTES / 2));
    WALKS.set(0);
    let result = rig.call("oversized", "project_get", json!({}));
    assert_eq!(result["code"], "too_large");
    assert_eq!(WALKS.get(), 0);
}

#[test]
fn expanded_clip_projection_releases_the_document_and_discards_a_stale_reply() {
    use crate::agent_tools::clips::BEFORE_WALK;
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let entered = std::sync::Arc::new(Barrier::new(2));
    let resume = std::sync::Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        let rig = &rig;
        let reading = entered.clone();
        let continue_read = resume.clone();
        let read = scope.spawn(move || {
            BEFORE_WALK.set(Some(Box::new(move || {
                reading.wait();
                continue_read.wait();
            })));
            rig.call("expanded", "project_get", json!({}))
        });
        entered.wait();
        let next = CLIPS.replace("C4 q", "F4 q");
        let reply = rig.dispatch(
            ToolId::ProjectEdit,
            &edit(CLIPS, &next, rig.revision())["args"],
            "test",
        );
        let revision = rig.revision();
        resume.wait();
        assert_eq!(reply.unwrap().value["ok"], true);
        assert_eq!(read.join().unwrap()["tool_code"], "clip.stale");
        assert_eq!(rig.revision(), revision);
    });
}

#[test]
fn standalone_placement_batch_skips_target_walks_and_desktop_snapshots() {
    use crate::agent_tools::clips::WALKS;
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let revision = rig.revision();
    let calls = (2..=17)
        .map(|bar| placement_move(&rig, &format!("{bar}:1")))
        .collect::<Vec<_>>();
    WALKS.set(0);
    let reply = rig.send(json!({"action":"invoke","id":"sixteen","calls":calls}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(WALKS.get(), 0);
    assert_eq!(reply["revision"], revision + 1);
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
    assert_eq!(rig.state().lock_inner().undo.undo_entries().len(), 1);
    assert!(rig.call("targets", "project_get", json!({}))["result"]["targets"].is_array());
    assert_eq!(WALKS.get(), 1);
}

#[test]
fn unfinished_acknowledgement_recovers_without_another_mutation_or_activity_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let next = CLIPS.replace("C4 q", "F4 q");
    let revision = rig.revision();
    let body = json!({"action":"invoke","id":"ack-gap","calls":[edit(CLIPS,&next,revision)]});
    receipt::FAIL_ACK.set(true);
    let interrupted = rig.send(body.clone());
    assert_eq!(interrupted["outcome"]["applied"]["state"], "done");
    assert_eq!(interrupted["outcome"]["acknowledged"]["state"], "failed");
    assert_eq!(interrupted["outcome"]["retry"], "resume");
    assert_eq!(rig.source(), next);
    assert_eq!(rig.revision(), revision + 1);

    let persisted = rig.send(json!({"action":"progress","id":"ack-gap"}));
    assert_eq!(persisted["outcome"]["acknowledged"]["state"], "pending");
    let settled = rig.send(body.clone());
    assert_eq!(settled["ok"], true, "{settled}");
    assert_eq!(settled["outcome"]["acknowledged"]["state"], "done");
    assert_eq!(rig.send(body), settled);
    assert_eq!(rig.revision(), revision + 1);
    assert_eq!(rig.events.load(Ordering::SeqCst), 1);
    assert_eq!(rig.host.store.view(&rig.binding.session).unwrap().len(), 1);
}

#[test]
fn history_and_archive_failures_are_separate_from_file_publication() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let next = CLIPS.replace("C4 q", "F4 q");
    let revision = rig.revision();
    let body = json!({"action":"invoke","id":"partial","calls":[edit(CLIPS,&next,revision)]});
    outcome::FAIL_HISTORY.set(true);
    outcome::FAIL_ARCHIVE_ACK.set(true);
    let partial = rig.send(body.clone());
    assert_eq!(partial["outcome"]["applied"]["state"], "done");
    assert_eq!(partial["outcome"]["journaled"]["code"], "history");
    assert_eq!(partial["outcome"]["persisted"]["state"], "done");
    assert_eq!(partial["outcome"]["archived"]["code"], "session_store");
    assert_eq!(partial["outcome"]["acknowledged"]["state"], "done");
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), next);
    assert_eq!(
        rig.send(json!({"action":"progress","id":"partial"})),
        partial
    );
    let settled = rig.send(body.clone());
    assert_eq!(settled["ok"], true, "{settled}");
    assert_eq!(settled["outcome"]["journaled"]["state"], "done");
    assert_eq!(settled["outcome"]["archived"]["state"], "done");
    assert_eq!(rig.send(body), settled);
    assert_eq!(rig.revision(), revision + 1);
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
    assert_eq!(rig.host.store.view(&rig.binding.session).unwrap().len(), 1);
}

#[test]
fn reopened_standalone_confirms_publication_and_journal_after_a_lost_ack() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    // A second commit captures its history cursor while the previous
    // journal entry already exists on disk.
    let first = CLIPS.replace("C4 q", "E4 q");
    let prior = rig
        .send(json!({"action":"invoke","id":"prior","calls":[edit(CLIPS,&first,rig.revision())]}));
    assert_eq!(prior["ok"], true, "{prior}");
    let next = first.replace("E4 q", "F4 q");
    let request = json!({"action":"invoke","id":"lost-standalone-ack","calls":[edit(&first,&next,rig.revision())]});
    receipt::FAIL_ACK.set(true);
    let reply = rig.send(request.clone());
    assert_eq!(reply["outcome"]["journaled"]["state"], "done");
    assert_eq!(reply["outcome"]["persisted"]["state"], "done");
    assert_eq!(reply["outcome"]["acknowledged"]["state"], "failed");
    let session = rig.binding.session.clone();
    drop(rig);

    let reopened = Rig::new(dir.path(), true, Some(session));
    let revision = reopened.revision();
    assert_eq!(reopened.source(), next);
    let recent = reopened.send(json!({"action":"recent"}));
    assert_eq!(recent["items"][0]["id"], "lost-standalone-ack");
    assert_eq!(recent["items"][0]["state"], "committed");
    let retry = reopened.send(request.clone());
    assert_eq!(retry["ok"], true, "{retry}");
    assert_eq!(retry["outcome"]["journaled"]["state"], "done");
    assert_eq!(retry["outcome"]["persisted"]["state"], "done");
    assert_eq!(retry["outcome"]["acknowledged"]["state"], "done");
    assert_eq!(reopened.send(request), retry);
    assert_eq!(reopened.revision(), revision);
    assert_eq!(reopened.events.load(Ordering::SeqCst), 0);
    assert_eq!(
        reopened
            .host
            .store
            .view(&reopened.binding.session)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn reopened_document_does_not_replay_or_publish_an_interrupted_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let next = CLIPS.replace("C4 q", "F4 q");
    let revision = rig.revision();
    let body = json!({"action":"invoke","id":"reopen","calls":[edit(CLIPS,&next,revision)]});
    receipt::FAIL_ACK.set(true);
    let partial = rig.send(body.clone());
    assert_eq!(partial["outcome"]["applied"]["state"], "done");
    let session = rig.binding.session.clone();
    drop(rig);

    let reopened = Rig::new(dir.path(), true, Some(session));
    let before = reopened.source();
    let revision = reopened.revision();
    let retry = reopened.send(body);
    assert_eq!(retry["outcome"]["applied"]["state"], "done");
    assert_eq!(retry["outcome"]["journaled"]["state"], "unconfirmed");
    assert_eq!(retry["outcome"]["retry"], "inspect");
    assert_eq!(reopened.source(), before);
    assert_eq!(reopened.revision(), revision);
    assert_eq!(
        fs::read_to_string(&reopened.binding.project).unwrap(),
        CLIPS
    );
    assert_eq!(
        reopened
            .host
            .store
            .view(&reopened.binding.session)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn progress_storage_does_not_block_status_and_cannot_outlive_an_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    assert_eq!(rig.call("inspect", "project_get", json!({}))["ok"], true);
    let entered = std::sync::Arc::new(Barrier::new(2));
    let resume = std::sync::Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        let rig = &rig;
        let reading = entered.clone();
        let continue_read = resume.clone();
        let progress = scope.spawn(move || {
            receipt::BEFORE_READ.set(Some(Box::new(move || {
                reading.wait();
                continue_read.wait();
            })));
            rig.send(json!({"action":"progress","id":"inspect"}))
        });
        entered.wait();
        assert_eq!(rig.send(json!({"action":"status"}))["ok"], true);
        assert_eq!(rig.send(json!({"action":"detach"}))["ok"], true);
        assert_eq!(rig.send(json!({"action":"attach"}))["ok"], true);
        resume.wait();
        assert_eq!(progress.join().unwrap()["code"], "not_attached");
    });
}

#[test]
fn clip_base_accepts_small_edit_and_refuses_mixed_stale_or_oversized_requests() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let inspected = rig.call("base-inspect", "project_get", json!({}));
    let base = &inspected["result"]["base"];
    assert_eq!(base["revision"], rig.revision());
    assert_eq!(base["source_sha256"].as_str().unwrap().len(), 64);

    let revision = rig.revision();
    let next = CLIPS.replace("C4 q", "F4 q");
    let args = json!({"path":"project","expected_revision":revision,"base":base,"dsl":next});
    let mut mixed = args.clone();
    mixed["expected_dsl"] = json!(CLIPS);
    assert_eq!(
        rig.call("mixed", "project_edit", mixed)["code"],
        "invalid_args"
    );
    let mut large = args.clone();
    large["dsl"] = json!(" ".repeat(1024 * 1024));
    assert_eq!(
        rig.call("large", "project_edit", large)["code"],
        "too_large"
    );
    assert_eq!(
        rig.send(json!({"action":"progress","id":"large"}))["code"],
        "not_found"
    );

    assert_eq!(
        rig.call("apply-base", "project_edit", args.clone())["ok"],
        true
    );
    assert_eq!(rig.source(), next);
    let mut stale = args;
    stale["expected_revision"] = json!(rig.revision());
    assert_eq!(
        rig.call("stale-base", "project_edit", stale)["tool_code"],
        "clip.source_changed"
    );
    assert_eq!(rig.revision(), revision + 1);
}

#[test]
fn a_small_agent_edit_does_not_republish_unrelated_project_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = format!(
        "@ocp \"{}\"\n@preset p | source: vst3, plugin: \"instrument\"\n",
        oc_dsl::DSL_VERSION
    );
    for i in 0..50 {
        source.push_str(&format!(
            "@clip c{i} | length: 257/256q\n  - i | preset: p\n    @0 C4 q\n"
        ));
    }
    source.push_str("@track t\n  clip: c0 [0 - 1]\n");
    fs::write(dir.path().join("Warnings.ocp"), &source).unwrap();
    let rig = Rig::with_project(dir.path(), true, None, "Warnings.ocp");
    let id = rig
        .state()
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clips[0]
        .id
        .0;
    let path = format!("clip:{id}");
    let read = rig.call("inspect", "project_extract", json!({"path":path}));
    let dsl = read["result"]["dsl_text"]
        .as_str()
        .unwrap()
        .replace("C4 q", "D4 q");
    let reply = rig.call(
        "edit", "project_edit",
        json!({"path":path,"dsl":dsl,"base":read["result"]["base"],"expected_revision":rig.revision()}),
    );
    assert_eq!(reply["changed"], true, "{reply}");
    let result = &reply["result"];
    assert!(reply.to_string().len() < 4096);
    assert_eq!(result["warning_count"], 50, "{result}");
    let offset = result["next_warning_offset"].as_u64().unwrap();
    assert_eq!(
        offset as usize,
        result["warnings"].as_array().unwrap().len()
    );
    let page = rig.call(
        "more",
        "project_validate",
        json!({"path":path,"dsl":dsl,"warning_offset":offset}),
    );
    assert_eq!(page["result"]["warning_count"], result["warning_count"]);
    assert!(page["result"]["next_warning_offset"].as_u64().unwrap() > offset);
    assert_ne!(
        page["result"]["warnings"][0]["span"],
        result["warnings"][0]["span"]
    );
    assert_eq!(rig.source(), source.replacen("C4 q", "D4 q", 1));
}

#[test]
fn external_description_is_part_of_terminal_request_identity_but_not_tool_args() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let args = json!({"view":"summary"});
    let first = json!({
        "action":"invoke", "id":"describe-summary",
        "calls":[{"tool":"project_get", "args":args, "description":"Read chorus overview"}]
    });
    let reply = rig.send(first.clone());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(rig.send(first.clone()), reply);

    let mut edited = first.clone();
    edited["calls"][0]["description"] = json!("Read the whole project overview");
    assert_eq!(rig.send(edited)["code"], "request_conflict");
    let mut invalid = first;
    invalid["id"] = json!("unsafe-description");
    invalid["calls"][0]["description"] = json!("Open /private/project.ocp");
    let refusal = rig.send(invalid);
    assert_eq!(refusal["code"], "invalid_description");
    assert!(!refusal.to_string().contains("/private/project.ocp"));

    let id = "legacy-summary";
    let omitted = rig.call(id, "project_get", args.clone());
    let explicit_null = rig.send(json!({
        "action":"invoke", "id":id,
        "calls":[{"tool":"project_get", "args":args, "description":null}]
    }));
    assert_eq!(omitted["ok"], true);
    assert_eq!(explicit_null, omitted);
}

#[test]
fn audition_marker_failure_leaves_the_session_archive_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let (session, _) = rig.host.store.find(&rig.binding.session).unwrap();
    let terminal = session.join("terminal");
    let backup = dir.path().join("saved-receipt");
    let before = rig.host.store.view(&rig.binding.session).unwrap().len();
    let request = json!({
        "action":"invoke", "binding":rig.binding, "id":"marker-failed",
        "calls":[{"tool":"audition_range", "args":{"start":0.0,"end":0.5}}]
    });
    let receipt = std::rc::Rc::new(std::cell::OnceCell::new());
    let replaced = receipt.clone();
    let saved = backup.clone();
    execution::BEFORE_AUDITION_MARKER.set(Some(Box::new(move || {
        let path = fs::read_dir(terminal)
            .unwrap()
            .map(|item| item.unwrap().path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(crate::project_data::is_sha256)
            })
            .unwrap();
        fs::rename(&path, saved).unwrap();
        fs::create_dir(&path).unwrap();
        replaced.set(path).unwrap();
    })));
    let failure = rig.send(request.clone());
    assert_eq!(failure["code"], "indeterminate", "{failure}");
    assert_eq!(
        rig.host.store.view(&rig.binding.session).unwrap().len(),
        before
    );

    let blocked = receipt.get().unwrap();
    fs::remove_dir(blocked).unwrap();
    fs::rename(&backup, blocked).unwrap();
    let retried = rig.send(request);
    assert_eq!(retried["ok"], true, "{retried}");
    assert_eq!(retried["outcome"]["archived"]["state"], "done");
}

#[test]
fn standalone_owns_history_and_persisted_audio_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let start = rig.send(json!({"action":"discover"}));
    assert_eq!(start["mode"], "standalone");
    assert!(start["workflow"][0].as_str().unwrap().contains("persist"));
    assert_eq!(start["session"], rig.binding.session);
    assert!(start.get("proof").is_none());
    assert_eq!(
        rig.send(json!({"action":"ready","proof":"wrong"}))["code"],
        "not_owner"
    );
    let tools = rig.send(json!({"action":"tools"}));
    assert_eq!(
        tools["tools"].as_array().unwrap().len(),
        crate::tool_registry::catalog().len()
    );
    let schema = rig.send(json!({"action":"schema","tool":"project.edit"}));
    assert_eq!(schema["tool"]["available"], true);
    assert!(
        schema["tool"]["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("expected_revision"))
    );
    assert!(rig.call("skills", "list_skills", json!({}))["ok"] == true);
    let project = rig.call("inspect", "project_get", json!({}));
    assert_eq!(project["result"]["workspace"], "clips");
    let rev = rig.revision();
    let next = CLIPS.replace("C4 q", "F4 q");
    let call = json!({"action":"invoke","id":"change","calls":[edit(CLIPS,&next,rev)]});
    let change = rig.send(call.clone());
    assert_eq!(change["ok"], true, "{change}");
    assert_eq!(rig.revision(), rev + 1);
    assert_eq!(rig.source(), next);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), next);
    assert_eq!(rig.send(call.clone()), change);
    assert_eq!(
        rig.call("change", "project_get", json!({}))["code"],
        "request_conflict"
    );
    assert_eq!(
        rig.call("stale", "undo", json!({"expected_revision":rev}))["code"],
        "stale"
    );
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev+1}))["ok"],
        true
    );
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), CLIPS);
    assert_eq!(
        rig.call("redo", "redo", json!({"expected_revision":rev+2}))["ok"],
        true
    );
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), next);
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
    receipt::FAIL_ACK.set(true);
    let audition = || {
        rig.send(json!({"action":"invoke","id":"listen","calls":[{
            "tool":"audition_range","description":"Listen to the pickup",
            "args":{"start":0.0,"end":0.5}
        }]}))
    };
    let first = audition();
    assert_eq!(first["outcome"]["archived"]["state"], "done");
    assert_eq!(first["outcome"]["acknowledged"]["state"], "failed");
    let audio = audition();
    assert_eq!(audio["ok"], true, "{audio}");
    assert_eq!(audio["result"]["clip"], first["result"]["clip"]);
    let path = audio["result"]["source_render"].as_str().unwrap();
    assert!(std::path::Path::new(path).is_file());
    assert!(audio["result"]["audio"].get("base64").is_none());
    let view = rig.host.store.view(&rig.binding.session).unwrap();
    assert!(view.iter().all(|row| matches!(
        message_kind(row),
        Some(MessageKind::HostNotice | MessageKind::Audition)
    )));
    assert_eq!(
        view.iter()
            .filter(|row| message_kind(row) == Some(MessageKind::Audition))
            .count(),
        1
    );
    let row = view.last().unwrap();
    assert_eq!(row["source_render"], path);
    assert_eq!(row["media"][0], audio["result"]["clip"]);
    let activities = view.iter().filter(|message| {
        message["message_meta"]["notice"]["operation"] == row["terminal_operation"]
    });
    let activities: Vec<_> = activities.collect();
    assert_eq!(activities.len(), 1, "{view:?}");
    let audition_call = &activities[0]["message_meta"]["notice"]["calls"][0];
    assert_eq!(audition_call["description"], "Listen to the pickup");
    assert_eq!(audition_call["status"], "done");
    let other_dir = tempfile::tempdir().unwrap();
    let other = Rig::new(other_dir.path(), true, None);
    assert!(
        other
            .host
            .store
            .terminal_artifact(&other.binding.session, &audio["result"])
            .is_err()
    );
    assert_eq!(
        other.call("cross", "audio_analyze", json!({"path":path}))["code"],
        "archive"
    );
    let old = rig.binding.clone();
    assert_eq!(
        rig.send(json!({"action":"shutdown","proof":"not-the-owner"}))["code"],
        "not_owner"
    );
    assert_eq!(
        rig.send(json!({"action":"shutdown","proof":rig.host.proof}))["shutdown"],
        true
    );
    drop(rig);
    let reopened = Rig::new(dir.path(), true, Some(old.session.clone()));
    assert_eq!(reopened.source(), next);
    assert_eq!(
        reopened.send(json!({"action":"status","binding":old}))["code"],
        "wrong_host"
    );
    let revision = reopened.revision();
    assert_eq!(reopened.send(call), change);
    assert_eq!(reopened.revision(), revision);
    let artifact = reopened.send(json!({"action":"artifact","id":"listen"}));
    assert_eq!(
        artifact["source_render"],
        json!(std::path::Path::new(path).canonicalize().unwrap())
    );
    for tool in ["audio_analyze", "analyze_notes", "audio_compare"] {
        let args = if tool == "audio_compare" {
            json!({"reference":path,"candidate":artifact["source_render"]})
        } else {
            json!({"path":artifact["source_render"]})
        };
        let reply = reopened.call(tool, tool, args);
        assert_eq!(reply["ok"], true, "{tool}: {reply}");
    }
    assert_eq!(artifact["audio"]["mime"], "audio/wav");
    assert!(
        artifact["audio"]["base64"]
            .as_str()
            .unwrap()
            .starts_with("UklG")
    );
    assert_eq!(
        reopened.call("rewind", "undo", json!({"expected_revision":revision}))["ok"],
        true
    );
    assert_eq!(reopened.source(), CLIPS);
}

#[test]
fn desktop_binding_preserves_unsaved_music_and_refuses_unapproved_or_stale_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let unsaved = CLIPS.replace("C4 q", "B4 q");
    let rev = rig.revision();
    rig.state()
        .lock_inner()
        .commit_clip(
            state::clip_document::Candidate::parse(unsaved.clone()).unwrap(),
            state::UndoEdit::new("User", state::UndoScope::Project),
            rev,
            None,
        )
        .unwrap();
    assert_eq!(
        rig.call("inspect", "project_dsl", json!({}))["result"]["dsl"],
        unsaved
    );
    let current = rig.revision();
    let changed = unsaved.replace("B4 q", "G4 q");
    let request =
        |id: &str| json!({"action":"invoke","id":id,"calls":[edit(&unsaved,&changed,current)]});
    assert_eq!(
        rig.with_check(request("draft"), &|_| false)["code"],
        "pending_draft"
    );
    for mode in [
        SessionPermission::RequireApproval,
        SessionPermission::Autoreview,
    ] {
        rig.host
            .store
            .set_permission(&rig.binding.session, mode)
            .unwrap();
        assert_eq!(
            rig.send(request(&format!("{mode:?}")))["code"],
            "approval_required"
        );
    }
    rig.host
        .store
        .set_permission(&rig.binding.session, SessionPermission::Write)
        .unwrap();
    assert_eq!(rig.source(), unsaved);
    let mut wrong = rig.binding.clone();
    wrong.session = rig.state().lock_inner().session_id.clone();
    assert_eq!(
        rig.send(json!({"action":"attach","binding":wrong}))["code"],
        "binding"
    );
    assert_eq!(rig.send(request("modify"))["ok"], true);
    assert_eq!(rig.source(), changed);
    assert_eq!(rig.events.load(Ordering::SeqCst), 1);
    let inner = rig.state().lock_inner();
    let history = inner.undo.history(&inner.project.properties);
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].author, Author::Person);
    assert_eq!(
        history[1].author,
        Author::Client {
            owner: state::terminal_owner(&rig.binding.session)
        }
    );
    drop(inner);
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":current+1}))["ok"],
        true
    );
    assert_eq!(rig.source(), unsaved);
    let denied = rig.call(
        "undo-person",
        "undo",
        json!({"expected_revision":current+2}),
    );
    assert_eq!(denied["tool_code"], "clip.history", "{denied}");
    assert_eq!(rig.source(), unsaved);
    assert_eq!(rig.revision(), current + 2);
    assert!(rig.state().lock_inner().undo.can_redo());
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), CLIPS);
    assert_eq!(
        rig.send(json!({"action":"shutdown","proof":"invalid"}))["code"],
        "not_owner"
    );
    assert_eq!(rig.send(json!({"action":"detach"}))["detached"], true);
    assert_eq!(rig.send(json!({"action":"status"}))["code"], "not_attached");
    assert_eq!(rig.source(), unsaved);
    assert!(!rig.host.stopping());
}

fn placement_move(rig: &Rig, start: &str) -> Value {
    let inner = rig.state().lock_inner();
    let track = &inner.authored.as_ref().unwrap().project.tracks[0];
    json!({"tool":"clip_operation","args":{
        "action":"move","track_id":track.id.0,"placement_id":track.placements[0].id.0,
        "start":start,"expected_revision":inner.revision,"expected_content_epoch":inner.content_epoch
    }})
}

#[test]
fn placement_batch_carries_real_epochs_across_a_noop_and_replays_once() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();
    let first = placement_move(&rig, "2:1");
    let mut last = placement_move(&rig, "4:1");
    last["args"]
        .as_object_mut()
        .unwrap()
        .remove("expected_content_epoch");
    let request = json!({"action":"invoke","id":"moves","calls":[first,first,last]});
    let reply = rig.send(request.clone());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["revision"], rev + 1);
    assert_eq!(rig.send(request), reply);
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
    {
        let inner = rig.state().lock_inner();
        assert_eq!(reply["content_epoch"], inner.content_epoch);
        assert_eq!(inner.undo.undo_entries().len(), 1);
        let row = &inner.authored.as_ref().unwrap().project.tracks[0];
        assert_eq!(row.placements[0].pass.start.bar, 4);
    }
    assert_eq!(
        fs::read_to_string(&rig.binding.project).unwrap(),
        rig.source()
    );
    assert_eq!(
        rig.call("back", "undo", json!({"expected_revision":rev+1}))["ok"],
        true
    );
    assert_eq!(rig.source(), CLIPS);

    let mut invalid = placement_move(&rig, "4:1");
    invalid["args"]["placement_id"] = json!(999);
    let failed = rig
        .send(json!({"action":"invoke","id":"bad","calls":[placement_move(&rig, "2:1"),invalid]}));
    assert_eq!(failed["index"], 1, "{failed}");
    assert_eq!(failed["tool_code"], "clip.operation");
    assert_eq!(rig.source(), CLIPS);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), CLIPS);
    assert_eq!(rig.revision(), rev + 2);
    assert!(rig.state().lock_inner().undo.can_redo());
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
}

#[test]
fn placement_batch_rejects_nonbase_epochs_and_stale_ids_after_source_edits() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let rev = rig.revision();
    let first = placement_move(&rig, "2:1");
    let mut stale = placement_move(&rig, "4:1");
    stale["args"]["expected_content_epoch"] = json!(rig.state().lock_inner().content_epoch + 1);
    let denied = rig.send(json!({"action":"invoke","id":"stale","calls":[first,stale]}));
    assert_eq!(denied["code"], "stale", "{denied}");

    let replacement = CLIPS.replace("@track Keys", "@track Other");
    let mixed = rig
        .send(json!({"action":"invoke","id":"mixed","calls":[edit(CLIPS,&replacement,rev),first]}));
    assert_eq!(mixed["index"], 1, "{mixed}");
    assert_eq!(mixed["tool_code"], "clip.stale");
    // The replacement can reuse both numeric IDs for a different track.
    // Guessing its provisional epoch cannot authorize that target.
    let guessed = rig.send(json!({"action":"invoke","id":"guessed",
        "calls":[edit(CLIPS,&replacement,rev),stale]}));
    assert_eq!(guessed["code"], "stale", "{guessed}");
    let mut omitted = first;
    omitted["args"]
        .as_object_mut()
        .unwrap()
        .remove("expected_content_epoch");
    let unguarded = rig.send(json!({"action":"invoke","id":"omitted",
        "calls":[edit(CLIPS,&replacement,rev),omitted]}));
    assert_eq!(unguarded["tool_code"], "clip.stale", "{unguarded}");
    assert_eq!(rig.revision(), rev);
    assert_eq!(rig.source(), CLIPS);
    assert!(rig.state().lock_inner().undo.undo_entries().is_empty());
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
}

#[test]
fn placement_batch_restores_the_epoch_on_failure_or_cancel_after_an_inverse() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    // Start from canonical source so the inverse restores the exact base text.
    let first =
        rig.send(json!({"action":"invoke","id":"seed","calls":[placement_move(&rig,"2:1")]}));
    assert_eq!(first["ok"], true, "{first}");
    let second =
        rig.send(json!({"action":"invoke","id":"seed-redo","calls":[placement_move(&rig,"3:1")]}));
    assert_eq!(second["ok"], true, "{second}");
    let future = rig.source();
    let seed = rig.call(
        "undo-seed-redo",
        "undo",
        json!({"expected_revision":rig.revision()}),
    );
    assert_eq!(seed["ok"], true, "{seed}");
    assert_eq!(seed["outcome"]["journaled"]["state"], "done");
    let base = rig.source();
    let retained_history = |inner: &AppStateInner| {
        let payload =
            |entry: &state::UndoEntry| (entry.id, entry.forward.as_ptr(), entry.inverse.as_ptr());
        (
            payload(&inner.undo.undo_entries()[0]),
            payload(&inner.undo.redo_entries()[0]),
        )
    };
    let (retained, cursor) = {
        let inner = rig.state().lock_inner();
        let cursor = state::HistoryCursor::captured(&inner.undo).unwrap();
        assert!(cursor.matches(&inner.undo));
        (retained_history(&inner), cursor)
    };
    let away = placement_move(&rig, "4:1");
    let back = placement_move(&rig, "2:1");
    let mut invalid = away.clone();
    invalid["args"]["placement_id"] = json!(999);
    let failed = rig.send(json!({"action":"invoke","id":"failed","calls":[away,back,invalid]}));
    assert_eq!(failed["index"], 2, "{failed}");
    assert_eq!(failed["tool_code"], "clip.operation");
    let assert_restored = || {
        let inner = rig.state().lock_inner();
        assert_eq!(inner.content_epoch, seed["content_epoch"].as_u64().unwrap());
        assert_eq!(inner.revision, seed["revision"].as_u64().unwrap());
        assert_eq!(inner.dsl_source, base);
        assert_eq!(inner.undo.undo_entries().len(), 1);
        assert_eq!(inner.undo.redo_entries().len(), 1);
        assert_eq!(retained_history(&inner), retained);
        assert!(cursor.matches(&inner.undo));
        assert!(inner.transaction.is_none());
        assert_eq!(rig.events.load(Ordering::SeqCst), 0);
        assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), base);
    };
    assert_restored();

    let job = json!({"action":"invoke","binding":rig.binding,"id":"inverse","calls":[away,back]});
    let cancelled = rig
        .client(
            &|id, args, owner| {
                let result = rig.dispatch(id, args, owner)?;
                if args["start"] == "2:1" {
                    assert_eq!(rig.source(), base);
                    let cancel = rig.send(json!({"action":"cancel","id":"inverse"}));
                    assert_eq!(cancel["cancel_requested"], true, "{cancel}");
                }
                Ok(result)
            },
            &|_| true,
            &|_| panic!("cancelled edits cannot publish"),
        )
        .handle(job.to_string().as_bytes());
    assert_eq!(cancelled["code"], "cancelled", "{cancelled}");
    assert_eq!(rig.send(job), cancelled);
    let view = rig.host.store.view(&rig.binding.session).unwrap();
    let calls = &view.last().unwrap()["message_meta"]["notice"]["calls"];
    assert_eq!(calls[0]["status"], "rolled_back");
    assert_eq!(calls[1]["status"], "cancelled");
    assert_restored();

    // A successful inverse still invalidates outstanding preparations.
    let accepted = rig.send(json!({"action":"invoke","id":"success","calls":[away,back]}));
    assert_eq!(accepted["ok"], true, "{accepted}");
    assert_eq!(accepted["changed"], false);
    assert_eq!(accepted["revision"], seed["revision"]);
    assert_ne!(accepted["content_epoch"], seed["content_epoch"]);
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
    let redo = rig.call(
        "redo-preserved",
        "redo",
        json!({"expected_revision":rig.revision()}),
    );
    assert_eq!(redo["ok"], true, "{redo}");
    assert_eq!(redo["outcome"]["journaled"]["state"], "done");
    assert_eq!(rig.source(), future);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), future);
}

#[test]
fn desktop_inverse_batch_refreshes_the_clip_edit_base_without_another_edit() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let edit_base = || {
        let inner = rig.state().lock_inner();
        json!({"document_start":inner.document_start,"revision":inner.revision,
            "content_epoch":inner.content_epoch,"save_epoch":inner.save_epoch})
    };
    let seed =
        rig.send(json!({"action":"invoke","id":"seed","calls":[placement_move(&rig,"2:1")]}));
    assert_eq!(seed["changed"], true, "{seed}");
    let before = edit_base();
    let source = rig.source();
    let away = placement_move(&rig, "4:1");
    let back = placement_move(&rig, "2:1");
    let request =
        json!({"action":"invoke","binding":rig.binding,"id":"inverse","calls":[away,back]});
    let events = std::cell::RefCell::new(Vec::new());
    let reply = rig
        .client(
            &|id, args, owner| rig.dispatch(id, args, owner),
            &|_| true,
            &|event| {
                events.borrow_mut().push(json!(event));
                true
            },
        )
        .handle(request.to_string().as_bytes());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["changed"], false);
    assert_eq!(reply["ui_synced"], true);
    assert_eq!(reply["revision"], before["revision"]);
    assert_ne!(reply["content_epoch"], before["content_epoch"]);
    assert_eq!(rig.source(), source);
    assert_eq!(rig.state().lock_inner().undo.undo_entries().len(), 1);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), CLIPS);
    let events = events.into_inner();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["replaces_document"], false);
    let snap = &events[0]["snapshot"];
    let patch = &snap["edit_patch"];
    assert_eq!(patch["base"]["content_epoch"], before["content_epoch"]);
    assert_eq!(patch["prefix"], source.encode_utf16().count() as u64);
    assert_eq!(patch["suffix"], 0);
    assert_eq!(snap["dsl_source"], "");
    assert!(snap["transaction_id"].is_null());
    let current = json!({"document_start":snap["document_start"], "revision":snap["revision"],
        "content_epoch":snap["content_epoch"], "save_epoch":snap["save_epoch"]});
    assert_eq!(current, edit_base());

    // Neither a replay nor a genuine no-op needs a second refresh.
    assert_eq!(rig.send(request), reply);
    let noop =
        rig.send(json!({"action":"invoke","id":"noop","calls":[placement_move(&rig, "2:1")]}));
    assert_eq!(noop["ok"], true, "{noop}");
    assert_eq!(noop["content_epoch"], reply["content_epoch"]);
    assert_eq!(rig.events.load(Ordering::SeqCst), 1); // seed only

    // A toolbar edit must still reject an old base and accept the refresh.
    let apply = |mut request: Value| {
        request["edit"] = json!({"kind":"tempo","tempo":137});
        tauri::async_runtime::block_on(crate::commands::clip_clock(
            serde_json::from_value(request).unwrap(),
            rig.app.state::<AppState>(),
        ))
    };
    assert!(matches!(
        apply(before),
        Err(crate::commands::ClipClockError::Stale)
    ));
    let reply = serde_json::to_value(apply(current).unwrap()).unwrap();
    assert_eq!(reply["revision"], rig.revision());
    assert!(reply["edit_patch"].is_object());
    assert_ne!(rig.source(), source);
}

#[test]
fn desktop_terminal_edit_and_undo_publish_exact_base_patches() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let initial = rig.source();
    let events = std::cell::RefCell::new(Vec::new());
    let run = |request: Value| {
        let source = rig.source();
        let revision = rig.revision();
        let reply = rig
            .client(
                &|id, args, owner| {
                    let dispatched = rig.dispatch(id, args, owner)?;
                    assert!(dispatched.clip_edit.is_some());
                    crate::project_extent::take_extent_calls();
                    Ok(dispatched)
                },
                &|_| true,
                &|event| {
                    assert_eq!(crate::project_extent::take_extent_calls(), 0);
                    events.borrow_mut().push(json!(event));
                    true
                },
            )
            .handle(request.to_string().as_bytes());
        assert_eq!(reply["ok"], true, "{reply}");
        let event = events.borrow_mut().pop().unwrap();
        let snapshot = &event["snapshot"];
        let patch = &snapshot["edit_patch"];
        assert_eq!(patch["base"]["revision"], revision);
        assert_eq!(snapshot["authored"]["project"]["clips"], json!([]));
        let prefix = patch["prefix"].as_u64().unwrap() as usize;
        let suffix = patch["suffix"].as_u64().unwrap() as usize;
        let mut source = source.encode_utf16().collect::<Vec<_>>();
        source.splice(
            prefix..source.len() - suffix,
            snapshot["dsl_source"].as_str().unwrap().encode_utf16(),
        );
        assert_eq!(String::from_utf16(&source).unwrap(), rig.source());
    };
    run(json!({
        "action":"invoke","binding":rig.binding,"id":"move",
        "calls":[placement_move(&rig,"2:1")]
    }));
    assert_ne!(rig.source(), initial);
    run(json!({
        "action":"invoke","binding":rig.binding,"id":"undo",
        "calls":[{"tool":"undo","args":{"expected_revision":rig.revision()}}]
    }));
    assert_eq!(rig.source(), initial);
    run(json!({
        "action":"invoke","binding":rig.binding,"id":"redo",
        "calls":[{"tool":"redo","args":{"expected_revision":rig.revision()}}]
    }));
    assert_ne!(rig.source(), initial);
}

#[test]
fn desktop_terminal_rolls_back_an_exact_edit_with_a_stale_publication() {
    for saved in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = Rig::new(dir.path(), true, None);
        rig.as_desktop();
        let source = rig.source();
        let revision = rig.revision();
        let request = json!({
            "action":"invoke","binding":rig.binding,"id":"stale",
            "calls":[placement_move(&rig,"2:1")]
        });
        let reply = rig
            .client(
                &|id, args, owner| {
                    let result = rig.dispatch(id, args, owner)?;
                    assert!(result.clip_edit.is_some());
                    let mut inner = rig.state().lock_inner();
                    if saved {
                        inner.save_epoch += 1;
                    } else {
                        inner.content_epoch += 1;
                    }
                    Ok(result)
                },
                &|_| true,
                &|_| panic!("a stale edit cannot publish"),
            )
            .handle(request.to_string().as_bytes());
        assert_eq!(reply["code"], "stale", "{reply}");
        assert_eq!(rig.source(), source);
        assert_eq!(rig.revision(), revision);
        assert!(rig.state().lock_inner().transaction.is_none());
    }
}

#[test]
fn batch_rolls_back_failed_edits_and_redo_and_notifies_once_on_success() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let source = rig.source();
    let rev = rig.revision();
    let first = placement_move(&rig, "2:1");
    let mut last = placement_move(&rig, "3:1");
    last["args"]["expected_revision"] = json!(rev);
    let reply = rig.send(json!({"action":"invoke","calls":[first, last],"id":"pair"}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(rig.revision(), rev + 1);
    assert_eq!(rig.state().lock_inner().undo.undo_entries().len(), 1);
    assert_eq!(rig.events.load(Ordering::SeqCst), 1);
    assert_eq!(
        rig.call("back", "undo", json!({"expected_revision":rev+1}))["ok"],
        true
    );
    let restored = rig.source();
    let revision = rig.revision();
    let move_call = placement_move(&rig, "4:1");
    let failed = rig.send(json!({"action":"invoke","id":"invalid","calls":[
        move_call, edit(&restored, "invalid", revision)]}));
    assert_eq!(failed["ok"], false);
    assert_eq!(rig.source(), restored);
    assert_eq!(rig.revision(), revision);
    assert!(rig.state().lock_inner().undo.can_redo());
    assert_eq!(rig.events.load(Ordering::SeqCst), 2);
    assert_eq!(
        rig.call("forward", "redo", json!({"expected_revision":revision}))["ok"],
        true
    );
    assert_ne!(rig.source(), source);
    assert!(rig.source().contains("3:1"), "{}", rig.source());
}

#[test]
fn cancelled_audio_compare_skips_retained_archive_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let client = rig.client(
        &|_, _, _| panic!("compare must use scoped dispatch"),
        &|_| true,
        &|_| true,
    );
    let args = json!({
        "reference": dir.path().join("unretained-reference.wav"),
        "candidate": dir.path().join("unretained-candidate.wav"),
    });
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let compare = || {
        client.dispatch_scoped(
            ToolId::AudioCompare,
            &args,
            &rig.binding,
            "terminal-test",
            &flag,
        )
    };
    assert!(matches!(
        compare(),
        Err(DispatchFailure::Protocol(Error::Cancelled))
    ));
    flag.store(false, Ordering::Release);
    assert!(matches!(
        compare(),
        Err(DispatchFailure::Protocol(Error::Archive))
    ));
}

#[test]
fn standalone_admission_rechecks_control_after_document_contention() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let client = rig.client(&|_, _, _| unreachable!(), &|_| true, &|_| false);
    let attached = rig.host.control.lock().unwrap().attached.clone();

    let mut held = Some(rig.state().lock_inner());
    let (control, document) = client
        .recheck_document_with(attached.as_ref(), || {
            assert!(rig.host.control.try_lock().is_ok());
            drop(held.take().expect("one wait"));
            true
        })
        .unwrap();
    assert_eq!(control.attached.as_deref(), Some(&rig.binding));
    assert!(client.check_selection(&rig.binding, &document).is_ok());
    drop(document);
    drop(control);

    let mut held = Some(rig.state().lock_inner());
    let result = client.recheck_document_with(attached.as_ref(), || {
        rig.host.control.try_lock().unwrap().running =
            Some(execution::Job::new(&rig.binding, "competing", 1));
        drop(held.take().expect("one wait"));
        true
    });
    assert!(matches!(result, Err(Error::Busy)));
}

#[test]
fn desktop_admission_refuses_document_contention_without_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let client = rig.client(&|_, _, _| unreachable!(), &|_| true, &|_| false);
    let attached = rig.host.control.lock().unwrap().attached.clone();
    let _held = rig.state().lock_inner();
    let result = client.recheck_document_with(attached.as_ref(), || {
        panic!("desktop admission must not wait");
    });
    assert!(matches!(result, Err(Error::Busy)));
}

#[test]
fn cancellation_excludes_conflicts_and_checks_binding_again_before_publication() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let requests = rig.app.state::<Requests>();
    let panel = requests
        .claim_for("panel", Some(&rig.binding.session))
        .unwrap()
        .unwrap();
    assert_eq!(
        rig.call("inspect", "project_get", json!({}))["code"],
        "busy"
    );
    requests.release_owned("panel", &panel.identity).unwrap();
    let rev = rig.revision();
    let next = CLIPS.replace("C4 q", "G4 q");
    let job = json!({"action":"invoke","id":"work","binding":rig.binding,"calls":[edit(CLIPS,&next,rev)]});
    let barrier = Barrier::new(2);
    std::thread::scope(|threads| {
        let worker = threads.spawn(|| {
            rig.client(
                &|id, args, owner| {
                    let result = rig.dispatch(id, args, owner);
                    barrier.wait();
                    barrier.wait();
                    result
                },
                &|_| true,
                &|_| false,
            )
            .handle(job.to_string().as_bytes())
        });
        barrier.wait();
        let progress = rig.send(json!({"action":"progress","id":"work"}));
        let cancel = rig.send(json!({"action":"cancel","id":"work"}));
        let busy = rig.send(job.clone());
        let panel = requests.claim_for("competing", None).unwrap();
        let hidden = rig.state().try_lock_inner().is_none();
        barrier.wait();
        assert_eq!(progress["state"], "running");
        assert_eq!(cancel["cancel_requested"], true);
        assert_eq!(busy["code"], "busy");
        assert!(panel.is_none() && hidden);
        assert_eq!(worker.join().unwrap()["code"], "cancelled");
    });
    assert_eq!(rig.send(job.clone())["code"], "cancelled");
    assert_eq!(rig.source(), CLIPS);
    assert_eq!(rig.revision(), rev);
    let mut second = job;
    second["id"] = json!("switch");
    let reply = rig
        .client(
            &|id, args, owner| {
                let result = rig.dispatch(id, args, owner);
                rig.state().lock_inner().session_lock = None;
                result
            },
            &|_| true,
            &|_| false,
        )
        .handle(second.to_string().as_bytes());
    assert_eq!(reply["code"], "binding");
    assert_eq!(rig.source(), CLIPS);
    assert!(!rig.state().lock_inner().undo.can_undo());
}

#[test]
fn terminal_preflight_reports_bounded_field_and_batch_index() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let revision = rig.revision();
    let source = rig.source();
    let secret = "/private/example with spaces/never-return-this";
    let request = json!({"action":"invoke","id":"bad-batch","calls":[
        edit(CLIPS, &CLIPS.replace("C4 q", "G4 q"), revision),
        {"tool":"project_edit","args":{"path":"project","expected_revision":revision,
            "expected_dsl":CLIPS,"dsl": {"secret":secret}}}
    ]});
    let reply = rig.send(request.clone());
    assert_eq!(reply["code"], "invalid_args");
    assert_eq!(reply["stage"], "validation");
    assert_eq!(reply["tool"], "project_edit");
    assert_eq!(reply["reason"], "type");
    assert_eq!(reply["field"], "dsl");
    assert_eq!(reply["index"], 1);
    assert!(!reply.to_string().contains("never-return-this"));
    assert_eq!(rig.send(request), reply);
    assert_eq!(rig.revision(), revision);
    assert_eq!(rig.source(), source);
    assert!(!rig.state().lock_inner().undo.can_undo());

    let single_batch = json!({"action":"invoke","id":"read-as-batch","batch":true,"calls":[
        {"tool":"project_get","args":{"view":"summary"}}
    ]});
    let reply = rig.send(single_batch.clone());
    assert_eq!(reply["reason"], "batch_edit_required");
    assert_eq!(reply["index"], 0);
    assert_eq!(rig.send(single_batch), reply);
    assert_eq!(
        rig.call("read-as-batch", "project_get", json!({"view":"summary"}))["code"],
        "request_conflict"
    );

    let key = rig.call("unknown-key", "project_get", json!({(secret): true}));
    assert_eq!(key["reason"], "unknown_field");
    assert!(!key.to_string().contains("never-return-this"));
    let missing = rig.call("no-selector", "audio_clip_transients", json!({}));
    assert_eq!(missing["reason"], "alternative");
    assert_eq!(missing["message"], "Use exactly one of clip_id, path");
    assert!(missing.get("index").is_none());
}

#[test]
fn terminal_onboarding_only_references_available_tools() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let (_, mut meta) = rig.host.store.find(&rig.binding.session).unwrap();
    meta.tool_surface = Some(crate::ai::host_notice::ToolSurface {
        names: vec!["project_get".into(), "audio_analyze".into()],
        permission: meta.permission,
    });
    let guide = rig
        .host
        .workflow(&rig.state().lock_inner(), &meta)
        .to_string();
    assert!(guide.contains("project_get") && guide.contains("audio_analyze"));
    for tool in crate::tool_registry::catalog() {
        if !matches!(tool.id, ToolId::ProjectGet | ToolId::AudioAnalyze) {
            assert!(
                !guide.contains(tool.name),
                "unavailable tool {} in {guide}",
                tool.name
            );
        }
    }
}

#[test]
fn no_alternate_spelling_can_escape_authority_or_schema_checks() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.host.edits = false;
    for tool in [
        "transport.play",
        "project.save",
        "project_edit",
        "plugins.load",
        "plugin_pull",
        "sessions.new",
        "transaction.commit",
        "render.offline",
        "sample.pull",
    ] {
        assert_eq!(rig.call(tool, tool, json!({}))["code"], "unavailable");
    }
    assert_eq!(
        rig.call("extra", "project.get", json!({"unexpected":true}))["code"],
        "invalid_args"
    );
    assert_eq!(
        rig.call("write", "audition.range", json!({"path":"elsewhere.wav"}))["code"],
        "unavailable"
    );
    rig.host.edits = true;
    assert_eq!(
        rig.call(
            "missing",
            "project.edit",
            json!({"path":"project","dsl":"@project \"x\""})
        )["code"],
        "revision_required"
    );
    assert_eq!(
        rig.call(&"x".repeat(97), "project_get", json!({}))["code"],
        "arguments"
    );
    let client = rig.client(&|_, _, _| unreachable!(), &|_| true, &|_| false);
    assert_eq!(client.handle(b"{")["code"], "arguments");
    assert_eq!(
        client.handle(&vec![0; 5 * 1024 * 1024])["code"],
        "too_large"
    );
    rig.state()
        .begin_transaction("Raw client".into(), "http".into())
        .unwrap();
    assert_eq!(
        rig.call("blocked", "project_get", json!({}))["code"],
        "busy"
    );
    assert_eq!(rig.state().batch_owner().as_deref(), Some("http"));
}

#[test]
fn lost_loopback_response_has_a_durable_result_and_does_not_replay() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();
    let next = CLIPS.replace("C4 q", "G4 q");
    let body = json!({"action":"invoke","id":"once","binding":rig.binding,"calls":[edit(CLIPS,&next,rev)]});
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let token = make_token().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    write!(client,"POST /session HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",body.to_string().len()).unwrap();
    drop(client);
    let (mut stream, _) = listener.accept().unwrap();
    let _ = super::super::handle_connection_with(&mut stream, |request| {
        assert!(super::super::authorized(&request.headers, &token));
        let value = rig.send(serde_json::from_slice(&request.body).unwrap());
        (200, value.to_string())
    });
    assert_eq!(rig.source(), next);
    let receipt = rig.send(json!({"action":"progress","id":"once"}));
    assert_eq!(rig.send(body), receipt);
    assert_eq!(rig.revision(), rev + 1);
    assert_eq!(rig.events.load(Ordering::SeqCst), 0);
    assert!(!receipt.to_string().contains(&token));
}

#[test]
fn replay_uses_current_permission_and_reservations_survive_an_interruption() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let next = CLIPS.replace("C4 q", "F4 q");
    let body =
        json!({"action":"invoke","id":"approved","calls":[edit(CLIPS,&next,rig.revision())]});
    assert_eq!(rig.send(body.clone())["ok"], true);
    rig.host
        .store
        .set_permission(&rig.binding.session, SessionPermission::RequireApproval)
        .unwrap();
    assert_eq!(rig.send(body)["code"], "approval_required");
    assert_eq!(
        rig.send(json!({"action":"progress","id":"approved"}))["code"],
        "approval_required"
    );
    let calls = json!([{"tool":"project_get","args":{}}]);
    let prepared: Vec<policy::Call> = serde_json::from_value(calls.clone()).unwrap();
    let reserve = |id| {
        receipt::Receipt::reserve(&rig.host.store, &rig.binding, id, &prepared, false, |_| {
            Ok(())
        })
        .unwrap()
    };
    drop(reserve("reserved"));
    assert_eq!(
        rig.send(json!({"action":"invoke","id":"reserved","calls":calls}))["ok"],
        true
    );

    reserve("started").start().unwrap();
    assert_eq!(
        rig.send(json!({"action":"invoke","id":"started","calls":calls}))["code"],
        "indeterminate"
    );
}

#[test]
fn project_sample_search_reuses_verified_media_without_an_index() {
    use oc_sample::{
        license::License,
        model::{Quality, SampleItem, SampleKind},
        provider::{FetchError, FetchResponse, SampleFetch},
        store::SampleStore,
    };

    struct FixtureFetch(Vec<u8>);
    impl SampleFetch for FixtureFetch {
        fn get(&self, _: &str, _: usize) -> std::result::Result<FetchResponse, FetchError> {
            Ok(FetchResponse {
                status: 200,
                body: self.0.clone(),
            })
        }
    }

    let workspace = tempfile::tempdir().unwrap();
    let rig = Rig::new(workspace.path(), true, None);
    let store = SampleStore::new(workspace.path().join(crate::samples::SAMPLES_SUBDIR));
    let sample = SampleItem {
        id: "commons:fixture".into(),
        provider: "wikimedia-commons".into(),
        name: "Fixture clap".into(),
        kind: SampleKind::DrumOneShot,
        duration_seconds: None,
        channels: None,
        sample_rate: None,
        license: License::cc0(),
        attribution: "Fixture credit".into(),
        source_url: String::new(),
        preview_url: None,
        download_url: "https://example.test/fixture.wav".into(),
        sha256: None,
        bytes: None,
        quality: Quality::Original,
        tags: vec![],
    };
    let bytes = oc_engine::wav::mono_wav_bytes(&[0.0; 800], 8000).unwrap();
    let saved = store.pull(&sample, &FixtureFetch(bytes), false).unwrap();
    fs::remove_file(store.index_path()).unwrap();
    let args = json!({"query":"clap", "providers":["project"], "limit":1});
    let found = rig.call("project-samples", "sample_search", args.clone());
    let item = &found["result"]["items"][0];
    assert_eq!(item["already_present"], true, "{found}");
    assert_eq!(item["media_path"], format!("media/samples/{}", saved.file));
    assert_eq!(item["attribution"], "Fixture credit");
    assert!(item.get("path").is_none());
    assert!(!found.to_string().contains(&saved.path));
    assert!(!store.index_path().exists());

    fs::remove_file(&saved.path).unwrap();
    let missing = rig.call("missing-sample", "sample_search", args);
    assert_eq!(missing["result"]["items"], json!([]), "{missing}");
    let mixed = rig.call(
        "mixed-project-search",
        "sample_search",
        json!({"query":"clap", "providers":["project","commons"]}),
    );
    assert_eq!(mixed["tool_code"], "project_sample_provider", "{mixed}");
}

#[test]
fn terminal_can_insert_a_factory_patch_from_its_catalog_id() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let listing = rig.call(
        "factory-library",
        "device_presets_list",
        json!({"device":"builtin.open_synth","source":"factory","limit":1,"query":"Glass Pad"}),
    );
    assert_eq!(
        listing["result"]["items"][0]["id"], "factory:glass-pad",
        "{listing}"
    );
    let selected = rig.call(
        "factory-voice",
        "device_presets_list",
        json!({"device":"builtin.open_synth","id":"factory:glass-pad"}),
    );
    let source = selected["result"]["items"][0]["preset_source"]
        .as_str()
        .unwrap();
    let inspected = rig.call("factory-project", "project_get", json!({}));
    let reply = rig.call(
        "factory-insert",
        "project_insert",
        json!({"dsl":source,"expected_revision":rig.revision(),"base":inspected["result"]["base"]}),
    );
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["changed"], true, "{reply}");
    let inner = rig.state().lock_inner();
    let params = &inner
        .authored
        .as_ref()
        .unwrap()
        .project
        .presets
        .iter()
        .find(|preset| preset.name == "Glass Pad")
        .unwrap()
        .params;
    assert!(params.iter().any(|(key, value)| {
        key.canonical_text() == "mod.1.amount"
            && matches!(value, oc_dsl::authored::Value::Number(n) if *n == 0.2)
    }));
    assert!(params.iter().any(|(key, value)| {
        key.canonical_text() == "mod.64.amount"
            && matches!(value, oc_dsl::authored::Value::Number(n) if *n == 0.0)
    }));
}

#[test]
fn registered_content_does_not_grant_path_or_scan_authority() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    for (tool, field, bad) in [
        ("content_libraries", "discovered_soundfonts", "catalogue"),
        ("soundfonts_list", "discovered", "path"),
    ] {
        let schema = rig.send(json!({"action":"schema", "tool":tool}));
        let advertised = &schema["tool"];
        assert_eq!(
            advertised["description"],
            advertised["inputSchema"]["description"]
        );
        assert!(advertised["inputSchema"]["properties"].get(bad).is_none());
        let result = rig.call(tool, tool, json!({}));
        assert_eq!(
            result["result"][field],
            json!(
                crate::soundfont_store::bundled_discovered()
                    .into_iter()
                    .collect::<Vec<_>>()
            ),
            "{result}"
        );
        assert_eq!(
            rig.call(&format!("{tool}-outside"), tool, json!({(bad):"elsewhere"}))["code"],
            "unavailable"
        );
    }
    let unknown = rig.call(
        "font-unregistered",
        "soundfonts_list",
        json!({"id":"../elsewhere.sf3","limit":1}),
    );
    assert_eq!(unknown["stage"], "catalog", "{unknown}");
    assert!(unknown["result"]["inspection"].is_null(), "{unknown}");
    if crate::soundfont_store::bundled_discovered().is_some() {
        let result = rig.call(
            "font-program",
            "soundfonts_list",
            json!({"id":crate::soundfont_store::BUNDLED_GM_ID,"bank":0,"limit":1}),
        );
        let inspection = &result["result"]["inspection"];
        assert_eq!(inspection["validated"], true, "{result}");
        assert_eq!(inspection["programs"].as_array().unwrap().len(), 1);
        assert_eq!(inspection["next_offset"], 1);
    }
    assert_eq!(
        rig.call(
            "external",
            "analyze_notes",
            json!({"path":"elsewhere.wav","project":"elsewhere.ocp"})
        )["code"],
        "unavailable"
    );
    let archive = rig.call("audio", "audio_analyze", json!({"path":"elsewhere.wav"}));
    assert_eq!(archive["code"], "archive");
    assert_eq!(archive["stage"], "dispatch");
    assert_eq!(archive["tool"], "audio_analyze");
    assert!(
        archive["message"]
            .as_str()
            .unwrap()
            .contains("retained audio reference")
    );
    assert!(!archive.to_string().contains("elsewhere.wav"));
    assert_eq!(
        rig.call(
            "compare",
            "audio_compare",
            json!({"reference":"left.wav","candidate":"right.wav","listen":true})
        )["code"],
        "unavailable"
    );
}

#[test]
fn closing_and_reopening_the_same_conversation_invalidates_the_desktop_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let id = rig.binding.session.clone();
    let guard = rig.host.store.acquire_lock(&id).unwrap();
    assert!(!rig.host.clear_stale_attachment(rig.state()));
    rig.state().lock_inner().session_lock = Some(OpenSessionLock { id, _guard: guard });
    assert!(rig.host.clear_stale_attachment(rig.state()));
    assert!(rig.host.control.lock().unwrap().attached.is_none());
    assert_eq!(rig.send(json!({"action":"status"}))["code"], "wrong_host");
    let discovery = rig.send(json!({"action":"discover"}));
    assert_ne!(discovery["host"], rig.binding.host);
    assert_eq!(discovery["attached"], false);
    rig.binding.host = discovery["host"].as_str().unwrap().to_owned();
    assert_eq!(rig.send(json!({"action":"status"}))["code"], "not_attached");
    assert_eq!(rig.send(json!({"action":"attach"}))["attached"], true);
}

#[test]
fn an_interrupted_launch_can_be_discovered_and_stopped_without_a_ready_request() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let rig = Rig::new(root, true, None);
    let endpoint = root.join("agent.json");
    let owner = root.join("session-owner.json");
    let token = make_token().unwrap();
    let publish = || super::super::publish_endpoint(root, 32123, &token, Some(&rig.host));
    fs::create_dir(&owner).unwrap();
    assert!(publish().is_err());
    assert!(!endpoint.exists());
    fs::remove_dir(&owner).unwrap();
    fs::create_dir(&endpoint).unwrap();
    assert!(publish().is_err());
    assert!(!owner.exists());
    fs::remove_dir(&endpoint).unwrap();

    publish().unwrap();
    let bytes = oc_audio::private_fs::read_private(&owner, 4096).unwrap();
    let owner: Value = serde_json::from_slice(&bytes).unwrap();
    let discovery = rig.send(json!({"action":"discover"}));
    let proof = owner["proof"].as_str().unwrap();
    assert_eq!(owner["pid"], std::process::id());
    assert_eq!(owner["host"], discovery["host"]);
    assert!(!discovery.to_string().contains(proof));
    assert!(!fs::read_to_string(endpoint).unwrap().contains(proof));
    assert_eq!(
        rig.send(json!({"action":"shutdown","proof":proof}))["shutdown"],
        true
    );
}

#[test]
fn read_does_not_publish_an_older_document_with_a_new_stamp_or_a_provisional_edit() {
    for branch in ["published", "provisional", "epoch"] {
        let dir = tempfile::tempdir().unwrap();
        let rig = Rig::new(dir.path(), true, None);
        let revision = rig.revision();
        let next = CLIPS.replace("C4 q", "B4 q");
        let request = json!({"action":"invoke","id":"read","binding":rig.binding,"calls":[{"tool":"project_dsl","args":{}}]});
        let reply = rig
            .client(
                &|id, args, owner| {
                    if branch == "epoch" {
                        let result = rig.dispatch(id, args, owner);
                        rig.state().lock_inner().content_epoch += 1;
                        return result;
                    }
                    if branch == "provisional" {
                        rig.state()
                            .begin_transaction("External".into(), "http".into())
                            .unwrap();
                    }
                    let before = rig.dispatch(id, args, owner);
                    let edit = edit(CLIPS, &next, revision);
                    let result = rig
                        .dispatch(ToolId::ProjectEdit, &edit["args"], "http")?
                        .value;
                    assert_ne!(result["ok"], false, "{result}");
                    assert_eq!(rig.source(), next);
                    if branch == "provisional" {
                        rig.dispatch(id, args, owner)
                    } else {
                        before
                    }
                },
                &|_| true,
                &|_| false,
            )
            .handle(request.to_string().as_bytes());
        assert_eq!(
            reply["code"],
            if branch == "provisional" {
                "busy"
            } else {
                "stale"
            },
            "{reply}"
        );
        assert!(reply.get("result").is_none());
        if branch == "provisional" {
            assert_eq!(rig.revision(), revision);
            rig.state()
                .close_owned_transaction(
                    Some("http"),
                    state::TransactionAction::Rollback,
                    state::TransactionBaseMode::Close,
                )
                .unwrap();
            assert_eq!(rig.source(), CLIPS);
        }
    }
}

#[test]
fn terminal_activity_closes_interrupted_calls_before_appending() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let store = &rig.host.store;
    let session = &rig.binding.session;
    let calls = ["started", "pending"].map(
        |id| json!({"id":id,"type":"function","function":{"name":"tracks_add","arguments":"{}"}}),
    );
    store
        .append_turn(
            session,
            &[
                json!({"role":"user","content":"Add a melody"}),
                json!({"role":"assistant","content":null,"tool_calls":calls}),
            ],
            None,
        )
        .unwrap();
    store.mark_started(session, "started").unwrap();
    let next = CLIPS.replace("C4 q", "G4 q");
    let call = edit(CLIPS, &next, rig.revision());
    assert_eq!(
        rig.send(json!({"action":"invoke","id":"change","calls":[call]}))["ok"],
        true
    );
    let (rows, _) = store.original(session).unwrap();
    assert_eq!(rows.len(), 5);
    for (i, (id, field)) in [("started", "outcome_unknown"), ("pending", "not_run")]
        .iter()
        .enumerate()
    {
        let row = &rows[i + 2];
        assert_eq!(row["tool_call_id"], *id);
        let content: Value = serde_json::from_str(row["content"].as_str().unwrap()).unwrap();
        assert_eq!(content[*field], true);
    }
    assert_eq!(message_kind(&rows[4]), Some(MessageKind::HostNotice));
    assert!(store.close_round(session).unwrap().is_empty());
}

#[test]
fn session_challenge_accepts_one_post_on_the_verified_connection() {
    use std::io::{BufRead, BufReader, Read};
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let token = make_token().unwrap();
    std::thread::scope(|threads| {
        let server = threads.spawn(|| {
            let (mut stream, _) = listener.accept().unwrap();
            let mut count = 0;
            super::super::handle_connection_with(&mut stream, |request| {
                count += 1;
                match count {
                    1 => {
                        assert_eq!(request.method, "GET");
                        assert!(!super::super::authorized(&request.headers, &token));
                        (200, "true".into())
                    }
                    _ => {
                        assert_eq!(request.method, "POST");
                        assert_eq!(request.path, "/session");
                        assert!(super::super::authorized(&request.headers, &token));
                        assert_eq!(request.body, b"{}");
                        (200, "{}".into())
                    }
                }
            })
            .unwrap();
            assert_eq!(count, 2);
        });
        let mut socket = TcpStream::connect(address).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        write!(
            socket,
            "GET /session-proof/{} HTTP/1.1\r\nConnection: keep-alive\r\n\r\n",
            make_token().unwrap()
        )
        .unwrap();
        let mut reader = BufReader::new(&socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).unwrap() > 0);
        }
        assert!(headers.contains("Connection: keep-alive"));
        let mut proof = [0u8; 4];
        reader.read_exact(&mut proof).unwrap();
        assert_eq!(&proof, b"true");
        write!(socket,"POST /session HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Length: 2\r\n\r\n{{}}").unwrap();
        let mut reply = String::new();
        socket.read_to_string(&mut reply).unwrap();
        assert!(reply.ends_with("{}") && reply.contains("Connection: close"));
        server.join().unwrap();
    });
}

#[test]
fn permission_updates_and_history_publication_exclude_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let next = CLIPS.replace("C4 q", "F4 q");
    let edit = edit(CLIPS, &next, rig.revision());
    assert_eq!(
        rig.send(json!({"action":"invoke","id":"first","calls":[edit]}))["ok"],
        true
    );
    let requests = rig.app.state::<Requests>();
    let session = &rig.binding.session;
    let change = |mode| commands::set_permission_for(&rig.host.store, &requests, session, mode);
    for tool in ["undo", "redo"] {
        let revision = rig.revision();
        let request = |id: &str| {
            json!({"action":"invoke","id":id,"binding":rig.binding,
            "calls":[{"tool":tool,"args":{"expected_revision":revision}}]})
        };
        // A permission writer was admitted first. The tool must wait until
        // the new setting is durable and then use it on its next attempt.
        {
            let _change = requests.begin_permission_change(session).unwrap();
            assert_eq!(rig.send(request(tool))["code"], "busy");
            rig.host
                .store
                .set_permission(session, SessionPermission::RequireApproval)
                .unwrap();
        }
        assert_eq!(
            rig.send(request(&format!("{tool}-denied")))["code"],
            "approval_required"
        );
        assert_eq!(rig.revision(), revision);
        change(SessionPermission::Write).unwrap();
        // Once the history tool passed preflight, a downgrade cannot slip
        // between its last check and the irreversible step.
        let result = rig
            .client(
                &|id, args, owner| {
                    assert!(change(SessionPermission::RequireApproval).is_err());
                    assert!(requests.begin_permission_change("unrelated").is_ok());
                    rig.dispatch(id, args, owner)
                },
                &|_| true,
                &|_| true,
            )
            .handle(request(tool).to_string().as_bytes());
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(rig.source(), if tool == "undo" { CLIPS } else { &next });
    }
    // A panel request can itself be named terminal. It retains its original
    // ability to change permissions while the panel is running.
    let panel = requests
        .claim_for("terminal", Some(session))
        .unwrap()
        .unwrap();
    assert!(change(SessionPermission::Autoreview).is_ok());
    requests.release_owned("terminal", &panel.identity).unwrap();
}

#[test]
fn project_access_failure_before_install_leaves_no_conversation_and_allows_retry() {
    use std::io::ErrorKind;
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let project = workspace.join("song.ocp");
    let sessions = workspace.join("sessions");
    let store = || Store::new(sessions.clone());
    let launch_with = |clips: bool| {
        Some(Launch {
            workspace: workspace.clone(),
            project: project.clone(),
            title: Some("Sketch".into()),
            session: None,
            clips,
            allow_edits: false,
            proof: make_token().unwrap(),
        })
    };
    let launch = || launch_with(true);
    let state = AppState::new();
    let revision = state.lock_inner().revision;
    let rejected_score = Host::open(&state, store(), launch_with(false))
        .err()
        .unwrap();
    assert_eq!(rejected_score.startup_exit(), 2);
    assert_eq!(rejected_score.reply()["code"], "arguments");
    let missing = Host::open(&state, store(), launch()).err().unwrap();
    assert_eq!(missing.startup_exit(), 6);
    assert_eq!(missing.reply()["code"], "project_not_found");
    assert!(!project.exists());
    let source = CLIPS;
    fs::write(&project, source).unwrap();
    for (kind, exit, code) in [
        (ErrorKind::PermissionDenied, 7, "project_access_denied"),
        (ErrorKind::TimedOut, 8, "project_access_timeout"),
        (ErrorKind::Other, 9, "project_unavailable"),
        (ErrorKind::NotFound, 6, "project_not_found"),
    ] {
        let failed = Host::open_with(&state, store(), launch(), |lease, limit| {
            assert_eq!(lease.path(), project.as_path());
            assert_eq!(
                limit,
                oc_dsl::source_map::SourceLimits::default()
                    .document
                    .max_encoded_bytes
            );
            Err(std::io::Error::new(kind, "private file name").into())
        })
        .err()
        .unwrap();
        assert_eq!(failed.startup_exit(), exit);
        assert_eq!(failed.reply(), json!({"ok": false, "code":code}));
        let inner = state.lock_inner();
        assert_eq!(inner.revision, revision);
        assert!(
            inner.file_path.is_none()
                && inner.project_lock.is_none()
                && inner.session_lock.is_none()
        );
        assert!(!sessions.exists());
        assert_eq!(fs::read_to_string(&project).unwrap(), source);
    }
    fs::write(&project, [0xff]).unwrap();
    let invalid = Host::open(&state, store(), launch()).err().unwrap();
    assert_eq!(invalid.startup_exit(), 5);
    assert!(!sessions.exists());
    fs::write(&project, source).unwrap();
    let host = Host::open(&state, store(), launch()).unwrap();
    let inner = state.lock_inner();
    assert_eq!(inner.file_path.as_ref(), Some(&project));
    assert!(inner.authored.is_some());
    assert!(Binding::current(&host.id, &inner).is_ok());
}

#[test]
fn owner_can_discover_and_stop_a_clean_standalone_after_the_project_moves() {
    for saved in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let rig = Rig::new(dir.path(), true, None);
        let original = &rig.binding.project;
        let moved = dir.path().join("moved.ocp");
        if saved {
            let next = CLIPS.replace("C4 q", "F4 q");
            let edit = edit(CLIPS, &next, rig.revision());
            assert_eq!(
                rig.send(json!({"action":"invoke","id":"change","calls":[edit]}))["ok"],
                true
            );
        }
        let before = fs::read(original).unwrap();
        fs::rename(original, &moved).unwrap();
        let discovery = rig.send(json!({"action":"discover"}));
        assert_eq!(discovery["project_available"], false, "{discovery}");
        assert_eq!(discovery["dirty"], false);
        assert_eq!(discovery["project"], json!(original));
        assert_eq!(discovery["host"], rig.binding.host);
        assert_eq!(
            rig.call("blocked", "project_get", json!({}))["code"],
            "binding"
        );
        assert_eq!(
            rig.send(json!({"action":"shutdown","proof":"wrong"}))["code"],
            "not_owner"
        );
        let mut other = rig.binding.clone();
        other.project = moved.clone();
        assert_eq!(
            rig.send(json!({"action":"shutdown","binding":other,"proof":rig.host.proof}))["code"],
            "binding"
        );
        assert!(!rig.host.stopping());
        assert_eq!(
            rig.send(json!({"action":"shutdown","proof":rig.host.proof}))["shutdown"],
            true
        );
        assert!(!original.exists());
        assert_eq!(fs::read(&moved).unwrap(), before);
    }
}

fn change_music(clips: bool, revision: u64) -> Value {
    if clips {
        edit(CLIPS, &CLIPS.replace("C4 q", "F4 q"), revision)
    } else {
        json!({"tool":"project_set_name","args":{"name":"New score","expected_revision":revision}})
    }
}

fn desktop_open_after_ready(clips: bool, changed: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), clips, None);
    rig.as_desktop();
    let state = rig.state();
    let source = rig.source();
    let saved = crate::commands::save_document(None, state, None).unwrap();
    assert!(saved.published);
    let path = dir.path().join("other.ocp");
    fs::write(&path, &source).unwrap();
    let install = || {
        let source = fs::read_to_string(&path).unwrap();
        if clips {
            let candidate = state::clip_document::Candidate::parse(source).unwrap();
            crate::commands::install_requested_clip(
                &mut state.lock_inner(),
                path.clone(),
                candidate,
                false,
                saved.revision,
            )
        } else {
            let (project, text) = crate::commands::parse_project_source(source).unwrap();
            crate::commands::install_requested_score(
                &mut state.lock_inner(),
                path.clone(),
                project,
                text,
                saved.revision,
            )
        }
    };
    if !changed {
        install().unwrap();
        assert_eq!(state.lock_inner().file_path.as_ref(), Some(&path));
        assert!(!state.lock_inner().dirty);
        return;
    }
    let ready = Barrier::new(2);
    let notify = Barrier::new(2);
    let call = change_music(clips, saved.revision);
    let request = json!({"action":"invoke","binding":rig.binding,"id":"desktop","calls":[call]});
    let result = std::thread::scope(|threads| {
        let worker = threads.spawn(|| {
            rig.client(
                &|id, args, owner| rig.dispatch(id, args, owner),
                &|_| {
                    ready.wait();
                    ready.wait();
                    true
                },
                &|_| {
                    notify.wait();
                    notify.wait();
                    true
                },
            )
            .handle(request.to_string().as_bytes())
        });
        ready.wait();
        let epoch = crate::commands::begin_project_load(state);
        ready.wait();
        notify.wait();
        let installed = install();
        notify.wait();
        let response = worker.join().unwrap();
        assert_eq!(response["ok"], true, "{response}");
        assert_eq!(*state.project_load_epoch.lock().unwrap(), epoch);
        installed
    });
    assert!(result.is_err());
    let inner = state.lock_inner();
    assert_eq!(inner.file_path.as_ref(), Some(&rig.binding.project));
    assert!(inner.dirty);
    assert_eq!(inner.revision, saved.revision + 1);
    assert_ne!(inner.dsl_source, source);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), source);
}

#[test]
fn desktop_open_defers_to_late_clip_edit() {
    desktop_open_after_ready(true, true);
}
#[test]
fn desktop_open_replaces_clean_clip() {
    desktop_open_after_ready(true, false);
}

fn changed_during_staging(clips: bool, replace: bool) {
    for existing in [false, true] {
        changed_with_backup(clips, replace, existing);
    }
}

fn changed_with_backup(clips: bool, replace: bool, existing: bool) {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), clips, None);
    let original = rig.binding.project.clone();
    let before = fs::read(&original).unwrap();
    let backup = crate::project_persist::backup_path(&original);
    if existing {
        fs::write(&backup, b"Earlier recovery point").unwrap();
    }
    let moved = dir.path().join("moved.ocp");
    let from = original.clone();
    let to = moved.clone();
    crate::project_resources::AFTER_STAGE.set(Some(Box::new(move || {
        fs::rename(&from, to).unwrap();
        if replace {
            fs::write(from, b"Other project").unwrap();
        }
    })));
    let call = change_music(clips, rig.revision());
    let result = rig.send(json!({"action":"invoke","id":"edit","calls":[call]}));
    assert_eq!(fs::read(&moved).unwrap(), before);
    if replace {
        assert_eq!(fs::read(&original).unwrap(), b"Other project");
    } else {
        assert!(!original.exists());
    }
    assert_eq!(result["code"], "save_failed", "{result}");
    assert_eq!(result["changed"], true);
    assert!(rig.state().lock_inner().dirty);
    if existing {
        assert_eq!(fs::read(&backup).unwrap(), b"Earlier recovery point");
    } else {
        assert!(!backup.exists());
    }
    let edited = rig.source();
    assert_ne!(edited.as_bytes(), before);
    if replace {
        fs::remove_file(&original).unwrap();
    }
    fs::rename(&moved, &original).unwrap();
    assert_eq!(
        rig.send(json!({"action":"shutdown","proof":rig.host.proof}))["shutdown"],
        true
    );
    assert_eq!(fs::read_to_string(original).unwrap(), edited);
    assert_eq!(fs::read(backup).unwrap(), before);
    assert!(!rig.state().lock_inner().dirty);
}

#[test]
fn standalone_clips_moved_after_staging() {
    changed_during_staging(true, false);
}
#[test]
fn standalone_clips_replaced_after_staging() {
    changed_during_staging(true, true);
}

#[test]
fn unsaved_history_cannot_recreate_or_overwrite_a_replaced_project() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let original = &rig.binding.project;
    let moved = dir.path().join("moved.ocp");
    let next = CLIPS.replace("C4 q", "F4 q");
    let edit = edit(CLIPS, &next, rig.revision());
    assert_eq!(
        rig.send(json!({"action":"invoke","id":"change","calls":[edit]}))["ok"],
        true
    );
    let request = json!({"action":"invoke","id":"history","binding":rig.binding,
        "calls":[{"tool":"undo","args":{"expected_revision":rig.revision()}}]});
    let result = rig
        .client(
            &|id, args, owner| {
                let result = rig.dispatch(id, args, owner);
                fs::rename(original, &moved).unwrap();
                result
            },
            &|_| true,
            &|_| true,
        )
        .handle(request.to_string().as_bytes());
    assert_eq!(result["code"], "save_failed", "{result}");
    assert_eq!(result["changed"], true);
    assert_eq!(rig.source(), CLIPS);
    assert_eq!(rig.send(json!({"action":"discover"}))["dirty"], true);
    let shutdown = || rig.send(json!({"action":"shutdown","proof":rig.host.proof}));
    assert_eq!(shutdown()["code"], "save_failed");
    assert!(!original.exists());
    fs::write(original, "Different document").unwrap();
    assert_eq!(shutdown()["code"], "save_failed");
    assert_eq!(fs::read_to_string(original).unwrap(), "Different document");
    assert!(!rig.host.stopping());
    fs::remove_file(original).unwrap();
    fs::rename(&moved, original).unwrap();
    assert_eq!(shutdown()["shutdown"], true);
    assert_eq!(fs::read_to_string(original).unwrap(), CLIPS);
}

#[test]
fn later_edits_and_clean_shutdown_leave_a_replacement_file_alone() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let original = &rig.binding.project;
    let next = CLIPS.replace("C4 q", "F4 q");
    let edit = edit(CLIPS, &next, rig.revision());
    assert_eq!(
        rig.send(json!({"action":"invoke","id":"change","calls":[edit]}))["ok"],
        true
    );
    assert!(!rig.state().lock_inner().dirty);
    let revision = rig.revision();
    let undo = |id| rig.call(id, "undo", json!({"expected_revision":revision}));
    fs::remove_file(original).unwrap();
    assert_eq!(undo("missing")["code"], "binding");
    assert!(!original.exists());
    fs::write(original, b"Another score").unwrap();
    assert_eq!(undo("replaced")["code"], "save_failed");
    assert_eq!(rig.source(), next);
    assert_eq!(rig.revision(), revision);
    assert_eq!(
        rig.send(json!({"action":"shutdown","proof":rig.host.proof}))["shutdown"],
        true
    );
    assert_eq!(fs::read(original).unwrap(), b"Another score");
}

#[cfg(unix)]
#[test]
fn owner_shutdown_after_redirecting_the_original_project_folder() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    let replacement = dir.path().join("replacement");
    fs::create_dir(&original).unwrap();
    fs::create_dir(&replacement).unwrap();
    let rig = Rig::with_project(dir.path(), true, None, "original/Song.ocp");
    let other = replacement.join("Song.ocp");
    fs::write(&other, b"Unrelated project").unwrap();
    let moved = dir.path().join("moved");
    fs::rename(&original, &moved).unwrap();
    std::os::unix::fs::symlink(&replacement, &original).unwrap();

    let discovery = rig.send(json!({"action":"discover"}));
    assert_eq!(discovery["project_available"], false, "{discovery}");
    assert_eq!(discovery["project"], json!(rig.binding.project));
    assert_eq!(discovery["workspace"], json!(rig.binding.workspace));
    assert_eq!(
        rig.call("blocked", "project_get", json!({}))["code"],
        "binding"
    );
    let shutdown = || rig.send(json!({"action":"shutdown","proof":rig.host.proof}));
    rig.state().lock_inner().dirty = true;
    assert_eq!(shutdown()["code"], "save_failed");
    assert!(!rig.host.stopping());
    rig.state().lock_inner().dirty = false;
    let reply = shutdown();
    assert_eq!(reply["shutdown"], true, "{reply}");
    assert_eq!(fs::read(&other).unwrap(), b"Unrelated project");
    assert_eq!(fs::read_to_string(moved.join("Song.ocp")).unwrap(), CLIPS);
}

fn selection(rig: &Rig) -> DesktopSelection {
    DesktopSelection {
        project: Some(rig.binding.project.clone()),
        workspace: Some(rig.binding.workspace.clone()),
        revision: rig.revision(),
        previous: Some(rig.binding.session.clone()),
        restoring: None,
        turn_active: false,
    }
}

#[test]
fn desktop_discovery_waits_for_panel_selection_without_disclosing_a_saved_session() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    fs::create_dir(workspace.join("set")).unwrap();
    let project = workspace.join("set/song.ocp");
    fs::write(&project, CLIPS).unwrap();
    let store = Store::new(workspace.join("sessions"));
    let saved = store
        .create(Some(&workspace), Some(&project), Some("Sketch"), None)
        .unwrap();

    // A fresh desktop has no launch binding, even if its workspace contains
    // exactly one conversation for the startup project.
    let state = AppState::new();
    let host = Host::open(&state, store, None).unwrap();
    let requests = Requests::default();
    let client = Client {
        host: &host,
        state: &state,
        requests: &requests,
        dispatch: &|_, _, _| panic!("discovery cannot run a tool"),
        ready: ReadyFn::Bool(&|_| panic!("discovery cannot call the webview")),
        notify: &|_| panic!("discovery cannot publish an edit"),
        release_ui: &|| {},
        emit_activity: &|_| {},
    };
    let discover = || client.handle(br#"{"action":"discover"}"#);
    let unbound = json!({"ok":false, "code":"binding"});
    assert_eq!(discover(), unbound);
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let candidate = state::clip_document::Candidate::parse(CLIPS.into()).unwrap();
        commands::install_clip_project(&mut inner, project.clone(), candidate, false).unwrap();
        inner.workspace = Some(WorkspaceChoice::Folder(workspace.join("elsewhere")));
    }
    assert_eq!(discover(), unbound);
    state.lock_inner().workspace = Some(WorkspaceChoice::Folder(workspace.clone()));
    for _ in 0..2 {
        assert_eq!(
            discover(),
            json!({"ok":false, "code":"binding", "hint":"select_conversation"})
        );
        assert!(state.lock_inner().session_lock.is_none());
    }
    assert_eq!(
        host.store
            .list(crate::ai::sessions::Scope::All)
            .unwrap()
            .len(),
        1
    );

    let stale = json!({
        "action": "status",
        "binding": {"host":"old", "workspace":workspace, "project":project, "session":saved.id},
    });
    assert_eq!(client.handle(stale.to_string().as_bytes()), unbound);

    commands::open_session_from(&state, &host.store, &saved.id, None).unwrap();
    let selected = discover();
    assert_eq!(selected["ok"], true);
    assert_eq!(selected["mode"], "desktop");
    assert_eq!(selected["attached"], false);
    assert_eq!(selected["session"], saved.id);
    assert_eq!(selected["workspace"], json!(workspace));
    assert_eq!(selected["project"], json!(project));
    assert!(selected.get("hint").is_none());
    commands::open_session_from(&state, &host.store, &saved.id, None).unwrap();
    assert_eq!(discover(), selected);

    // A different binding with a selected conversation needs no selection hint.
    state.lock_inner().workspace = Some(WorkspaceChoice::Folder(workspace.join("set")));
    assert_eq!(discover(), unbound);
}

#[test]
fn a_nested_panel_conversation_reopens_in_the_same_workspace_on_saved_and_standalone_hosts() {
    use super::super::saved_completion;
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("set")).unwrap();
    let file = "set/nested.ocp";
    let mut desktop = Rig::with_project(dir.path(), true, None, file);
    desktop.as_desktop();
    let created = desktop
        .host
        .start_panel(
            desktop.state(),
            &desktop.app.state::<Requests>(),
            selection(&desktop),
        )
        .unwrap()
        .unwrap();
    let request = saved_completion::Binding::parse(&json!({
        "project_path": desktop.binding.project,
        "session_id": created.id,
    }))
    .unwrap()
    .unwrap();
    request
        .validate(desktop.state(), &desktop.host.store)
        .unwrap();
    drop(desktop);

    let standalone = Rig::with_project(dir.path(), true, Some(created.id), file);
    request
        .validate(standalone.state(), &standalone.host.store)
        .unwrap();
    assert_eq!(
        standalone.binding.workspace,
        dir.path().canonicalize().unwrap()
    );
    assert_eq!(
        standalone.call("read", "project_dsl", json!({}))["result"]["dsl"],
        CLIPS
    );
}

#[test]
fn an_explicit_new_conversation_revokes_the_old_terminal_and_needs_no_provider() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let requests = rig.app.state::<Requests>();
    let previous = rig.binding.clone();
    let previous_selection = selection(&rig);
    let created = rig
        .host
        .start_panel(rig.state(), &requests, selection(&rig))
        .unwrap()
        .unwrap();
    assert_ne!(created.id, previous.session);
    assert_eq!(created.turns, 0);
    assert!(created.model.is_empty() && created.provider.is_empty());
    assert!(rig.host.store.view(&created.id).unwrap().is_empty());
    assert_eq!(
        created.project_path,
        Some(BoundProject::of(&previous.project))
    );
    assert!(requests.active().unwrap().is_none());
    assert!(rig.host.control.lock().unwrap().attached.is_none());
    assert_eq!(rig.send(json!({"action":"status"}))["code"], "wrong_host");
    assert_eq!(
        rig.call("old", "project_get", json!({}))["code"],
        "wrong_host"
    );
    let edit = edit(CLIPS, &CLIPS.replace("C4 q", "B4 q"), rig.revision());
    assert_eq!(
        rig.send(json!({"action":"invoke","id":"old-write","calls":[edit]}))["code"],
        "wrong_host"
    );
    assert_eq!(rig.source(), CLIPS);
    assert!(
        rig.host
            .start_panel(rig.state(), &requests, previous_selection)
            .is_err()
    );
    let discovered = rig.send(json!({"action":"discover"}));
    assert_eq!(discovered["session"], created.id);
    assert_eq!(discovered["attached"], false);
    let current = Binding::current(&rig.host.id, &rig.state().lock_inner()).unwrap();
    rig.binding = current;
    assert_eq!(rig.send(json!({"action":"attach"}))["attached"], true);
    assert_eq!(
        rig.call("read", "project_dsl", json!({}))["result"]["dsl"],
        CLIPS
    );
}

#[test]
fn a_saved_project_can_start_without_a_previous_conversation_but_an_untitled_one_stays_lazy() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let requests = rig.app.state::<Requests>();
    let mut untitled = selection(&rig);
    untitled.project = None;
    rig.state().lock_inner().file_path = None;
    assert!(
        rig.host
            .start_panel(rig.state(), &requests, untitled)
            .unwrap()
            .is_none()
    );
    assert!(rig.state().lock_inner().session_lock.is_none());
    assert!(rig.host.control.lock().unwrap().attached.is_none());
    rig.state().lock_inner().file_path = Some(rig.binding.project.clone());
    let mut fresh = selection(&rig);
    fresh.previous = None;
    let created = rig
        .host
        .start_panel(rig.state(), &requests, fresh)
        .unwrap()
        .unwrap();
    assert_eq!(
        rig.send(json!({"action":"discover"}))["session"],
        created.id
    );
    assert!(rig.host.store.view(&created.id).unwrap().is_empty());
}

#[test]
fn desktop_attachment_refresh_allows_a_terminal_writer_to_reach_publication() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let next = CLIPS.replace("C4 q", "G4 q");
    let job = json!({"action":"invoke","id":"refresh","binding":rig.binding,
        "calls":[edit(CLIPS, &next, rig.revision())]});
    let rig = &rig;
    std::thread::scope(|threads| {
        let (staged, wait) = std::sync::mpsc::channel();
        let (resume, paused) = std::sync::mpsc::channel::<()>();
        let writer = threads.spawn(move || {
            rig.client(
                &|id, args, owner| {
                    let result = rig.dispatch(id, args, owner);
                    staged.send(()).unwrap();
                    let _ = paused.recv_timeout(std::time::Duration::from_secs(15));
                    result
                },
                &|_| true,
                &|_| true,
            )
            .handle(job.to_string().as_bytes())
        });
        wait.recv_timeout(std::time::Duration::from_secs(15))
            .unwrap();
        assert!(rig.state().try_lock_inner().is_none());
        // A remount notification arrives after staging and before the final
        // checkpoint. Detect a lock inversion without hanging on a regression.
        let mut available = false;
        let cleared = rig.host.clear_if_changed(|| {
            available = rig.host.control.try_lock().is_ok();
            drop(resume);
            if !available {
                return Some(rig.binding.clone());
            }
            Binding::current(&rig.host.id, &rig.state().lock_inner()).ok()
        });
        assert!(available && !cleared);
        assert_eq!(writer.join().unwrap()["changed"], true);
    });
    assert_eq!(rig.source(), next);
    assert_eq!(rig.send(json!({"action":"status"}))["attached"], true);
}

#[test]
fn desktop_attachment_refresh_cannot_revoke_a_new_attach_with_the_same_binding() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let cleared = rig.host.clear_if_changed(|| {
        assert!(rig.host.control.try_lock().is_ok());
        assert_eq!(rig.send(json!({"action":"detach"}))["detached"], true);
        assert_eq!(rig.send(json!({"action":"attach"}))["attached"], true);
        // A late failure describes the old attachment.
        None
    });
    assert!(!cleared);
    assert_eq!(rig.send(json!({"action":"status"}))["attached"], true);
    assert!(rig.host.clear_if_changed(|| None));
    assert_eq!(rig.send(json!({"action":"status"}))["code"], "not_attached");
}

#[test]
fn panel_remount_keeps_the_selected_lock_and_a_real_switch_invalidates_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let open = |id: &str| commands::open_session_from(rig.state(), &rig.host.store, id, None);
    for _ in 0..2 {
        open(&rig.binding.session).unwrap();
        assert!(!rig.host.clear_stale_attachment(rig.state()));
        assert_eq!(rig.send(json!({"action":"status"}))["attached"], true);
    }
    let other = rig
        .host
        .store
        .create(
            Some(&rig.binding.workspace),
            Some(&rig.binding.project),
            None,
            None,
        )
        .unwrap();
    open(&other.id).unwrap();
    assert!(rig.host.clear_stale_attachment(rig.state()));
    assert_eq!(rig.send(json!({"action":"status"}))["code"], "wrong_host");
    open(&rig.binding.session).unwrap();
    assert_eq!(rig.send(json!({"action":"status"}))["code"], "wrong_host");
}

#[test]
fn refused_new_conversations_leave_the_selected_lock_and_active_turn_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let requests = rig.app.state::<Requests>();
    let start = |selection| rig.host.start_panel(rig.state(), &requests, selection);
    let turn = requests
        .claim_for("panel", Some(&rig.binding.session))
        .unwrap()
        .unwrap();
    assert!(start(selection(&rig)).is_err());
    assert!(requests.session_is("panel", &rig.binding.session).unwrap());
    requests.release_owned("panel", &turn.identity).unwrap();
    let mut active = selection(&rig);
    active.turn_active = true;
    assert!(start(active).is_err());
    let mut stale = selection(&rig);
    stale.revision += 1;
    assert!(start(stale).is_err());
    let mut wrong = selection(&rig);
    wrong.project = Some(dir.path().join("other.ocp"));
    assert!(start(wrong).is_err());
    let mut wrong = selection(&rig);
    wrong.workspace = Some(dir.path().join("elsewhere"));
    assert!(start(wrong).is_err());
    assert_eq!(rig.send(json!({"action":"status"}))["attached"], true);
    assert!(
        rig.host
            .store
            .view(&rig.binding.session)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_workspace_round_trip_requires_a_new_attachment_even_when_the_panel_restores_the_same_session()
{
    let dir = tempfile::tempdir().unwrap();
    let _registry = crate::workspaces::test_root(dir.path().join("state"));
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let original = rig.binding.workspace.to_str().unwrap();
    let other = dir.path().join("empty");
    fs::create_dir(&other).unwrap();

    // Choosing the open file's own directory or falling back to that directory
    // does not change the effective scope.
    commands::detached_for(rig.state());
    commands::open_for(rig.state(), original).unwrap();
    assert!(!rig.host.clear_stale_attachment(rig.state()));
    assert_eq!(rig.send(json!({"action":"status"}))["attached"], true);

    commands::open_for(rig.state(), other.to_str().unwrap()).unwrap();
    assert_eq!(
        rig.state().lock_inner().file_path.as_ref(),
        Some(&rig.binding.project)
    );
    commands::open_for(rig.state(), original).unwrap();
    commands::open_session_from(rig.state(), &rig.host.store, &rig.binding.session, None).unwrap();
    // Even if both notifications arrive late, the old binding cannot revive.
    assert_eq!(rig.send(json!({"action":"status"}))["code"], "wrong_host");
    let edit = edit(CLIPS, &CLIPS.replace("C4 q", "F4 q"), rig.revision());
    assert_eq!(
        rig.send(json!({"action":"invoke","id":"old-workspace","calls":[edit]}))["code"],
        "wrong_host"
    );
    assert_eq!(rig.source(), CLIPS);
    assert!(rig.host.clear_stale_attachment(rig.state()));
    let discovered = rig.send(json!({"action":"discover"}));
    assert_ne!(discovered["host"], rig.binding.host);
    assert_eq!(discovered["attached"], false);
}

#[test]
fn a_blank_panel_cannot_replace_an_unexpected_selected_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let requests = rig.app.state::<Requests>();
    let mut blank = selection(&rig);
    blank.previous = None;
    assert!(rig.host.start_panel(rig.state(), &requests, blank).is_err());
    assert_eq!(rig.send(json!({"action":"status"}))["attached"], true);

    let mut unrelated = selection(&rig);
    unrelated.previous = None;
    unrelated.restoring = Some("different".into());
    assert!(
        rig.host
            .start_panel(rig.state(), &requests, unrelated)
            .is_err()
    );
    let mut restoring = selection(&rig);
    restoring.restoring = restoring.previous.take();
    let created = rig
        .host
        .start_panel(rig.state(), &requests, restoring)
        .unwrap()
        .unwrap();
    assert_eq!(
        rig.send(json!({"action":"discover"}))["session"],
        created.id
    );
}

fn placement_comments_fixture(dir: &std::path::Path) -> String {
    let source = format!(
        "// opening\n{}",
        CLIPS
            .replace("@clip line", "@clip line // definition")
            .replace("C4 q", "C4 q // voice")
            .replace(", x2", ", x2 // arrangement")
    );
    fs::write(dir.join("Two voices Ω.ocp"), &source).unwrap();
    source
}

fn assert_placement_comments(text: &str, independent: bool) {
    let mut comments: Vec<_> = text
        .lines()
        .filter_map(|line| line.split_once("//").map(|(_, note)| note.trim()))
        .collect();
    comments.sort_unstable();
    let mut expected = vec!["arrangement", "definition", "opening", "voice"];
    if independent {
        // Only the definition owns the header and voice comments.
        expected.extend(["definition", "voice"]);
        expected.sort_unstable();
        assert!(text.contains("@clip solo // definition"), "{text}");
    }
    assert_eq!(comments, expected, "{text}");
}

fn placement_unique(rig: &Rig) -> Value {
    let mut request = placement_move(rig, "1:1");
    let args = request["args"].as_object_mut().unwrap();
    args.remove("track_id");
    args.remove("start");
    args.insert("action".into(), json!("make_unique"));
    args.insert("name".into(), json!("solo"));
    request
}

#[test]
fn placement_comments_survive_terminal_chain_replay_history_and_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let source = placement_comments_fixture(dir.path());
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();
    let first = placement_move(&rig, "2:1");
    let request = json!({"action":"invoke","id":"arrange","calls":[first,first,placement_unique(&rig),placement_move(&rig,"4:1")]});
    let reply = rig.send(request.clone());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["revision"], rev + 1);
    assert_eq!(rig.send(request), reply);
    let edited = rig.source();
    assert!(edited.starts_with(source.split("  clip:").next().unwrap()));
    assert!(edited.contains("  clip: solo [4:1"));
    assert!(edited.contains(", x2 // arrangement"));
    assert_placement_comments(&edited, true);
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev+1}))["ok"],
        true
    );
    assert_eq!(rig.source(), source);
    assert_eq!(
        rig.call("redo", "redo", json!({"expected_revision":rev+2}))["ok"],
        true
    );
    assert_eq!(rig.source(), edited);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), edited);
    let id = rig.binding.session.clone();
    assert_eq!(
        rig.send(json!({"action":"shutdown","proof":rig.host.proof}))["shutdown"],
        true
    );
    drop(rig);
    let reopened = Rig::new(dir.path(), true, Some(id));
    assert_eq!(reopened.source(), edited);
}

#[test]
fn placement_comments_on_desktop_and_direct_agent_edits_use_the_same_source() {
    use crate::tool_registry::arguments::ToolArguments;
    let dir = tempfile::tempdir().unwrap();
    let source = placement_comments_fixture(dir.path());
    let rig = Rig::new(dir.path(), true, None);
    let run = |call: Value| {
        let op = crate::commands::clip_operation::ClipOperation::decode(&call["args"]).unwrap();
        let previous = rig.source();
        let reply = tauri::async_runtime::block_on(crate::commands::clip_operation(
            op,
            rig.app.state::<AppState>(),
        ))
        .unwrap();
        let wire = serde_json::to_value(reply).unwrap();
        let patch = &wire["edit_patch"];
        let prefix = patch["prefix"].as_u64().unwrap() as usize;
        let suffix = patch["suffix"].as_u64().unwrap() as usize;
        let mut text = previous.encode_utf16().collect::<Vec<_>>();
        if let Some(edits) = patch["text_edits"].as_array() {
            // Sparse edits: (retained units, removed units, inserted text).
            let mut cursor = 0;
            for edit in edits {
                let retain = edit[0].as_u64().unwrap() as usize;
                let remove = edit[1].as_u64().unwrap() as usize;
                let insert = edit[2].as_str().unwrap().encode_utf16().collect::<Vec<_>>();
                cursor += retain;
                let inserted = insert.len();
                text.splice(cursor..cursor + remove, insert);
                cursor += inserted;
            }
        } else {
            text.splice(
                prefix..text.len() - suffix,
                wire["dsl_source"].as_str().unwrap().encode_utf16(),
            );
        }
        let text = String::from_utf16(&text).unwrap();
        assert_eq!(text, rig.source());
        text
    };
    let moved = run(placement_move(&rig, "2:1"));
    assert!(moved.starts_with(source.split("  clip:").next().unwrap()));
    assert!(moved.contains(", x2 // arrangement"));
    let isolated = run(placement_unique(&rig));
    assert!(isolated.starts_with(&moved.replace("clip: line", "clip: solo")));
    let args = placement_move(&rig, "3:1");
    let result = crate::agent_tools::clips::dispatch(
        rig.state(),
        ToolId::ClipOperation,
        &args["args"],
        "agent",
    )
    .unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert!(rig.source().contains("clip: solo [3:1"));
    assert_placement_comments(&rig.source(), true);
}

#[test]
fn clip_inspection_pages_follow_session_policy_and_expire_after_an_edit() {
    check_clip_inspection_pages(false);
    check_clip_inspection_pages(true);
}

fn check_clip_inspection_pages(attached: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    if attached {
        rig.as_desktop();
    }
    let schema = rig.send(json!({"action":"schema","tool":"project_get"}));
    assert!(
        schema["tool"]["inputSchema"]["properties"]["view"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("summary"))
    );
    let schema = rig.send(json!({"action":"schema","tool":"project_search"}));
    let kinds = schema["tool"]["inputSchema"]["definitions"]["ProjectSearchKind"]["enum"]
        .as_array()
        .unwrap();
    assert!(kinds.contains(&json!("placement")));
    assert!(!kinds.contains(&json!("phrase")));
    rig.host.edits = false;
    let read_only = rig.send(json!({"action":"discover"}));
    assert!(!read_only["workflow"].to_string().contains("project_edit"));
    let skill = rig.call("read-only", "read_skill", json!({"id":"dsl-subtree-paths"}));
    let tools = skill["result"]["tools"].as_array().unwrap();
    assert!(!tools.contains(&json!("clip_operation")));
    assert!(!tools.contains(&json!("edit_subtree")));
    assert!(tools.contains(&json!("project_get")));
    assert!(
        !skill["result"]["body"]
            .as_str()
            .unwrap()
            .contains("make_unique")
    );
    let summary = rig.call("overview", "project_get", json!({"view":"summary"}));
    let stamp = &summary["result"];
    assert_eq!(stamp["workspace"], "clips");
    let mut args = json!({"view":"events","expected_revision":stamp["revision"],"expected_content_epoch":stamp["content_epoch"],"limit":1});
    let first = rig.call("one", "project_get", args.clone());
    assert_eq!(first["result"]["next_offset"], 1, "{first}");
    assert!(first.to_string().len() < receipt::MAX_RESULT);
    assert_eq!(rig.call("one", "project_get", args.clone()), first);
    args["offset"] = first["result"]["next_offset"].clone();
    let last = rig.call("two", "project_get", args.clone());
    assert_eq!(last["result"]["items"][0]["index"], 1);
    assert!(last["result"]["next_offset"].is_null());
    rig.host.edits = true;
    let next = CLIPS.replace("C4 q", "G4 q");
    let changed = rig
        .send(json!({"action":"invoke","id":"change","calls":[edit(CLIPS,&next,rig.revision())]}));
    assert_eq!(changed["ok"], true, "{changed}");
    // Reusing a request ID replays the original snapshot, even after an edit.
    let replay = rig.call("overview", "project_get", json!({"view":"summary"}));
    assert_eq!(replay, summary);
    let stale = rig.call("old-page", "project_get", args);
    assert_eq!(stale["tool_code"], "clip.stale", "{stale}");
    let next = rig.call("refresh", "project_get", json!({"view":"summary"}));
    let updated = &next["result"];
    assert_ne!(updated["revision"], stamp["revision"]);
    let page = rig.call(
        "fresh-page",
        "project_get",
        json!({"view":"events","expected_revision":updated["revision"],
               "expected_content_epoch":updated["content_epoch"],"limit":1}),
    );
    let event = &page["result"]["items"][0]["event"];
    assert_eq!(event["kind"]["Notes"]["pitches"][0]["note"], "G", "{page}");
    let entry = rig.send(json!({"action": if attached { "attach" } else { "discover" }}));
    let guide = entry["workflow"].to_string();
    assert!(
        guide.contains("project_extract")
            && guide.contains("clip_operation")
            && guide.contains("To tune an OpenSynth patch"),
        "{entry}"
    );
    assert!(
        rig.send(json!({"action":"status"}))
            .get("workflow")
            .is_none()
    );
    let notes = rig.call("notes-guide", "read_skill", json!({"id":"writing-notes"}));
    let body = notes["result"]["body"].as_str().unwrap();
    assert!(body.contains("project_edit") && !body.contains("edit_subtree"));
    let skill = rig.call("editing", "read_skill", json!({"id":"dsl-subtree-paths"}));
    let instructions = skill["result"]["body"].as_str().unwrap();
    assert!(
        instructions.contains("mute") && instructions.contains("unmute"),
        "{instructions}"
    );
}

fn placement_toggle(rig: &Rig, action: &str) -> Value {
    let mut request = placement_move(rig, "1:1");
    let args = request["args"].as_object_mut().unwrap();
    args.remove("track_id");
    args.remove("start");
    args.insert("action".into(), json!(action));
    request
}

#[test]
fn placement_mute_persists_once_per_change_without_rewriting_the_shared_definition() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = placement_comments_fixture(dir.path());
    source.push_str("\n  clip: line [5:1 - 6:1] // leave audible\n");
    fs::write(dir.path().join("Two voices Ω.ocp"), &source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();
    let first = placement_toggle(&rig, "mute");
    let mut invalid = first.clone();
    invalid["args"]["placement_id"] = json!(99999);
    let bad = rig.send(json!({"action":"invoke","id":"bad-mute","calls":[first,invalid]}));
    assert_eq!(bad["ok"], false);
    assert_eq!(rig.source(), source);
    let request = json!({"action":"invoke","id":"mute","calls":[first,first]});
    let reply = rig.send(request.clone());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["revision"], rev + 1);
    assert_eq!(rig.send(request), reply);
    let edited = source.replacen(", x2", ", x2, mute", 1);
    assert_ne!(edited, source);
    assert_eq!(rig.source(), edited);
    let stale = rig.send(json!({"action":"invoke","id":"stale","calls":[first]}));
    assert_eq!(stale["ok"], false);
    let noop =
        rig.send(json!({"action":"invoke","id":"same","calls":[placement_toggle(&rig, "mute")]}));
    assert_eq!(noop["ok"], true, "{noop}");
    assert_eq!(rig.revision(), rev + 1);
    let live =
        rig.send(json!({"action":"invoke","id":"live","calls":[placement_toggle(&rig, "unmute")]}));
    assert_eq!(live["ok"], true, "{live}");
    assert_eq!(rig.source(), source);
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev+2}))["ok"],
        true
    );
    assert_eq!(rig.source(), edited);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), edited);
}

#[test]
fn structured_unmute_refuses_new_gaps_but_source_repair_reports_the_final_gap() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"@clip a | sample: "a.wav", tempo_follow: true

@track row
  clip: a [0 - 2], mute"#;
    fs::write(dir.path().join("Two voices Ω.ocp"), source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let revision = rig.revision();
    let single = placement_toggle(&rig, "unmute");
    for (id, calls) in [
        ("both", vec![single.clone(), placement_toggle(&rig, "mute")]),
        ("enable", vec![single]),
    ] {
        let request = json!({"action":"invoke","id":id,"calls":calls});
        let reply = rig.send(request.clone());
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(reply["tool_code"], "clip.playback");
        assert_eq!(rig.send(request), reply);
        assert_eq!(rig.source(), source);
        assert_eq!(rig.revision(), revision);
    }
    // An explicit source replacement may open a valid but unplayable file.
    let audible = source.replace(", mute", "");
    let request =
        json!({"action":"invoke","id":"source","calls":[edit(source, &audible, revision)]});
    let reply = rig.send(request.clone());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["playback_gap_code"], "not_yet_playable");
    assert_eq!(reply["playback_gap"]["code"], reply["playback_gap_code"]);
    assert!(reply["playback_gap"]["form"].is_string());
    assert!(reply["playback_gap"]["message"].is_string());
    assert_eq!(rig.send(request), reply);
    let restored = rig
        .send(json!({"action":"invoke","id":"restore","calls":[placement_toggle(&rig, "mute")]}));
    assert_eq!(restored["ok"], true, "{restored}");
    assert!(restored.get("playback_gap_code").is_none());
    assert!(restored.get("playback_gap").is_none());
}

#[test]
fn concurrent_shutdown_exits_only_the_succeeding_shutdown_request() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let proof = rig.host.proof.clone().unwrap();
    let shutdown_body = json!({
        "action": "shutdown",
        "proof": proof,
        "binding": rig.binding,
    })
    .to_string();
    let status_body = json!({"action": "status", "binding": rig.binding}).to_string();
    let invoke_body = json!({
        "action": "invoke",
        "id": "during-shutdown",
        "binding": rig.binding,
        "calls": [{"tool": "project_get", "args": {"view": "summary"}}]
    })
    .to_string();

    let entered = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    std::thread::scope(|threads| {
        let entered_bg = Arc::clone(&entered);
        let resume_bg = Arc::clone(&resume);
        let first_shutdown = threads.spawn(|| {
            BEFORE_FLUSH.set(Some(Box::new(move || {
                entered_bg.wait();
                resume_bg.wait();
                Err(Error::SaveFailed)
            })));
            rig.client(
                &|id, args, owner| rig.dispatch(id, args, owner),
                &|_| true,
                &|_| true,
            )
            .handle_outcome(shutdown_body.as_bytes())
        });
        entered.wait();
        let status_outcome = rig
            .client(
                &|id, args, owner| rig.dispatch(id, args, owner),
                &|_| true,
                &|_| true,
            )
            .handle_outcome(status_body.as_bytes());
        let invoke_outcome = rig
            .client(
                &|id, args, owner| rig.dispatch(id, args, owner),
                &|_| true,
                &|_| true,
            )
            .handle_outcome(invoke_body.as_bytes());
        assert_eq!(status_outcome.reply["code"], "busy");
        assert!(!status_outcome.should_exit);
        assert_eq!(invoke_outcome.reply["code"], "busy");
        assert!(!invoke_outcome.should_exit);
        resume.wait();
        let failed = first_shutdown.join().unwrap();
        assert_eq!(failed.reply["code"], "save_failed");
        assert!(!failed.should_exit);
        assert!(!rig.host.stopping());
    });

    // Retry shutdown cleanly: only this succeeding request sets should_exit.
    let second = rig
        .client(
            &|id, args, owner| rig.dispatch(id, args, owner),
            &|_| true,
            &|_| true,
        )
        .handle_outcome(shutdown_body.as_bytes());
    assert_eq!(second.reply["shutdown"], true);
    assert!(second.should_exit);
}

#[test]
fn session_owner_cleanup_removes_only_matching_owned_host() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let owner_path = root.join("session-owner.json");

    // Non-matching PID is never removed.
    fs::write(
        &owner_path,
        json!({"host": "host-a", "pid": std::process::id() + 99999, "proof": "a".repeat(64)})
            .to_string(),
    )
    .unwrap();
    assert!(!super::super::remove_owned_session_owner(&owner_path, "host-a").unwrap());
    assert!(owner_path.exists());

    // Non-matching host is never removed.
    fs::write(
        &owner_path,
        json!({"host": "host-b", "pid": std::process::id(), "proof": "a".repeat(64)}).to_string(),
    )
    .unwrap();
    assert!(!super::super::remove_owned_session_owner(&owner_path, "host-a").unwrap());
    assert!(owner_path.exists());

    // Matching PID and host is removed.
    assert!(super::super::remove_owned_session_owner(&owner_path, "host-b").unwrap());
    assert!(!owner_path.exists());
}

#[test]
fn terminal_render_preview_keeps_source_identity_without_archive_paths() {
    let preview = super::outcome::archive_preview(&json!({
        "manifest_path":"/private/manifest", "source_render":"/private/master",
        "stems":[{"path":"/private/file", "frames":480}],
        "signal_stems":[{"path":"/private/bus","target":"room"}],
        "retained_sources":[{"source_render":"/private/row", "owner_id":7}]
    }));
    assert_eq!(
        preview,
        json!({
            "stems":[{"frames":480}], "retained_sources":[{"owner_id":7}],
            "signal_stems":[{"target":"room"}]
        })
    );
}

#[test]
fn structured_tool_failure_preserves_cause_and_redacts_paths() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();

    // Validation failure from a tool returning ok: false preserves structured fields.
    let bad_edit = json!({
        "action": "invoke",
        "id": "bad-validate",
        "binding": rig.binding,
        "calls": [edit(CLIPS, "@track broken\n  @clip x [0 - 1] | ???", rev)]
    });
    let reply = rig.send(bad_edit);
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["code"], "tool_failed");
    assert_eq!(reply["stage"], "validate");
    assert_eq!(reply["tool"], "project_edit");
    assert!(reply["message"].as_str().is_some_and(|m| !m.is_empty()));

    // Dispatch failure redacts absolute filesystem paths.
    let req = json!({
        "action": "invoke",
        "id": "dispatch-fail",
        "binding": rig.binding,
        "calls": [{"tool": "project_get", "args": {"view": "summary"}}]
    });
    let fail_reply = rig
        .client(
            &|_, _, _| {
                Err(DispatchFailure::tool(
                    "render",
                    Some("render_error".into()),
                    "failed to open /Users/alice/private/secret.wav while rendering",
                ))
            },
            &|_| true,
            &|_| true,
        )
        .handle(req.to_string().as_bytes());
    assert_eq!(fail_reply["ok"], false, "{fail_reply}");
    assert_eq!(fail_reply["code"], "tool_failed");
    assert_eq!(fail_reply["stage"], "render");
    assert_eq!(fail_reply["tool_code"], "render_error");
    let msg = fail_reply["message"].as_str().unwrap();
    assert!(msg.contains("[path]"), "{msg}");
    assert!(!msg.contains("/Users/alice"), "{msg}");
}

#[test]
fn desktop_preflight_timeout_reports_ui_unresponsive_distinct_from_pending_draft() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let rev = rig.revision();
    let next = CLIPS.replace("C4 q", "G4 q");
    let req = |id: &str| {
        json!({
            "action": "invoke",
            "id": id,
            "binding": rig.binding,
            "calls": [edit(CLIPS, &next, rev)]
        })
    };

    let refused = rig
        .client_full(
            &|id, args, owner| rig.dispatch(id, args, owner),
            &|_| permit::AskOutcome::Refused,
            &|_| true,
            &|| {},
            &|_| {},
        )
        .handle(req("refused").to_string().as_bytes());
    assert_eq!(refused["code"], "pending_draft", "{refused}");

    let timed_out = rig
        .client_full(
            &|id, args, owner| rig.dispatch(id, args, owner),
            &|_| permit::AskOutcome::TimedOut,
            &|_| true,
            &|| {},
            &|_| {},
        )
        .handle(req("timed-out").to_string().as_bytes());
    assert_eq!(timed_out["code"], "ui_unresponsive", "{timed_out}");
    assert_eq!(rig.source(), CLIPS);
}

#[test]
fn external_args_preview_redacts_nested_sources_and_paths_within_valid_json() {
    let source = "private clip notes 演奏\n".repeat(2000);
    let mut changes = vec![
        json!({
            "op": "replace", "selector": "clip(line).instrument(voice)", "dsl": source,
            "files": ["/private/audio/take.wav", r"C:\private\take.wav", "handoff/take.wav"],
        }),
        json!({
            "op": "replace", "selector": "track(Keys)",
            "metadata": {"expected_dsl": "private expected source", "path": "/private/score.ocp"},
        }),
    ];
    let preview = bounded_args_preview(&json!({
        "op": "batch", "selector": "project", "changes": changes,
    }))
    .unwrap();
    let decoded: Value = serde_json::from_str(&preview).unwrap();
    assert!(preview.len() <= crate::ai::host_notice::MAX_EXTERNAL_PREVIEW_CHARS);
    assert_eq!(decoded["op"], "batch");
    assert_eq!(decoded["selector"], "project");
    assert_eq!(
        decoded["changes"][0]["selector"],
        "clip(line).instrument(voice)"
    );
    assert_eq!(
        decoded["changes"][0]["dsl"],
        format!("[dsl: {} bytes]", source.len())
    );
    assert_eq!(
        decoded["changes"][0]["files"],
        json!(["[path]", "[path]", "handoff/take.wav"])
    );
    assert_eq!(
        decoded["changes"][1]["metadata"]["expected_dsl"],
        "[dsl: 23 bytes]"
    );
    assert_eq!(decoded["changes"][1]["metadata"]["path"], "[path]");
    assert!(!preview.contains("private"), "{preview}");

    changes.extend((0..14).map(|index| {
        json!({
            "op": "replace", "selector": format!("clip({index})"),
            "detail": "long 演奏 detail ".repeat(2000),
        })
    }));
    let long = bounded_args_preview(&json!({
        "op": "batch", "selector": "project", "changes": changes,
    }))
    .unwrap();
    let decoded: Value = serde_json::from_str(&long).unwrap();
    assert!(long.len() <= crate::ai::host_notice::MAX_EXTERNAL_PREVIEW_CHARS);
    assert_eq!(decoded["preview_truncated"], true);
    assert_eq!(decoded["op"], "batch");
    assert_eq!(
        decoded["changes"][0]["selector"],
        "clip(line).instrument(voice)"
    );
    assert_eq!(decoded["changes"][1]["selector"], "track(Keys)");
    assert!(!long.contains("private"), "{long}");
}

#[test]
fn live_external_activity_streams_and_releases_ui_before_archival() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let rev = rig.revision();
    let next = CLIPS.replace("C4 q", "G4 q");

    let order = Mutex::new(Vec::<String>::new());
    let events = Mutex::new(Vec::<Value>::new());
    let mut call = edit(CLIPS, &next, rev);
    call["description"] = json!("Change the first note");
    let req = json!({
        "action": "invoke",
        "id": "live-edit",
        "binding": rig.binding,
        "calls": [call]
    });
    let reply = rig
        .client_full(
            &|id, args, owner| rig.dispatch(id, args, owner),
            &|_| permit::AskOutcome::Admitted,
            &|_| {
                order.lock().unwrap().push("notify".into());
                true
            },
            &|| {
                order.lock().unwrap().push("release_ui".into());
            },
            &|payload| {
                let activity = &payload["external_activity"];
                let stage = if activity.get("meta").is_some() {
                    "archived"
                } else {
                    activity["status"].as_str().unwrap()
                };
                if stage == "done" {
                    assert!(
                        rig.host
                            .store
                            .view(&rig.binding.session)
                            .unwrap()
                            .is_empty()
                    );
                }
                order.lock().unwrap().push(format!("activity:{stage}"));
                events.lock().unwrap().push(payload);
            },
        )
        .handle(req.to_string().as_bytes());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["changed"], true);

    let log = order.lock().unwrap().clone();
    assert_eq!(
        log,
        vec![
            "activity:running",
            "notify",
            "release_ui",
            "activity:done",
            "activity:archived"
        ],
        "expected UI release immediately after notify and before archival"
    );

    let captured = events.lock().unwrap();
    assert_eq!(captured.len(), 3);
    assert_eq!(captured[0]["external_activity"]["status"], "running");
    assert_eq!(captured[1]["external_activity"]["status"], "done");
    assert_eq!(
        captured[1]["external_activity"]["calls"][0]["tool"],
        "project_edit"
    );
    // Raw DSL must be redacted in args preview.
    let preview = captured[1]["external_activity"]["calls"][0]["args_preview"]
        .as_str()
        .unwrap();
    assert!(preview.contains("[dsl:"), "{preview}");
    assert!(!preview.contains("G4 q"), "{preview}");

    // Archived row persists structured ExternalActivity and updates
    // acknowledged_history_ids without advancing history_mark.
    let (_, meta) = rig.host.store.find(&rig.binding.session).unwrap();
    assert!(meta.history_mark.is_none());
    assert_eq!(meta.acknowledged_history_ids.len(), 1);
    let rows = rig.host.store.view(&rig.binding.session).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["message_meta"]["notice"]["kind"],
        "external_activity"
    );
    let archived = &rows[0]["message_meta"]["notice"]["calls"];
    assert_eq!(*archived, captured[1]["external_activity"]["calls"]);
    assert_eq!(archived[0]["status"], "done");
    assert_eq!(archived[0]["description"], "Change the first note");
}

#[test]
fn external_activity_result_preview_bounds_nested_source_paths_and_audio() {
    use crate::ai::host_notice::MAX_EXTERNAL_PREVIEW_CHARS;

    let result = json!({
        "region": {"dsl_text":"@secret score source", "source_text":"unpublished notes"},
        "audio":{"base64":"never retain a PCM page", "frames":32},
        "details":[{"summary":"Inspect C:\\workspace\\private.wav", "secret":"do not retain"}],
        "tail":"  ".repeat(5000),
    });
    let preview = bounded_result_preview(&result).unwrap();
    let value: Value = serde_json::from_str(&preview).unwrap();
    assert!(preview.len() <= MAX_EXTERNAL_PREVIEW_CHARS);
    assert_eq!(value["details"][0]["summary"], "Inspect [path]");
    assert_eq!(value["audio"], json!({"frames":32}));
    assert_eq!(value["region"]["dsl_text"], "[dsl: 20 bytes]");
    assert!(!preview.contains("do not retain"));
    assert!(!preview.contains("unpublished notes"));
    let huge = json!({"results": vec![Value::Null; 4096]});
    let preview: Value = serde_json::from_str(&bounded_result_preview(&huge).unwrap()).unwrap();
    assert_eq!(preview, json!({"preview_truncated":true}));
}

#[test]
fn external_activity_retains_reads_noops_and_failed_batches_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let seed = placement_move(&rig, "2:1");
    let seeded = rig.send(json!({"action":"invoke","id":"seed","calls":[seed]}));
    assert_eq!(seeded["ok"], true, "{seeded}");
    let source = rig.source();
    let revision = rig.revision();
    let read = json!({"action":"invoke","id":"read","calls":[{
        "tool":"project_get","args":{},"description":"Inspect the arrangement"
    }]});
    let noop = json!({"action":"invoke","id":"noop","calls":[placement_move(&rig,"2:1")]});
    let moved = placement_move(&rig, "3:1");
    let mut invalid = placement_move(&rig, "4:1");
    invalid["args"]["placement_id"] = json!(999);
    let batch = json!({"action":"invoke","id":"rollback","binding":rig.binding,
        "calls":[moved,moved,invalid,placement_move(&rig,"4:1")]});
    let read_reply = rig.send(read.clone());
    assert_eq!(read_reply["ok"], true, "{read_reply}");
    let noop_reply = rig.send(noop.clone());
    assert_eq!(noop_reply["ok"], true, "{noop_reply}");
    assert_eq!(noop_reply["changed"], false, "{noop_reply}");
    assert_eq!(noop_reply["outcome"]["archived"]["state"], "done");

    let captured = Mutex::new(Vec::new());
    let failed = rig
        .client_full(
            &|id, args, owner| rig.dispatch(id, args, owner),
            &|_| permit::AskOutcome::Admitted,
            &|_| panic!("failed batch must not publish"),
            &|| {},
            &|payload| captured.lock().unwrap().push(payload),
        )
        .handle(batch.to_string().as_bytes());
    assert_eq!(failed["index"], 2, "{failed}");
    assert_eq!(failed["tool_code"], "clip.operation");
    assert_eq!(rig.source(), source);
    assert_eq!(rig.revision(), revision);
    assert_eq!(rig.send(read), read_reply);
    assert_eq!(rig.send(noop), noop_reply);
    assert_eq!(rig.send(batch), failed);
    let view = rig.host.store.view(&rig.binding.session).unwrap();
    assert_eq!(view.len(), 4, "{view:?}");
    let read = &view[1]["message_meta"]["notice"]["calls"][0];
    assert_eq!(read["description"], "Inspect the arrangement");
    assert_eq!(read["status"], "done");
    let noop = &view[2]["message_meta"]["notice"]["calls"][0];
    assert_eq!(noop["status"], "done");
    assert_eq!(noop["changed"], false);
    let stored = &view[3]["message_meta"]["notice"]["calls"];
    let events = captured.lock().unwrap();
    assert_eq!(events[1]["external_activity"]["status"], "failed");
    assert_eq!(*stored, events[1]["external_activity"]["calls"]);
    assert_eq!(stored[0]["status"], "rolled_back");
    assert_eq!(stored[1]["status"], "done");
    assert_eq!(stored[2]["status"], "failed");
    assert_eq!(stored[2]["error_code"], "clip.operation");
    assert_eq!(stored[3]["status"], "skipped");
}

#[test]
fn external_activity_finishes_live_even_when_archive_fails() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let (path, _) = rig.host.store.find(&rig.binding.session).unwrap();
    let transcript = path.join(crate::ai::sessions::MESSAGES_FILE);
    fs::create_dir(&transcript).unwrap();
    let next = CLIPS.replace("C4 q", "G4 q");
    let request = json!({"action":"invoke","id":"archive-blocked","binding":rig.binding,
        "calls":[edit(CLIPS,&next,rig.revision())]});
    let captured = Mutex::new(Vec::new());
    let partial = rig
        .client_full(
            &|id, args, owner| rig.dispatch(id, args, owner),
            &|_| permit::AskOutcome::Admitted,
            &|_| true,
            &|| {},
            &|payload| captured.lock().unwrap().push(payload),
        )
        .handle(request.to_string().as_bytes());
    assert_eq!(
        partial["outcome"]["archived"]["code"], "session_store",
        "{partial}"
    );
    assert_eq!(rig.source(), next);
    let events = captured.lock().unwrap();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1]["external_activity"]["status"], "done");
    assert_eq!(events[1]["external_activity"]["calls"][0]["status"], "done");
    fs::remove_dir(transcript).unwrap();
    let settled = rig.send(request.clone());
    assert_eq!(settled["outcome"]["archived"]["state"], "done", "{settled}");
    assert_eq!(rig.send(request), settled);
    assert_eq!(rig.host.store.view(&rig.binding.session).unwrap().len(), 1);
}

#[test]
fn startup_busy_causes_distinguish_project_in_use_and_session_in_use() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let project = workspace.join("song.ocp");
    fs::write(&project, CLIPS).unwrap();
    let sessions = workspace.join("sessions");
    let store = Store::new(sessions.clone());
    let existing = store
        .create(Some(&workspace), Some(&project), Some("Existing"), None)
        .unwrap();

    // 1. Hold project lock from an independent owner -> ProjectInUse (exit 10).
    let state_a = AppState::new();
    let project_key = crate::project_data::path_key(&project);
    let _proj_lock = crate::process_lock::CleanupLock::for_key(&project_key).unwrap();
    let err = Host::open(
        &state_a,
        Store::new(sessions.clone()),
        Some(Launch {
            workspace: workspace.clone(),
            project: project.clone(),
            title: None,
            session: Some(existing.id.clone()),
            clips: true,
            allow_edits: true,
            proof: make_token().unwrap(),
        }),
    )
    .err()
    .unwrap();
    assert_eq!(err, Error::ProjectInUse);
    assert_eq!(err.startup_exit(), 10);
    drop(_proj_lock);

    // 2. Hold session lock from an independent owner -> SessionInUse (exit 11).
    let state_b = AppState::new();
    let _sess_lock =
        crate::process_lock::SessionCleanupLock::for_path(&store.lock_path(&existing.id))
            .expect("foreign session lock");
    let err = Host::open(
        &state_b,
        Store::new(sessions),
        Some(Launch {
            workspace,
            project,
            title: None,
            session: Some(existing.id),
            clips: true,
            allow_edits: true,
            proof: make_token().unwrap(),
        }),
    )
    .err()
    .unwrap();
    assert_eq!(err, Error::SessionInUse);
    assert_eq!(err.startup_exit(), 11);
}

#[test]
fn project_insert_and_chained_project_edit_batch_and_range_inspection() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let inspected = rig.call("inspect-1", "project_get", json!({}));
    let base = inspected["result"]["base"].clone();
    let rev = rig.revision();

    // 1. project_insert adds new top-level definitions without rewriting root project,
    //    and returns the newly created target IDs.
    let insert_reply = rig.call(
        "insert-1",
        "project_insert",
        json!({
            "dsl": r#"@preset extra_synth | source: builtin
@clip extra | length: 4q
  - lead | preset: extra_synth
    @0 E4 q
    @1 G4 q
@track Counter
  clip: extra [1:1 - 2:1]
  clip: extra [1:1 - 2:1]"#,
            "expected_revision": rev,
            "base": base,
        }),
    );
    assert_eq!(insert_reply["ok"], true, "{insert_reply}");
    assert_eq!(insert_reply["changed"], true);
    let created = insert_reply["result"]["created"].as_array().unwrap();
    assert!(
        created
            .iter()
            .any(|h| h["kind"] == "clip" && h["name"] == "extra"),
        "{created:?}"
    );
    assert!(
        created
            .iter()
            .any(|h| h["kind"] == "track" && h["name"] == "Counter"),
        "{created:?}"
    );

    // 2. active_range and coincident_triggers inspect the inserted overlapping clips.
    let summary = rig.call("sum-2", "project_get", json!({"view": "summary"}));
    let rev2 = summary["result"]["revision"].as_u64().unwrap();
    let epoch2 = summary["result"]["content_epoch"].as_u64().unwrap();
    let active = rig.call(
        "active-1",
        "project_get",
        json!({
            "view": "active_range",
            "start_bar": 1,
            "end_bar": 2,
            "expected_revision": rev2,
            "expected_content_epoch": epoch2,
        }),
    );
    assert_eq!(active["ok"], true, "{active}");
    let active_items = active["result"]["items"].as_array().unwrap();
    assert!(
        active_items
            .iter()
            .any(|row| row["track"] == "Counter" && row["same_row_overlap"] == true),
        "{active_items:?}"
    );

    let triggers = rig.call(
        "triggers-1",
        "project_get",
        json!({
            "view": "coincident_triggers",
            "start_bar": 1,
            "end_bar": 2,
            "expected_revision": rev2,
            "expected_content_epoch": epoch2,
        }),
    );
    assert_eq!(triggers["ok"], true, "{triggers}");
    let collisions = triggers["result"]["items"].as_array().unwrap();
    assert!(
        !collisions.is_empty() && collisions[0]["count"].as_u64().unwrap() >= 2,
        "{collisions:?}"
    );

    // 3. Multi-call project_edit batch chains the staged base cleanly across steps.
    let extra_id = created
        .iter()
        .find(|h| h["kind"] == "clip" && h["name"] == "extra")
        .unwrap()["id"]
        .as_u64()
        .unwrap();
    let counter_id = created
        .iter()
        .find(|h| h["kind"] == "track" && h["name"] == "Counter")
        .unwrap()["id"]
        .as_u64()
        .unwrap();
    let extra_extract = rig.call(
        "ext-1",
        "project_extract",
        json!({"path": format!("clip:{extra_id}")}),
    );
    let batch_base = extra_extract["result"]["base"].clone();
    let batch_rev = rig.revision();
    let batch = rig.send(json!({
        "action": "invoke",
        "id": "chained-edits",
        "calls": [
            {
                "tool": "project_edit",
                "args": {
                    "path": format!("clip:{extra_id}"),
                    "dsl": "@clip extra | length: 4q\n  - lead | preset: extra_synth\n    @0 F4 q\n    @1 A4 q",
                    "expected_revision": batch_rev,
                    "base": batch_base,
                }
            },
            {
                "tool": "project_edit",
                "args": {
                    "path": format!("track:{counter_id}"),
                    "dsl": "@track Counter\n  clip: extra [1:1 - 2:1]\n  clip: extra [2:1 - 3:1]",
                    "expected_revision": batch_rev,
                    "base": batch_base,
                }
            }
        ]
    }));
    assert_eq!(batch["ok"], true, "{batch}");
    assert_eq!(batch["changed"], true);
    assert!(rig.source().contains("F4 q"));
    assert!(rig.source().contains("clip: extra [2:1 - 3:1]"));
}

#[test]
fn reference_attach_enforces_workspace_containment_and_unlocks_analysis_tools() {
    let outside = tempfile::tempdir().unwrap();
    let outside_wav = outside.path().join("outside.wav");
    let samples = vec![0.25f32; 44100 * 2];
    oc_engine::wav::write_stereo_f32_wav(&outside_wav, &samples, 44100).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let inside_wav = dir.path().join("reference.wav");
    oc_engine::wav::write_stereo_f32_wav(&inside_wav, &samples, 44100).unwrap();

    // 1. Outside-workspace reference is refused.
    let refused = rig.call(
        "ref-outside",
        "audio_reference_attach",
        json!({"path": outside_wav.display().to_string()}),
    );
    assert_eq!(refused["ok"], false, "{refused}");
    let traversal = rig.call(
        "ref-traversal",
        "audio_reference_attach",
        json!({"path": "some/../reference.wav"}),
    );
    assert_eq!(traversal["ok"], false, "{traversal}");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_wav, dir.path().join("redirected.wav")).unwrap();
        let redirected = rig.call(
            "ref-redirected",
            "audio_reference_attach",
            json!({"path": "redirected.wav"}),
        );
        assert_eq!(redirected["ok"], false, "{redirected}");
    }

    // 2. Workspace-relative reference succeeds and returns a retained source_render.
    let attached = rig.call(
        "ref-inside",
        "audio_reference_attach",
        json!({"path": "reference.wav"}),
    );
    assert_eq!(attached["ok"], true, "{attached}");
    let retained = attached["result"]["source_render"].as_str().unwrap();
    assert!(retained.ends_with(".wav"), "{attached}");
    assert!((attached["result"]["duration_s"].as_f64().unwrap() - 1.0).abs() < 0.05);

    let mut truncated = fs::read(&inside_wav).unwrap();
    truncated.truncate(100);
    fs::write(dir.path().join("truncated.wav"), truncated).unwrap();
    let refused = rig.call(
        "ref-truncated",
        "audio_reference_attach",
        json!({"path": "truncated.wav"}),
    );
    assert_eq!(refused["ok"], false, "{refused}");

    let render = json!({"action":"invoke","id":"render-retained","binding":rig.binding,
        "calls":[{"tool":"render_range","args":{"path":"render.wav","start":0,"end":1,"retain_audio":true}}]});
    let render_path = dir.path().canonicalize().unwrap().join("render.wav");
    let retained_render = rig.send(render.clone());
    assert_eq!(retained_render["ok"], true, "{retained_render}");
    assert!(render_path.is_file());
    assert_eq!(
        retained_render["result"]["source_render_unavailable"],
        false
    );
    let archived = retained_render["result"]["source_render"].as_str().unwrap();
    assert_ne!(std::path::Path::new(archived), render_path);
    let format = &retained_render["result"]["source_render_format"];
    assert_eq!(format["frames"], format["sample_rate"], "{format}");
    assert_eq!(rig.send(render), retained_render);
    let before = rig.call(
        "render-analysis",
        "audio_analyze",
        json!({"path":retained_render["result"]["source_render"]}),
    );
    assert_eq!(before["ok"], true, "{before}");

    // 3. audio_analyze, audition_clip_source, and audio_clip_transients all accept the attached reference.
    let analysis = rig.call("ref-analyze", "audio_analyze", json!({"path": retained}));
    assert_eq!(analysis["ok"], true, "{analysis}");
    let clip_src = rig.call(
        "ref-listen",
        "audition_clip_source",
        json!({"path": retained, "source_start_seconds": 0.0, "duration_seconds": 0.5}),
    );
    assert_eq!(clip_src["ok"], true, "{clip_src}");
    assert_eq!(clip_src["result"]["archived_render"], true);
    let transients = rig.call(
        "ref-transients",
        "audio_clip_transients",
        json!({"path": retained, "source_start_seconds": 0.0, "duration_seconds": 0.5}),
    );
    assert_eq!(transients["ok"], true, "{transients}");

    // 4. render_range refuses paths escaping the bound workspace.
    let escape = rig.call(
        "render-escape",
        "render_range",
        json!({"path": outside.path().join("escape.wav").display().to_string(), "start": 0.0, "end": 1.0}),
    );
    assert_eq!(escape["code"], "unavailable", "{escape}");

    // 5. Targeted audition_range with placement_id (auto-window) + dry + paging metadata.
    let placement_id = rig
        .state()
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .tracks[0]
        .placements[0]
        .id
        .0;
    let audition = rig.call(
        "audition-targeted",
        "audition_range",
        json!({"placement_id": placement_id, "dry": true}),
    );
    assert_eq!(audition["ok"], true, "{audition}");
    assert!(audition["result"]["full_render_frames"].as_u64().unwrap() > 0);
    assert!(audition["result"]["delivered_end_s"].as_f64().unwrap() > 0.0);

    // 6. Session catalog admits the expanded clip media/editing toolset when allow_edits=true,
    //    and withholds workspace-writing tools when allow_edits=false.
    let tools = rig.send(json!({"action": "tools"}));
    let available = |name: &str| {
        tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .and_then(|t| t["available"].as_bool())
            .unwrap_or(false)
    };
    for expected in [
        "project_insert",
        "audio_reference_attach",
        "audition_clip_source",
        "audio_clip_transients",
        "render_range",
        "sample_search",
        "sample_pull",
        "separate_stems",
    ] {
        assert!(
            available(expected),
            "expected {expected} to be available in clip session"
        );
    }
}

#[test]
fn a_terminal_attached_to_a_legacy_desktop_session_can_edit_its_score() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let path = workspace.join("Score.ocp");
    fs::write(&path, SCORE).unwrap();
    let app = mock_builder()
        .manage(AppState::new())
        .manage(Requests::default())
        .build(mock_context(noop_assets()))
        .unwrap();
    let state = app.state::<AppState>();
    let store = Store::new(workspace.join("sessions"));
    let saved = store
        .create(Some(&workspace), Some(&path), Some("Score"), None)
        .unwrap();
    let host = Host::open(&state, store, None).unwrap();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let revision = inner.revision;
        let (project, text) = commands::parse_project_source(SCORE.into()).unwrap();
        commands::install_requested_score(&mut inner, path, project, text, revision).unwrap();
        inner.workspace = Some(WorkspaceChoice::Folder(workspace));
    }
    commands::open_session_from(&state, &host.store, &saved.id, None).unwrap();
    let binding = Binding::current(&host.id, &state.lock_inner()).unwrap();
    let mut rig = Rig {
        host,
        app: app.handle().clone(),
        binding,
        events: AtomicUsize::new(0),
    };
    rig.as_desktop();
    let revision = rig.revision();
    let reply = rig.call(
        "legacy-edit",
        "project_set_name",
        json!({"name":"Updated score","expected_revision":revision}),
    );
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(rig.revision(), revision + 1);
    assert!(rig.source().contains("Updated score"));
}

#[test]
fn session_sample_pull_refuses_explicit_destinations_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    for desktop in [false, true] {
        if desktop {
            rig.as_desktop();
        }
        let catalog = rig.send(json!({"action":"schema", "tool":"sample_pull"}));
        let entry = &catalog["tool"];
        assert_eq!(entry["available"], true, "{catalog}");
        assert!(entry["inputSchema"]["properties"].get("dest").is_none());
        assert_eq!(entry["description"], entry["inputSchema"]["description"]);
        assert!(
            entry["description"]
                .as_str()
                .unwrap()
                .contains("media/samples")
        );
        let client = rig.client(
            &|id, args, _| {
                assert_eq!(id, ToolId::SamplePull);
                assert!(args.get("dest").is_none());
                Ok(json!({"status":"ok"}).into())
            },
            &|_| true,
            &|_| true,
        );
        let call = |request, args| {
            client.handle(
                json!({
                    "action":"invoke", "binding":rig.binding,"id":format!("{desktop}-{request}"),
                    "calls":[{"tool":"sample_pull","args":args}]
                })
                .to_string()
                .as_bytes(),
            )
        };
        for (index, dest) in [
            json!(outside.path().join("escape")),
            json!("../escape"),
            json!(null),
            json!("media/alternate"),
        ]
        .into_iter()
        .enumerate()
        {
            let reply = call(index, json!({"id":"openverse:fixture","dest":dest}));
            assert_eq!(reply["code"], "unavailable", "{reply}");
            assert_eq!(reply["field"], "dest", "{reply}");
            assert_eq!(reply["reason"], "session_field_unavailable", "{reply}");
        }
        assert_eq!(call(4, json!({"id":"openverse:fixture"}))["ok"], true);
    }
    rig.host.edits = false;
    let reply = rig.call(
        "read-only-pull",
        "sample_pull",
        json!({"id":"openverse:fixture"}),
    );
    assert_eq!(reply["code"], "unavailable", "{reply}");
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn session_workspace_outputs_refuse_symlinks_and_separation_defaults_inside() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let root = &rig.binding.workspace;
    fs::write(root.join("input.wav"), b"fixture").unwrap();
    std::os::unix::fs::symlink(outside.path().join("uncreated"), root.join("dangling")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("outside")).unwrap();
    let scoped = |id, args: &Value, _: &str| {
        assert_eq!(id, ToolId::SeparateStems);
        assert_eq!(args["path"], json!(root.join("input.wav")));
        assert_eq!(args["out_dir"], json!(root));
        Ok(json!({"ok":true}).into())
    };
    let client = rig.client(&scoped, &|_| true, &|_| true);
    let dispatch = |id, args| {
        client.dispatch_scoped(
            id,
            &args,
            &rig.binding,
            "test",
            &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
    };
    for path in ["dangling", "dangling/escaped.wav", "outside/escaped.wav"] {
        assert!(matches!(
            dispatch(ToolId::RenderRange, json!({"path":path})),
            Err(DispatchFailure::Protocol(Error::Unavailable))
        ));
    }
    for out_dir in ["dangling", "outside", "../outside"] {
        assert!(matches!(
            dispatch(
                ToolId::SeparateStems,
                json!({"path":"input.wav","out_dir":out_dir})
            ),
            Err(DispatchFailure::Protocol(Error::Unavailable))
        ));
    }
    assert!(dispatch(ToolId::SeparateStems, json!({"path":"input.wav"})).is_ok());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn a_replacement_workspace_does_not_inherit_the_session_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    fs::create_dir(&root).unwrap();
    let mut rig = Rig::new(&root, true, None);
    let archive = dir.path().join("sessions");
    fs::rename(root.join("sessions"), &archive).unwrap();
    rig.host.store = Store::new(archive);
    let client = rig.client(&|_, _, _| unreachable!(), &|_| true, &|_| true);
    assert!(client.check_workspace(&rig.binding).is_ok());
    let original = dir.path().join("original");
    fs::rename(&root, &original).unwrap();
    fs::create_dir(&root).unwrap();
    fs::hard_link(
        original.join(rig.binding.project.file_name().unwrap()),
        &rig.binding.project,
    )
    .unwrap();
    assert_eq!(rig.binding.clone().canonical().unwrap(), rig.binding);
    assert!(matches!(
        client.check_workspace(&rig.binding),
        Err(Error::Binding)
    ));
    let status = rig.send(json!({"action":"discover"}));
    assert_eq!(status["project_available"], false, "{status}");
    let reply = rig.call(
        "new-directory",
        "sample_pull",
        json!({"id":"openverse:fixture"}),
    );
    assert_eq!(reply["code"], "binding", "{reply}");
    assert!(!root.join("media").exists());
}

#[test]
fn measurement_validity_survives_terminal_analysis_of_retained_audio() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let revision = rig.revision();
    let wav = dir.path().join("short.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
    for frame in 0..9_600 {
        let sample = (frame % 160 - 80) as i16 * 32;
        writer.write_sample(sample).unwrap();
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();

    let attached = rig.call(
        "attach",
        "audio_reference_attach",
        json!({"path": "short.wav"}),
    );
    assert_eq!(attached["ok"], true, "{attached}");
    let source_render = &attached["result"]["source_render"];
    let format = &attached["result"]["source_render_format"];
    let analysis = rig.call("analyze", "audio_analyze", json!({"path": source_render}));
    assert_eq!(analysis["ok"], true, "{analysis}");
    let result = &analysis["result"];
    assert_eq!(result["sample_rate"], format["sample_rate"]);
    assert_eq!(result["channels"], format["channels"]);
    assert_eq!(
        result["measurement_validity"]["schema"],
        "oc.audio_measurement_validity.v1"
    );
    assert_eq!(
        result["measurement_validity"]["pcm_frames"],
        format["frames"]
    );
    assert_eq!(
        result["measurement_validity"]["metrics"]["octave"]["reason"],
        "insufficient_frames"
    );

    let compared = rig.call(
        "compare",
        "audio_compare",
        json!({"reference": source_render, "candidate": source_render}),
    );
    assert_eq!(compared["ok"], true, "{compared}");
    let result = &compared["result"];
    assert_eq!(
        result["measurement_validity"]["aligned_pcm_frames"],
        format["frames"]
    );
    assert_eq!(
        result["measurement_validity"]["metrics"]["third_octave"]["reason"],
        "insufficient_frames"
    );
    assert!(result["score"]["value"].is_number());
    assert_eq!(result["level"]["delta"]["rms_dbfs"], 0.0);
    assert!(result.get("valid").is_none());

    let pair = json!({"reference": source_render, "candidate": source_render});
    for (key, value) in [
        ("listen", json!(true)),
        ("listening_only", json!(true)),
        ("channel", json!("mono")),
        ("clip_sample_rate", json!(16_000)),
    ] {
        let mut forbidden = pair.clone();
        forbidden[key] = value;
        assert_eq!(
            rig.call(key, "audio_compare", forbidden)["code"],
            "unavailable"
        );
    }

    let mut invalid = pair.clone();
    invalid["reference_start"] = json!(-0.1);
    invalid["duration"] = json!(0.1);
    let refusal = rig.call("invalid-range", "audio_compare", invalid);
    assert_eq!(refusal["code"], "tool_failed", "{refusal}");
    assert_eq!(refusal["stage"], "analysis", "{refusal}");
    assert!(refusal.get("result").is_none());

    let other_dir = tempfile::tempdir().unwrap();
    let other = Rig::new(other_dir.path(), true, None);
    assert_eq!(
        other.call("other-session", "audio_compare", pair.clone())["code"],
        "archive"
    );
    fs::remove_file(source_render.as_str().unwrap()).unwrap();
    assert_eq!(
        rig.call("expired", "audio_compare", pair)["code"],
        "archive"
    );
    assert_eq!(rig.revision(), revision);
}

#[test]
fn retained_audition_reports_file_geometry_and_compares_to_a_48k_reference() {
    use base64::Engine as _;

    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    rig.state().lock_inner().audio.sample_rate = 48_000;
    crate::commands::render_range(
        dir.path().join("reference.wav").display().to_string(),
        crate::commands::RangeRequest {
            start_s: Some(0.0),
            end_s: Some(0.5),
            ..Default::default()
        },
        rig.state(),
    )
    .unwrap();
    let attached = rig.call(
        "attach-reference",
        "audio_reference_attach",
        json!({"path": "reference.wav"}),
    );
    assert_eq!(attached["ok"], true, "{attached}");
    let reference = &attached["result"]["source_render"];
    assert_eq!(
        attached["result"]["source_render_format"]["sample_rate"],
        48_000
    );
    assert_eq!(attached["result"]["source_render_format"]["frames"], 24_000);

    let default = rig.call(
        "listen-default",
        "audition_range",
        json!({"start": 0.25, "end": 0.5}),
    );
    assert_eq!(
        default["result"]["inline_audio_format"]["sample_rate"], 48_000,
        "{default}"
    );

    for rate in [16_000, 44_100, 48_000] {
        let id = format!("listen-{rate}");
        let reply = rig.call(
            &id,
            "audition_range",
            json!({"start": 0.25, "end": 0.5, "channel": "stereo", "clip_sample_rate": rate}),
        );
        assert_eq!(reply["ok"], true, "{reply}");
        let result = &reply["result"];
        assert_eq!(result["full_render_format"]["sample_rate"], 48_000);
        assert_eq!(result["full_render_format"]["frames"], 12_000);
        assert_eq!(result["full_render_frames"], 12_000);
        assert_eq!(result["native_reference_unavailable"], false, "{result}");
        assert_eq!(result["native_format"]["sample_rate"], 48_000);
        assert_eq!(result["native_format"]["frames"], 12_000);
        assert_eq!(result["native_format"]["encoding"], "float32");
        let native = rig.send(json!({"action":"native_audio","id":format!("pcm-{rate}"),
            "reference":result["native_reference"],"start_frame":1,"frame_count":10}));
        assert_eq!(native["next_frame"], 11, "{native}");
        assert_eq!(native["native_format"], result["native_format"]);
        let candidate = result["source_render"].as_str().unwrap();
        let wav = hound::WavReader::open(candidate).unwrap();
        let retained = &result["source_render_format"];
        assert_eq!(retained["frames"], 11_025);
        assert_eq!(retained["frames"], wav.duration());
        assert_eq!(retained["sample_rate"], wav.spec().sample_rate);
        assert_eq!(retained["channels"], wav.spec().channels);
        assert_eq!(retained["start_s"], 0.25);
        assert_eq!(retained["end_s"], 0.5);
        let artifact = rig.send(json!({"action":"artifact","id":id}));
        assert_eq!(artifact["ok"], true, "{artifact}");
        assert_eq!(artifact["source_render_format"], *retained);
        let derivation = &artifact["listening_derivation"];
        assert_eq!(derivation, &result["listening_derivation"]);
        assert_eq!(derivation["input_nyquist_hz"], 24_000.0);
        assert_eq!(derivation["bandwidth_ceiling_hz"], f64::from(rate) * 0.5);
        assert_eq!(derivation["channel"], "stereo");
        assert_eq!(derivation["resampled"], rate != 48_000);
        let inline = &artifact["inline_audio_format"];
        assert_eq!(inline, &result["inline_audio_format"]);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(artifact["audio"]["base64"].as_str().unwrap())
            .unwrap();
        let clip = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(inline["frames"], clip.duration());
        assert_eq!(inline["sample_rate"], rate);
        assert_eq!(inline["sample_rate"], clip.spec().sample_rate);
        assert_eq!(inline["channels"], clip.spec().channels);
    }

    let last = rig.send(json!({"action":"artifact","id":"listen-48000"}));
    let mut args = json!({
        "reference": reference, "candidate": last["source_render"],
        "reference_start": 0.25, "candidate_start": 0.0, "duration": 0.25,
    });
    let compared = rig.call("compare-passage", "audio_compare", args.clone());
    assert_eq!(compared["ok"], true, "{compared}");
    assert_eq!(compared["result"]["comparison_sample_rate"], 48_000);
    assert_eq!(compared["result"]["candidate_source_sample_rate"], 44_100);
    let validity = &compared["result"]["measurement_validity"];
    let candidate_geometry = &validity["candidate"];
    assert_eq!(candidate_geometry["sample_rate_hz"], 44_100);
    assert_eq!(candidate_geometry["pcm_frames"], 11_025);
    assert_eq!(candidate_geometry["comparison_sample_rate_hz"], 48_000);
    assert_eq!(candidate_geometry["nyquist_ceiling_hz"], 22_050.0);
    assert_eq!(
        candidate_geometry.get("source_bandwidth_hz"),
        Some(&Value::Null)
    );
    for source in [&validity["reference"], candidate_geometry] {
        let start = source["aligned_start_frame"].as_u64().unwrap();
        let end = source["aligned_end_frame_exclusive"].as_u64().unwrap();
        assert_eq!(validity["aligned_pcm_frames"], end - start);
    }
    assert_eq!(compared["result"]["window"]["reference_start_s"], 0.25);
    assert_eq!(compared["result"]["window"]["candidate_start_s"], 0.0);
    assert!(
        compared["result"]["sample"]["correlation"]
            .as_f64()
            .unwrap()
            > 0.99
    );
    args["allow_mismatch"] = json!(false);
    let strict = rig.call("compare-strict", "audio_compare", args);
    assert_eq!(strict["code"], "tool_failed", "{strict}");
    assert!(
        strict.to_string().contains("sample-rate mismatch"),
        "{strict}"
    );

    fs::remove_file(last["source_render"].as_str().unwrap()).unwrap();
    let expired = rig.send(json!({"action":"artifact","id":"listen-48000"}));
    assert_eq!(expired["ok"], true, "{expired}");
    assert_eq!(expired["source_render_unavailable"], true);
    assert!(expired["source_render"].is_null());
    assert!(expired["source_render_format"].is_null());
    assert_eq!(expired["inline_audio_format"], last["inline_audio_format"]);
}

#[test]
fn truncated_audition_continues_contiguously_and_keeps_full_source_render() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), true, None);
    // Stereo 44.1 kHz inline WAV caps at ~8.9162 s; a 10 s window must report
    // truncated=true, an exact next_start_s, and keep the full 10 s source_render.
    let first = rig.call(
        "audition-page-1",
        "audition_range",
        json!({
            "start": 0.0,
            "end": 10.0,
            "channel": "stereo",
            "clip_sample_rate": 44100,
        }),
    );
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["result"]["truncated"], true, "{first}");
    let next_start = first["result"]["next_start_s"]
        .as_f64()
        .expect("truncated audition must supply next_start_s");
    assert!(
        next_start > 8.5 && next_start < 9.5,
        "unexpected next_start_s={next_start}"
    );
    let full_frames = first["result"]["full_render_frames"].as_u64().unwrap();
    assert!(
        full_frames >= 400_000,
        "full_render_frames should cover full 10 s window, got {full_frames}"
    );

    // Contiguous continuation from next_start_s finishes the remaining tail without truncation.
    let second = rig.call(
        "audition-page-2",
        "audition_range",
        json!({
            "start": next_start,
            "end": 10.0,
            "channel": "stereo",
            "clip_sample_rate": 44100,
        }),
    );
    assert_eq!(second["ok"], true, "{second}");
    assert!(
        second["result"].get("truncated") != Some(&json!(true)),
        "tail page should not truncate: {second}"
    );
    assert!(second["result"].get("next_start_s").is_none());

    let first_artifact = rig.send(json!({"action":"artifact","id":"audition-page-1"}));
    assert_eq!(first_artifact["next_start_s"], next_start);
    assert_eq!(first_artifact["inline_audio_format"]["end_s"], next_start);
    assert_eq!(first_artifact["source_render_format"]["duration_s"], 10.0);
    assert_eq!(
        second["result"]["inline_audio_format"]["start_s"],
        second["result"]["start_s"]
    );

    // The first call's retained source_render keeps the full 10 s untruncated render.
    let source_render = first["result"]["source_render"].as_str().unwrap();
    let analyzed = rig.call(
        "analyze-full",
        "audio_analyze",
        json!({"path": source_render}),
    );
    assert_eq!(analyzed["ok"], true, "{analyzed}");
    let dur = analyzed["result"]["duration_seconds"]
        .as_f64()
        .or_else(|| analyzed["result"]["duration_s"].as_f64())
        .unwrap();
    assert!(dur >= 9.9, "expected full 10 s source_render, got {dur}");
}

#[test]
fn clip_project_imports_aligned_stems_and_enforces_policy_description_parity() {
    let dir = tempfile::tempdir().unwrap();
    let empty_clip = "@project \"Stems\"\n  tempo: 120\n";
    fs::write(dir.path().join("Empty.ocp"), empty_clip).unwrap();
    let mut rig = Rig::with_project(dir.path(), true, None, "Empty.ocp");

    // Stage two aligned WAV stems inside handoff/.
    let handoff = dir.path().join("handoff");
    fs::create_dir_all(&handoff).unwrap();
    let samples = vec![0.1f32; 8000];
    fs::write(
        handoff.join("kick.wav"),
        oc_engine::wav::mono_wav_bytes(&samples, 8000).unwrap(),
    )
    .unwrap();
    fs::write(
        handoff.join("bass.wav"),
        oc_engine::wav::mono_wav_bytes(&samples, 8000).unwrap(),
    )
    .unwrap();

    // Direct clip-mode import_aligned_stems creates authored sample clips & tracks.
    let rev = rig.revision();
    let summary = crate::commands::import_aligned_stems_for_agent(
        rig.state(),
        vec!["handoff/kick.wav".into(), "handoff/bass.wav".into()],
        rev,
        "agent",
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&summary).unwrap()["stem_count"], 2);
    assert_eq!(
        rig.state()
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .tracks
            .len(),
        2
    );
    assert!(rig.source().contains("@clip \"kick\""));
    assert!(rig.source().contains("@track \"bass\""));

    // Targeted render_range writes a workspace-contained WAV file with placement_id + dry.
    let placement_id = rig
        .state()
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .tracks[0]
        .placements[0]
        .id
        .0;
    let out_wav = dir.path().join("kick-dry.wav");
    let rendered = crate::commands::render_range_for_agent_filtered(
        out_wav.display().to_string(),
        crate::commands::RangeRequest::default(),
        Some(&crate::commands::RangeFilter {
            placement_id: Some(placement_id),
            dry: true,
            ..Default::default()
        }),
        None,
        rig.state(),
        false,
    )
    .unwrap();
    assert!(out_wav.is_file());
    assert!(rendered.frames > 0);

    // T10 policy/description parity: stripped parameters (audio_compare.listen)
    // must not appear in tool descriptions, and read-only workflow never names
    // unavailable write tools.
    let catalog_rw = rig.send(json!({"action": "tools"}));
    let compare = catalog_rw["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "audio_compare")
        .unwrap();
    assert!(
        !compare["description"]
            .as_str()
            .unwrap()
            .contains("listen=true"),
        "audio_compare description leaked excluded parameter: {compare}"
    );
    assert!(
        compare["inputSchema"]["properties"].get("listen").is_none(),
        "{compare}"
    );
    assert_eq!(
        compare["description"],
        compare["inputSchema"]["description"]
    );

    rig.host.edits = false;
    let ro_discover = rig.send(json!({"action": "discover"}));
    let ro_workflow = ro_discover["workflow"].to_string();
    for write_tool in [
        "project_edit",
        "project_insert",
        "render_range",
        "sample_pull",
    ] {
        assert!(
            !ro_workflow.contains(write_tool),
            "read-only workflow mentioned unavailable tool {write_tool}: {ro_workflow}"
        );
    }
    let catalog_ro = rig.send(json!({"action": "tools"}));
    for write_tool in [
        "project_insert",
        "render_range",
        "sample_pull",
        "separate_stems",
    ] {
        let entry = catalog_ro["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == write_tool)
            .unwrap();
        assert_eq!(
            entry["available"], false,
            "expected {write_tool} unavailable in read-only session"
        );
    }
}
