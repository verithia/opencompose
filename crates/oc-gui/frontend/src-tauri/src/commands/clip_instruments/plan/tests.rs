use super::{
    analysis::{WORK, Work},
    *,
};
use crate::state::clip_document::Candidate as AuthoredCandidate;
use std::fmt::Write;

fn request(
    project: &Project,
    clip_index: usize,
    placement_id: Option<PlacementId>,
    scope: Scope,
) -> InspectRequest {
    let clip = &project.clips[clip_index];
    let ClipContent::Instrument(score) = &clip.content else {
        panic!("expected an instrument clip");
    };
    InspectRequest {
        base: Base::capture(&AppState::new().lock_inner()),
        placement_id,
        clip_id: clip.id,
        instrument_id: score.instruments[0].id,
        scope,
    }
}

fn preset<'a>(reply: &'a InspectReply, name: &str) -> &'a ProjectPresetSummary {
    reply
        .presets
        .iter()
        .find(|preset| preset.name == name)
        .unwrap()
}

#[test]
fn preset_picker_work_visits_selected_performance_and_project_once() {
    const CANDIDATES: usize = 24;
    const OTHER_CLIPS: usize = 40;
    const EVENTS: usize = 64;

    let mut source = String::from(
        "@kit old\n  pad snare | note: D2\n  pad kick | note: C2\n  pad unused | note: G2\n",
    );
    for n in 0..CANDIDATES {
        writeln!(&mut source, "@kit kit_{n}").unwrap();
        if n % 2 == 0 {
            source.push_str("  pad snare | note: D2\n  pad kick | note: C2\n");
        } else {
            source.push_str("  pad snare | note: E2\n  pad different | note: C2\n");
        }
    }
    source.push_str("@clip groove\n  - drums | preset: old\n");
    for n in 0..EVENTS {
        let pad = if n % 2 == 0 { "kick" } else { "snare" };
        writeln!(&mut source, "    @{n} {pad} q").unwrap();
    }
    for n in 0..OTHER_CLIPS {
        let kit = if n % 2 == 0 { "old" } else { "kit_0" };
        writeln!(
            &mut source,
            "@clip another_{n} | length: 1q\n  - drums | preset: {kit}",
        )
        .unwrap();
    }
    source.push_str("@track row\n  clip: groove [0 - 1]\n  clip: groove [1 - 2]\n");
    let document = AuthoredCandidate::parse(source).unwrap().document;
    let project = &document.project;
    let request = request(project, 0, None, Scope::Definition);
    let probe = oc_dsl::probe::scope();
    WORK.set(Work::default());
    let reply = Inspection::capture(project, document.session.as_ref(), &request)
        .unwrap()
        .into_owned()
        .inspect(&request)
        .unwrap();
    assert_eq!(
        WORK.get(),
        Work {
            definitions: OTHER_CLIPS + 1,
            instruments: OTHER_CLIPS + 1,
            events: EVENTS,
            source_pads: 3,
            target_pads: 3 + CANDIDATES * 2 + reply.create_kit_impact.target_pads.len(),
            pad_comparisons: (CANDIDATES + 1) * 2,
            comparisons: CANDIDATES + 3,
            ..Work::default()
        },
    );
    assert_eq!(probe.counts(), oc_dsl::probe::Counts::default());
    assert_eq!(probe.work(oc_dsl::probe::Stage::SessionBase), 0);
    assert_eq!(preset(&reply, "old").use_count, OTHER_CLIPS / 2 + 1);
    assert_eq!(preset(&reply, "kit_0").use_count, OTHER_CLIPS / 2);
    assert_eq!(preset(&reply, "kit_1").use_count, 0);
    assert_eq!(
        preset(&reply, "old").impact.status,
        ReplacementStatus::Current
    );
    assert_eq!(
        reply.create_device_impact.status,
        ReplacementStatus::Incompatible
    );

    let clip = &project.clips[0];
    let ClipContent::Instrument(score) = &clip.content else {
        unreachable!();
    };
    for (row, candidate) in reply.presets.iter().zip(&project.presets) {
        assert_eq!(
            row.impact,
            inspect_existing_replacement(
                &ProjectView::from(project),
                clip,
                &score.instruments[0],
                &project.presets[0],
                candidate
            ),
        );
        assert_eq!(row.impact.affected_notes, EVENTS);
        assert_eq!(row.impact.used_pads.as_slice(), ["kick", "snare"]);
        assert!(Shared::ptr_eq(
            &row.impact.used_pads,
            &reply.create_kit_impact.used_pads
        ));
    }
    assert_eq!(
        preset(&reply, "kit_0").impact.status,
        ReplacementStatus::Compatible
    );
    assert_eq!(
        preset(&reply, "kit_1").impact.mismatched_pads,
        [
            PadImpact {
                pad: "kick".to_owned(),
                note: Some(36),
                reason: PadMismatchKind::Missing,
                note_count: EVENTS / 2,
            },
            PadImpact {
                pad: "snare".to_owned(),
                note: Some(38),
                reason: PadMismatchKind::NoteChanged { to_note: Some(40) },
                note_count: EVENTS / 2,
            },
        ],
    );
}

