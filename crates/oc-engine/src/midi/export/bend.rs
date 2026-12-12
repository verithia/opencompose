//! RPN 0 and pitch wheel state are shared by every track on an SMF channel.

use super::*;
use oc_dsl::controller::BendInterval;

pub(super) struct ChannelBends {
    owner: usize,
    range: f64,
    points: Vec<(u64, usize, BendInterval)>,
}

/// Put a channel's setup and wheel writes in one SMF track so the setup
/// precedes even a tick-zero wheel in a parallel file.
pub(super) fn plan(
    project: &Project,
    channels: &BTreeMap<usize, u8>,
    clock: &ProjectClock,
    ppq: u16,
    losses: &mut LossBook,
) -> Result<BTreeMap<usize, ChannelBends>, MidiError> {
    let mut streams = BTreeMap::new();
    for (&index, &channel) in channels {
        let track = &project.tracks[index];
        let range = oc_dsl::preset::bend_range_semitones(&project.presets, track.preset.as_deref());
        for lane in track
            .automation()
            .filter(|lane| gm::is_pitch_bend_lane(&lane.param))
        {
            for (tick, point) in lane_ticks(clock, lane, ppq)? {
                let interval = BendInterval::from_point(&point.value)
                    .and_then(|interval| interval.validate(range).map(|()| interval))
                    .map_err(|reason| MidiError::InvalidExport {
                        message: format!("{} pitch bend at ±{range}st: {reason}", track.name),
                    })?;
                let stream = streams.entry(channel).or_insert_with(|| ChannelBends {
                    owner: index,
                    range,
                    points: Vec::new(),
                });
                stream.range = stream.range.max(range);
                stream.points.push((tick, index, interval));
            }
        }
    }
    let mut by_track = BTreeMap::new();
    for (channel, mut stream) in streams {
        let tracks = channels.values().filter(|&&ch| ch == channel).count();
        if tracks > 1 {
            losses.add(LossKind::Automation, tracks - 1,
                format!("Channel {channel} shares one pitch wheel across {tracks} tracks. Use separate channels for independent bends."));
            stream.points.sort_by_key(|&(tick, _, _)| tick);
            for group in stream.points.chunk_by(|a, b| a.0 == b.0) {
                let (tick, first, value) = group[0];
                if group.iter().any(|point| point.1 != first)
                    && group.iter().any(|point| point.2 != value)
                {
                    return Err(MidiError::InvalidExport {
                        message: format!(
                            "Conflicting pitch bends on channel {channel} at tick {tick}. Choose separate channels."
                        ),
                    });
                }
            }
        }
        by_track.insert(stream.owner, stream);
    }
    Ok(by_track)
}

impl ChannelBends {
    pub(super) fn write(
        self,
        events: &mut Vec<PayloadEvent>,
        sequence: &mut usize,
        channel: u8,
    ) -> Result<usize, MidiError> {
        let range = RpnSensitivity::new(self.range);
        if range.semitones() != oc_dsl::midi::DEFAULT_BEND_RANGE_SEMITONES {
            push_rpn_range(events, sequence, channel, range);
        }
        let count = self.points.len();
        for (tick, _, interval) in self.points {
            let wheel =
                interval
                    .to_wire(range.semitones())
                    .map_err(|reason| MidiError::InvalidExport {
                        message: format!("Channel {channel} pitch bend: {reason}"),
                    })?;
            events.push(PayloadEvent::new(
                tick,
                RANK_CONTROL,
                sequence,
                channel,
                EventKind::Bend(wheel),
            ));
        }
        Ok(count)
    }
}

/// RPN 0 has cent resolution. Round the range outwards so every admitted
/// interval still fits, then encode the wheel against the announced range.
#[derive(Clone, Copy)]
struct RpnSensitivity(u16);

impl RpnSensitivity {
    fn new(range: f64) -> Self {
        let cents = range * 100.0;
        let rounded = cents.round();
        // Summing coarse and fine components can land one ULP above a whole cent.
        let representable = if rounded / 100.0 >= range.next_down() {
            rounded
        } else {
            cents.ceil()
        };
        Self((representable as u16).max(1))
    }

    fn semitones(self) -> f64 {
        f64::from(self.0) / 100.0
    }
}

fn push_rpn_range(
    events: &mut Vec<PayloadEvent>,
    sequence: &mut usize,
    channel: u8,
    range: RpnSensitivity,
) {
    let coarse = (range.0 / 100) as u8;
    let fine = (range.0 % 100) as u8;
    for (controller, value) in [
        (101, 0),
        (100, 0),
        (6, coarse),
        (38, fine),
        (101, 127),
        (100, 127),
    ] {
        events.push(PayloadEvent::new(
            0,
            RANK_CONTROL,
            sequence,
            channel,
            EventKind::Cc { controller, value },
        ));
    }
}
