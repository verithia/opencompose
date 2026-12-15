//! Index the part of the interpreted schedule where abandoning preroll
//! loses pedal-held voices. Reuse the same release and reset rules as loops.

use super::*;
use oc_dsl::midi::{WIRE_CHANNEL_MAX, WIRE_CHANNEL_MIN};
use std::ops::RangeInclusive;

const MASTERS: [u8; 2] = [WIRE_CHANNEL_MIN, WIRE_CHANNEL_MAX];

#[derive(Default)]
struct MpeMembers([Option<RangeInclusive<u8>>; 2]);

impl MpeMembers {
    fn apply_control(&self, state: &mut ChaseState, channel: u8, controller: u8, value: u8) {
        let masters = || {
            MASTERS
                .into_iter()
                .zip(&self.0)
                .filter_map(|(master, members)| Some((master, members.as_ref()?)))
        };
        let members =
            masters().find_map(|(master, members)| (master == channel).then_some(members));
        let mut push = |channel| {
            state.push(
                0,
                &MidiMessage::ControlChange {
                    channel,
                    controller,
                    value,
                },
            );
        };
        if let Some(members) = members {
            for member in members.clone() {
                push(member);
            }
        }
        if members.is_none() || matches!(controller, 120 | 123) {
            push(channel);
        }
        // An explicitly addressed master note can occupy any member. Keep
        // its history when any possible member is still holding the pedal.
        for (master, members) in masters() {
            let held = members.clone().any(|member| state.pedal_down(member));
            if state.pedal_down(master) != held {
                state.set_pedal(master, held);
            }
        }
    }
}

#[derive(Default)]
struct Intervals(Vec<(u64, u64)>);

impl Intervals {
    fn from_events<'a>(
        events: impl Iterator<Item = (u64, std::borrow::Cow<'a, MidiMessage>)> + Clone,
        clears_pedal: bool,
        mpe: &MpeMembers,
    ) -> Self {
        use MidiMessage::*;
        if !events.clone().any(|(_, event)| {
            matches!(
                *event,
                ControlChange {
                    controller: 64,
                    value: 64..,
                    ..
                }
            )
        }) {
            return Self::default();
        }
        let mut state = ChaseState::new(clears_pedal);
        let mut spans = Vec::new();
        let mut start = None;
        for (frame, event) in events {
            match *event {
                NoteOn { .. }
                | NoteOff { .. }
                | NativeVoice(NativeVoiceEvent::On { .. } | NativeVoiceEvent::Off { .. }) => {
                    state.push(0, &event);
                }
                ControlChange {
                    channel,
                    controller: controller @ (64 | 120 | 121 | 123),
                    value,
                } => mpe.apply_control(&mut state, channel, controller, value),
                _ => continue,
            }
            let held = state
                .pedal
                .iter()
                .zip(state.voice_counts.iter())
                .any(|(&down, &count)| down && count != 0);
            if held {
                start.get_or_insert(frame);
            } else if let Some(begin) = start.take()
                && begin < frame
            {
                spans.push((begin, frame));
            }
        }
        if let Some(begin) = start {
            spans.push((begin, u64::MAX));
        }
        Self(spans)
    }

    fn contains(&self, target: u64) -> bool {
        // A seek renders [0, target). Events at the destination are still pending.
        let next = self.0.partition_point(|&(_, end)| end < target);
        self.0.get(next).is_some_and(|&(begin, _)| begin < target)
    }
}

pub(in crate::render_thread) struct SustainHistory {
    score: Intervals,
    performance: Intervals,
}

impl SustainHistory {
    pub(in crate::render_thread) fn requires_replay(&self, target: u64) -> bool {
        self.score.contains(target) || self.performance.contains(target)
    }
}

impl RenderState {
    pub(in crate::render_thread) fn sustain_for_lane(&self, lane: usize) -> SustainHistory {
        let source = &self.renderers[lane];
        let clears = source.all_sound_off_clears_sustain();
        let mpe = MpeMembers(MASTERS.map(|master| source.mpe_member_channels(master)));
        let score = self.events_by_track[lane].iter().map(|&index| {
            let event = &self.events[index];
            (event.time_samples, std::borrow::Cow::Borrowed(&event.event))
        });
        let performance = self.performance_events[lane].iter().map(|command| {
            (
                command.sample,
                std::borrow::Cow::Owned(performance_message(command)),
            )
        });
        SustainHistory {
            score: Intervals::from_events(score, clears, &mpe),
            performance: Intervals::from_events(performance, clears, &MpeMembers::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_boundaries_and_device_reset_control_replay() {
        let pedal = |channel| MidiMessage::ControlChange {
            channel,
            controller: 64,
            value: 127,
        };
        let note = MidiMessage::NoteOn {
            channel: 1,
            note: 60,
            velocity: 88,
        };
        let events = [
            pedal(0),
            note.clone(),
            pedal(1),
            MidiMessage::NoteOff {
                channel: 1,
                note: 60,
            },
            MidiMessage::ControlChange {
                channel: 1,
                controller: 120,
                value: 0,
            },
            note,
        ];
        let index = |clears| {
            Intervals::from_events(
                events
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (i as u64, std::borrow::Cow::Borrowed(e))),
                clears,
                &MpeMembers::default(),
            )
        };
        let ordinary = index(false);
        assert!(!ordinary.contains(2));
        assert!(ordinary.contains(3));
        assert!(ordinary.contains(4));
        assert!(!ordinary.contains(5));
        assert!(ordinary.contains(6));
        assert!(!index(true).contains(6));
    }
}
