//! The send path's render loop must not allocate, whatever the block size.
//! Measurement uses the shared thread-local allocator in the test aggregator.

use oc_test_support::operations;
use std::path::PathBuf;

use oc_engine::interpret::MidiMessage;
use oc_engine::soundfont::SoundFontRenderer;

use crate::sf2_builder;

use sf2_builder::{Font, Sample, generators as g};

const RATE: u32 = 48_000;
const NOTE: u8 = 60;

fn send_font(chorus_send: i16, reverb_send: i16) -> PathBuf {
    let mut font = Font::new("sends");
    font.add_sample(Sample::sine("sine", RATE, NOTE, 440.0, RATE as usize).with_loop(0, RATE));
    font.add_instrument(
        "instrument",
        vec![vec![
            (g::SAMPLE_ID, 0),
            (g::SAMPLE_MODES, 1),
            (g::OVERRIDING_ROOT_KEY, i16::from(NOTE)),
            (g::KEY_RANGE, sf2_builder::range(0, 127) as i16),
            (g::CHORUS_SEND, chorus_send),
            (g::REVERB_SEND, reverb_send),
        ]],
    );
    font.add_preset("preset", 0, 0, vec![vec![(g::INSTRUMENT, 0)]]);
    font.write_temp()
}

#[test]
fn the_send_path_does_not_allocate_while_rendering() {
    let font = send_font(1000, 1000);
    let mut renderer = SoundFontRenderer::new(RATE, &font).unwrap();
    renderer
        .send(&MidiMessage::NoteOn {
            channel: 0,
            note: NOTE,
            velocity: 100,
        })
        .unwrap();
    let mut block = vec![0.0f32; 128 * 2];
    // Warm up both pass sizes before counting; nothing below may allocate.
    renderer.render_into(&mut block);
    let mut large = vec![0.0f32; 400 * 2];
    renderer.render_into(&mut large);
    let allocations = operations(|| {
        for _ in 0..64 {
            renderer.render_into(&mut block);
        }
        // A block larger than the preallocated pass is split instead of growing.
        for _ in 0..8 {
            renderer.render_into(&mut large);
        }
    });
    assert_eq!(allocations, 0, "the send path allocated");
}

#[test]
fn published_note_dispatch_and_reset_are_allocation_free() {
    use oc_engine::sf2::Sf2Renderer;
    let path = send_font(1000, 1000);
    let mut player = Sf2Renderer::new(RATE, &path).unwrap();
    let note = MidiMessage::NoteOn {
        channel: 0,
        note: NOTE,
        velocity: 127,
    };
    let mut audio = [0.0; 512];
    let count = operations(|| {
        player.send(&note).unwrap();
        player.render_into(&mut audio);
        player.reset();
        player.send(&note).unwrap();
        player.render_into(&mut audio);
    });
    assert_eq!(count, 0);
    assert!(audio.iter().any(|x| x.abs() > 0.01));
}

#[test]
fn dense_note_dispatch_caps_voices_and_keeps_the_latest_declared_zones() {
    use oc_engine::sf2::Sf2Renderer;
    let mut font = Font::new("dense");
    let sample = font.add_sample(Sample::sine("tone", RATE, NOTE, 400.0, 4096));
    let zones = (0..160)
        .map(|index| {
            let pan = if index < 32 { -500 } else { 500 };
            vec![(g::SAMPLE_ID, sample as i16), (g::PAN, pan)]
        })
        .collect();
    font.add_instrument("dense", zones);
    font.add_preset("preset", 0, 0, vec![vec![(g::INSTRUMENT, 0)]]);
    let path = font.write_temp();
    let mut player = Sf2Renderer::new(RATE, &path).unwrap();
    let note = MidiMessage::NoteOn {
        channel: 0,
        note: NOTE,
        velocity: 64,
    };
    let mut block = [0.0; 512];
    assert_eq!(
        operations(|| {
            for _ in 0..8 {
                player.send(&note).unwrap();
                player.render_into(&mut block);
            }
        }),
        0
    );
    assert_eq!(player.active_voices(), 128);
    for [left, right] in block.as_chunks::<2>().0 {
        assert!(left.abs() < 1e-6);
        assert!(right.is_finite());
    }
    assert!(block.iter().any(|x| x.abs() > 0.01));
}

