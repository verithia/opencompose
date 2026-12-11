//! Project track-channel resolution shared by playback, projection and export.

use oc_dsl::ast::{ControllerEvent, PatternDef, Project, Track};
use std::collections::{BTreeMap, BTreeSet};

use crate::interpret::default_public_channel;

fn validate_channel(channel: u8, context: &str) -> Result<(), String> {
    if oc_dsl::midi::is_channel(channel) {
        Ok(())
    } else {
        Err(format!(
            "{context} channel {channel} is outside {}..={}",
            oc_dsl::midi::CHANNEL_MIN,
            oc_dsl::midi::CHANNEL_MAX
        ))
    }
}

fn record_channel(
    channel: Option<u8>,
    context: &str,
    used: &mut BTreeSet<u8>,
) -> Result<(), String> {
    if let Some(channel) = channel {
        validate_channel(channel, context)?;
        used.insert(channel);
    }
    Ok(())
}

fn record_controller_channels(
    controllers: &[ControllerEvent],
    context: &str,
    used: &mut BTreeSet<u8>,
) -> Result<(), String> {
    for controller in controllers {
        record_channel(controller.channel, context, used)?;
    }
    Ok(())
}

fn record_pattern_channels(pattern: &PatternDef, used: &mut BTreeSet<u8>) -> Result<(), String> {
    let context = format!("pattern '{}'", pattern.name);
    for note in &pattern.events {
        record_channel(note.channel, &context, used)?;
    }
    for hit in &pattern.hits {
        record_channel(hit.channel, &context, used)?;
    }
    record_controller_channels(&pattern.controllers, &context, used)
}

fn collect_track_authored_channels(
    project: &Project,
    track: &Track,
    used: &mut BTreeSet<u8>,
) -> Result<(), String> {
    record_channel(track.channel, &format!("track '{}'", track.name), used)?;
    for phrase in &track.phrases {
        let context = format!("phrase '{}'", phrase.name);
        record_channel(phrase.channel, &context, used)?;
        for note in &phrase.events {
            record_channel(note.channel, &context, used)?;
        }
        record_controller_channels(&phrase.controllers, &context, used)?;
    }
    for pattern in &track.patterns {
        let context = "drum pattern";
        for hit in &pattern.hits {
            record_channel(hit.channel, context, used)?;
        }
        record_controller_channels(&pattern.controllers, context, used)?;
    }
    for clip in track.pattern_clips() {
        if let Some(pattern) = project
            .patterns
            .iter()
            .find(|pattern| pattern.name == clip.pattern)
        {
            record_pattern_channels(pattern, used)?;
        }
    }
    for pattern in &track.inline_patterns {
        record_pattern_channels(pattern, used)?;
    }
    Ok(())
}

fn melodic_cycle() -> Vec<u8> {
    (0..(usize::from(oc_dsl::midi::CHANNEL_MAX) - 1))
        .map(|index| default_public_channel(index, false))
        .collect()
}

fn next_free_melodic(used: &BTreeSet<u8>, default: u8) -> u8 {
    let cycle = melodic_cycle();
    let start = cycle
        .iter()
        .position(|channel| *channel == default)
        .unwrap_or(0);
    for step in 1..cycle.len() {
        let candidate = cycle[(start + step) % cycle.len()];
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    default
}

/// Resolve public channels for the selected tracks.
///
/// Explicit overrides and `track.channel` win; drum tracks default to
/// `DRUM_CHANNEL`; melodic tracks default from their project index with the
/// same wrapping rule playback uses, probing past authored channels and the
/// drum channel when another channel is free. Once all 15 melodic channels are
/// occupied, later tracks wrap and share a channel instead of failing.
pub(crate) fn resolve_track_channels(
    project: &Project,
    selected: &[usize],
    overrides: &BTreeMap<usize, u8>,
) -> Result<BTreeMap<usize, u8>, String> {
    let selected_set: BTreeSet<usize> = selected.iter().copied().collect();
    let mut assigned = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (&index, &channel) in overrides {
        validate_channel(channel, "channel override")?;
        assigned.insert(index, channel);
        if selected_set.contains(&index) {
            used.insert(channel);
        }
    }
    for &index in selected {
        if assigned.contains_key(&index) {
            continue;
        }
        let track = &project.tracks[index];
        if let Some(channel) = track.channel {
            validate_channel(channel, &format!("track '{}'", track.name))?;
            assigned.insert(index, channel);
            used.insert(channel);
        }
    }
    for &index in selected {
        collect_track_authored_channels(project, &project.tracks[index], &mut used)?;
    }
    for &index in selected {
        if assigned.contains_key(&index) {
            continue;
        }
        let track = &project.tracks[index];
        let is_drum = oc_dsl::instruments::is_drum_instrument(&track.instrument);
        let default = default_public_channel(index, is_drum);
        let channel = if is_drum {
            default
        } else if used.contains(&default) {
            next_free_melodic(&used, default)
        } else {
            default
        };
        assigned.insert(index, channel);
        used.insert(channel);
    }
    Ok(assigned)
}
