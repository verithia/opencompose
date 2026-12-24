//! Incremental preparation against a complete rebuild. Seeded random edit
//! sequences run over the examples and a generated session. After every
//! edit, the shared, proof-reusing and fragment-reusing path must equal a
//! deep copy prepared from nothing: project, identity watermark, canonical
//! text, findings and the lowered score or its error. Earlier snapshots must
//! stay untouched by copy-on-write edits.
use oc_dsl::{
    authored::{
        lowering::{Checked, Prepared},
        ops::*,
        *,
    },
    position::Position,
    probe,
    units::Rational,
};
use std::fmt::Write;

const STEPS: usize = 200;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn generated(rows: usize) -> String {
    let mut text = String::from(
        "@project \"Parity\"\n  tempo: 120\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n\
         @preset q | source: builtin\n@bus drum | routes: [room: {level: -2dB}, master]\n@bus room\n\
         @clip shared\n  - lead | preset: p, routes: [drum]\n",
    );
    for n in 0..8 {
        writeln!(text, "    @{n}q E4 8th v=90").unwrap();
    }
    text.push_str(
        "@clip hit | sample: \"hit.wav\", speed: 1.25\n\
         @clip dormant\n  - lead | preset: q\n    C4 q\n\
         @clip fade | automation: clip(dormant).lead.mix.vol\n  @0 50%\n  @2 25%\n",
    );
    for i in 0..rows {
        writeln!(
            text,
            "@clip c{i}\n  - lead | preset: p\n  - bass | preset: q"
        )
        .unwrap();
        for n in 0..8 {
            writeln!(text, "    @{n}q C3 8th v=100").unwrap();
        }
        writeln!(text, "@track t{i}\n  clip: c{i} [0 - 16], name: take{i}").unwrap();
    }
    text.push_str(
        "@track shared_row\n  clip: shared [0 - 8], name: s0\n  clip: shared [8 - 16], name: s1\n\
         @track samples\n  clip: hit [0 - 2], name: h0\n\
         @track lanes\n  clip: fade [0 - 4], name: f0\n  clip: dormant [0 - 4], name: d0, mute\n",
    );
    text
}

fn fixtures() -> Vec<(String, Project)> {
    let mut list = vec![("generated".to_owned(), parse(&generated(12)).unwrap())];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "ocp"))
        .collect();
    paths.sort();
    for path in paths {
        let text = std::fs::read_to_string(&path).unwrap();
        if let Ok(project) = parse(&text) {
            list.push((path.file_name().unwrap().to_string_lossy().into(), project));
        }
    }
    assert!(list.len() > 1, "no authored examples");
    list
}

fn placements(p: &Project) -> Vec<(TrackId, PlacementId)> {
    p.tracks
        .iter()
        .flat_map(|row| row.placements.iter().map(move |pl| (row.id, pl.id)))
        .collect()
}

fn at(quarters: usize) -> Position {
    Position::from_quarters(Rational::from_i128(quarters as i128))
}

