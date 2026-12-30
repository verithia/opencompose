use super::*;
use oc_dsl::{
    authored::{ClipOffset, EventKind},
    units::Rational,
};

const SOURCE: &str = concat!(
    "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
    "@clip  riff | length: 4q   // definition header\n",
    "  - v | preset: p\n",
    "    @1 C4 q // original note\n",
    "@track selected\n",
    "  clip: riff [1:1 - 2:1], offset: 0.5q, loop: 9q, name: a // loop comment\n",
    "@track other\n",
    "  clip: riff [4:1 - 5:1], name: b // sibling use",
);

fn velocity(project: &Project, index: usize) -> Option<u8> {
    let ClipContent::Instrument(body) = &project.clips[index].content else {
        panic!("expected an instrument clip");
    };
    let EventKind::Notes { performance, .. } = &body.instruments[0].events[0].kind else {
        panic!("expected a note");
    };
    performance.velocity
}

fn change(project: &mut Project, id: ClipId, ids: &mut Ids) -> Result<(), Issue> {
    let clip = ids.selected_definition_mut(project, id)?;
    let ClipContent::Instrument(body) = &mut clip.content else {
        return Err(target());
    };
    let EventKind::Notes { performance, .. } = &mut body.instruments[0].events[0].kind else {
        return Err(target());
    };
    performance.velocity = Some(54);
    Ok(())
}

