use super::*;
use crate::{commands, state::clip_document::Candidate};
use oc_dsl::authored::PlacedContent;
use serde_json::{Value, json};

const SONG: &str = r#"@clip hit | sample: "beat.wav", speed: 1.25 // time
  gain: 80% // level
  pitch: 1st+25ct
  gain_envelope:
    @0s 0dB
    @1s -4dB
@track drums
  clip: hit [0 - 2]
  clip: hit [2 - 4]
"#;

fn opened(source: &str) -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    inner.audio.soundfont_path = None;
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Song.ocp"),
        Candidate::parse(source.into()).unwrap(),
        true,
    )
    .unwrap();
    drop(inner);
    (dir, state)
}

fn request(state: &AppState, scope: &str, changes: Value) -> SampleSettings {
    request_at(state, scope, changes, 0)
}

fn request_at(state: &AppState, scope: &str, changes: Value, index: usize) -> SampleSettings {
    let inner = state.lock_inner();
    let p = &inner.authored.as_ref().unwrap().project.tracks[0].placements[index];
    let clip_id = match &p.content {
        PlacedContent::Inline(c) => c.id,
        PlacedContent::Shared(r) => r.id.unwrap(),
    };
    serde_json::from_value(json!({
        "base": {"document_start": inner.document_start, "revision":inner.revision,
            "content_epoch":inner.content_epoch, "save_epoch":inner.save_epoch},
        "placement_id":p.id, "clip_id":clip_id, "scope":scope, "changes":changes,
    }))
    .unwrap()
}

fn submit(
    state: &AppState,
    request: SampleSettings,
) -> Result<crate::commands::shared::ProjectSnapshot, Issue> {
    tauri::async_runtime::block_on(apply(state, request))?;
    Ok(crate::commands::snapshot(&state.lock_inner()))
}

#[test]
fn definition_sample_settings_preserve_placement_count_and_undo() {
    let source = SONG.split("@track").next().unwrap();
    let (_dir, state) = opened(source);
    let change = {
        let inner = state.lock_inner();
        let clip = &inner.authored.as_ref().unwrap().project.clips[0];
        serde_json::from_value(json!({
            "base": {"document_start":inner.document_start, "revision":inner.revision,
                "content_epoch":inner.content_epoch, "save_epoch":inner.save_epoch},
            "clip_id":clip.id, "scope":"definition", "changes":{"speed":1.5,"reverse":true}
        }))
        .unwrap()
    };
    let project = submit(&state, change).unwrap().authored.unwrap().project;
    assert!(project.tracks.is_empty());
    assert_eq!(project.clips.len(), 1);
    let mut inner = state.lock_inner();
    let edited = inner.dsl_source.clone();
    assert!(edited.contains("speed: 1.5 // time"));
    assert!(edited.contains("gain: 80% // level"));
    assert!(edited.contains("reverse: true"));
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, edited);
}

