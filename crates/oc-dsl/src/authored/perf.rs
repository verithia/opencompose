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
    validate: Duration,
}

fn measure(rows: usize) -> Timings {
    let text = session(rows);
    let doc = parse_document(&text).unwrap();
    let p = &doc.project;
    assert_eq!(p.schedule().unwrap().instances.len(), rows);
    let parse = median(|| parse_document(black_box(&text)).unwrap());
    let map =
        median(|| crate::source_map::SourceMap::new(black_box(&text), Default::default()).unwrap());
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
    let mut edited = text.clone();
    let at = text.rfind("C4").unwrap();
    edited.replace_range(at..at + 2, "F#4");
    let edit = median(|| parse_document(black_box(&edited)).unwrap());
    println!(
        "{rows} tracks, map alone {map:?}, local position checks alone {local:?}, single note full reparse {edit:?}"
    );
    let validate = median(|| black_box(p).check_session().unwrap());
    let resolve = median(|| black_box(p).resolve_schedule().unwrap());
    let format = median(|| serialize(black_box(p)));
    println!(
        "warm median of 7, {rows} tracks / {} notes / {} bytes: parse+map {parse:?}, resolve schedule {resolve:?}, validate session {validate:?}, format {format:?}",
        rows * 64,
        text.len()
    );
    Timings { parse, validate }
}

#[test]
fn authored_session_growth() {
    measure(1);
    let medium = measure(16);
    let large = measure(64);
    // Four times the notes, placements and groups share the score growth budget.
    assert!(large.parse <= medium.parse * 10);
    assert!(large.validate <= medium.validate * 10);
}