fn stage_use(
    base: &Candidate,
    pass: Option<u64>,
    make_unique: bool,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<Option<Staged>, Issue> {
    let project = &base.document.project;
    stage(
        project.clone(),
        base.document.session.as_ref().unwrap(),
        &base.source,
        Request {
            id: project.tracks[0].placements[0].id,
            pass: pass.map(|n| NonZeroU64::new(n).unwrap()),
            make_unique,
        },
        apply,
    )
}

#[test]
fn placement_pass_isolation_retains_source_and_untouched_uses() {
    let base = Candidate::parse(SOURCE.replace('\n', "\r\n")).unwrap();
    let original = &base.document.project;
    let original_id = original.tracks[0].placements[0].id;
    let next = stage_use(&base, Some(2), true, change).unwrap().unwrap();
    let project = &next.candidate.document.project;
    let placements = &project.tracks[0].placements;
    assert_eq!(project.clips.len(), 2);
    assert_eq!(placements.len(), 3);
    assert_eq!(placements[0].id, original_id);
    assert_eq!(placements[0].name.as_deref(), Some("a"));
    assert_eq!(placements[1].id, next.placement);
    assert_eq!(
        next.created_placements,
        [placements[1].id, placements[2].id]
    );
    assert_eq!(next.clip, project.clips[1].id);
    assert!(Shared::ptr_eq(&original.clips[0], &project.clips[0]));
    assert!(Shared::ptr_eq(&original.tracks[1], &project.tracks[1]));
    assert_eq!(velocity(project, 0), None);
    assert_eq!(velocity(project, 1), Some(54));
    let expected = [(0, 4), (4, 8), (8, 9)];
    for (placement, (start, end)) in placements.iter().zip(expected) {
        let q = Rational::from_i128;
        assert_eq!(
            project.placement_window(placement),
            Some((q(start), q(end)))
        );
        assert_eq!(
            placement.offset,
            Some(ClipOffset::Quarters(q(1).checked_div(q(2)).unwrap())),
        );
        let PlacedContent::Shared(reference) = &placement.content else {
            panic!("expected a shared reference");
        };
        let expected = if placement.id == next.placement {
            next.clip
        } else {
            original.clips[0].id
        };
        assert_eq!(reference.id, Some(expected));
    }
    let source = next.candidate.source.as_str();
    assert!(source.contains("    @1 C4 q // original note\r\n"));
    assert_eq!(source.matches("// original note").count(), 2);
    assert!(source.ends_with("v=54 // original note"));
    assert!(source.contains(&format!(
        "@clip  {} | length: 4q   // definition header\r\n",
        project.clips[1].name
    )));
    assert!(source.contains("name: a // loop comment\r\n"));
    assert!(
        source.contains("@track other\r\n  clip: riff [4:1 - 5:1], name: b // sibling use\r\n")
    );
    assert!(!source.ends_with('\n'));
    assert!(!source.replace("\r\n", "").contains('\n'));
}

#[test]
fn placement_pass_isolation_keeps_exact_final_partial_pass() {
    let base = Candidate::parse(SOURCE.to_owned()).unwrap();
    let last = stage_use(&base, Some(3), true, change).unwrap().unwrap();
    let project = &last.candidate.document.project;
    let placements = &project.tracks[0].placements;
    assert_eq!(placements.len(), 2);
    assert_eq!(placements[1].id, last.placement);
    assert_eq!(placements[1].loop_length, None);
    assert_eq!(
        project.placement_window(&placements[1]),
        Some((Rational::from_i128(8), Rational::from_i128(9))),
    );
    assert_eq!(
        project.placement_window(&placements[0]),
        Some((Rational::zero(), Rational::from_i128(8))),
    );
}

#[test]
fn placement_pass_isolation_requires_a_change_permission_and_valid_candidate() {
    let base = Candidate::parse(SOURCE.to_owned()).unwrap();
    for (pass, code) in [
        (Some(2), "clip.isolation_required"),
        (None, "clip.isolation_required"),
        (Some(4), "clip.pass"),
    ] {
        let issue = stage_use(&base, pass, false, change).err().unwrap();
        assert_eq!(issue.code, code);
    }
    for make_unique in [true, false] {
        assert!(
            stage_use(&base, Some(2), make_unique, |_, _, _| Ok(()))
                .unwrap()
                .is_none()
        );
    }
    let invalid = stage_use(&base, Some(2), true, |project, id, ids| {
        let clip = ids.selected_definition_mut(project, id)?;
        let ClipContent::Instrument(body) = &mut clip.content else {
            return Err(target());
        };
        body.instruments[0].preset = "missing".into();
        Ok(())
    });
    assert!(invalid.is_err());
    assert_eq!(base.source.as_str(), SOURCE);
    assert_eq!(base.document.project.clips.len(), 1);
    assert_eq!(base.document.project.tracks[0].placements.len(), 1);
    assert_eq!(velocity(&base.document.project, 0), None);
}

#[test]
fn placement_pass_isolation_refuses_group_membership() {
    let source = format!("{SOURCE}\n@group paired | members: [a, b], link: [range]");
    let base = Candidate::parse(source.clone()).unwrap();
    let issue = stage_use(&base, Some(2), true, change).err().unwrap();
    assert_eq!(issue.code, "clip.operation");
    assert_eq!(base.source.as_str(), source);
    assert_eq!(base.document.project.placement_groups[0].members.len(), 2);
}

#[test]
fn placement_pass_isolation_keeps_source_definition_and_comments() {
    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip riff | length: 4q
  - v | preset: p
    @1 C4 q // note
    // trailing body comment

@track selected
  clip: riff [0 - 4], loop: 8q // placement
  // next placement
  clip: other [8 - 9]
@clip other | length: q
  - v | preset: p
    @0 E4 q"#;
    let base = Candidate::parse(source.to_owned()).unwrap();
    let next = stage_use(&base, Some(2), true, change).unwrap().unwrap();
    let project = &next.candidate.document.project;
    let original = &base.document.project.clips[0];
    assert_eq!(project.clips.len(), 3);
    assert!(Shared::ptr_eq(original, &project.clips[0]));
    assert_eq!(velocity(project, 0), None);
    assert_eq!(velocity(project, 2), Some(54));
    let source = next.candidate.source.as_str();
    assert!(source.contains("// placement\n"));
    assert!(source.contains("    @1 C4 q // note\n    // trailing body comment\n"));
    assert_eq!(source.matches("// placement").count(), 1);
    assert_eq!(source.matches("// note").count(), 2);
    assert_eq!(source.matches("// trailing body comment").count(), 2);
    assert!(source.contains("  // next placement\n  clip: other [8 - 9]\n"));
}
