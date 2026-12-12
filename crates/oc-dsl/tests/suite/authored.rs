//! The authored reader has its own language boundary.
use oc_dsl::authored::*;
use oc_dsl::units::Rational;

#[test]
fn removed_owners_are_located_even_in_aliases() {
    for field in [
        "preset",
        "instrument",
        "engine",
        "channel",
        "port",
        "pair",
        "mix",
        "effects",
        "route",
        "send",
        "output",
        "performance",
        "engine_params",
        "gain_automation",
        "playlist_lane",
        "solo",
    ] {
        let item = match field {
            "send" => "send(room: 50%)".into(),
            "output" => "output=main".into(),
            _ => format!("{field}: old"),
        };
        for owner in ["@track", "@clip", "@pattern", "@phrase"] {
            for sep in [" | ", "\n  "] {
                removed(&format!("{owner} \"🌃\"{sep}{item}"), field);
            }
        }
    }
    for keyword in [
        "@audio_clip",
        "@vocal_tune",
        "@vocal_harmony",
        "@automation",
        "@gain_automation",
    ] {
        removed(&format!("{keyword} old"), keyword);
    }
    for (text, field) in [
        ("@track t | automation: old", "automation"),
        ("@project | playlist_rows: []", "playlist_rows"),
        ("@section a [0 - 1] | repeat: 2", "repeat"),
        ("@track t\n  clip: a [0 - 1], id: test", "id"),
        ("@track t\n  @phrase p [0 - 1] | preset: x", "preset"),
        ("@track t\n  effects:\n    - gain: gain=1dB", "effects"),
        ("@pattern p\n  events:\n    C4 q", "events"),
        ("@clip c | sample: \"a\", fade_in: 2ms", "fade_in"),
    ] {
        removed(text, field)
    }
}

fn removed(text: &str, field: &str) {
    let err = parse(text).unwrap_err();
    assert!(
        matches!(err.kind,DiagnosticKind::Removed{ref spelling,replacement} if spelling==field&&!replacement.is_empty()),
        "{text} {err:?}"
    );
    assert_eq!(err.span.text(text), Some(field), "{text}");
}

#[test]
fn spans_comments_utf16_and_limits() {
    let text = "// title\r\n@track \"🌃 // B\" // row\r\n  clip: c [1 - 2], x3";
    let doc = parse_document(text).unwrap();
    let source = doc.source;
    assert_eq!(source.comments.len(), 2);
    assert_eq!(source.comments[1].text(text), Some("// row"));
    let row = &source.blocks[0];
    assert_eq!(row.children[0].span.text(text), Some("clip: c [1 - 2], x3"));
    let range = source.utf16_range(row.span).unwrap();
    assert_eq!(range.end.line, 1);
    assert_eq!(
        range.end.character as usize,
        row.text.encode_utf16().count()
    );
    let limits = oc_dsl::source_map::SourceLimits {
        max_parse_depth: 1,
        ..Default::default()
    };
    assert_eq!(
        parse_with_limits(text, limits).unwrap_err().kind,
        DiagnosticKind::Limit
    );
    assert_eq!(
        parse("@track x | color: \"🎶").unwrap_err().kind,
        DiagnosticKind::Delimiter
    );
}

#[test]
fn parameter_names_depend_on_owner_in_json() {
    let p=parse("@preset tone | source: builtin\n  effects:\n    - chorus: mix=55%\n@clip echo | automation: preset(tone).out(main).fx1.mix\n  @2 50%").unwrap();
    let json = serde_json::to_string(&p).unwrap();
    assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), p);
    assert!(
        serde_json::from_str::<oc_dsl::address::Address>(
            r#"{"ClipParameter":{"clip":"a","instrument":"b","parameter":{"SchemaPath":["mix"]}}}"#
        )
        .is_err()
    );
}

#[test]
fn exact_extent_tracks_the_latest_end_per_instrument() {
    for (events, end) in [
        ("C4 h\n    @0 E4 q\n    rest q~h", 4),
        ("[kick tom] h\n    snare", 3),
        ("C4 w\n    @0 D4 q\n    @8 cc66 127", 4),
    ] {
        let p = parse(&format!(
            "@clip c\n  - a | preset: p\n    {events}\n  - b | preset: p\n    D4 h"
        ))
        .unwrap();
        assert_eq!(
            p.clips[0].extent().unwrap(),
            Extent::Musical(Rational::from_i128(end))
        );
    }
}