/// One random edit. `None` when the editor refuses it or nothing applies.
fn edit(p: &Project, rng: &mut Rng) -> Option<Project> {
    let all = placements(p);
    let tracks: Vec<_> = p.tracks.iter().map(|row| row.id).collect();
    let pick = |rng: &mut Rng| all.get(rng.below(all.len())).copied();
    let typed = |edit: Edit| {
        let editor = Editor::new(p.clone(), 1).ok()?;
        let mut gesture = editor.begin();
        gesture.push(edit).ok()?;
        editor.preview(&gesture).ok()
    };
    let mut next = p.clone();
    match rng.below(12) {
        0 | 1 => {
            let (_, id) = pick(rng)?;
            typed(Edit::Move {
                id,
                to: *tracks.get(rng.below(tracks.len()))?,
                start: at(rng.below(48)),
                scope: Scope::Single,
            })
        }
        2 => {
            let (_, id) = pick(rng)?;
            let boundary = if rng.below(2) == 0 {
                Boundary::Start(at(rng.below(16)))
            } else {
                Boundary::End(at(1 + rng.below(24)))
            };
            typed(Edit::TrimBoundary { id, boundary })
        }
        3 => {
            let (_, id) = pick(rng)?;
            let placement = next.placement_mut(id)?;
            placement.muted = !placement.muted;
            Some(next)
        }
        4 => {
            let row = rng.below(next.tracks.len());
            let track = next.tracks.get_mut(row)?.make_mut();
            track.muted = !track.muted;
            Some(next)
        }
        5 => {
            let ids: Vec<_> = next
                .definitions()
                .filter(|c| matches!(c.content, ClipContent::Instrument(_)))
                .map(|c| c.id)
                .collect();
            let id = *ids.get(rng.below(ids.len()))?;
            let ClipContent::Instrument(body) = &mut next.definition_mut(id)?.content else {
                return None;
            };
            let parts = body.instruments.len();
            let part = body.instruments.get_mut(rng.below(parts))?;
            let len = part.events.len();
            let event = part.events.get_mut(rng.below(len))?;
            match &mut event.kind {
                EventKind::Notes { performance, .. } | EventKind::Hits { performance, .. } => {
                    performance.velocity = Some(20 + rng.below(100) as u8);
                }
                _ => return None,
            }
            Some(next)
        }
        6 => {
            let ids: Vec<_> = next
                .definitions()
                .filter(|c| matches!(c.content, ClipContent::Sample(_)))
                .map(|c| c.id)
                .collect();
            let id = *ids.get(rng.below(ids.len()))?;
            let ClipContent::Sample(sample) = &mut next.definition_mut(id)?.content else {
                return None;
            };
            sample.speed = Some([0.5, 1.0, 1.5, 2.0][rng.below(4)]);
            Some(next)
        }
        7 => {
            let bus = next.buses.get_mut(rng.below(p.buses.len()))?.make_mut();
            bus.mix.gain = Some(Level::Db(-(rng.below(24) as f64)));
            Some(next)
        }
        8 => {
            // Tempo moves second-based offsets; swing moves every swung event.
            match rng.below(3) {
                0 => next.clock.tempo = Some([90.0, 120.0, 133.0][rng.below(3)]),
                1 => next.clock.swing = [None, None, None, Some(56.0)][rng.below(4)],
                _ => {
                    let (_, id) = pick(rng)?;
                    let half = oc_dsl::units::ExactDecimal::parse_decimal("0.5").ok()?;
                    return typed(Edit::Slip {
                        id,
                        offset: Some(ClipOffset::Seconds(half)),
                    });
                }
            }
            Some(next)
        }
        9 => {
            let (_, id) = pick(rng)?;
            typed(Edit::Duplicate {
                id,
                delta: Rational::from_i128(16 + rng.below(16) as i128),
                scope: Scope::Single,
            })
        }
        10 => {
            let preset = next.presets.get_mut(rng.below(p.presets.len()))?.make_mut();
            preset.bend_range = Some((1 + rng.below(12)) as f64);
            Some(next)
        }
        _ => {
            let (_, id) = pick(rng)?;
            typed(Edit::Split {
                id,
                at: at(1 + rng.below(12)),
                right_name: None,
            })
        }
    }
}

/// A copy that shares nothing with the edited lineage.
fn rebuilt(project: &Project) -> Project {
    let mut copy: Project = serde_json::from_value(serde_json::to_value(project).unwrap()).unwrap();
    copy.length_spellings = project.length_spellings.clone();
    copy
}

fn outcome(score: &Result<oc_dsl::ast::Project, lowering::LowerError>) -> String {
    match score {
        Ok(score) => format!("{score:?}"),
        Err(error) => format!("error {error:?}"),
    }
}

