use super::*;
use crate::{address::CanonicalParameter, midi};
use FindingKind as F;
use window::Clock;

/// The editor and cold validation use the same tie breaking and overlap sites.
pub(super) fn check_overlaps(
    windows: &mut [(Rational, Rational, PlacementId)],
    track: &str,
    report: &mut Report,
    span: impl Fn(&Report, u64) -> Option<ByteSpan>,
) -> Check {
    windows.sort_by_key(|a| (a.0, a.1, a.2.0));
    let Some((&first, rest)) = windows.split_first() else {
        return Ok(());
    };
    let mut prior = first;
    for &next in rest.iter() {
        if prior.1 > next.0 {
            report.related(
                report.site(next.2.0, track).at(span(report, next.2.0)),
                F::PlacementOverlap {
                    track: track.to_owned(),
                    first: prior.2,
                    second: next.2,
                },
                span(report, prior.2.0),
            )?;
            if prior.1 > next.1 {
                continue;
            }
        }
        prior = next;
    }
    Ok(())
}

enum AssignmentOwner<'a> {
    Preset(&'a PresetDefinition),
    Effect(&'a Effect),
}

fn duplicate<'a>(
    seen: &mut HashSet<&'a str>,
    site: Site,
    name: &'a str,
    namespace: &'static str,
    r: &mut Report,
) -> Check {
    if !seen.insert(name) {
        r.issue(
            site,
            F::DuplicateName {
                namespace,
                name: name.to_owned(),
            },
        )?;
    }
    Ok(())
}

fn later(a: ExactDecimal, b: ExactDecimal) -> bool {
    a.checked_sub(b)
        .is_ok_and(|v| !v.is_negative() && !v.is_zero())
}