#[test]
fn hairpin_keeps_the_highest_velocity_layers_without_allocating_at_onset() {
    use oc_engine::sf2::{DynamicRamp, Sf2Renderer};
    let mut font = Font::new("twelve layers");
    let mut zones = Vec::new();
    for index in 0..12 {
        let frequency = 200.0 * (f64::from(index) + 1.0);
        let sample = font.add_sample(Sample::sine("layer", RATE, NOTE, frequency, RATE as usize));
        let maximum = if index == 11 { 127 } else { (index + 1) * 10 };
        zones.push(vec![
            (g::SAMPLE_ID, sample as i16),
            (
                g::VEL_RANGE,
                sf2_builder::range(index * 10 + 1, maximum) as i16,
            ),
        ]);
    }
    font.add_instrument("instrument", zones);
    font.add_preset("preset", 0, 0, vec![vec![(g::INSTRUMENT, 0)]]);
    let path = font.write_temp();
    let mut player = Sf2Renderer::new(RATE, &path).unwrap();
    player.set_dynamic_ramps(vec![DynamicRamp {
        start_frame: 0,
        end_frame: u64::from(RATE / 2),
        start_velocity: 6,
        target_velocity: 127,
    }]);
    let note = MidiMessage::NoteOn {
        channel: 0,
        note: NOTE,
        velocity: 6,
    };
    let mut audio = vec![0.0; RATE as usize * 2];
    assert_eq!(
        operations(|| {
            player.send(&note).unwrap();
            player.render_into(&mut audio);
        }),
        0
    );
    let late = crate::sf2_analysis::left(&audio[RATE as usize..]);
    let high = crate::sf2_analysis::goertzel(&late, f64::from(RATE), 2400.0);
    let eighth = crate::sf2_analysis::goertzel(&late, f64::from(RATE), 1600.0);
    assert!(
        high > 0.0001 && high > eighth * 100.0,
        "top layer {high}, eighth {eighth}"
    );
}

#[test]
fn the_prepared_sf3_first_note_and_callback_are_allocation_free() {
    use oc_engine::sf2::Sf2Renderer;
    let ogg = include_bytes!("fixtures/sf3-tone-22050.ogg");
    let mut font = Font::new("prepared Ogg");
    font.compressed = true;
    font.add_sample(Sample::ogg(
        "tone",
        22_050,
        NOTE,
        22_050,
        0,
        22_050,
        ogg.to_vec(),
    ));
    font.add_instrument("instrument", vec![vec![(g::SAMPLE_ID, 0)]]);
    font.add_preset("preset", 0, 0, vec![vec![(g::INSTRUMENT, 0)]]);
    let root = tempfile::tempdir().unwrap();
    let path = font.write(&root.path().join("prepared.sf3"));
    let note = MidiMessage::NoteOn {
        channel: 0,
        note: NOTE,
        velocity: 127,
    };
    let mut player = Sf2Renderer::new_streaming(RATE, &path, [&note], false).unwrap();
    let mut block = [0.0; 2048];
    assert_eq!(
        operations(|| {
            player.send(&note).unwrap();
            player.render_into(&mut block);
        }),
        0
    );
    assert!(block.iter().any(|sample| sample.abs() > 0.01));
}

#[test]
fn sf2_crossfade_overflow_uses_the_complete_hard_selected_layer() {
    use oc_engine::sf2::{DynamicRamp, Sf2Renderer};
    let mut font = Font::new("crossfade overflow");
    font.add_sample(Sample::sine("tone", RATE, NOTE, 400.0, 4096));
    let zones = (0..129)
        .map(|index| {
            let (range, pan) = if index < 64 {
                (sf2_builder::range(1, 63), -500)
            } else {
                (sf2_builder::range(64, 127), 500)
            };
            vec![
                (g::SAMPLE_ID, 0),
                (g::VEL_RANGE, range as i16),
                (g::PAN, pan),
            ]
        })
        .collect();
    font.add_instrument("instrument", zones);
    font.add_preset("preset", 0, 0, vec![vec![(g::INSTRUMENT, 0)]]);
    let path = font.write_temp();
    let mut player = Sf2Renderer::new(RATE, &path).unwrap();
    player.set_dynamic_ramps(vec![DynamicRamp {
        start_frame: 0,
        end_frame: 256,
        start_velocity: 32,
        target_velocity: 127,
    }]);
    let note = MidiMessage::NoteOn {
        channel: 0,
        note: NOTE,
        velocity: 32,
    };
    let mut audio = [0.0; 1024];
    assert_eq!(
        operations(|| {
            player.send(&note).unwrap();
            player.render_into(&mut audio);
        }),
        0
    );
    assert_eq!(player.active_voices(), 64);
    assert!(audio.as_chunks::<2>().0.iter().all(|frame| frame[1] == 0.0));
    assert!(audio.iter().any(|sample| sample.abs() > 0.01));
}