fn run(name: &str, start: Project, seed: u64) -> Totals {
    let mut rng = Rng(seed);
    let first = Checked::new(start).unwrap().prepare();
    let (mut project, mut proof) = (first.project, first.proof);
    let (mut reused, mut full) = (0, 0);
    let mut accepted = 0;
    let mut playable = 0;
    for step in 0..STEPS {
        let before = serialize(&project);
        let Some(next) = edit(&project, &mut rng) else {
            continue;
        };
        assert_eq!(
            serialize(&project),
            before,
            "{name} step {step} wrote through a share"
        );
        let Ok(checked) = Checked::new(next.clone()) else {
            continue;
        };
        accepted += 1;
        let scope = probe::scope();
        let Prepared {
            project: incremental,
            score,
            proof: next_proof,
        } = checked.reusing(Some(&proof)).prepare();
        let measured = scope.take();
        if probe::ENABLED {
            assert_eq!(
                measured.lowerings, 1,
                "{name} step {step} lowered more than once"
            );
        }
        reused += measured.fragments;
        // Only the test owns the independent full pass. Count it separately
        // from the edit, including when the candidate failed to lower.
        let mut reference = rebuilt(&next);
        let expected = reference.prepare_playback();
        let rebuilt_work = scope.take();
        if probe::ENABLED {
            assert_eq!(rebuilt_work.lowerings, 1, "{name} step {step} reference");
        }
        full += rebuilt_work.fragments;
        assert_eq!(outcome(&score), outcome(&expected), "{name} step {step}");
        playable += usize::from(score.is_ok());
        assert_eq!(incremental, reference, "{name} step {step}");
        assert_eq!(
            incremental.identity_high_water, reference.identity_high_water,
            "{name} step {step}"
        );
        assert_eq!(
            serialize(&incremental),
            serialize(&reference),
            "{name} step {step}"
        );
        assert_eq!(
            format!("{:?}", incremental.validate()),
            format!("{:?}", reference.validate()),
            "{name} step {step}"
        );
        if let (Ok(old), Ok(new)) = (&expected, &score) {
            assert!(lowering::ScoreDelta::between(old, new).is_empty());
        }
        project = incremental;
        proof = next_proof;
    }
    assert!(
        accepted > STEPS / 4,
        "{name}: only {accepted} edits applied"
    );
    assert!(playable > 0, "{name}: no edit lowered");
    Totals {
        reused,
        full,
        accepted,
        playable,
    }
}

#[derive(Default)]
struct Totals {
    reused: usize,
    full: usize,
    accepted: usize,
    playable: usize,
}

#[test]
fn random_edit_sequences_prepare_like_a_complete_rebuild() {
    let mut totals = Totals::default();
    for (i, (name, project)) in fixtures().into_iter().enumerate() {
        let run = run(&name, project, 0x9E37_79B9_7F4A_7C15 ^ (i as u64 + 1));
        totals.reused += run.reused;
        totals.full += run.full;
        totals.accepted += run.accepted;
        totals.playable += run.playable;
    }
    // Some examples name unavailable devices; most edits must still lower.
    assert!(totals.playable * 2 > totals.accepted);
    if probe::ENABLED {
        // Most edits touch one performance; clock edits rebuild them all.
        let Totals { reused, full, .. } = totals;
        assert!(
            reused * 3 < full,
            "reused path built {reused} of {full} performances"
        );
    }
}

#[test]
fn a_score_delta_names_only_what_an_edit_changed() {
    use lowering::ScoreDelta;
    let source = "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  effects:\n    - compression: ratio=2:1\n@bus room | routes: [master]\n@clip a\n  - x | preset: p, routes: [room]\n    C4 q\n@clip b\n  - y | preset: p, vol: -3dB\n    E4 q\n@track one\n  clip: a [0 - 4], name: first\n@track two\n  clip: b [0 - 4], name: second\n";
    let base = parse(source).unwrap();
    let lower = |p: &Project| p.clone().prepare_playback().unwrap();
    let before = lower(&base);
    let name = |n: usize| before.tracks[n].name.clone();
    assert!(ScoreDelta::between(&before, &before).is_empty());

    let mut moved = base.clone();
    moved.tracks[0].make_mut().placements[0].pass.start =
        Position::from_quarters(Rational::from_i128(1));
    moved.tracks[0].make_mut().placements[0].pass.end =
        Position::from_quarters(Rational::from_i128(5));
    let delta = ScoreDelta::between(&before, &lower(&moved));
    assert_eq!(delta.changed, [name(0)]);
    assert!(delta.added.is_empty() && delta.removed.is_empty() && delta.mix.is_empty());

    let mut muted = base.clone();
    muted.tracks[1].make_mut().muted = true;
    let after = lower(&muted);
    let delta = ScoreDelta::between(&before, &after);
    assert_eq!(delta.removed, [name(1)]);
    assert_eq!(ScoreDelta::between(&after, &before).added, [name(1)]);

    let mut louder = base.clone();
    let ClipContent::Instrument(body) = &mut louder.clips[1].make_mut().content else {
        panic!()
    };
    body.instruments[0].main_mix.as_mut().unwrap().gain = Some(Level::Db(-9.0));
    // An instrument output's level lives on its output node.
    let delta = ScoreDelta::between(&before, &lower(&louder));
    assert!(
        delta.buses && delta.changed.is_empty() && delta.mix.is_empty(),
        "{delta:?}"
    );

    let mut fader = before.clone();
    fader.tracks[1].mix.volume_db -= 6.0;
    let delta = ScoreDelta::between(&before, &fader);
    assert_eq!(delta.mix, [name(1)]);
    assert!(delta.changed.is_empty() && delta.chains.is_empty() && !delta.buses);
    let mut chain = fader.clone();
    chain.tracks[1].effects.clear();
    chain.tracks[1]
        .effects
        .push(before.buses[0].effects.first().cloned().unwrap_or_else(|| {
            oc_dsl::authored::lowering::insert_for_inspection(&base.presets[0].effects[0].chain[0])
                .unwrap()
        }));
    assert_eq!(ScoreDelta::between(&before, &chain).chains, [name(1)]);
    let mut preset = before.clone();
    preset.presets[1].bend_range = Some(7.0);
    assert_eq!(ScoreDelta::between(&before, &preset).changed, [name(1)]);

    let mut bus = base.clone();
    bus.buses[0].make_mut().mix.gain = Some(Level::Db(-6.0));
    let delta = ScoreDelta::between(&before, &lower(&bus));
    assert!(
        delta.buses && delta.changed.is_empty() && delta.mix.is_empty(),
        "{delta:?}"
    );

    let mut tempo = base.clone();
    tempo.clock.tempo = Some(90.0);
    assert!(ScoreDelta::between(&before, &lower(&tempo)).global);
}