impl<'a> Context<'a> {
    pub(super) fn check(&mut self, r: &mut Report) -> Check {
        let mut seen = HashSet::new();
        for bus in &self.project.buses {
            let site = r.site(bus.id.0, &bus.name);
            duplicate(&mut seen, site, &bus.name, "bus", r)?;
            self.effect_ids(&bus.effects, &bus.name, r)?;
        }
        if let Some(master) = &self.project.master {
            self.effect_ids(&master.effects, "master", r)?;
        }
        seen.clear();
        for preset in &self.project.presets {
            let site = r.site(preset.id.0, &preset.name);
            duplicate(&mut seen, site, &preset.name, "preset", r)?;
            self.preset(preset, site, r)?;
        }
        seen.clear();
        let mut dependent = HashMap::new();
        let mut warned = HashSet::new();
        for clip in self.project.definitions() {
            let id = clip.id.0;
            let site = r.site(id, &clip.name);
            duplicate(&mut seen, site, &clip.name, "clip", r)?;
            if !matches!(clip.content, ClipContent::Sample(_)) {
                match clip.content_extent() {
                    Ok(Extent::Musical(q))
                        if !q.is_positive() && clip.authored_length.is_none() =>
                    {
                        r.issue(site, F::MissingExtent)?
                    }
                    Ok(Extent::Musical(q))
                        if clip.authored_length.is_some_and(|length| length < q) =>
                    {
                        r.issue(site.at(r.field(id, "length")), F::ShortLength)?
                    }
                    Ok(Extent::PlacementDependent) => {
                        dependent.insert(clip.id, clip);
                        if let Some(proof) = &mut r.placements {
                            proof.timing.insert(clip.id);
                        }
                    }
                    Err(_) => r.issue(site, F::LocalPosition)?,
                    _ => {}
                }
            }
            match &clip.content {
                ClipContent::Instrument(c) => self.instrument(clip, c, r)?,
                ClipContent::Automation(a) => {
                    if let Some(proof) = &mut r.placements {
                        proof.isolation_blocked = true;
                    }
                    self.automation_lanes.push((clip, a));
                    if let Some(point) = timing::unordered_point(a) {
                        dependent.remove(&clip.id);
                        r.issue(r.site(point.0, &clip.name), F::LocalPosition)?;
                    }
                }
                ClipContent::Sample(s) => {
                    for (field, bad) in [
                        (
                            "gain_envelope:",
                            s.gain_envelope
                                .windows(2)
                                .position(|p| !later(p[1].at, p[0].at)),
                        ),
                        (
                            "warp:",
                            s.warp.windows(2).position(|p| {
                                !later(p[1].source, p[0].source)
                                    || !later(p[1].destination, p[0].destination)
                            }),
                        ),
                    ] {
                        if let Some(i) = bad {
                            let line = r
                                .line(id)
                                .and_then(|l| l.children.iter().find(|child| child.text == field))
                                .and_then(|l| l.children.get(i + 1));
                            r.issue(site.at(line.map(|l| l.span)), F::LocalPosition)?;
                        }
                    }
                }
            }
        }
        let clock = Clock::new(&self.project.properties()).ok();
        for t in &self.project.tracks {
            let mut row_windows: Vec<(Rational, Rational, PlacementId)> = Vec::new();
            for p in &t.placements {
                let site = r.site(p.id.0, &t.name);
                let clip = match &p.content {
                    PlacedContent::Inline(c) => &**c,
                    PlacedContent::Shared(s) => {
                        let Some(&clip) = self
                            .clips
                            .get(s.name.as_str())
                            .filter(|clip| Some(clip.id) == s.id)
                        else {
                            r.issue(
                                site,
                                F::MissingClip {
                                    clip: s.name.clone(),
                                },
                            )?;
                            continue;
                        };
                        clip
                    }
                };
                let window = clock
                    .as_ref()
                    .and_then(|c| timing::placement_window(c, p, self.caps.song_end));
                let Some(window) = window else {
                    r.issue(
                        site,
                        F::PlacementRange {
                            placement: p.id,
                            song_end: self.caps.song_end,
                        },
                    )?;
                    continue;
                };
                if let (Some(clock), Some(clip)) = (&clock, dependent.get(&clip.id)) {
                    timing::check_passes(
                        clock,
                        self.project.clock.tempo_map.is_empty(),
                        clip,
                        p,
                        site,
                        r,
                        &mut warned,
                    )?;
                }
                if !p.muted && !t.muted {
                    self.active.insert(clip.id);
                    if matches!(clip.content, ClipContent::Automation(_)) {
                        self.automation_placements
                            .push(targets::AutomationPlacement {
                                clip: clip.id,
                                row: t,
                                placement: p,
                                window,
                            });
                    } else {
                        row_windows.push((window.0, window.1, p.id));
                    }
                }
            }
            check_overlaps(&mut row_windows, &t.name, r, |report, id| {
                report.line(id).map(|l| l.span)
            })?;
        }
        if let Some(proof) = &mut r.placements {
            proof.clock = clock;
        }
        Ok(())
    }

