//! Streaming preparation and score submission for translated VST3 instruments.
use super::*;
use oc_host::vst2_bridge::BridgedVst3;
use oc_host::vst3_instance::{
    Vst3MidiEvent, Vst3MidiMessage, Vst3NoteExpressionValue, Vst3OrderedEvent,
    Vst3StandardNoteExpression,
};

pub(crate) fn queue_translated_vst3_score(
    plugin: &mut BridgedVst3,
    event: &MidiMessage,
    offset: u32,
) -> Result<(), String> {
    let (channel, message) = match *event {
        MidiMessage::NoteOn {
            channel,
            note,
            velocity,
        } => (
            channel,
            Vst3MidiMessage::NoteOn {
                key: note,
                velocity,
            },
        ),
        MidiMessage::NoteOff { channel, note } => (
            channel,
            Vst3MidiMessage::NoteOff {
                key: note,
                velocity: 0,
            },
        ),
        MidiMessage::ControlChange {
            channel,
            controller,
            value,
        } => (
            channel,
            Vst3MidiMessage::ControlChange { controller, value },
        ),
        MidiMessage::ControlChange14 {
            channel,
            controller,
            value,
        } => (
            channel,
            Vst3MidiMessage::ControlChange14 { controller, value },
        ),
        MidiMessage::ProgramChange { channel, program } => {
            (channel, Vst3MidiMessage::ProgramChange { program })
        }
        MidiMessage::PitchBend { channel, value } => {
            (channel, Vst3MidiMessage::PitchBend { value })
        }
        MidiMessage::ChannelPressure { channel, pressure } => {
            (channel, Vst3MidiMessage::ChannelPressure { pressure })
        }
        MidiMessage::PolyPressure {
            channel,
            note,
            pressure,
        } => (
            channel,
            Vst3MidiMessage::PolyPressure {
                key: note,
                pressure,
            },
        ),
        MidiMessage::NoteExpression {
            channel,
            note,
            ref expression,
            value,
        } => {
            let kind = Vst3StandardNoteExpression::from_name(expression)
                .ok_or_else(|| format!("Unsupported VST3 note expression '{expression}'"))?;
            let value = if kind == Vst3StandardNoteExpression::Tuning {
                Vst3NoteExpressionValue::TuningSemitones(value)
            } else {
                Vst3NoteExpressionValue::Normalized(value)
            };
            value
                .normalized_for(kind)
                .map_err(|error| error.to_string())?;
            (
                channel,
                Vst3MidiMessage::NoteExpression {
                    key: note,
                    kind,
                    value,
                },
            )
        }
        MidiMessage::PluginParam { ref name, value } => {
            return plugin.queue_parameter(name, value, offset);
        }
        MidiMessage::NativeVoice(_) => {
            return Err("native voice events require builtin.open_synth".into());
        }
    };
    plugin.queue_event(Vst3OrderedEvent::Midi(Vst3MidiEvent {
        channel,
        sample_offset: offset,
        message,
    }))
}
