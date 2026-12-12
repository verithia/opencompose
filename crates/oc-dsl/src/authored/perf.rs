//! Run with `cargo test -p oc-dsl --features perf-tests --lib -- authored::perf --nocapture --test-threads=1`.
use super::*;
use std::{
    fmt::Write,
    hint::black_box,
    time::{Duration, Instant},
};

fn session(rows: usize) -> String {
    let mut text =
        String::from("@project \"Session 🎵\"\n  tempo: 120\n@preset p | source: builtin\n");
    for i in 0..rows {
        writeln!(text, "@clip c{i}\n  - lead | preset: p, routes: [master]").unwrap();
        for n in 0..64 {
            writeln!(text, "    @{n}q C4 8th v=100").unwrap();
        }
        writeln!(
            text,
            "@track t{i}\n  clip: c{i} [0 - 64], name: take{i}\n@group g{i} | members: [take{i}]"
        )
        .unwrap();
    }
    text
}

fn median<T>(mut run: impl FnMut() -> T) -> Duration {
    black_box(run());
    let mut samples = [Duration::ZERO; 7];
    for sample in &mut samples {
        let start = Instant::now();
        let result = black_box(run());
        *sample = start.elapsed();
        drop(result);
    }
    samples.sort_unstable();
    samples[samples.len() / 2]
}

struct Timings {
    parse: Duration,
    session: Duration,
    semantic: Duration,
}

fn measure(name: &str, text: &str) -> Timings {
    let doc = parse_document(text).unwrap();
    let p = &doc.project;
    let parse = median(|| parse_document(black_box(text)).unwrap());
    let map =
        median(|| crate::source_map::SourceMap::new(black_box(text), Default::default()).unwrap());
    let session = median(|| black_box(p).check_session().unwrap());
    let findings = validate(&doc);
    assert!(
        findings
            .iter()
            .all(|f| f.severity() == validation::Severity::Warning),
        "unexpected semantic findings: {findings:?}"
    );
    let semantic = median(|| validate(black_box(&doc)));
    let resolve = median(|| black_box(p).resolve_schedule().unwrap());
    let format = median(|| serialize(black_box(p)));
    println!(
        "warm median of 7, {name} / {} bytes: parse+map {parse:?} (map alone {map:?}), resolve schedule {resolve:?}, session checks {session:?}, semantic validation {semantic:?}, format {format:?}",
        text.len()
    );
    Timings {
        parse,
        session,
        semantic,
    }
}

fn generated(rows: usize) -> Timings {
    let text = session(rows);
    let timings = measure(&format!("{rows} tracks / {} notes", rows * 64), &text);
    let session = EditSession::open(&text, Default::default()).unwrap();
    let doc = session.document();
    let p = &doc.project;
    assert_eq!(p.schedule().unwrap().instances.len(), rows);
    let local = median(|| {
        let mut positions = read::LocalPositions::default();
        for clip in &p.clips {
            let ClipContent::Instrument(c) = &clip.content else {
                unreachable!()
            };
            for event in &c.instruments[0].events {
                positions
                    .check(black_box(event.position.as_ref().unwrap()))
                    .unwrap();
            }
        }
    });
    println!("{rows} tracks, local position checks alone {local:?}");
    for (location, at) in [
        ("first", text.find("C4").unwrap()),
        ("last", text.rfind("C4").unwrap()),
    ] {
        let mut edited = text.clone();
        edited.replace_range(at..at + 2, "F#4");
        let edit = median(|| parse_document(black_box(&edited)).unwrap());
        let range = doc
            .source
            .utf16_range(crate::source_map::ByteSpan::checked(&text, at, at + 2).unwrap())
            .unwrap();
        let changed = session.reparse(&edited, range).unwrap();
        assert!(changed.reparsed_block().is_some());
        assert_eq!(
            serialize(&changed.document().project),
            serialize(&super::parse(&edited).unwrap())
        );
        let incremental = median(|| session.reparse(black_box(&edited), range).unwrap());
        println!(
            "{rows} tracks, {location} note full reparse {edit:?}, incremental {incremental:?}"
        );
        if rows == 64 {
            assert!(incremental < edit);
        }
    }
    timings
}

#[test]
fn authored_session_growth() {
    generated(1);
    let medium = generated(16);
    let large = generated(64);
    // Four times the notes, placements and groups share the score growth budget.
    assert!(large.parse <= medium.parse * 10);
    assert!(large.session <= medium.session * 10);
    assert!(large.semantic <= medium.semantic * 10);
}
