use oc_dsl::authored::{validation::*, *};

fn syntax(source: &str, code: &str, token: &str) -> Diagnostic {
    let e = parse_document(source).unwrap_err();
    assert_eq!(e.code(), code, "{source}");
    assert_eq!(e.severity(), Severity::Error);
    assert_eq!(e.span.text(source), Some(token));
    assert_eq!(e.subject.supplied, token);
    assert!(!e.hint().is_empty());
    e
}

#[test]
fn lfo_speed() {
    for (fields, token) in [
        ("", "lfo"),
        (", rate: 0Hz", "0Hz"),
        (", rate: 2", "2"),
        (", period: 1s", "1s"),
        (", period: 0q", "0q"),
        (", rate: 1Hz, period: q", "q"),
    ] {
        let error = syntax(
            &format!("@clip wave | automation: master.vol, mode: lfo{fields}\n  @1 80%"),
            "authored.lfo_speed",
            token,
        );
        assert_eq!(error.subject.clip.as_deref(), Some("wave"));
    }
}

#[test]
fn lfo_phase() {
    syntax(
        "@clip wave | automation: master.vol, mode: lfo, rate: 1Hz, phase: 90\n  @1 80%",
        "authored.lfo_phase",
        "90",
    );
}

#[test]
fn lfo_random() {
    for (fields, token) in [
        ("random: fixed", "fixed"),
        ("seed: 42", "42"),
        ("random: occurrence, seed: -1", "-1"),
        ("random: other, seed: 0", "other"),
    ] {
        syntax(
            &format!(
                "@clip wave | automation: master.vol, mode: lfo, period: q, {fields}\n  @1 80%"
            ),
            "authored.lfo_random",
            token,
        );
    }
}

#[test]
fn channels_name_the_entry() {
    for (fragment, token) in [
        (", channel: 17", "17"),
        ("\n    C4 q ch=0", "0"),
        ("\n    cc64 127 ch=19", "19"),
    ] {
        let error = syntax(
            &format!("@clip \"東京\"\n  - keys | preset: p{fragment}"),
            "authored.channel",
            token,
        );
        assert_eq!(error.subject.clip.as_deref(), Some("東京"));
        assert_eq!(error.subject.entry.as_deref(), Some("keys"));
    }
}

#[test]
fn positive_step() {
    for s in ["0", "-1q", "0q", "1s"] {
        syntax(&format!("@clip wave | step: {s}"), "authored.step", s);
    }
}

#[test]
fn required_range() {
    for label in ["clip:", "@clip"] {
        syntax(
            &format!("@track t\n  {label} a"),
            "authored.missing_range",
            "a",
        );
    }
}

#[test]
fn ordered_range() {
    for pass in ["[1 - 1]", "[2 - 1]", "[1s - 0.5s]"] {
        syntax(
            &format!("@track t\n  clip: c {pass}"),
            "authored.range",
            pass,
        );
    }
}

#[test]
fn position_bounds() {
    for token in ["-1", "1/1000001q", "1:2", "5+8th", "1/4"] {
        syntax(
            &format!("@clip c\n  - x | preset: p\n    @{token} C4"),
            "authored.position",
            token,
        );
    }
}

#[test]
fn unique_names_and_entries() {
    for (source, token) in [
        ("@clip c | length: q\n@track t\n  @clip c [0 - 1]", "c"),
        (
            "@kit p\n@preset p | source: builtin",
            "@preset p | source: builtin",
        ),
        ("@clip a\n  - x | preset: p\n  - x | preset: p", "x"),
        ("@clip a\n  - x | preset: p\n  - x.out2\n  - x.out2", "out2"),
        (
            "@track r\n  clip: c [0 - 1], name: first\n@track other\n  clip: c [1 - 2], name: first",
            "clip: c [1 - 2], name: first",
        ),
        (
            "@group g | members: []\n@group g | members: []",
            "@group g | members: []",
        ),
    ] {
        syntax(source, "authored.duplicate", token);
    }
}
