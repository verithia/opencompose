use super::*;
fn hover(source: &str, needle: &str) -> String {
    let offset = source.rfind(needle).unwrap();
    let position = crate::position::location(source, offset).unwrap();
    let project = oc_dsl::authored::parse(source).unwrap();
    let hover = hover_info(source, &Some(project), position).unwrap();
    let HoverContents::Markup(contents) = hover.contents else {
        panic!()
    };
    contents.value
}
#[test]
fn positions_and_units_reuse_the_owning_clock() {
    let source = "@project | time_signature: 6/8\n@marker drop @2:1\n@clip a\n  - keys | preset: p\n    @5q+3*8th D4 q.\n";
    assert_eq!(
        hover(source, "@2:1"),
        "Position `@2:1` = 3q from project start"
    );
    assert_eq!(
        hover(source, "@5q"),
        "Position `@5q+3*8th` = 13/2q from clip start"
    );
    assert_eq!(hover(source, "q."), "Musical duration `q.` = 3/2q");
    assert_eq!(
        hover(
            "@clip a | sample: \"v.wav\"\n  gain_envelope:\n    @2s -3dB",
            "@2s"
        ),
        "Original-file time `@2s`"
    );
}
#[test]
fn declaration_and_output_hover_respect_separate_ports() {
    let source = "@clip drums | length: 4q\n  - kit | preset: p, vol: 0dB\n  - kit.kick | vol: -1dB\n  - kit.out2 | pan: 0.1";
    assert!(hover(source, "kit |").contains("Main (output 1) also plays alongside kick, out2"));
    assert!(hover(source, "kit.kick").contains("output `kick`, index supplied by the device"));
    assert!(hover(source, "kit.out2").contains("output 2 (out2)"));
    assert!(!hover(&source.replace(", vol: 0dB", ""), "kit |").contains("Main"));
}
#[test]
fn labelled_and_positional_effect_hover_bind_the_same_id() {
    let source = "@bus hall\n  effects:\n    - duck | compression: ratio=2:1\n@clip a | automation: bus(hall).fx(duck).ratio, length: 4q";
    let effect = hover(source, "duck |");
    assert!(effect.starts_with("fx1 / fx(duck) — compression (effect ID "));
    assert!(hover(source, "bus(hall)").ends_with(&effect));
    assert!(hover(&source.replace("fx(duck)", "fx1"), "bus(hall)").ends_with(&effect));
    let native = "@preset keys | source: vst3, plugin: \"id\"\n@clip a | automation: preset(keys).\"My Cutoff\"#41, length: 4q";
    assert!(hover(native, "Cutoff").ends_with("native parameter ID 41"));
}
#[test]
fn pitch_and_dynamics_use_the_dsl_domains() {
    for (token, midi) in [("C-1", 0), ("Bb-1", 10), ("G9", 127)] {
        assert!(
            hover(
                &format!("@clip a\n  - keys | preset: p\n    @0 {token} q"),
                token
            )
            .ends_with(&format!("MIDI {midi}"))
        );
    }
    for token in ["A9", "Cb-1", "C-2"] {
        assert!(hover_info(token, &None, Position::default()).is_none());
    }
    for token in ["ppp", "pp", "p", "mp", "mf", "f", "ff", "fff"] {
        let velocity = Dynamics::from_token(token).unwrap().to_velocity();
        assert!(
            hover(
                &format!("@clip a\n  - keys | preset: piano\n    @0 C4 q {token}"),
                token
            )
            .ends_with(&format!("velocity {velocity} / 127"))
        );
    }
}

#[test]
fn sidechain_and_indexed_effect_group_use_their_own_receivers() {
    let source = "@bus hall\n  effects:\n    - duck | compression: ratio=2:1\n@bus stem | routes: [hall.fx(duck).sidechain1]";
    let route = hover(source, "hall.fx");
    assert!(route.contains(&hover(source, "duck |")));
    assert!(route.ends_with("auxiliary input 1"));
    let source = "@preset rack | source: builtin\n  effects:\n    out(2):\n      - duck | compression: ratio=2:1\n@clip a | automation: preset(rack).out(out2).fx(duck).ratio, length: 4q";
    assert!(hover(source, "preset(rack)").ends_with(&hover(source, "duck |")));
}

#[test]
fn preset_field_resolves_to_the_named_preset_even_when_a_bus_shares_its_name() {
    let source = "@bus keys\n@preset keys | source: soundfont\n@clip figure\n  - entry | preset: keys\n    @0 C4 q";
    let project = oc_dsl::authored::parse(source).unwrap();
    assert_eq!(
        hover(source, "keys"),
        format!("Preset `keys` (ID {})", project.presets[0].id.0)
    );
}
