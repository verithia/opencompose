use super::*;
fn snapshot(source: &str) -> Vec<String> {
    let line = source.split('\n').next_back().unwrap();
    let position = Position::new(
        source.matches('\n').count() as u32,
        line.encode_utf16().count() as u32,
    );
    complete(source, &oc_dsl::authored::parse(source).ok(), position)
        .into_iter()
        .map(|item| item.label)
        .collect()
}
#[test]
fn canonical_blocks_entries_and_placements() {
    assert_eq!(snapshot("@"), BLOCKS);
    assert_eq!(
        snapshot("@clip a | "),
        ["length:", "color:", "sample:", "automation:"]
    );
    assert_eq!(
        snapshot("@clip a\n  - piano | "),
        ["preset:", "ch:", "transpose:", "vol:", "pan:", "routes:"]
    );
    assert_eq!(
        snapshot("@clip a\n  - drums.out2 | "),
        ["vol:", "pan:", "routes:"]
    );
    assert_eq!(
        snapshot("@track t\n  clip: a ["),
        [
            "0", "5q+3*8th", "1:1", "1:1+8th", "4q+20ms", "2.5s", "250ms"
        ]
    );
    assert!(
        snapshot("@track t\n  clip: a [0 - 4], ")
            .iter()
            .any(|k| k == "x2")
    );
    assert!(
        !snapshot("@track t\n  clip: a [0 - 4], loop: x2, ")
            .iter()
            .any(|k| k == "x2" || k == "loop:")
    );
    assert_eq!(snapshot("@track t\n  "), ["color:", "mute", "clip:"]);
    assert!(snapshot("@track t\n  @clip a [").is_empty());
    assert_eq!(
        snapshot("@clip a | length: q\n@track t\n  @clip hidden [0 - 1]\n  clip: "),
        ["a"]
    );
}

#[test]
fn event_completion_starts_with_a_required_position() {
    let text = "@clip a\n  - keys | preset: p\n    ";
    let anchors = ["@0", "@5q+3*8th", "@4q+20ms", "@2.5s", "@250ms"];
    assert_eq!(snapshot(text), anchors);
    assert!(snapshot(&format!("{text}C4 q ")).is_empty());
    assert_eq!(
        snapshot(&format!("{text}@0 ")),
        ["rest", "cc64", "bend", "pressure", "poly"]
    );
    assert_eq!(
        snapshot(&format!("{text}@0 C4 q ")),
        [
            "ppp",
            "pp",
            "p",
            "mp",
            "mf",
            "f",
            "ff",
            "fff",
            "v=",
            "ch=",
            "articulation=",
            "bend=",
            "expression="
        ]
    );
    assert_eq!(
        snapshot(&format!("{text}@1 bend ")),
        ["1st", "-50ct", "raw="]
    );
    assert_eq!(snapshot(&format!("{text}@0 cc1 ")), ["127", "50%"]);
    assert_eq!(snapshot(&format!("{text}@0 poly 60 40% ")), ["ch="]);
}

#[test]
fn units_source_time_and_lfo_exclusivity() {
    let start = "@clip a | automation: master.vol, mode: lfo, ";
    let keys = snapshot(start);
    assert!(!keys.iter().any(|k| k == "step:"));
    assert!(snapshot("@clip a | step: ").is_empty());
    assert!(keys.iter().any(|k| k == "rate:") && keys.iter().any(|k| k == "period:"));
    for speed in ["period: q", "rate: 2Hz"] {
        let keys = snapshot(&format!("{start}{speed}, "));
        assert!(!keys.iter().any(|k| k == "rate:" || k == "period:"));
    }
    for (key, values) in [
        ("phase", "deg cycles"),
        ("clock", "free transport"),
        ("retrigger", "off note transport"),
        ("random", "fixed occurrence"),
        ("rate", "Hz"),
    ] {
        assert_eq!(
            snapshot(&format!("{start}{key}: ")),
            values.split_whitespace().collect::<Vec<_>>()
        );
    }
    let units = snapshot(&format!("{start}period: "));
    assert!(units.iter().any(|k| k == "32nd") && !units.iter().any(|k| k == "s" || k == "ms"));
    assert!(
        units
            .iter()
            .all(|k| oc_dsl::position::parse_event_duration(k).is_ok())
    );
    assert_eq!(
        snapshot("@clip a | sample: \"x\"\n  gain_envelope:\n    @"),
        ["@2.5s", "@250ms"]
    );
}
#[test]
fn routes_and_addresses_follow_the_receiver() {
    let source = "@bus drum\n  effects:\n    - duck | compression: ratio=2:1\n@bus hall\n  effects:\n    - room | reverb: mix=20%\n";
    let complete = |tail: &str| snapshot(&format!("{source}{tail}"));
    assert_eq!(
        complete("@bus b | routes: ["),
        ["master", "bus(", "clip(", "drum", "hall", "b"]
    );
    assert_eq!(
        complete("@bus b | routes: [drum: {"),
        ["level:", "tap:", "pan:", "layout:", "scope:", "name:"]
    );
    assert_eq!(
        complete("@bus b | routes: [drum: {level: 50%, tap: "),
        ["post", "pre", "pre_fx"]
    );
    assert_eq!(
        complete("@clip a | automation: bus(drum)."),
        ["vol", "pan", "to(", "fx1", "fx(duck)"]
    );
    assert_eq!(complete("@bus b | routes: [drum.fx(duck)."), ["sidechain1"]);
    assert_eq!(complete("@control_source env | from: "), ["clip("]);
    assert_eq!(
        complete("@clip a | automation: "),
        ["clip(", "preset(", "bus(", "master"]
    );
    assert!(complete("// @").is_empty());
}

#[test]
fn output_group_headers_use_numbers_and_addresses_use_output_selectors() {
    let source = "@preset rack | source: builtin\n  effects:\n    ";
    let groups = snapshot(source);
    assert!(groups.contains(&"out(2):".into()));
    assert!(!groups.contains(&"out(out2):".into()));
    let source = format!(
        "{source}out(2):\n      - duck | compression: ratio=2:1\n@clip a | automation: preset(rack).out(out2)."
    );
    assert_eq!(snapshot(&source), ["fx1", "fx(duck)"]);
}

#[test]
fn output_selectors_do_not_own_notes_and_tuplets_keep_event_context() {
    let keys = "@clip a\n  - kit | preset: p\n    ";
    assert_eq!(
        snapshot(&format!("{keys}@0 C4 q3:2 ")),
        snapshot(&format!("{keys}@0 C4 q "))
    );
    assert!(
        !snapshot("@clip a\n  - kit.out2 | pan: 0.1\n    ")
            .iter()
            .any(|s| s == "rest" || s == "@0" || s == "cc64")
    );
}