const BINDINGS: &str = r#"@preset clean | source: builtin, plugin: "builtin.open_synth"
@preset shared | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=2:1
@preset candidate | source: builtin, plugin: "builtin.open_synth"
@preset unbound | source: builtin, plugin: "builtin.open_synth"
@clip free
  - keys | preset: clean
    @0 C4 q
@clip bound
  - keys | preset: shared
    @0 C4 q
@clip other
  - keys | preset: candidate
    @0 C4 q
@clip shared_lane | automation: preset(shared).filter.cutoff
  @0 200Hz
  @1q 300Hz
@clip candidate_lane | automation: preset(candidate).filter.cutoff
  @0 200Hz
  @1q 300Hz
@control_link shared_control | from: cc(1, 1)
  -> target: clip(bound).keys.filter.cutoff, formula: linear
@control_link candidate_control | from: cc(1, 2)
  -> target: preset(candidate).filter.cutoff, formula: linear
@bus detector | routes: [clip(bound).keys.out(main).fx(duck).sidechain1: {scope: placement(first)}]
@track free_row
  clip: free [0 - 1]
@track bound_row
  clip: bound [0 - 1], name: first
  clip: bound [1 - 2], name: second
@track other_row
  clip: other [0 - 1]
"#;

#[test]
fn preset_picker_keeps_shared_candidate_and_clip_bindings_distinct() {
    let document = AuthoredCandidate::parse(BINDINGS.to_owned())
        .unwrap()
        .document;
    let project = &document.project;
    let session = document.session.as_ref();
    let free = request(project, 0, None, Scope::Definition);
    WORK.set(Work::default());
    let reply = inspect(project, session, &free).unwrap();
    let work = WORK.get();
    assert_eq!(work.definitions, project.clips.len());
    assert_eq!(work.control_targets, 2);
    assert_eq!(work.routes, 1);
    assert_eq!(work.comparisons, project.presets.len() + 2);

    let current = &preset(&reply, "clean").impact;
    assert_eq!(current.status, ReplacementStatus::Current);
    assert!(!current.has_automation);
    assert!(!current.has_control_links);
    assert!(!current.has_incoming_sidechains);
    let shared = &preset(&reply, "shared").impact;
    assert_eq!(shared.status, ReplacementStatus::Bound);
    assert!(shared.has_automation);
    assert!(!shared.has_control_links);
    assert!(!shared.has_incoming_sidechains);
    let candidate = &preset(&reply, "candidate").impact;
    assert_eq!(candidate.status, ReplacementStatus::Bound);
    assert!(candidate.has_automation);
    assert!(candidate.has_control_links);
    assert!(!candidate.has_incoming_sidechains);
    assert_eq!(
        preset(&reply, "unbound").impact.status,
        ReplacementStatus::Compatible
    );
    assert_eq!(
        reply.create_device_impact.status,
        ReplacementStatus::Compatible
    );

    let placement = project.tracks[1].placements[0].id;
    let linked = request(project, 1, Some(placement), Scope::Linked);
    let reply = inspect(project, session, &linked).unwrap();
    let current = &preset(&reply, "shared").impact;
    assert_eq!(current.status, ReplacementStatus::Current);
    assert!(current.has_automation && current.has_control_links && current.has_incoming_sidechains);
    let bound = &preset(&reply, "unbound").impact;
    assert_eq!(bound.status, ReplacementStatus::Bound);
    assert_eq!(
        bound.reason.as_deref(),
        Some(
            "Has automation, control links, incoming sidechains bound to this instrument or preset."
        ),
    );
    assert_eq!(preset(&reply, "shared").use_count, 1);

    let occurrence = request(project, 1, Some(placement), Scope::Occurrence);
    let reply = inspect(project, session, &occurrence).unwrap();
    let bound = &preset(&reply, "unbound").impact;
    assert_eq!(bound.status, ReplacementStatus::Bound);
    assert!(bound.has_automation && bound.has_control_links);
    assert!(!bound.has_incoming_sidechains);
    assert_eq!(preset(&reply, "shared").use_count, 2);
}
