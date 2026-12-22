//! Entry state for binary sustain. The prepared built-ins start pedal-up.
//! Keep a single continuous receiver across a placement's passes.
use super::*;

impl Instance<'_> {
    /// The MIDI fallback must keep this receiver's CC64 in the authored
    /// schedule. Eligibility of the performance still requires lowering.
    pub fn has_binary_sustain_receiver(&self) -> bool {
        self.sustain_receiver().is_some()
    }

    fn sustain_receiver(&self) -> Option<&str> {
        let preset = self.preset;
        if preset.state.is_some() || preset.create_from.is_some() {
            return None;
        }
        match &preset.source {
            PresetSource::Device {
                kind: DeviceKind::Builtin,
                plugin: Some(plugin),
                ..
            } if plugin == "builtin.sampler"
                || (plugin == oc_device_schema::synth::SYNTH_PLUGIN_ID
                    && !preset.params.iter().any(|(key, _)| {
                        matches!(
                            key.canonical_text().as_str(),
                            "voice.mode" | "voice_mode" | "mono" | "legato"
                        )
                    })) =>
            {
                Some(plugin.as_str())
            }
            PresetSource::Device {
                kind: DeviceKind::Soundfont,
                ..
            } => Some("soundfont"),
            _ => None,
        }
    }
}

pub(super) fn check_automation(track: &score::Track, instance: &Instance) -> Result<()> {
    use crate::automation::{decode_plugin_automation_param, is_pitch_bend_lane};

    if track.phrases[0].controllers.is_empty() {
        return Ok(());
    }
    for lane in track.automation().filter(|lane| !lane.muted) {
        // Independent graph controls and the pitch wheel cannot emit pedal
        // edges. A continuous native synth write does not replace its receiver.
        if lane.effect_lane().is_some() || is_pitch_bend_lane(&lane.param) {
            continue;
        }
        if decode_plugin_automation_param(&lane.param)
            .as_deref()
            .and_then(|name| {
                super::patch::PatchControl::new(name)
                    .ok()
                    .map(|control| !control.discrete())
            })
            == Some(true)
        {
            continue;
        }
        return Err(gap(instance.label(), PlaybackGap::SustainAutomation));
    }
    Ok(())
}

pub(super) fn project(
    instance: &Instance,
    passes: &[&Occurrence],
    clock: &Clock,
    budget: &mut Budget,
    mpe: Option<score::MpeConfig>,
) -> Result<Vec<score::ControllerEvent>> {
    let unsupported = || gap(instance.label(), PlaybackGap::ControllerEvent);
    instance.sustain_receiver().ok_or_else(unsupported)?;
    if mpe.is_some_and(|m| m.enabled()) {
        return Err(unsupported());
    }
    // The schedule appends each placement's windows in increasing start order.
    // The adapter keeps that order when it groups windows by placement ID.
    if passes
        .iter()
        .any(|pass| pass.placement.id != instance.id.placement)
    {
        return Err(LowerError::InvalidProject);
    }
    let entry = instance.instrument;
    let ClipContent::Instrument(content) = &instance.clip.content else {
        return Err(LowerError::InvalidProject);
    };
    // The phrase adapter can establish entry state and preserve a control
    // before a simultaneous attack. It cannot express a control in the
    // middle of a chord, or several competing writes on the same channel.
    let mut time = None;
    let mut notes = false;
    let mut written = std::collections::BTreeSet::new();
    for scheduled in &instance.events {
        if time != Some(scheduled.start) {
            time = Some(scheduled.start);
            notes = false;
            written.clear();
        }
        if matches!(scheduled.event.kind, EventKind::Controller(_)) {
            if !written.insert(scheduled.channel)
                || notes
                    && passes
                        .binary_search_by_key(&scheduled.start, |p| p.window.start)
                        .is_err()
            {
                return Err(unsupported());
            }
        } else {
            notes = true;
        }
    }
    let mut channels = BTreeMap::new();
    let default_channel = entry
        .midi_channel
        .map_or(crate::midi::DEFAULT_CHANNEL, MidiChannel::get);
    let channel = |e: &InstrumentEvent| e.channel.map_or(default_channel, MidiChannel::get);
    for event in &entry.events {
        match &event.kind {
            EventKind::Controller(control) if control.binary_sustain().is_some() => {
                channels.insert(channel(event), 0u8);
            }
            EventKind::Rest { .. } => {}
            EventKind::Notes { performance, .. }
                if performance.bend.is_none()
                    && performance.articulation.is_none()
                    && performance.expression.is_empty() => {}
            _ => return Err(unsupported()),
        }
    }

    let mut events = Vec::new();
    let mut emit = |at: Rational, ch: u8, value: u8| -> Result<()> {
        budget.charge(1)?;
        events.push(score::ControllerEvent {
            start_beat: at.to_f64(),
            position: None,
            channel: (ch != default_channel).then_some(ch),
            kind: ControllerKind::ControlChange {
                controller: 64,
                value,
            },
        });
        Ok(())
    };
    for (index, pass) in passes.iter().enumerate() {
        let w = pass.window;
        let mut cursor = w.origin;
        let mut prior = BTreeMap::<u8, (Rational, u8)>::new();
        let mut at_entry = std::collections::BTreeSet::new();
        let mut changes = Vec::new();
        for event in &entry.events {
            let (at, _) = event_time(clock, w.origin, content.step, &mut cursor, event)?;
            let EventKind::Controller(ControllerKind::ControlChange { value, .. }) = event.kind
            else {
                continue;
            };
            let ch = channel(event);
            if at < w.start {
                if prior.get(&ch).is_none_or(|&(prev, _)| prev <= at) {
                    prior.insert(ch, (at, value));
                }
            } else if at < w.end {
                if at == w.start {
                    at_entry.insert(ch);
                }
                changes.push((at, ch, value));
            }
        }
        // Keep exact-entry events in declaration order. Chase only the
        // remaining channels, after those writes and before the attacks.
        for (&ch, &held) in &channels {
            let initial = prior.get(&ch).map_or(0, |&(_, v)| v);
            if !at_entry.contains(&ch) && held != initial {
                changes.push((w.start, ch, initial));
            }
        }
        changes.sort_by_key(|&(at, _, _)| at);
        for (at, ch, value) in changes {
            emit(at, ch, value)?;
            *channels.get_mut(&ch).ok_or(LowerError::InvalidProject)? = value;
        }
        // Keep the pedal down through internal passes. A distinct placement
        // gets its own entry chase, even when it reuses this clip definition.
        if passes
            .get(index + 1)
            .is_none_or(|next| next.placement.id != pass.placement.id)
        {
            for (&ch, held) in &mut channels {
                if *held != 0 {
                    emit(w.end, ch, 0)?;
                    *held = 0;
                }
            }
        }
    }
    Ok(events)
}
