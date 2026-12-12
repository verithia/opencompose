//! MIDI export must keep percussion on channel 10 and melodic tracks off it.

use midly::{MidiMessage, TrackEventKind};
use oc_engine::interpret::{InterpretSettings, MidiMessage as InterpretedMessage, try_interpret};
use oc_engine::midi::{ExportOptions, export_smf};

fn project_with(melodic: usize) -> String {
    let mut source = String::from(
        r#"@ocp "0.2.0"

@project "channels"
  tempo: 120
  time_signature: 4/4

@track drums | instrument: drums/electronic
  @pattern beat [1:1 - 2:1]
    kick 1:0 ff
    snare 2:0 mf

"#,
    );
    for index in 1..=melodic {
        source.push_str(&format!(
            "@track t{index} | instrument: synth/lead_saw\n  @phrase p [1:1 - 2:1]\n    C4 q ff\n\n"
        ));
    }
    source
}

fn note_channels(project: &str) -> Vec<(usize, u8)> {
    let parsed = oc_dsl::parse(project).expect("project parses");
    let result = export_smf(&parsed, &ExportOptions::default()).expect("export succeeds");
    let smf = midly::Smf::parse(&result.bytes).expect("bytes are a valid SMF");
    let mut channels = Vec::new();
    for (index, track) in smf.tracks.iter().enumerate() {
        for event in track {
            if let TrackEventKind::Midi { channel, message } = event.kind
                && matches!(message, MidiMessage::NoteOn { .. })
            {
                let channel = u8::from(channel) + 1;
                if !channels.contains(&(index, channel)) {
                    channels.push((index, channel));
                }
            }
        }
    }
    channels
}

#[test]
fn percussion_keeps_channel_ten_and_melodic_tracks_avoid_it() {
    let channels = note_channels(&project_with(12));
    let used: Vec<u8> = channels.iter().map(|(_, channel)| *channel).collect();
    assert!(used.contains(&10), "the drum track should be on channel 10");
    let melodic_on_ten = channels
        .iter()
        .filter(|(_, channel)| *channel == 10)
        .count();
    assert_eq!(melodic_on_ten, 1, "only the drum track may use channel 10");
}

#[test]
fn fifteen_melodic_tracks_skip_channel_ten_and_fit_in_the_port() {
    let channels = note_channels(&project_with(15));
    let melodic: Vec<u8> = channels
        .iter()
        .filter(|(_, channel)| *channel != 10)
        .map(|(_, channel)| *channel)
        .collect();
    assert_eq!(
        melodic.len(),
        15,
        "every melodic track gets its own channel"
    );
    assert!(
        !melodic.contains(&10),
        "no melodic track may be assigned channel 10"
    );
    assert!(
        melodic.iter().all(|channel| (1..=16).contains(channel)),
        "channels stay inside the 16-channel port"
    );
}

#[test]
fn public_channels_convert_to_wire_at_the_playback_boundary() {
    let source = r#"@project "channels"
  tempo: 120
@track low | instrument: synth/lead_saw, ch: 1
  @phrase p [1:1 - 2:1]
    C4 q ff
@track high | instrument: synth/lead_saw, ch: 16
  @phrase p [1:1 - 2:1]
    D4 q ff
@track kit | instrument: drums/electronic
  @pattern beat [1:1 - 2:1]
    kick 1:0 ff
"#;
    let project = oc_dsl::parse(source).expect("project parses");
    let events = try_interpret(&project, &InterpretSettings::default()).expect("render events");
    let note_channels: Vec<(u8, u8)> = events
        .into_iter()
        .filter_map(|event| match event.event {
            InterpretedMessage::NoteOn { channel, note, .. } => Some((note, channel)),
            _ => None,
        })
        .collect();
    assert!(note_channels.contains(&(60, 0)), "public ch: 1 -> wire 0");
    assert!(
        note_channels.contains(&(62, 15)),
        "public ch: 16 -> wire 15"
    );
    assert!(
        note_channels.contains(&(36, 9)),
        "unset drum track -> wire 9"
    );
}