#[test]
fn signed_sample_gain_survives_publication_and_history() {
    use crate::{commands::clip_reply::EditReply, state::AppStateInner};

    let definition = "@clip hit | sample: \"beat.wav\", gain: -0dB\n";
    let linked = format!("{definition}@track drums\n  clip: hit [0 - 2], trim: -0dB\n");
    let inline = "@clip hit | sample: \"beat.wav\", gain: -0dB\n\n@track drums\n  clip: hit [0 - 2], trim: -0dB\n";
    for (scope, source) in [
        ("definition", definition),
        ("linked", linked.as_str()),
        ("occurrence", inline),
    ] {
        let (_dir, state) = opened(source);
        let edit = if scope == "definition" {
            let inner = state.lock_inner();
            serde_json::from_value(json!({
                "base": Base::capture(&inner),
                "clip_id": inner.authored.as_ref().unwrap().project.clips[0].id,
                "scope": scope,
                "changes": {"gain_db": 0.0}
            }))
            .unwrap()
        } else {
            request(&state, scope, json!({"gain_db": 0.0}))
        };
        let check = |inner: &AppStateInner, reply: EditReply, gain: f64| {
            let project = &inner.authored.as_ref().unwrap().project;
            let clip = project.definitions().next().unwrap();
            let ClipContent::Sample(sample) = &clip.content else {
                panic!("expected an authored sample");
            };
            let Some(Level::Db(level)) = sample.gain else {
                panic!("expected gain in decibels");
            };
            assert_eq!(level.to_bits(), gain.to_bits());
            assert!(inner.dsl_source.contains(&format!("gain: {gain}dB")));
            let wire = serde_json::to_value(reply).unwrap();
            let patch = &wire["edit_patch"];
            let number = serde_json::to_string(&gain).unwrap();
            assert!(
                patch
                    .to_string()
                    .contains(&format!(r#"["Db",{{"Set":{number}}}]"#)),
                "{scope}: {wire}"
            );
            if scope != "definition" {
                assert_eq!(
                    inner.project.audio_clip(0).unwrap().gain_db.to_bits(),
                    gain.to_bits()
                );
                assert!(
                    patch["audio"]["edits"]
                        .to_string()
                        .contains(&format!(r#"["gain_db",{{"Set":{number}}}]"#)),
                    "{scope}: {wire}"
                );
            }
        };
        let reply = tauri::async_runtime::block_on(apply(&state, edit)).unwrap();
        let mut inner = state.lock_inner();
        check(&inner, reply, 0.0);
        assert_eq!(inner.undo.applied_level(), 1);
        let base = Base::capture(&inner);
        let (_, previous) = inner.undo_with_previous().unwrap();
        check(
            &inner,
            EditReply::published(base, Some(&previous), &inner),
            -0.0,
        );
        assert_eq!(inner.dsl_source, source);
        let base = Base::capture(&inner);
        let (_, previous) = inner.redo_with_previous().unwrap();
        check(
            &inner,
            EditReply::published(base, Some(&previous), &inner),
            0.0,
        );
    }
}

#[test]
fn linked_settings_preserve_comments_and_unedited_units_through_undo_and_reopen() {
    let (_dir, state) = opened(SONG);
    let stale = request(&state, "linked", json!({"reverse": false}));
    let change = request(
        &state,
        "linked",
        json!({"speed":1.5, "gain_db": -3.5, "source_tempo":110, "tempo_follow":true, "keep_pitch":false}),
    );
    submit(&state, change).unwrap();
    assert_eq!(submit(&state, stale).unwrap_err().code, "clip.stale");
    let mut inner = state.lock_inner();
    let source = inner.dsl_source.clone();
    for token in [
        "speed: 1.5 // time",
        "gain: -3.5dB // level",
        "pitch: 1st+25ct",
        "source_tempo: 110",
        "keep_pitch: false",
        "tempo_follow: true",
        "@1s -4dB",
    ] {
        assert!(source.contains(token), "{source}");
    }
    let reopened = Candidate::parse(source.to_string()).unwrap();
    assert_eq!(reopened.document.project.clips.len(), 1);
    assert!(reopened.document.playback_gap.is_none());
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn occurrence_changes_only_one_copy_and_failed_or_empty_edits_never_split() {
    let (_dir, state) = opened(SONG);
    let revision = state.lock_inner().revision;
    let mut wrong = request(&state, "occurrence", json!({"gain_db": -2}));
    wrong.clip_id = ClipId(999);
    assert_eq!(submit(&state, wrong).unwrap_err().code, "clip.target");
    submit(&state, request(&state, "occurrence", json!({"speed":1.25}))).unwrap();
    let invalid = request(&state, "occurrence", json!({"tempo_follow":true}));
    assert_eq!(submit(&state, invalid).unwrap_err().code, "clip.playback");
    assert_eq!(state.lock_inner().revision, revision);
    assert_eq!(state.lock_inner().dsl_source, SONG);
    let valid = request(
        &state,
        "occurrence",
        json!({"reverse":true,"stretch":1.2,"pitch_st":-0.5,"formant":1,"preserve_formants":true}),
    );
    let result = submit(&state, valid).unwrap().authored.unwrap().project;
    assert_eq!(result.clips.len(), 2);
    let sample = |i: usize| match &result.clips[i].content {
        ClipContent::Sample(s) => s,
        _ => panic!(),
    };
    assert_eq!(sample(0).reverse, None);
    assert_eq!(sample(1).reverse, Some(true));
    assert_eq!(sample(1).pitch.unwrap().semitones, -0.5);
    assert_eq!(sample(1).gain_envelope, sample(0).gain_envelope);
    assert_eq!(sample(1).gain, sample(0).gain);
    assert_eq!(state.lock_inner().undo.applied_level(), 1);
}

#[test]
fn single_use_sample_without_a_trailing_newline_accepts_several_settings() {
    let (_dir, state) = opened(
        "@clip drum | sample: \"drum.wav\"\r\n\r\n@track Drums\r\n  clip: drum [0 - 2] // keep",
    );
    let change = request(
        &state,
        "occurrence",
        json!({"invert":true,"reverse":true,"bypass_processing":true}),
    );
    submit(&state, change).unwrap();
    let source = state.lock_inner().dsl_source.clone();
    assert!(source.ends_with("clip: drum [0 - 2] // keep"));
    assert!(!source.replace("\r\n", "").contains('\n'));
    assert!(source.contains("invert: true"));
    assert!(source.contains("\r\n\r\n@track Drums"));
}

#[test]
fn an_invalid_pitch_or_formant_change_cannot_replace_a_playable_take() {
    let (_dir, state) = opened(SONG);
    for patch in [
        json!({"pitch_st": 25}),
        json!({"formant": 13}),
        json!({"pitch_st": 16, "preserve_formants": true}),
    ] {
        let change = request(&state, "linked", patch.clone());
        let error = submit(&state, change).expect_err("unplayable sample edit");
        assert_eq!(error.code, "clip.playback", "{patch}");
        assert_eq!(state.lock_inner().dsl_source, SONG);
        assert_eq!(state.lock_inner().undo.applied_level(), 0);
    }
}

#[test]
fn pitch_compensation_is_checked_before_publishing_a_split_at_the_device_rate() {
    let (_dir, state) = opened(SONG);
    state.lock_inner().audio.sample_rate = 48000;
    let change = |patch| submit(&state, request(&state, "occurrence", patch));
    let mut settings = json!({"stretch":3, "speed":1, "pitch_st":12, "keep_pitch":true});
    let error = change(settings.clone()).expect_err("pitch doubles the requested duration ratio");
    assert_eq!(error.code, "clip.playback");
    assert!(error.message.contains("stretch ratio 6.0000"), "{error:?}");
    assert_eq!(state.lock_inner().dsl_source, SONG);
    assert_eq!(state.lock_inner().undo.applied_level(), 0);

    settings["keep_pitch"] = json!(false);
    change(settings.clone()).unwrap();
    state.lock_inner().undo_step().unwrap();
    settings["keep_pitch"] = json!(true);
    settings["bypass_processing"] = json!(true);
    change(settings).unwrap();
}

#[test]
fn separate_unplayable_samples_can_be_repaired_one_at_a_time() {
    let (_dir, state) = opened(
        r#"@clip a | sample: "a.wav", stretch: 3, pitch: 12st
@clip b | sample: "b.wav", stretch: 3, pitch: 12st
@track takes
  clip: a [0 - 2]
  clip: b [2 - 4]
"#,
    );
    for i in 0..2 {
        let patch = |stretch| request_at(&state, "linked", json!({"stretch":stretch}), i);
        assert_eq!(
            submit(&state, patch(3.5)).unwrap_err().code,
            "clip.playback"
        );
        submit(&state, patch(1.0)).unwrap();
    }
    assert_eq!(state.lock_inner().undo.applied_level(), 2);
}

#[test]
fn a_set_source_tempo_clears_back_to_unset_on_its_own_line_or_header() {
    let tempo = |state: &AppState| {
        let inner = state.lock_inner();
        match &inner.authored.as_ref().unwrap().project.clips[0].content {
            ClipContent::Sample(sample) => sample.source_tempo,
            _ => panic!("expected a sample"),
        }
    };
    for text in [
        SONG.replace(
            "  pitch: 1st+25ct\n",
            "  source_tempo: 96\n  pitch: 1st+25ct\n",
        ),
        SONG.replace("speed: 1.25 //", "source_tempo: 96, speed: 1.25 //"),
        SONG.replace("speed: 1.25 //", "speed: 1.25, source_tempo: 96 //"),
    ] {
        let (_dir, state) = opened(&text);
        assert_eq!(tempo(&state), Some(96.0));
        // An absent field keeps the tempo; null clears it.
        submit(&state, request(&state, "linked", json!({"speed": 1.5}))).unwrap();
        assert_eq!(tempo(&state), Some(96.0));
        submit(
            &state,
            request(&state, "linked", json!({"source_tempo": null})),
        )
        .unwrap();
        assert_eq!(tempo(&state), None);
        let mut inner = state.lock_inner();
        let cleared = inner.dsl_source.clone();
        assert!(!cleared.contains("source_tempo"), "{cleared}");
        for token in [
            "speed: 1.5",
            "// time",
            "gain: 80% // level",
            "pitch: 1st+25ct",
        ] {
            assert!(cleared.contains(token), "{cleared}");
        }
        let reopened = Candidate::parse(cleared.to_string()).unwrap();
        let ClipContent::Sample(sample) = &reopened.document.project.clips[0].content else {
            panic!("expected a sample")
        };
        assert_eq!(sample.source_tempo, None);
        inner.undo_step().unwrap();
        assert!(inner.dsl_source.contains("source_tempo: 96"));
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, cleared);
    }
}
