//! Whole-document work per ordinary edit on a large generated clip project.
//! Each case runs the desktop command's own entry point and counts full
//! parses, validations, identity walks, deep copies, lowerings and document
//! indexes. The counts are exact and independent of timing.

use super::super::{clip_mixer_node, clip_notes, clip_samples};
use crate::commands;
use crate::commands::clip_operation::ClipOperation;
use crate::state::{AppState, clip_document::Candidate};
use oc_dsl::{
    authored::{ClipContent, PlacedContent, Project},
    probe::{self, Counts},
};
use serde_json::{Value, json};
use std::fmt::Write;

/// Rows of 64 notes each, plus shared, sample, bus and automation material.
const ROWS: usize = 48;

pub(super) fn fixture() -> String {
    let mut text = String::from(
        "@project \"Cost\"\n  tempo: 120\n@preset p | source: builtin\n\
         @bus drum | routes: [room: {level: -2dB}, master]\n@bus room\n\
         @clip shared\n  - lead | preset: p, routes: [drum]\n",
    );
    for n in 0..16 {
        writeln!(text, "    @{n}q E4 8th v=90").unwrap();
    }
    text.push_str(
        "@clip hit | sample: \"media/hit.wav\", speed: 1.25\n\
         @clip dormant\n  - lead | preset: p\n    C4 q\n\
         @clip fade | automation: clip(dormant).lead.mix.vol\n  @0 50%\n  @2 25%\n",
    );
    for i in 0..ROWS {
        writeln!(text, "@clip c{i}\n  - lead | preset: p, routes: [master]").unwrap();
        for n in 0..64 {
            writeln!(text, "    @{n}q C4 8th v=100").unwrap();
        }
        writeln!(text, "@track t{i}\n  clip: c{i} [0 - 64], name: take{i}").unwrap();
    }
    text.push_str(
        "@track shared_row\n  clip: shared [0 - 16], name: s0\n  clip: shared [16 - 32], name: s1\n\
         @track samples\n  clip: hit [0 - 2], name: h0\n  clip: hit [4 - 6], name: h1\n\
         @track lanes\n  clip: fade [0 - 4], name: f0\n  clip: dormant [0 - 4], name: d0, mute\n",
    );
    text
}

pub(super) fn open() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        inner.audio.soundfont_path = None;
        commands::install_clip_project(
            &mut inner,
            dir.path().join("Cost.ocp"),
            Candidate::parse(fixture()).unwrap(),
            true,
        )
        .unwrap();
    }
    (dir, state)
}

fn project(state: &AppState) -> Project {
    state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone()
}

fn base(state: &AppState) -> Value {
    let inner = state.lock_inner();
    json!({"document_start":inner.document_start,"revision":inner.revision,
        "content_epoch":inner.content_epoch,"save_epoch":inner.save_epoch})
}