#[test]
fn phrase_note_and_hit_channels_convert_at_the_playback_boundary() {
    let source = r#"@project "channels"
  tempo: 120
@track lead | instrument: synth/lead_saw, ch: 1
  @phrase p [1:1 - 2:1] | ch: 3
    C4 q ff
    @1 D4 q ff ch=4
@track kit | instrument: drums/electronic
  @pattern beat [1:1 - 2:1]
    kick 1:0 ff ch=5
    snare 1:1 ff
"#;
    let project = oc_dsl::parse(source).expect("project parses");
    let events = try_interpret(&project, &InterpretSettings::default()).expect("render events");
    let note_channels: Vec<(u8, u8)> = events
        .into_iter()
        .filter_map(|event| match event.event {
            InterpretedMessage::NoteOn { channel, note, .. } => Some((note, channel)),
            _ => None,
        })
        .collect();
    assert!(
        note_channels.contains(&(60, 2)),
        "phrase ch: 3 -> wire 2 (phrase override wins over track ch: 1)"
    );
    assert!(
        note_channels.contains(&(62, 3)),
        "note ch=4 -> wire 3 (per-event override wins over phrase ch: 3)"
    );
    assert!(
        note_channels.contains(&(36, 4)),
        "hit ch=5 -> wire 4 (per-event drum hit override)"
    );
    assert!(
        note_channels.contains(&(38, 9)),
        "unset drum hit follows the track default public 10 -> wire 9"
    );
}

#[test]
fn export_keeps_public_channel_spelling_and_writes_wire_indices() {
    let source = r#"@project "channels"
  tempo: 120
@track low | instrument: synth/lead_saw, ch: 1
  @phrase p [1:1 - 2:1]
    C4 q ff
@track high | instrument: synth/lead_saw, ch: 16
  @phrase p [1:1 - 2:1]
    D4 q ff
@track kit | instrument: drums/electronic
  @pattern beat [1:1 - 2:1]
    kick 1:0 ff
"#;
    let project = oc_dsl::parse(source).expect("project parses");
    let result = export_smf(&project, &ExportOptions::default()).expect("export succeeds");
    let smf = midly::Smf::parse(&result.bytes).expect("bytes are a valid SMF");
    let mut written_channels = std::collections::BTreeSet::new();
    for track in &smf.tracks {
        for event in track {
            if let TrackEventKind::Midi { channel, message } = event.kind
                && matches!(message, MidiMessage::NoteOn { .. })
            {
                written_channels.insert(u8::from(channel));
            }
        }
    }
    assert_eq!(
        written_channels,
        [0, 9, 15].into_iter().collect(),
        "authored public channels convert once; unset drum defaults to wire 9"
    );
    let mut reported: Vec<u8> = result
        .report
        .written
        .iter()
        .map(|track| track.channel)
        .collect();
    reported.sort_unstable();
    assert_eq!(reported, vec![1, 10, 16]);
}

#[test]
fn export_skips_authored_channels_and_honours_phrase_and_note_channels() {
    let source = r#"@project "channels"
  tempo: 120
@track authored | instrument: synth/lead_saw, ch: 1
  @phrase p [1:1 - 2:1]
    C4 q ff
@track unset | instrument: synth/lead_saw
  @phrase p [1:1 - 2:1]
    D4 q ff
@track phrase_override | instrument: synth/lead_saw, ch: 16
  @phrase p [1:1 - 2:1] | ch: 3
    E4 q ff
    @1 F4 q ff ch=4
"#;
    let project = oc_dsl::parse(source).expect("project parses");
    let result = export_smf(&project, &ExportOptions::default()).expect("export succeeds");
    let smf = midly::Smf::parse(&result.bytes).expect("bytes are a valid SMF");
    let mut note_channels = std::collections::BTreeMap::new();
    for track in &smf.tracks {
        for event in track {
            if let TrackEventKind::Midi { channel, message } = event.kind
                && let MidiMessage::NoteOn { key, .. } = message
            {
                note_channels.insert(u8::from(key), u8::from(channel));
            }
        }
    }
    assert_eq!(note_channels.get(&60), Some(&0), "authored track ch: 1");
    assert_eq!(
        note_channels.get(&62),
        Some(&1),
        "unset track avoids authored ch: 1 and gets public 2 -> wire 1"
    );
    assert_eq!(note_channels.get(&64), Some(&2), "phrase ch: 3 -> wire 2");
    assert_eq!(note_channels.get(&65), Some(&3), "note ch=4 -> wire 3");
    let mut reported: Vec<(String, u8)> = result
        .report
        .written
        .iter()
        .map(|track| (track.name.clone(), track.channel))
        .collect();
    reported.sort();
    assert_eq!(
        reported,
        vec![
            ("authored".to_string(), 1),
            ("phrase_override".to_string(), 16),
            ("unset".to_string(), 2),
        ]
    );
}