/// One random edit of a lowered score, including edits that make another
/// track's checks fail without touching that track.
fn score_edit(score: &mut oc_dsl::ast::Project, rng: &mut Rng) {
    let tracks = score.tracks.len();
    let bus = |rng: &mut Rng| ["room", "drum", "ghost", "master"][rng.below(4)].to_owned();
    match rng.below(16) {
        0..=8 => {
            let Some(track) = score.tracks.get_mut(rng.below(tracks)) else {
                return;
            };
            let Some(phrase) = track.phrases.first_mut() else {
                return;
            };
            let len = phrase.events.len();
            if let Some(event) = phrase.events.get_mut(rng.below(len)) {
                match rng.below(3) {
                    0 => event.velocity = Some([0, 64, 100, 127, 90, 70][rng.below(6)]),
                    1 => event.start_beat = [-1.0, 0.0, 2.5, 3.0][rng.below(4)],
                    _ => event.pitch_bend = [None, Some(0.5), Some(99.0)][rng.below(3)],
                }
            }
        }
        9 => {
            let count = score.buses.len();
            if let Some(b) = score.buses.get_mut(rng.below(count)) {
                match rng.below(3) {
                    0 => b.name = bus(rng),
                    1 => b.effects.clear(),
                    _ => b.volume_db -= 1.0,
                }
            } else if let Some(master) = &mut score.master {
                master.effects.clear();
            }
        }
        10 => {
            let count = score.presets.len();
            if count > 0 {
                let preset = &mut score.presets[rng.below(count)];
                if rng.below(2) == 0 {
                    preset.name.push('x');
                } else {
                    preset.bend_range = [None, Some(2.0), Some(-1.0)][rng.below(3)];
                }
            }
        }
        11 => {
            score.properties.time_signature.numerator = [2, 3, 4, 0][rng.below(4)];
            score.properties.tempo = [60.0, 120.0, 90.0, 0.0][rng.below(4)];
        }
        12 => {
            if let Some(track) = score.tracks.get_mut(rng.below(tracks)) {
                track.mix.output = [None, Some(bus(rng))][rng.below(2)].clone();
            }
        }
        13 => {
            if let Some(track) = score.tracks.get_mut(rng.below(tracks)) {
                track.name.push('y');
            }
        }
        14 => {
            if tracks > 1 {
                score.tracks.swap(rng.below(tracks), rng.below(tracks));
            }
        }
        _ => {
            if let Some(track) = score.tracks.get_mut(rng.below(tracks)) {
                track.preset = [None, Some("missing".to_owned())][rng.below(2)].clone();
            }
        }
    }
}

