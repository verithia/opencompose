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

fn elapsed<T>(run: impl FnOnce() -> T) -> Duration {
    let start = Instant::now();
    let result = black_box(run());
    let duration = start.elapsed();
    drop(result);
    duration
}

fn median<T>(mut run: impl FnMut() -> T) -> Duration {
    black_box(run());
    let mut samples = [Duration::ZERO; 7];
    for sample in &mut samples {
        *sample = elapsed(&mut run);
    }
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn measure(name: &str, text: &str) {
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
    let resolve = median(|| {
        black_box(p)
            .resolve_schedule(
                &window::Clock::new(&p.properties()).unwrap(),
                None,
                None,
                None,
                None,
            )
            .unwrap()
    });
    let format = median(|| serialize(black_box(p)));
    let checked = median(|| serialize_checked(black_box(p)).unwrap());
    println!(
        "warm median of 7, {name} / {} bytes: parse+map {parse:?} (map alone {map:?}), resolve schedule {resolve:?}, session checks {session:?}, semantic validation {semantic:?}, format {format:?}, format with readback {checked:?}",
        text.len()
    );
}

#[test]
fn reference_session_stages() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../benchmarks/session-20tracks.ocp");
    let text = std::fs::read_to_string(path).unwrap();
    assert_eq!(parse(&text).unwrap().tracks.len(), 20);
    measure("20-track reference session", &text);
}

fn generated(rows: usize) {
    let text = session(rows);
    measure(&format!("{rows} tracks / {} notes", rows * 64), &text);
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
}

// Keep the two sizes adjacent so a change in CPU load affects both
// measurements. Alternate which size runs first.
fn growth<T>(stage: &str, medium: impl Fn() -> T, large: impl Fn() -> T) {
    black_box(medium());
    black_box(large());
    let mut ratios = [0.0; 7];
    for (i, ratio) in ratios.iter_mut().enumerate() {
        let (a, b) = if i % 2 == 0 {
            (elapsed(&medium), elapsed(&large))
        } else {
            let b = elapsed(&large);
            (elapsed(&medium), b)
        };
        *ratio = b.as_secs_f64() / a.as_secs_f64();
    }
    ratios.sort_by(f64::total_cmp);
    let ratio = ratios[ratios.len() / 2];
    println!("{stage}: 4x entries, median paired time ratio {ratio:.2}");
    assert!(
        ratio <= 10.,
        "{stage} growth exceeded the budget: {ratios:?}"
    );
}

#[test]
fn authored_session_growth() {
    for rows in [1, 16, 64] {
        generated(rows);
    }
    let medium = session(16);
    let large = session(64);
    growth(
        "parse",
        || parse_document(&medium).unwrap(),
        || parse_document(&large).unwrap(),
    );
    let medium = parse_document(&medium).unwrap();
    let large = parse_document(&large).unwrap();
    growth(
        "session",
        || medium.project.check_session().unwrap(),
        || large.project.check_session().unwrap(),
    );
    growth("semantic", || validate(&medium), || validate(&large));
}

fn kit(size: usize) -> String {
    let mut text = String::from("@kit drums\n");
    for n in 0..size {
        writeln!(text, "  pad k{n} | note: 60").unwrap();
    }
    text.push_str("@clip beat\n  - d | preset: drums\n");
    for _ in 0..size {
        writeln!(text, "    k{} q", size - 1).unwrap();
    }
    text
}

fn scoped_routes(size: usize) -> String {
    let mut text = String::from(
        "@preset p | source: builtin\n  effects:\n    - compression: ratio=2:1\n@clip c\n  - x | preset: p\n    @0 C4 q\n@track row\n",
    );
    for n in 0..size {
        writeln!(text, "  clip: c [{n}q - {}q], name: take{n}", n + 1).unwrap();
    }
    for n in 0..size {
        writeln!(
            text,
            "@bus b{n} | routes: [clip(c).x.out(main).fx1.sidechain1: {{scope: placement(take{})}}]",
            size - 1
        ).unwrap();
    }
    text
}

fn kit_outputs(size: usize) -> String {
    let mut text = kit(size);
    for n in 0..size {
        writeln!(text, "  - d.k{n} | routes: []").unwrap();
    }
    text
}

#[test]
fn repeated_validation_lookups() {
    for (case, generate) in [
        ("kit pads and hits", kit as fn(usize) -> String),
        ("placements and scoped routes", scoped_routes),
        ("kit pads, hits and auxiliary outputs", kit_outputs),
    ] {
        let medium = generate(1024);
        let large = generate(4096);
        let medium = parse_document(&medium).unwrap();
        let large = parse_document(&large).unwrap();
        for (size, doc) in [(1024, &medium), (4096, &large)] {
            assert_eq!(validate(doc).first(), None);
            let time = median(|| validate(black_box(doc)));
            println!("warm median of 7, {size} {case}, semantic validation {time:?}");
        }
        growth(case, || validate(&medium), || validate(&large));
    }
}