    pub(super) fn output(
        &self,
        preset: PresetId,
        selector: &OutputSelector,
    ) -> Result<CanonicalOutput, &PortIndex> {
        self.ports.canonical(preset, selector)
    }
    fn selected(
        &self,
        p: &PresetDefinition,
        selector: &OutputSelector,
        site: Site,
        r: &mut Report,
    ) -> Check<Option<CanonicalOutput>> {
        match self.output(p.id, selector) {
            Ok(port) => Ok(Some(port)),
            Err(index) => {
                // Only retained findings copy the available inventory.
                // Charge before allocating a list for each failed selector.
                let entries = index.entries();
                if matches!(selector, OutputSelector::Port(_)) {
                    r.expand::<String>(entries.len(), site)?;
                    for (_, name) in entries {
                        r.reserve(name.as_deref().map_or(0, str::len), site)?;
                    }
                } else {
                    r.expand::<u32>(entries.len(), site)?;
                }
                let cause = index.error(selector);
                r.issue(
                    site,
                    F::InvalidOutput {
                        preset: p.name.clone(),
                        selector: selector.clone(),
                        cause,
                    },
                )?;
                Ok(None)
            }
        }
    }
    fn preset(&mut self, p: &'a PresetDefinition, site: Site, r: &mut Report) -> Check {
        if let Some(count) = self
            .caps
            .native_outputs
            .get(&p.id)
            .map(Vec::len)
            .or_else(|| self.caps.outputs.get(&p.id).map(Vec::len))
        {
            r.charge(count, site)?;
        }
        if let PresetSource::Kit { pads, layers, .. } = &p.source {
            let mut notes = HashMap::new();
            let lines = r.line(p.id.0).map_or(&[][..], |l| l.children.as_slice());
            let mut rows = lines.iter().filter(|l| l.text.starts_with("pad "));
            for pad in pads {
                let at = site.at(rows.next().map(|l| l.span));
                match notes.entry(pad.name.as_str()) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(&pad.note);
                    }
                    std::collections::hash_map::Entry::Occupied(_) => {
                        r.issue(
                            at,
                            F::DuplicateName {
                                namespace: "pad",
                                name: pad.name.clone(),
                            },
                        )?;
                    }
                }
            }
            let mut rows = lines.iter().filter(|l| l.text.starts_with("layer "));
            for layer in layers {
                let span = rows.next().map(|l| l.span);
                if !notes.contains_key(layer.pad.as_str()) {
                    unknown_pad(p, pads, &layer.pad, site.at(span), r)?;
                }
            }
            self.pad_notes.insert(p.id, notes);
        }
        self.assignments(
            AssignmentOwner::Preset(p),
            site.at(r.field(p.id.0, "params")),
            r,
        )?;
        let mut seen = HashMap::new();
        let mut selectors = r.effect_selectors(p.id);
        for group in &p.effects {
            self.effect_ids(&group.chain, &p.name, r)?;
            let at = selectors.next();
            let Some(output) = self.selected(p, &group.selector, site.at(at), r)? else {
                continue;
            };
            if let CanonicalOutput::Port(port) = output
                && let Some((first, span)) = seen.insert(port, (group.selector.clone(), at))
            {
                r.related(
                    site.at(at),
                    F::DuplicateOutput {
                        preset: p.name.clone(),
                        port,
                        first,
                        second: group.selector.clone(),
                    },
                    span,
                )?;
            }
        }
        Ok(())
    }
    pub(super) fn missing_id(
        &self,
        device: Device,
        parameter: &ParameterIdentity,
    ) -> Option<FindingKind> {
        if let ParameterIdentity::Hosted { label, id } = parameter
            && self
                .caps
                .hosted_parameters
                .get(&device)
                .is_some_and(|known| !known.contains(id))
        {
            return Some(F::MissingParameter {
                device,
                id: *id,
                label: label.clone(),
            });
        }
        None
    }
    fn assignments(&self, owner: AssignmentOwner<'_>, site: Site, r: &mut Report) -> Check {
        let (device, name, params) = match owner {
            AssignmentOwner::Preset(p) => (Device::Preset(p.id), p.name.as_str(), &p.params),
            AssignmentOwner::Effect(fx) => (
                Device::Effect(fx.id),
                fx.label.as_deref().unwrap_or_else(|| fx.device.lane_name()),
                &fx.attributes,
            ),
        };
        let synth_preset = match owner {
            AssignmentOwner::Preset(p) if p.source.is_open_synth() => Some(p),
            _ => None,
        };
        let fx_slots = synth_preset.map(|p| synth_control::resolve_fx_slot_types(&p.params));
        let fx_count = synth_preset.and_then(|p| synth_control::resolve_fx_count(&p.params));
        let mut seen = HashSet::new();
        let mut spans = None;
        for (i, (parameter, value)) in params.iter().enumerate() {
            let mut identity = parameter.canonical_parameter();
            let mut advisory = None;
            let invalid_value = match &mut identity {
                CanonicalParameter::Schema(key) if let Some(preset) = synth_preset => {
                    synth_control::bind(key);
                    let slots = fx_slots.as_ref().expect("resolved alongside synth_preset");
                    if let Some(control) = synth_control::SynthControl::for_preset_param(key, slots)
                    {
                        if !control.accepts_assignment(value) {
                            Some((ValueDomain::Synth, control.expectation(), key.clone()))
                        } else if !preset.declares_synth_patch()
                            && let Some((slot, "enabled")) =
                                oc_device_schema::synth::parse_fx_key(key)
                            && slot <= fx_count.unwrap_or(16)
                            && slots.get(slot - 1).copied().flatten().is_none()
                        {
                            Some((
                                ValueDomain::Synth,
                                format!("an active FX module declared via fx.{slot}.type"),
                                key.clone(),
                            ))
                        } else {
                            advisory = control
                                .advisory(value, preset.declares_source_for(key, value))
                                .map(|advisory| advisory.finding(key));
                            None
                        }
                    } else {
                        synth_control::SynthControl::invalid_fx_assignment(
                            key,
                            value,
                            slots,
                            fx_count,
                            preset.declares_synth_patch(),
                        )
                        .map(|expected| (ValueDomain::Synth, expected, key.clone()))
                    }
                }
                CanonicalParameter::Hosted(_) if !values::ValueRule::Hosted.accepts(value) => {
                    Some((
                        ValueDomain::Hosted,
                        ValueDomain::Hosted.expectation().into(),
                        parameter.canonical_text(),
                    ))
                }
                _ => None,
            };
            let invalid_insert = match (&owner, &identity) {
                (AssignmentOwner::Effect(fx), CanonicalParameter::Schema(key)) => {
                    values::invalid_insert(fx, key, value)
                }
                _ => None,
            };
            let issue = if !seen.insert(identity) {
                F::DuplicateParameter {
                    device,
                    parameter: parameter.clone(),
                }
            } else if let Some(issue) = self.missing_id(device, parameter) {
                issue
            } else if let Some(issue) = invalid_insert {
                issue
            } else if let Some((domain, expected, key)) = invalid_value {
                F::InvalidValue {
                    domain,
                    subject: ValueSubject::Assignment {
                        device,
                        parameter: parameter.clone(),
                        name: name.to_owned(),
                        key,
                    },
                    expected,
                }
            } else if let Some(advisory) = advisory {
                advisory
            } else {
                continue;
            };
            let at = spans
                .get_or_insert_with(|| r.assignments(device).unwrap_or_default())
                .get(i)
                .map(|&(key, value)| match issue {
                    F::InvalidValue { .. }
                    | F::InvalidEffectValue { .. }
                    | F::UnsupportedSynthControl { .. }
                    | F::MissingSynthSource { .. } => value,
                    _ => key,
                });
            r.issue(site.at(at), issue)?;
        }
        if let Some(preset) = synth_preset
            && !preset.declares_synth_patch()
        {
            let slots = fx_slots.as_ref().expect("resolved alongside synth_preset");
            self.check_synth_fxmod_targets(preset, slots, device, site, &mut spans, r)?;
        }
        Ok(())
    }

    fn check_synth_fxmod_targets(
        &self,
        preset: &PresetDefinition,
        raw_slots: &[Option<&'static oc_device_schema::synth::FxTypeSpec>; 16],
        device: Device,
        site: Site,
        spans: &mut Option<Vec<(ByteSpan, ByteSpan)>>,
        r: &mut Report,
    ) -> Check {
        use oc_device_schema::synth as schema;
        use std::collections::BTreeMap;

        #[derive(Default)]
        struct FxModSlot {
            fx_index: Option<(usize, usize)>,
            parameter: Option<(usize, usize)>,
        }

        let mut fx_count: Option<usize> = None;
        let mut fxmod_routes: BTreeMap<usize, FxModSlot> = BTreeMap::new();

        for (i, (parameter, value)) in preset.params.iter().enumerate() {
            let key = parameter.canonical_text();
            if key == "fx.count" {
                if let Value::Number(n) = value
                    && n.is_finite()
                {
                    fx_count = Some((n.round().max(0.0) as usize).min(16));
                }
                continue;
            }
            if let Some(rest) = key.strip_prefix("fxmod.")
                && let Some((slot_str, field)) = rest.split_once('.')
                && let Ok(slot) = slot_str.parse::<usize>()
                && (1..=64).contains(&slot)
            {
                match field {
                    "fx_index" => {
                        if let Value::Number(n) = value
                            && n.is_finite()
                            && *n >= 0.0
                        {
                            fxmod_routes.entry(slot).or_default().fx_index =
                                Some((n.round() as usize, i));
                        }
                    }
                    "parameter" => {
                        if let Some(control) = synth_control::SynthControl::new(&key)
                            && let Some(id) = control.native(value)
                        {
                            fxmod_routes.entry(slot).or_default().parameter =
                                Some((id.round() as usize, i));
                        }
                    }
                    _ => {}
                }
            }
        }
        if fxmod_routes.is_empty() {
            return Ok(());
        }
        // Runtime compacts populated slots in 0..fx_count into dense rack indices.
        let limit = fx_count.unwrap_or(16);
        let active_rack: Vec<(usize, &'static schema::FxTypeSpec)> = raw_slots[..limit]
            .iter()
            .enumerate()
            .filter_map(|(slot_idx, spec)| spec.map(|s| (slot_idx + 1, s)))
            .collect();

        for (slot, route) in fxmod_routes {
            let FxModSlot {
                fx_index,
                parameter,
            } = route;
            let target_idx = fx_index.map_or(0, |(idx, _)| idx);
            if let Some(&(rack_slot, fx_spec)) = active_rack.get(target_idx) {
                if let Some((param_id, assign_idx)) = parameter
                    && !schema::fx_param_supports_type(param_id, fx_spec.index)
                {
                    let param_label = schema::synth_catalog()
                        .fx_param_kinds
                        .options
                        .get(param_id)
                        .map_or("unknown", |opt| opt.label);
                    let at = spans
                        .get_or_insert_with(|| r.assignments(device).unwrap_or_default())
                        .get(assign_idx)
                        .map(|&(_, value_span)| value_span);
                    r.issue(
                        site.at(at),
                        F::IncompatibleSynthFxMod {
                            slot,
                            detail: format!(
                                "parameter '{param_label}' ({param_id}) is not supported by '{}' in fx.{rack_slot}",
                                fx_spec.id
                            ),
                        },
                    )?;
                }
            } else {
                let assign_idx = fx_index
                    .map(|(_, idx)| idx)
                    .or_else(|| parameter.map(|(_, idx)| idx));
                let at = assign_idx.and_then(|idx| {
                    spans
                        .get_or_insert_with(|| r.assignments(device).unwrap_or_default())
                        .get(idx)
                        .map(|&(_, value_span)| value_span)
                });
                let detail = if active_rack.is_empty() {
                    format!(
                        "targets fx_index {target_idx}, but no FX modules are declared in this preset"
                    )
                } else {
                    format!(
                        "targets fx_index {target_idx} (slot fx.{}), which is past the {} active FX module(s); fx_index is 0-based (0 targets fx.1)",
                        target_idx + 1,
                        active_rack.len()
                    )
                };
                r.issue(site.at(at), F::IncompatibleSynthFxMod { slot, detail })?;
            }
        }
        Ok(())
    }
    fn effect_ids(&self, effects: &[Effect], owner: &str, r: &mut Report) -> Check {
        for effect in effects {
            let site = Site {
                entry: effect.label.as_deref(),
                ..r.site(effect.id.0, owner)
            };
            values::dynamic_eq_widths(effect, site, r)?;
            self.assignments(AssignmentOwner::Effect(effect), site, r)?;
        }
        Ok(())
    }
    fn instrument(
        &mut self,
        c: &'a ClipDefinition,
        content: &'a InstrumentClip,
        r: &mut Report,
    ) -> Check {
        let mut outputs: HashMap<_, Vec<_>> = HashMap::new();
        for o in &content.outputs {
            outputs.entry(o.instrument).or_default().push(o);
        }
        let mut seen = HashSet::new();
        for d in &content.instruments {
            let site = Site {
                entry: Some(&d.name),
                ..r.site(d.id.0, &c.name)
            };
            duplicate(&mut seen, site, &d.name, "instrument", r)?;
            self.entries.insert((&c.name, &d.name), d);
            let Some(&p) = self.presets.get(d.preset.as_str()) else {
                r.issue(
                    site.at(r.field(d.id.0, "preset")),
                    F::MissingPreset {
                        preset: d.preset.clone(),
                    },
                )?;
                continue;
            };
            events(d, p, self.pad_notes.get(&p.id), site, r)?;
            let aux = outputs.remove(&d.id).unwrap_or_default();
            if (d.main_mix.is_some() || aux.is_empty())
                && let Some(port) = self.selected(p, &OutputSelector::Main, site, r)?
            {
                self.mixes.insert((d.id, port), d.main_mix.as_ref());
            }
            let mut used = HashMap::from([(1, (OutputSelector::Main, site.span))]);
            for o in aux {
                let at = site.at(r.line(o.id.0).map(|l| l.span));
                let Some(output) = self.selected(p, &o.selector, at, r)? else {
                    continue;
                };
                if let CanonicalOutput::Port(port) = output
                    && let Some((first, span)) = used.insert(port, (o.selector.clone(), at.span))
                {
                    r.related(
                        at,
                        F::DuplicateOutput {
                            preset: p.name.clone(),
                            port,
                            first,
                            second: o.selector.clone(),
                        },
                        span,
                    )?;
                }
                self.mixes.insert((d.id, output), Some(&o.mix));
            }
        }
        Ok(())
    }
}

fn unknown_pad(p: &PresetDefinition, pads: &[Pad], pad: &str, site: Site, r: &mut Report) -> Check {
    r.expand::<String>(pads.len(), site)?;
    for available in pads {
        r.reserve(available.name.len(), site)?;
    }
    r.issue(
        site,
        F::UnknownPad {
            preset: p.name.clone(),
            pad: pad.into(),
            available: pads.iter().map(|v| v.name.clone()).collect(),
        },
    )
}

pub(super) fn pitch_bounds(d: &InstrumentDefinition) -> (bool, impl Fn(&Pitch) -> bool) {
    let delta = d
        .transpose
        .map_or(0., |v| v.semitones + v.cents.unwrap_or_default() / 100.);
    let max = f64::from(midi::SEVEN_BIT_MAX);
    let invalid = !(-max..=max).contains(&delta);
    let outside = move |pitch: &Pitch| {
        pitch
            .checked_to_midi()
            .is_none_or(|n| !(0.0..=max).contains(&(f64::from(n) + delta)))
    };
    (invalid, outside)
}

fn events(
    d: &InstrumentDefinition,
    p: &PresetDefinition,
    notes: Option<&HashMap<&str, &Pitch>>,
    site: Site,
    r: &mut Report,
) -> Check {
    let pads = match &p.source {
        PresetSource::Kit { pads, .. } => pads.as_slice(),
        _ => &[],
    };
    let mut note = None;
    let mut hits = None;
    let mut mixed = false;
    let (mut bad, outside) = pitch_bounds(d);
    for event in &d.events {
        let at = site.at(r.line(event.id.0).map(|l| l.span));
        match &event.kind {
            EventKind::Notes { pitches, .. } => {
                note = Some(at);
                bad |= pitches.iter().any(&outside);
            }
            EventKind::Hits { pads: targets, .. } => {
                hits = Some(at);
                for pad in targets {
                    if let Some(note) = notes.and_then(|map| map.get(pad.as_str())) {
                        bad |= outside(note);
                    } else {
                        unknown_pad(p, pads, pad, at, r)?;
                    }
                }
            }
            _ => {}
        }
        if !mixed && let (Some(n), Some(h)) = (note, hits) {
            r.related(
                at,
                F::MixedEvents,
                if matches!(event.kind, EventKind::Notes { .. }) {
                    h.span
                } else {
                    n.span
                },
            )?;
            mixed = true;
        }
    }
    if bad {
        r.issue(site.at(r.field(d.id.0, "transpose")), F::Transpose)?;
    }
    Ok(())
}