#[test]
fn scoped_score_validation_matches_a_full_pass_after_random_edits() {
    use oc_dsl::validator::ScoreValidation;
    let (mut units, mut full_units, mut failing) = (0, 0, 0);
    // A score whose track checks resolve a bus insert through a send. Such a
    // send is refused for playback, so its track is always checked again.
    let sends = oc_dsl::parse(
        "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n\
         @track t | instrument: synth/lead_square\n  mix: | send(bus(glue).fx(duck).sidechain1: 25%)\n  @phrase a [1:1 - 2:1]\n    C4 q\n\
         @track u | instrument: synth/lead_square\n  @phrase b [1:1 - 2:1]\n    E4 q\n",
    )
    .unwrap();
    assert!(oc_dsl::validate(&sends).is_err());
    let scores = fixtures()
        .into_iter()
        .filter_map(|(name, mut project)| Some((name, project.prepare_playback().ok()?)))
        .chain([("sends".to_owned(), sends)]);
    for (i, (name, mut score)) in scores.enumerate() {
        let mut rng = Rng(0xD1B5_4A32_D192_ED03 ^ (i as u64 + 1));
        let mut cache = ScoreValidation::default();
        for step in 0..STEPS {
            score_edit(&mut score, &mut rng);
            let scope = probe::scope();
            let (scoped, next) = cache.validate(&score);
            units += scope.take().score_units;
            let full = oc_dsl::validate(&score);
            full_units += scope.take().score_units;
            failing += usize::from(full.is_err());
            assert_eq!(
                format!("{scoped:?}"),
                format!("{full:?}"),
                "{name} step {step}"
            );
            cache = next;
        }
    }
    assert!(
        failing > STEPS,
        "too few refused scores to compare: {failing}"
    );
    if probe::ENABLED {
        // Small examples, global edits and refused scores check everything again.
        assert!(
            units < full_units,
            "scoped checks {units} of {full_units} tracks"
        );
    }
}

#[test]
fn a_note_edit_checks_one_score_track_and_a_global_edit_checks_all() {
    use oc_dsl::validator::ScoreValidation;
    let mut score = parse(&generated(12)).unwrap().prepare_playback().unwrap();
    let tracks = score.tracks.len();
    let notes: Vec<_> = (0..tracks)
        .filter(|&i| {
            score.tracks[i]
                .phrases
                .first()
                .is_some_and(|p| !p.events.is_empty())
        })
        .collect();
    let (a, b) = (notes[1], notes[2]);
    let (first, cache) = ScoreValidation::default().validate(&score);
    assert!(first.is_ok());
    let scope = probe::scope();
    score.tracks[a].phrases[0].events[0].velocity = Some(64);
    let (result, cache) = cache.validate(&score);
    let local = scope.take().score_units;
    score.presets[0].bend_range = Some(3.0);
    let (_, cache) = cache.validate(&score);
    let global = scope.take().score_units;
    score.tracks[b].phrases[0].events[0].velocity = Some(0);
    let (refused, cache) = cache.validate(&score);
    let failing = scope.take().score_units;
    let (again, _) = cache.validate(&score);
    let repeated = scope.take().score_units;
    assert!(result.is_ok());
    assert_eq!(
        format!("{refused:?}"),
        format!("{:?}", oc_dsl::validate(&score))
    );
    assert_eq!(format!("{again:?}"), format!("{refused:?}"));
    if probe::ENABLED {
        assert_eq!((local, global, failing), (1, tracks, 1));
        // A refused score cannot establish that any track is clean.
        assert_eq!(repeated, tracks);
    }
}

#[test]
fn removing_a_performance_retains_only_independent_validations() {
    use oc_dsl::validator::ScoreValidation;
    let mut score = parse(&generated(12)).unwrap().prepare_playback().unwrap();
    let (result, cache) = ScoreValidation::default().validate(&score);
    result.unwrap();
    let removed = score.tracks.remove(0).preset.unwrap();
    score.presets.retain(|p| p.name != removed);
    let scope = probe::scope();
    let (result, _) = cache.validate(&score);
    let checked = scope.take().score_units;
    assert_eq!(
        format!("{result:?}"),
        format!("{:?}", oc_dsl::validate(&score))
    );
    result.unwrap();
    if probe::ENABLED {
        assert!(checked < score.tracks.len(), "{checked}");
    }
    let missing = score.tracks[0].preset.as_ref().unwrap();
    score.presets.retain(|p| &p.name != missing);
    let (refused, _) = cache.validate(&score);
    assert!(refused.is_err());
    assert_eq!(
        format!("{refused:?}"),
        format!("{:?}", oc_dsl::validate(&score))
    );
}