pub(super) fn named(project: &Project, name: &str) -> (u64, u64, u64) {
    project
        .tracks
        .iter()
        .flat_map(|row| row.placements.iter().map(move |p| (row, p)))
        .find(|(_, p)| p.name.as_deref() == Some(name))
        .map(|(row, p)| {
            let clip = match &p.content {
                PlacedContent::Inline(c) => c.id,
                PlacedContent::Shared(r) => r.id.unwrap(),
            };
            (row.id.0, p.id.0, clip.0)
        })
        .unwrap()
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Kind {
    Move,
    SameTrack,
    Trim,
    Mute,
    LinkedNote,
    InsertNote,
    DeleteNote,
    SampleSettings,
    RouteLevel,
}

/// Run one edit through its desktop command and return the published source.
pub(super) fn run(state: &AppState, kind: Kind) -> String {
    let doc = project(state);
    let (revision, epoch) = {
        let inner = state.lock_inner();
        (inner.revision, inner.content_epoch)
    };
    let operation = |args: Value| {
        let request: ClipOperation = serde_json::from_value(args).unwrap();
        tauri::async_runtime::block_on(commands::apply_clip_operation(state, request))
            .map(drop)
            .map_err(|message| message.to_string())
    };
    let result = match kind {
        Kind::Move => {
            let (track, placement, _) = named(&doc, "take3");
            let (to, _, _) = named(&doc, "take7");
            operation(
                json!({"action":"move","placement_id":placement,"track_id":to,
                "start":"20:1","expected_revision":revision,"expected_content_epoch":epoch}),
            )
            .map(|()| assert_ne!(track, to))
        }
        Kind::SameTrack => {
            let (track, placement, _) = named(&doc, "take3");
            operation(
                json!({"action":"move","placement_id":placement,"track_id":track,
                "start":"20:1","expected_revision":revision,"expected_content_epoch":epoch}),
            )
        }
        Kind::Trim => {
            let (_, placement, _) = named(&doc, "take5");
            operation(
                json!({"action":"trim","placement_id":placement,"edge":"end",
                "position":"9:1","expected_revision":revision,"expected_content_epoch":epoch}),
            )
        }
        Kind::Mute => {
            let (_, placement, _) = named(&doc, "take9");
            operation(json!({"action":"mute","placement_id":placement,
                "expected_revision":revision,"expected_content_epoch":epoch}))
        }
        Kind::LinkedNote | Kind::InsertNote | Kind::DeleteNote => {
            let (_, placement, clip) = named(&doc, "s0");
            let definition = doc.clips.iter().find(|c| c.id.0 == clip).unwrap();
            let ClipContent::Instrument(body) = &definition.content else {
                panic!("instrument clip")
            };
            let instrument = &body.instruments[0];
            let change = match kind {
                Kind::InsertNote => {
                    json!({"action":"insert","pitch":67,"start":"3q","duration":"1/2q","velocity":90})
                }
                Kind::DeleteNote => {
                    json!({"action":"delete","event_id":instrument.events[3].id})
                }
                _ => {
                    json!({"action":"update","event_id":instrument.events[3].id,"member":0,"pitch":67})
                }
            };
            let request = serde_json::from_value(json!({
                "placement_id":placement,"instrument_id":instrument.id,"scope":"linked",
                "change":change
            }))
            .unwrap();
            let base = serde_json::from_value(base(state)).unwrap();
            tauri::async_runtime::block_on(clip_notes::apply(state, base, request))
                .map(drop)
                .map_err(|issue| issue.message)
        }
        Kind::SampleSettings => {
            let (_, placement, clip) = named(&doc, "h0");
            let request = serde_json::from_value(json!({
                "base":base(state),"placement_id":placement,"clip_id":clip,"scope":"linked",
                "changes":{"speed":1.5}
            }))
            .unwrap();
            tauri::async_runtime::block_on(clip_samples::apply(state, request))
                .map(drop)
                .map_err(|issue| issue.message)
        }
        Kind::RouteLevel => {
            let bus = |name: &str| doc.buses.iter().find(|b| b.name == name).unwrap().id;
            let request = serde_json::from_value(json!({
                "base":base(state),"node":{"kind":"bus","bus_id":bus("room")},
                "change":{"kind":"input","source":{"kind":"bus","bus_id":bus("drum")},"index":0,"db":-7.5}
            }))
            .unwrap();
            tauri::async_runtime::block_on(clip_mixer_node::apply(state, request))
                .map(drop)
                .map_err(|issue| issue.message)
        }
    };
    result.unwrap_or_else(|message| panic!("{kind:?} refused: {message}"));
    state.lock_inner().dsl_source.to_string()
}

fn counted(kind: Kind) -> Counts {
    let (_dir, state) = open();
    let before = state.lock_inner().dsl_source.clone();
    let scope = probe::scope();
    let after = run(&state, kind);
    let counts = scope.counts();
    // The largest eligible declaration here is the 16-note shared clip.
    // A parse-count check alone would also pass for a full-file read.
    assert!(
        scope.parsed_bytes() < 2048,
        "{kind:?} read {} bytes",
        scope.parsed_bytes()
    );
    assert_ne!(before, after, "{kind:?} published no change");
    counts
}

fn expect(counts: [usize; 10]) -> Counts {
    let [
        parses,
        validations,
        identity_walks,
        project_clones,
        definition_copies,
        lowerings,
        document_indexes,
        renders,
        fragments,
        score_units,
    ] = counts;
    Counts {
        parses,
        validations,
        identity_walks,
        project_clones,
        definition_copies,
        lowerings,
        document_indexes,
        renders,
        fragments,
        score_units,
    }
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "whole-document probes count only in debug builds"
)]
fn ordinary_edits_do_bounded_whole_document_work() {
    // Parser invocations, validations, identity walks, project clones,
    // definition copies, lowerings, document indexes, canonical renders,
    // instrument performances rebuilt, score tracks validated. A project
    // clone shares declarations, and cloning a session proof shares its
    // checked project. Local edits refresh one declaration and parse the
    // standalone canonical clip for note and sample edits. The fixture has
    // 50 performances.
    let expected = [
        (Kind::Move, expect([2, 0, 0, 6, 0, 1, 0, 0, 1, 1])),
        (Kind::SameTrack, expect([1, 0, 0, 5, 0, 1, 0, 0, 1, 1])),
        (Kind::Trim, expect([1, 0, 0, 5, 0, 1, 0, 0, 1, 1])),
        // Muting drops a performance without invalidating the independent tracks.
        (Kind::Mute, expect([1, 0, 0, 5, 0, 1, 0, 0, 0, 0])),
        (Kind::LinkedNote, expect([2, 0, 0, 5, 1, 1, 0, 0, 2, 2])),
        (Kind::InsertNote, expect([2, 0, 0, 5, 1, 1, 0, 0, 2, 2])),
        (Kind::DeleteNote, expect([2, 0, 0, 5, 1, 1, 0, 0, 2, 2])),
        (Kind::SampleSettings, expect([2, 0, 0, 5, 1, 1, 0, 0, 0, 1])),
        (Kind::RouteLevel, expect([1, 0, 0, 5, 0, 1, 0, 0, 0, 0])),
    ];
    let actual: Vec<_> = expected
        .iter()
        .map(|&(kind, _)| (kind, counted(kind)))
        .collect();
    assert_eq!(format!("{actual:#?}"), format!("{expected:#?}"));
}

#[test]
fn repeating_mute_skips_preparation_and_checks_the_live_revision() {
    let (_dir, state) = open();
    let before = run(&state, Kind::Mute);
    let scope = probe::scope();
    assert_eq!(run(&state, Kind::Mute), before);
    let (revision, epoch, id) = {
        let inner = state.lock_inner();
        let (_, id, _) = named(&inner.authored.as_ref().unwrap().project, "take9");
        (inner.revision, inner.content_epoch, id)
    };
    let call = |revision| {
        crate::agent_tools::clips::dispatch(
        &state, crate::tool_registry::ToolId::ClipOperation,
        &json!({"action":"mute","placement_id":id,"expected_revision":revision,"expected_content_epoch":epoch}),
        "test",
    ).unwrap()
    };
    let reply = call(revision);
    assert_eq!(reply["publish"], false, "{reply}");
    assert_eq!(reply["revision"], revision);
    assert_eq!(reply["content_epoch"], epoch);
    assert_ne!(call(revision + 1)["ok"], true);
    let counts = scope.counts();
    assert_eq!(
        counts.parses
            + counts.validations
            + counts.lowerings
            + counts.identity_walks
            + counts.renders,
        0,
        "{counts:?}"
    );
}
