use super::*;
use crate::{
    agent_tools::clips,
    state::{AppState, clip_document::Candidate},
    tool_registry::ToolId,
};
use oc_dsl::authored::{EventId, EventKind};

const SONG: &str = r#"@project Song
@preset keys | source: builtin, plugin: "builtin.open_synth"
@bus room
@clip line
  - voice | preset: keys, routes: [room]
    @0 C4 q
    @2 [E4 G4] h mf
  - silent | preset: keys, routes: []
    @0 C3 q
@clip env | automation: clip(line).voice.mix.vol
  @0 25%
  @3 100%
@clip audio | sample: "hit.wav"

@track Keys
  clip: line [0 - 4]
  clip: line [4 - 8]
  clip: env [0 - 4]
  clip: audio [8 - 9]
"#;

fn state() -> AppState {
    from_source(SONG.into())
}

fn from_source(source: String) -> AppState {
    let state = AppState::new();
    let doc = Candidate::parse(source).unwrap();
    {
        let mut inner = state.lock_inner();
        inner.dsl_source = doc.source;
        inner.authored = Some(doc.document);
    }
    state
}

fn get(state: &AppState, args: Value) -> Value {
    clips::dispatch(state, ToolId::ProjectGet, &args, "agent").unwrap()
}

fn page(state: &AppState, view: &str, owner: Option<u64>) -> Value {
    let summary = get(state, json!({"view":"summary"}));
    get(
        state,
        json!({"view":view,"owner_id":owner,"expected_revision":summary["revision"],"expected_content_epoch":summary["content_epoch"]}),
    )
}