#[test]
fn scoped_score_validation_checks_tracks_with_previously_suppressed_errors() {
    use oc_dsl::{error::ValidationError, validator::ScoreValidation};

    let mut score = oc_dsl::parse(
        r#"@ocp "0.1.0"
@project "Pattern swell"
  tempo: 120
  time_signature: 4/4
@pattern line | instrument: strings/violin
  events:
    @0 C4 w pp
    @2.0 cresc
    @2 E4 w
    @4 G4 w f
@track first | instrument: strings/violin
  clip: line [1:1 - 3:1]
@track second | instrument: strings/violin
  clip: line [1:1 - 3:1]
"#,
    )
    .unwrap();
    oc_dsl::validate(&score).unwrap();

    // Both slips put the hairpin just below a subdivision boundary. Only the
    // first error is reported because the two expansions have the same cause.
    for track in &mut score.tracks {
        track.pattern_clip_mut(0).unwrap().offset_quarters = 0.000001;
    }
    let (first, cache) = ScoreValidation::default().validate(&score);
    let errors = first.unwrap_err();
    assert!(matches!(
        errors.as_slice(),
        [ValidationError::InvalidValue { field, .. }] if field == "track 'first'.patterns.hairpins"
    ));

    score.tracks[0].pattern_clip_mut(0).unwrap().offset_quarters = 0.0;
    let full = oc_dsl::validate(&score).unwrap_err();
    assert!(matches!(
        full.as_slice(),
        [ValidationError::InvalidValue { field, .. }] if field == "track 'second'.patterns.hairpins"
    ));
    let (scoped, _) = cache.validate(&score);
    assert_eq!(format!("{:?}", scoped.unwrap_err()), format!("{full:?}"));
}

#[test]
fn moving_one_placement_rechecks_only_its_performance() {
    use probe::Stage;
    let first = Checked::new(parse(&generated(12)).unwrap())
        .unwrap()
        .prepare();
    first.score.unwrap();
    let mut next = first.project;
    let row = next
        .tracks
        .iter_mut()
        .find(|t| t.name == "shared_row")
        .unwrap();
    let pass = &mut row.make_mut().placements[1].pass;
    pass.start = at(10);
    pass.end = at(18);
    let checked = Checked::new(next).unwrap();
    let scope = probe::scope();
    let moved = checked.reusing(Some(&first.proof)).prepare();
    if probe::ENABLED {
        assert_eq!(scope.work(Stage::InferredExtent), 0);
        assert_eq!(scope.work(Stage::Ownership), 1);
        assert_eq!(scope.counts().fragments, 1);
    }
    assert_eq!(
        moved.score.unwrap(),
        rebuilt(&moved.project).prepare_playback().unwrap()
    );

    let mut next = moved.project;
    let clip = next.clips.iter_mut().find(|c| c.name == "shared").unwrap();
    let ClipContent::Instrument(body) = &mut clip.make_mut().content else {
        unreachable!()
    };
    body.instruments[0].events.pop();
    let checked = Checked::new(next).unwrap();
    scope.take();
    let edited = checked.reusing(Some(&moved.proof)).prepare();
    if probe::ENABLED {
        assert_eq!(scope.work(Stage::InferredExtent), 1);
        assert_eq!(scope.work(Stage::Ownership), 2);
    }
    assert_eq!(
        edited.score.unwrap(),
        rebuilt(&edited.project).prepare_playback().unwrap()
    );
}

#[test]
fn cached_performance_still_checks_a_new_wheel_lane_and_repeats_failures() {
    let text = "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip a\n  - x | preset: p\n    @0 A4 h bend=1st\n@clip lane | automation: clip(a).x.pitch_bend, hold\n  @0 2st curve=stairs\n  @2 2st\n@track t\n  clip: a [0 - 4]\n  clip: lane [0 - 2], mute";
    let first = Checked::new(parse(text).unwrap()).unwrap().prepare();
    first.score.unwrap();
    let mut next = first.project;
    next.tracks[0].make_mut().placements[1].muted = false;
    let expected = rebuilt(&next).prepare_playback();
    assert!(expected.is_err());
    let mut proof = first.proof;
    for _ in 0..2 {
        let checked = Checked::new(next.clone()).unwrap();
        let scope = probe::scope();
        let edited = checked.reusing(Some(&proof)).prepare();
        if probe::ENABLED {
            assert_eq!(scope.counts().fragments, 0);
            assert_eq!(scope.work(probe::Stage::Ownership), 1);
        }
        assert_eq!(outcome(&edited.score), outcome(&expected));
        proof = edited.proof;
    }
}