#[test]
fn export_uses_preset_bend_range_as_the_one_source() {
    let source = r#"@project "bend range"
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@track lead | preset: lead, instrument: synth/lead
  @phrase p [1:1 - 2:1]
    C4 q ff
  automation: pitch_bend {1:1=-2st, 2:1=2st}
"#;
    let project = oc_dsl::parse(source).expect("project parses");
    let result = export_smf(&project, &ExportOptions::default()).expect("export succeeds");
    let smf = midly::Smf::parse(&result.bytes).expect("bytes are a valid SMF");
    let mut ranges = Vec::new();
    let mut bends = Vec::new();
    for track in &smf.tracks {
        for event in track {
            if let TrackEventKind::Midi { message, .. } = event.kind {
                match message {
                    MidiMessage::Controller { controller, value } if u8::from(controller) == 6 => {
                        ranges.push(u8::from(value));
                    }
                    MidiMessage::PitchBend { bend } => {
                        bends.push(bend.as_int());
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(ranges, vec![12], "preset bend_range drives the RPN range");
    assert_eq!(
        bends,
        vec![-1365, 1365],
        "semitone bend uses the preset range"
    );
    let legacy_source = source.replace(
        "@track lead | preset: lead, instrument: synth/lead\n",
        "@track lead | preset: lead, instrument: synth/lead\n  engine_params: {midi_bend_range: 2}\n",
    );
    let legacy = oc_dsl::parse(&legacy_source).expect("legacy fixture parses");
    let errors = oc_dsl::validate(&legacy).expect_err("legacy override is refused");
    assert!(
        errors.iter().any(|error| matches!(
            error,
            oc_dsl::error::ValidationError::InvalidValue { field, .. }
                if field.contains("midi_bend_range")
        )),
        "{errors:?}"
    );
}

#[test]
fn twenty_melodic_tracks_export_with_wrapped_non_drum_channels() {
    let source = project_with(19);
    let channels = note_channels(&source);
    assert_eq!(channels.len(), 20, "every track exports a note channel");
    assert!(
        channels
            .iter()
            .all(|(_, channel)| (1..=16).contains(channel))
    );
    let drum_tracks: Vec<_> = channels
        .iter()
        .filter(|(_, channel)| *channel == 10)
        .collect();
    assert_eq!(drum_tracks.len(), 1, "only the drum track uses channel 10");
    let melodic: std::collections::BTreeSet<u8> = channels
        .iter()
        .filter(|(_, channel)| *channel != 10)
        .map(|(_, channel)| *channel)
        .collect();
    assert_eq!(
        melodic.len(),
        15,
        "the 19 melodic tracks wrap across all 15 melodic channels"
    );
}

#[test]
fn export_default_channel_matches_playback_track_index() {
    let source = r#"@project "channels"
  tempo: 120
@track authored | instrument: synth/lead_saw, ch: 3
  @phrase p [1:1 - 2:1]
    C4 q ff
@track unset | instrument: synth/lead_saw
  @phrase p [1:1 - 2:1]
    D4 q ff
"#;
    let parsed = oc_dsl::parse(source).expect("project parses");
    let events = try_interpret(&parsed, &InterpretSettings::default()).expect("render events");
    let playback_channel = events
        .into_iter()
        .find_map(|event| match event.event {
            InterpretedMessage::NoteOn {
                note: 62, channel, ..
            } => Some(channel),
            _ => None,
        })
        .expect("unset track note");
    assert_eq!(
        playback_channel, 1,
        "track index 1 defaults to public 2/wire 1"
    );
    let exported = export_smf(&parsed, &ExportOptions::default()).expect("export succeeds");
    let smf = midly::Smf::parse(&exported.bytes).unwrap();
    let exported_channel = smf
        .tracks
        .iter()
        .flatten()
        .find_map(|event| match event.kind {
            TrackEventKind::Midi {
                channel,
                message: MidiMessage::NoteOn { key, .. },
            } if key.as_int() == 62 => Some(channel.as_int()),
            _ => None,
        })
        .expect("exported unset note");
    assert_eq!(exported_channel, playback_channel);
}

#[test]
fn note_channel_overrides_carry_pedals_hairpin_and_keyswitch() {
    let source = r#"@project "events"
  tempo: 120
@preset bank
  source: soundfont
  program: 0
  params: {keyswitch_duration_ms: 10, articulation_legato_keyswitch: "C0"}
@track strings | preset: bank, instrument: strings/violin, ch: 1
  @phrase line [1:1 - 4:1] | ch: 2
    @0.0 cresc
    @0 C4 w ppp articulation=legato ch=4
    @4 C4 w
    @8 C4 w fff
    @0 pedal down
    @4 pedal up
"#;
    let project = oc_dsl::parse(source).expect("project parses");
    let events = try_interpret(&project, &InterpretSettings::default()).expect("render events");
    let keyswitch = events.iter().any(|event| {
        matches!(
            event.event,
            InterpretedMessage::NoteOn {
                channel: 3,
                note: 12,
                ..
            }
        )
    });
    assert!(keyswitch, "legato keyswitch follows note ch=4 -> wire 3");
    let pedal = events.iter().any(|event| {
        matches!(
            event.event,
            InterpretedMessage::ControlChange {
                channel: 3,
                controller: 64,
                ..
            }
        )
    });
    assert!(pedal, "pedal follows note ch=4 -> wire 3");
    let expression = events.iter().any(|event| {
        matches!(
            event.event,
            InterpretedMessage::ControlChange {
                channel: 3,
                controller: 11,
                ..
            }
        )
    });
    assert!(expression, "hairpin CC11 follows note ch=4 -> wire 3");
}

#[test]
fn pattern_definition_notes_and_hits_honor_channel_overrides() {
    let source = r#"@project "patterns"
  tempo: 120
@pattern riff | instrument: synth/lead_saw
  events:
    C4 q ff ch=4
@pattern groove | instrument: drums/electronic
  hits:
    kick 1:0 ff ch=5
@track lead | instrument: synth/lead_saw
  clip: riff [1:1 - 2:1]
@track drums | instrument: drums/electronic
  clip: groove [1:1 - 2:1]
"#;
    let project = oc_dsl::parse(source).expect("project parses");
    let events = try_interpret(&project, &InterpretSettings::default()).expect("render events");
    let channels: Vec<(u8, u8)> = events
        .iter()
        .filter_map(|event| match event.event {
            InterpretedMessage::NoteOn { channel, note, .. } => Some((note, channel)),
            _ => None,
        })
        .collect();
    assert!(
        channels.contains(&(60, 3)),
        "pattern-def note ch=4 -> wire 3: {channels:?}"
    );
    assert!(
        channels.contains(&(36, 4)),
        "pattern-def hit ch=5 -> wire 4: {channels:?}"
    );
}

#[test]
fn legacy_midi_bend_range_is_refused_on_track_and_preset() {
    for source in [
        r#"@project "legacy"
  tempo: 120
@track lead | instrument: synth/lead_saw
  engine_params: {midi_bend_range: 2}
  @phrase p [1:1 - 2:1]
    C4 q ff
"#,
        r#"@project "legacy"
  tempo: 120
@preset lead
  source: builtin
  plugin: "builtin.open_synth"
  params: {midi_bend_range: 2}
@track lead | preset: lead, instrument: synth/lead_saw
  @phrase p [1:1 - 2:1]
    C4 q ff
"#,
    ] {
        let project = oc_dsl::parse(source).expect("project parses");
        let errors = oc_dsl::validate(&project).unwrap_err();
        assert!(
            errors.iter().any(|error| matches!(
                error,
                oc_dsl::error::ValidationError::InvalidValue { field, .. }
                    if field.contains("midi_bend_range")
            )),
            "{errors:?}"
        );
    }
}

#[test]
fn note_override_keeps_matching_releases_without_injecting_setup() {
    let source = "@project\n@track t | instrument: piano/acoustic_grand, ch: 1\n  @phrase p [1:1 - 2:1]\n    C4 q ff\n    D4 q ff ch=2\n    E4 q ff\n  automation: volume {1:1=112}\n";
    let project = oc_dsl::parse(source).unwrap();
    let expected = [(60, 0), (62, 1), (64, 0)];
    let mut attacks = Vec::new();
    let mut releases = Vec::new();
    let mut explicit = false;
    for event in try_interpret(&project, &InterpretSettings::default()).unwrap() {
        match event.event {
            InterpretedMessage::NoteOn { channel, note, .. } => attacks.push((note, channel)),
            InterpretedMessage::NoteOff { channel, note } => releases.push((note, channel)),
            InterpretedMessage::ProgramChange { channel, .. } => assert_eq!(channel, 0),
            InterpretedMessage::ControlChange {
                channel,
                controller,
                value,
            } => {
                assert_eq!(channel, 0);
                explicit |= controller == 7 && value == 112;
            }
            _ => {}
        }
    }
    assert_eq!(attacks, expected);
    assert_eq!(releases, expected);
    assert!(explicit);
    attacks.clear();
    releases.clear();
    explicit = false;
    let file = export_smf(&project, &ExportOptions::default()).unwrap();
    for event in midly::Smf::parse(&file.bytes)
        .unwrap()
        .tracks
        .iter()
        .flatten()
    {
        if let TrackEventKind::Midi { channel, message } = event.kind {
            match message {
                MidiMessage::NoteOn { key, .. } => attacks.push((key.as_int(), channel.as_int())),
                MidiMessage::NoteOff { key, .. } => releases.push((key.as_int(), channel.as_int())),
                MidiMessage::ProgramChange { .. } => assert_eq!(channel.as_int(), 0),
                MidiMessage::Controller { controller, value } => {
                    assert_eq!(channel.as_int(), 0);
                    explicit |= controller.as_int() == 7 && value.as_int() == 112;
                }
                _ => {}
            }
        }
    }
    assert_eq!(attacks, expected);
    assert_eq!(releases, expected);
    assert!(explicit);
}