#[test]
fn discovery_follows_authored_ids_and_selected_outputs() {
    let state = state();
    let summary = get(&state, json!({"view":"summary"}));
    assert_eq!(summary["placement_count"], 4);
    assert_eq!(summary["clip_count"], 3);
    assert_eq!(summary["shared_clip_count"], 3);
    assert_eq!(summary["event_count"], 3);
    assert_eq!(summary["point_count"], 2);
    assert!(summary.get("authored").is_none());
    assert!(!summary.to_string().contains("hit.wav"));
    let full = get(&state, json!({}));
    assert_eq!(full, get(&state, json!({"view":"full"})));
    assert!(full["authored"]["project"]["tracks"].is_array());
    let placements = page(&state, "placements", None);
    let rows = &placements["items"];
    assert_eq!(rows[0]["clip_id"], rows[1]["clip_id"]);
    assert_eq!(rows[0]["shared"], true);
    assert_eq!(rows[3]["shared"], true);
    let parts = page(&state, "instruments", rows[0]["clip_id"].as_u64());
    assert_eq!(parts["count"], 2);
    let voice = &parts["items"][0];
    assert_eq!(
        voice["preset_id"],
        full["authored"]["project"]["presets"][0]["id"]
    );
    let notes = page(&state, "events", voice["id"].as_u64());
    assert_eq!(notes["count"], 2);
    assert_eq!(
        notes["items"][1]["event"]["kind"]["Notes"]["pitches"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        page(&state, "outputs", voice["id"].as_u64())["items"][0]["routing"],
        "explicit"
    );
    let off = parts["items"][1]["id"].as_u64();
    assert_eq!(
        page(&state, "outputs", off)["items"][0]["routing"],
        "disconnected"
    );
    assert_eq!(page(&state, "routes", off)["count"], 0);
    let audio = rows[3]["clip_id"].as_u64();
    assert_eq!(
        page(&state, "routes", audio)["items"][0]["implicit_master"],
        true
    );
    let lanes = page(&state, "automation", None);
    let lane = &lanes["items"][0];
    assert_eq!(lane["point_count"], 2);
    assert_eq!(page(&state, "points", lane["clip_id"].as_u64())["count"], 2);
    let targets = page(&state, "targets", None);
    assert_eq!(targets["count"], full["targets"].as_array().unwrap().len());
    let preset = targets["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "preset")
        .unwrap();
    assert_eq!(preset["affected_placements"], 2);
    let bus = targets["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "bus")
        .unwrap();
    assert_eq!(bus.get("affected_placements"), Some(&Value::Null));
    let definition = targets["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["clip_kind"] == "sample")
        .unwrap();
    assert_eq!(definition["path"], format!("clip:{}", rows[3]["clip_id"]));
    assert_eq!(definition["affected_placements"], 1);
    let search = clips::dispatch(
        &state,
        ToolId::ProjectSearch,
        &json!({"query":"voice","kinds":["instrument"]}),
        "agent",
    )
    .unwrap();
    assert_eq!(search["results"][0]["id"], voice["id"]);
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
}

#[test]
fn preset_effect_counts_follow_each_selected_output_in_targets_and_search() {
    for (mix, left, right, expected) in [
        ("", "out2", "out2", json!([1, 2, 0, null])),
        ("", "room", "room", json!([1, null, null, null])),
        (", vol: 0dB", "out2", "room", json!([3, 2, null, null])),
    ] {
        let state = from_source(format!(
            r#"@preset keys | source: clap, plugin: "sine"
  effects:
    out(main):
      - trimMain | gain: gain=1dB
    out(2):
      - trimTwo | gain: gain=2dB
    out(3):
      - trimThree | gain: gain=3dB
    out("Overhead"):
      - trimNamed | gain: gain=4dB
@clip single
  - voice | preset: keys
    @0 C4 q
@clip pair
  - left | preset: keys{mix}
    @0 D4 q
  - right | preset: keys
    @0 E4 q
  - left.{left}
  - right.{right}
@track Keys
  clip: single [0 - 4]
  clip: pair [4 - 8]
  clip: pair [8 - 12]
"#
        ));
        let targets = page(&state, "targets", None);
        let search = clips::dispatch(
            &state,
            ToolId::ProjectSearch,
            &json!({"query":"trim","kinds":["effect"]}),
            "agent",
        )
        .unwrap();
        for rows in [&targets["items"], &search["results"]] {
            let counts: Vec<_> = rows
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["kind"] == "effect")
                .map(|row| row.get("affected_placements").unwrap())
                .collect();
            assert_eq!(json!(counts), expected, "{left} and {right}");
        }
    }
}

#[test]
fn stale_or_unstamped_pages_never_fall_back_to_full_reads() {
    let state = state();
    let mut args = json!({"view":"placements"});
    assert_eq!(get(&state, args.clone())["code"], "clip.revision_required");
    args["expected_revision"] = json!(state.lock_inner().revision);
    args["expected_content_epoch"] = json!(state.lock_inner().content_epoch);
    assert_eq!(get(&state, args.clone())["count"], 4);
    state.lock_inner().content_epoch += 1;
    assert_eq!(get(&state, args.clone())["code"], "clip.stale");
    args["expected_content_epoch"] = json!(state.lock_inner().content_epoch);
    state.lock_inner().revision += 1;
    assert_eq!(get(&state, args)["code"], "clip.stale");
    for bad in [
        json!({"view":"unknown"}),
        json!({"view":"summary","offset":1}),
        json!({"limit":51}),
        json!({"view":"events","expected_revision":-1}),
    ] {
        let reply = get(&state, bad);
        assert_eq!(reply["code"], "clip.arguments");
        assert!(reply.get("authored").is_none());
    }
}

#[test]
fn oversized_placement_spelling_keeps_identity_and_cursor() {
    // The parsed start is zero, but a Position retains its exact source text.
    let start = "0".repeat(9_000);
    let state = from_source(SONG.replacen("[0 - 4]", &format!("[{start} - 4]"), 1));
    let full = get(&state, json!({}));
    let placements = &full["authored"]["project"]["tracks"][0]["placements"];
    assert_eq!(placements[0]["pass"]["start"]["authored"], start);
    let summary = get(&state, json!({"view":"summary"}));
    let mut args = json!({"view":"placements","limit":1,"expected_revision":summary["revision"],
        "expected_content_epoch":summary["content_epoch"]});
    let first = get(&state, args.clone());
    let row = &first["items"][0];
    assert_eq!(row["oversized"], true);
    assert!(row.get("pass").is_none());
    assert_eq!(row["id"], placements[0]["id"]);
    assert_eq!(row["path"], format!("placement:{}", placements[0]["id"]));
    assert!(first.to_string().len() <= MAX_SENT_CHARS);
    assert_eq!(first["next_offset"], 1);
    args["offset"] = first["next_offset"].clone();
    let second = get(&state, args);
    assert_eq!(second["items"][0]["id"], placements[1]["id"]);
    assert_eq!(second["items"][0]["pass"], placements[1]["pass"]);
}

#[test]
fn wide_rational_fields_keep_the_owner_without_panicking_or_rounding() {
    use oc_dsl::{
        authored::{ClipOffset, PlaybackLength},
        units::Rational,
    };
    // The parser caps input denominators. Exercise a wider typed in-memory
    // value here to check that the JSON boundary never rounds it to a float.
    let state = state();
    let wide = Rational::new(1, i128::from(u64::MAX) + 1).unwrap();
    {
        let mut inner = state.lock_inner();
        let placement = &mut inner.authored.as_mut().unwrap().project.tracks[0]
            .make_mut()
            .placements[0];
        placement.offset = Some(ClipOffset::Quarters(wide));
        placement.loop_length = Some(PlaybackLength::Quarters(wide));
    }
    assert_eq!(get(&state, json!({}))["code"], "clip.snapshot_range");
    for (view, field) in [("placements", "offset"), ("placements", "loop_length")] {
        let reply = page(&state, view, None);
        let row = &reply["items"][0];
        assert!(row["id"].is_u64(), "{reply}");
        assert_eq!(row["oversized"], true, "{view}");
        assert!(row.get(field).is_none(), "{view}.{field}");
    }
}

#[test]
fn abbreviated_ports_join_routes_by_output_id_and_extract_by_clip() {
    let prefix = "n".repeat(170);
    let state = from_source(format!(
        r#"@preset keys | source: clap, plugin: "sine"
@bus room
@clip line
  - voice | preset: keys
    @0 C4 q
  - voice.{prefix}a | routes: [room]
  - voice.{prefix}b | routes: [master]
@track Keys
  clip: line [0 - 4]
"#
    ));
    let full = get(&state, json!({}));
    let clip = &full["authored"]["project"]["clips"][0];
    let body = &clip["content"]["Instrument"];
    let owner = body["instruments"][0]["id"].as_u64().unwrap();
    let outputs = page(&state, "outputs", Some(owner));
    let routes = page(&state, "routes", Some(owner));
    assert_eq!(outputs["count"], 2);
    assert_eq!(routes["count"], 2);
    let ports = &outputs["items"];
    assert!(ports[0]["port"].as_str().unwrap().ends_with('…'));
    assert_eq!(ports[0]["port"], ports[1]["port"]);
    assert_ne!(ports[0]["output_id"], ports[1]["output_id"]);
    for i in 0..2 {
        let route = &routes["items"][i];
        let out = &body["outputs"][i];
        assert_eq!(ports[i]["clip_id"], clip["id"]);
        assert_eq!(ports[i]["output_id"], out["id"]);
        assert_eq!(route["clip_id"], clip["id"]);
        assert_eq!(route["output_id"], out["id"]);
        assert_eq!(route["index"], 0);
        assert_eq!(route["route"], out["mix"]["routes"]["Explicit"][0]);
    }
    let extract = clips::dispatch(
        &state,
        ToolId::ProjectExtract,
        &json!({"path":format!("clip:{}", ports[0]["clip_id"])}),
        "agent",
    )
    .unwrap();
    let text = extract["dsl_text"].as_str().unwrap();
    assert!(text.contains(&format!("voice.{prefix}a")));
    assert!(text.contains(&format!("voice.{prefix}b")));
}

#[test]
fn oversized_event_advances_and_multimegabyte_reads_stay_inline() {
    let state = state();
    {
        let mut inner = state.lock_inner();
        let doc = inner.authored.as_mut().unwrap();
        let ClipContent::Instrument(body) = &mut doc.project.clips[0].make_mut().content else {
            panic!()
        };
        let events = &mut body.instruments[0].events;
        let template = events[1].clone();
        let EventKind::Notes { performance, .. } = &mut events[0].kind else {
            panic!()
        };
        performance.articulation = Some("Ω".repeat(20_000));
        for id in 100..24_100 {
            let mut copy = template.clone();
            copy.id = EventId(id);
            events.push(copy);
        }
        assert!(serde_json::to_vec(&doc).unwrap().len() > 4 * 1024 * 1024);
    }
    let summary = get(&state, json!({"view":"summary"}));
    let mut args = json!({"view":"events","expected_revision":summary["revision"],"expected_content_epoch":summary["content_epoch"],"limit":50});
    let first = get(&state, args.clone());
    assert_eq!(first["items"][0]["oversized"], true);
    assert!(first["count"].as_u64().unwrap() < 50);
    assert_eq!(first["count"], first["next_offset"]);
    args["offset"] = first["next_offset"].clone();
    let next = get(&state, args.clone());
    assert_eq!(next["items"][0]["index"], first["count"]);
    args["offset"] = json!(24_001);
    let tail = get(&state, args);
    assert_eq!(tail["count"], 2);
    assert_eq!(tail["items"][0]["id"], 24_099);
    assert!(tail["next_offset"].is_null());
    for reply in [summary, first, next, tail] {
        assert!(reply.to_string().len() <= 8_000);
    }
}

#[test]
fn panel_inspection_schema_matches_the_active_reader() {
    use crate::ai::agent_loop::wire::offered_tool_specs;

    for (clips, expected) in [(true, true), (false, false)] {
        let tools = offered_tool_specs(None, false, clips);
        let get = tools
            .iter()
            .find(|tool| tool.name == "project_get")
            .unwrap();
        let views = get.parameters["properties"]["view"]["enum"]
            .as_array()
            .unwrap();
        assert!(views.contains(&json!("summary")));
        assert_eq!(views.contains(&json!("events")), expected);
        let search = tools
            .iter()
            .find(|tool| tool.name == "project_search")
            .unwrap();
        let kinds = search.parameters["definitions"]["ProjectSearchKind"]["enum"]
            .as_array()
            .unwrap();
        assert_eq!(kinds.contains(&json!("placement")), expected);
        assert_eq!(kinds.contains(&json!("phrase")), !expected);
    }
}

#[test]
fn many_one_row_pages_reuse_the_prepared_index() {
    use crate::{
        agent_tools::clips::WALKS,
        state::clip_document::inspection::{BEFORE_INDEX_BUILD, INDEX_BUILDS},
    };
    use std::sync::Arc;
    INDEX_BUILDS.set(0);
    WALKS.set(0);
    let mut source = String::new();
    for i in 0..100 {
        source.push_str(&format!("@clip s{i} | sample: \"tone.wav\"\n"));
    }
    source.push_str("@track row\n");
    for i in 0..100 {
        source.push_str(&format!("  clip: s{i} [{i}q - {}q]\n", i + 1));
    }
    let state = Arc::new(from_source(source));
    let captured = Arc::clone(&state);
    BEFORE_INDEX_BUILD.set(Some(Box::new(move || {
        assert!(
            captured.try_lock_inner().is_some(),
            "index build must release the document"
        );
    })));
    let summary = get(&state, json!({"view":"summary"}));
    let mut args = json!({"view":"targets","limit":1,
        "expected_revision":summary["revision"],"expected_content_epoch":summary["content_epoch"]});
    let mut paths = HashSet::new();
    loop {
        let result = get(&state, args.clone());
        assert_eq!(result["count"], 1, "{result}");
        assert!(paths.insert(result["items"][0]["path"].as_str().unwrap().to_owned()));
        if result["next_offset"].is_null() {
            break;
        }
        args["offset"] = result["next_offset"].clone();
    }
    assert_eq!(paths.len(), 201);
    assert_eq!(INDEX_BUILDS.get(), 1);
    assert_eq!(WALKS.get(), 0);
}

#[test]
fn target_index_follows_edits_history_and_document_replacement() {
    let root = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let install = |source: &str, filename: &str| {
        crate::commands::install_clip_project(
            &mut state.lock_inner(),
            root.path().join(filename),
            Candidate::parse(source.to_owned()).unwrap(),
            true,
        )
        .unwrap();
    };
    install(SONG, "start.ocp");
    let search = |name: &str| {
        clips::dispatch(
            &state,
            ToolId::ProjectSearch,
            &json!({"query":name,"kinds":["track"]}),
            "agent",
        )
        .unwrap()["count"]
            .as_u64()
            .unwrap()
    };
    let summary = get(&state, json!({"view":"summary"}));
    let old_page = json!({"view":"targets",
        "expected_revision":summary["revision"],"expected_content_epoch":summary["content_epoch"]});
    assert_eq!(search("Keys"), 1);

    let edited = clips::dispatch(
        &state,
        ToolId::ProjectEdit,
        &json!({
            "path":"project", "dsl":SONG.replace("@track Keys", "@track Strings"),
            "expected_dsl":SONG, "expected_revision":summary["revision"]
        }),
        "agent",
    )
    .unwrap();
    assert_eq!(edited["ok"], true, "{edited}");
    assert_eq!(search("Strings"), 1);
    assert_eq!(get(&state, old_page.clone())["code"], "clip.stale");

    for (tool, name) in [(ToolId::Undo, "Keys"), (ToolId::Redo, "Strings")] {
        let stamp = get(&state, json!({"view":"summary"}));
        let response = clips::dispatch(
            &state,
            tool,
            &json!({"expected_revision":stamp["revision"]}),
            "agent",
        )
        .unwrap();
        assert_eq!(response["ok"], true, "{response}");
        assert_eq!(search(name), 1);
    }

    install(&SONG.replace("@track Keys", "@track Bass"), "external.ocp");
    assert_eq!(search("Bass"), 1);
    assert_eq!(search("Strings"), 0);
    assert_eq!(get(&state, old_page)["code"], "clip.stale");
}

#[test]
fn scoped_agent_edits_reuse_the_installed_source_reader() {
    use oc_dsl::probe::{self, Stage};

    let state = state();
    let clip_id = state.lock_inner().authored.as_ref().unwrap().project.clips[0].id;
    let path = format!("clip:{}", clip_id.0);
    let call = |tool, args| clips::dispatch(&state, tool, &args, "agent").unwrap();
    let extract = || call(ToolId::ProjectExtract, json!({"path": path}));
    let untouched_definition = || {
        let inner = state.lock_inner();
        inner
            .authored
            .as_ref()
            .unwrap()
            .session
            .as_ref()
            .unwrap()
            .readback(&inner.dsl_source)
            .unwrap()
            .project()
            .clips[1]
            .clone()
    };
    let untouched = untouched_definition();

    let scope = oc_dsl::probe::scope();
    let original = extract();
    assert_eq!(scope.counts().parses, 0);
    drop(scope);

    let session = state.lock_inner().authored.as_mut().unwrap().session.take();
    assert_eq!(extract(), original);
    state.lock_inner().authored.as_mut().unwrap().session = session;

    let scope = oc_dsl::probe::scope();
    let unchanged = call(
        ToolId::ProjectValidate,
        json!({"path": path, "dsl": original["dsl_text"]}),
    );
    assert_eq!(unchanged["valid"], true, "{unchanged}");
    assert_eq!(scope.counts().parses, 0);
    drop(scope);

    let updated = original["dsl_text"]
        .as_str()
        .unwrap()
        .replacen("C4 q", "D4 q", 1);
    let scope = oc_dsl::probe::scope();
    let valid = call(
        ToolId::ProjectValidate,
        json!({"path": path, "dsl": updated}),
    );
    assert_eq!(valid["valid"], true, "{valid}");
    assert_eq!(scope.counts().parses, usize::from(cfg!(debug_assertions)));
    assert_eq!(
        scope.work(Stage::RetainedOwners),
        usize::from(probe::ENABLED)
    );
    drop(scope);

    let scope = oc_dsl::probe::scope();
    let edit = call(
        ToolId::ProjectEdit,
        json!({"path":path, "dsl":updated, "base":original["base"],
               "expected_revision":original["revision"]}),
    );
    assert_eq!(edit["ok"], true, "{edit}");
    assert_eq!(scope.counts().parses, usize::from(cfg!(debug_assertions)));
    assert_eq!(
        scope.work(Stage::RetainedOwners),
        usize::from(probe::ENABLED)
    );
    assert!(oc_dsl::authored::Shared::ptr_eq(
        &untouched,
        &untouched_definition(),
    ));
    let after = extract();
    assert_eq!(after["owner"]["id"], clip_id.0);
    assert_eq!(after["dsl_text"], updated);
}

#[test]
fn search_preflights_without_an_index_and_reuses_a_warm_index_without_cloning() {
    use crate::state::clip_document::inspection::INDEX_BUILDS;

    let state = state();
    let search = |query| {
        clips::dispatch(
            &state,
            ToolId::ProjectSearch,
            &json!({"query":query}),
            "agent",
        )
        .unwrap()
    };
    let before = INDEX_BUILDS.get();
    assert_eq!(search("")["code"], "clip.search");
    assert_eq!(INDEX_BUILDS.get(), before);
    assert_eq!(search("Keys")["count"], 2);
    assert_eq!(INDEX_BUILDS.get(), before + 1);
    let probe = oc_dsl::probe::scope();
    assert_eq!(search("Keys")["count"], 2);
    assert_eq!(probe.counts().project_clones, 0);
    assert_eq!(INDEX_BUILDS.get(), before + 1);
}

#[test]
fn search_releases_the_document_lock_and_rechecks_the_working_stamp() {
    use crate::state::clip_document::inspection::BEFORE_INDEX_BUILD;
    use std::sync::Arc;

    let state = Arc::new(state());
    let captured = Arc::clone(&state);
    BEFORE_INDEX_BUILD.set(Some(Box::new(move || {
        assert!(
            captured.try_lock_inner().is_some(),
            "index build must release the document"
        );
    })));
    let replacement = Candidate::parse(SONG.replace("@track Keys", "@track Bass")).unwrap();
    let captured = Arc::clone(&state);
    BEFORE_SEARCH.set(Some(Box::new(move || {
        let mut inner = captured
            .try_lock_inner()
            .expect("search must release the document");
        inner.authored = Some(replacement.document);
        inner.dsl_source = replacement.source;
        inner.bump_revision();
    })));
    let result = clips::dispatch(
        &state,
        ToolId::ProjectSearch,
        &json!({"query":"Keys"}),
        "agent",
    )
    .unwrap();
    assert_eq!(result["code"], "clip.stale");
    assert!(result.get("results").is_none());
}
