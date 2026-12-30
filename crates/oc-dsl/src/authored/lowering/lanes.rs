//! Resolve addresses before grouping curves. A held tail ends at the next
//! writer, even when that writer later releases to the base value.
use super::mixer::NodeOwner;
use super::*;
use crate::authored::hosted_receiver::{HostedInsertParameter, normalized_automation_value};
use crate::{
    address::{EffectSelector, MixControl},
    ast::{AutomationLane, ParamValue, TimeRange},
    automation::{
        NAMED_INSERT_AUTOMATION_PREFIX, encode_plugin_automation_param, is_native_automation_key,
        is_pitch_bend_lane, named_insert_automation_matches, resolve_effect_selector,
    },
};

mod held_curve;
mod readback;
#[cfg(test)]
mod vst2_insert_tests;
pub(super) use readback::ReadIndex;
pub use readback::{AutomationRead, AutomationReadOwner, AutomationScoreSlot};

#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
enum Owner {
    Track(usize),
    Bus(usize),
    Master,
}
#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Binding {
    owner: Owner,
    parameter: String,
    hosted: bool,
}

// Both scopes use the score's schedule order and the same typed receiver.
struct Receiver<'a> {
    index: usize,
    instance: &'a Instance<'a>,
}

type TrackTargets<'a> = BTreeMap<&'a str, BTreeMap<&'a str, Vec<Receiver<'a>>>>;
type InheritedTargets<'a> = BTreeMap<&'a str, Vec<Receiver<'a>>>;

struct Targets<'a, 'lookup> {
    project: &'a Project,
    instances: &'a BTreeMap<PerformanceId, Instance<'a>>,
    nodes: &'a mixer::Nodes,
    lookup: &'a routing::OutputLookup<'lookup>,
    clip_receivers: std::cell::OnceCell<TrackTargets<'a>>,
    preset_receivers: std::cell::OnceCell<InheritedTargets<'a>>,
}

impl<'a> Targets<'a, '_> {
    // Master and bus addresses bind only through the mixer. A clip address
    // needs scheduled performances, but not the preset inheritance rules.
    fn clip_receivers(&self) -> &TrackTargets<'a> {
        self.clip_receivers.get_or_init(|| {
            crate::probe::record(crate::probe::Stage::AutomationTargets);
            let mut tracks = TrackTargets::new();
            for (index, instance) in self.instances.values().enumerate() {
                tracks
                    .entry(instance.clip.name.as_str())
                    .or_default()
                    .entry(instance.instrument.name.as_str())
                    .or_default()
                    .push(Receiver { index, instance });
            }
            tracks
        })
    }

    fn preset_receivers(&self) -> &InheritedTargets<'a> {
        self.preset_receivers.get_or_init(|| {
            crate::probe::record(crate::probe::Stage::AutomationTargets);
            let local = self
                .project
                .definitions()
                .filter_map(|clip| match &clip.content {
                    ClipContent::Automation(lane) => match &lane.target {
                        Address::ClipParameter {
                            clip, instrument, ..
                        } if self.lookup.accepts_automation_receiver(lane) => {
                            Some((clip.as_str(), instrument.as_str()))
                        }
                        _ => None,
                    },
                    _ => None,
                })
                .collect::<BTreeSet<_>>();
            let mut tracks = InheritedTargets::new();
            for (index, instance) in self.instances.values().enumerate() {
                let key = (
                    instance.clip.name.as_str(),
                    instance.instrument.name.as_str(),
                );
                let uses = tracks.entry(instance.preset.name.as_str()).or_default();
                if !local.contains(&key) {
                    uses.push(Receiver { index, instance });
                }
            }
            tracks
        })
    }

    // Only scheduled instruments have playback tracks. A bus, even if muted
    // or disconnected, still owns its inserts and fader.
    fn without_instruments(&self, address: &Address) -> bool {
        match address {
            Address::ClipParameter {
                clip, instrument, ..
            }
            | Address::ClipOutputEffect {
                clip, instrument, ..
            }
            | Address::ClipMix {
                clip,
                instrument: Some(instrument),
                ..
            } => self
                .clip_receivers()
                .get(clip.as_str())
                .is_none_or(|entries| !entries.contains_key(instrument.as_str())),
            Address::PresetParameter { preset, .. }
            | Address::PresetOutputEffect { preset, .. } => self
                .preset_receivers()
                .get(preset.as_str())
                .is_none_or(Vec::is_empty),
            _ => false,
        }
    }

    fn resolve(&self, clip: &AutomationClip, output: &score::Project) -> Result<Vec<Binding>> {
        let a = &clip.target;
        let bad = || gap(a.canonical_text(), PlaybackGap::TypedAutomationLane);
        let mapped = clip.mapped_bounds().map_err(|_| bad())?;
        let parameter = || match a.parameter_identity() {
            Some(ParameterIdentity::SchemaPath(path)) => Ok(path.joined()),
            _ => Err(bad()),
        };
        let instrument = |index: usize| {
            let preset = &output.presets[index];
            let (parameter, hosted) = match a.parameter_identity() {
                Some(ParameterIdentity::Hosted { id, .. }) => {
                    let receiver = preset
                        .source
                        .as_deref()
                        .zip(preset.plugin.as_deref())
                        .and_then(|(format, plugin)| HostedReceiver::for_device(format, plugin))
                        .ok_or_else(bad)?;
                    (
                        encode_plugin_automation_param(&receiver.score_key(*id, "")),
                        true,
                    )
                }
                _ => {
                    let mut name = parameter()?;
                    if name.starts_with(NAMED_INSERT_AUTOMATION_PREFIX) {
                        let selector = preset
                            .source
                            .as_deref()
                            .zip(preset.plugin.as_deref())
                            .and_then(|(format, id)| {
                                crate::authored::hosted_receiver::listed_selector(format, id)
                            })
                            .ok_or_else(bad)?;
                        let key =
                            crate::automation::named_insert_automation_parameter(&name, &selector)
                                .filter(|key| !key.trim().is_empty())
                                .ok_or_else(bad)?;
                        (encode_plugin_automation_param(&key), true)
                    } else if is_pitch_bend_lane(&name) {
                        ("pitch_bend".to_owned(), false)
                    } else {
                        if !synth_control::bind(&mut name)
                            || preset.plugin.as_deref()
                                != Some(oc_device_schema::synth::SYNTH_PLUGIN_ID)
                        {
                            return Err(bad());
                        }
                        (encode_plugin_automation_param(&name), false)
                    }
                }
            };
            Ok(Binding {
                owner: Owner::Track(index),
                parameter,
                hosted,
            })
        };
        let at_effect_slot =
            |owner, chain: &[score::Effect], slot: usize| -> Result<Option<Binding>> {
                let device = &chain.get(slot).ok_or_else(bad)?.effect_type;
                let (parameter, hosted) = match a.parameter_identity() {
                    Some(ParameterIdentity::Hosted { id, .. }) => (
                        HostedInsertParameter::resolve(device, *id)
                            .ok_or_else(bad)?
                            .score_key(),
                        true,
                    ),
                    _ => {
                        let key = parameter()?;
                        let hosted = is_native_automation_key(&key);
                        (key, hosted)
                    }
                };
                if parameter.starts_with(NAMED_INSERT_AUTOMATION_PREFIX)
                    && !named_insert_automation_matches(device, &parameter)
                {
                    return Ok(None);
                }
                if let Some(bounds) = mapped {
                    mapping::check_receiver(device, &parameter, bounds).map_err(|_| bad())?;
                }
                if !crate::automation::supports_bezier_effect(device, &parameter)
                    && clip.points.iter().any(|point| point.bezier.is_some())
                {
                    return Err(bad());
                }
                Ok(Some(Binding {
                    owner,
                    hosted,
                    parameter: format!("fx{}.{}", slot + 1, parameter),
                }))
            };
        let effect = |key: Option<NodeOwner>, selector: &EffectSelector| {
            let (owner, chain) = if let Some(key) = key {
                let i = *self.nodes.inserts.get(&key).ok_or_else(bad)?;
                (Owner::Bus(i), &output.buses[i].effects)
            } else {
                (
                    Owner::Master,
                    &output.master.as_ref().ok_or_else(bad)?.effects,
                )
            };
            let slot = resolve_effect_selector(chain, selector).map_err(|_| bad())?;
            at_effect_slot(owner, chain, slot)
        };
        let gain = |owner| Binding {
            owner,
            parameter: String::new(),
            hosted: false,
        };
        // A definition-level address reaches every performance of the
        // definition. Each performance owns its own fader, inserts and tail.
        let tracks = |clip: &str, name: &str| {
            self.clip_receivers()
                .get(clip)
                .and_then(|entries| entries.get(name))
                .ok_or_else(bad)
        };
        Ok(match a {
            Address::BusEffect {
                bus, effect: fx, ..
            } => effect(Some(NodeOwner::Bus(bus.clone())), fx)?
                .into_iter()
                .collect(),
            Address::MasterEffect { effect: fx, .. } => effect(None, fx)?.into_iter().collect(),
            Address::ClipOutputEffect { .. } => self
                .lookup
                .clip_output_effect_receivers(a, routing::ReceiverExpansion::Uses)
                .map_err(|issue| match issue {
                    routing::RouteIssue::NeedsOutputFacts => {
                        gap(a.canonical_text(), PlaybackGap::OutputSelector)
                    }
                    _ => bad(),
                })?
                .into_iter()
                .filter_map(|receiver| match receiver {
                    routing::AutomationReceiver {
                        use_id:
                            routing::UseId::Placement {
                                placement,
                                instrument,
                            },
                        port,
                        slot,
                        active: true,
                        ..
                    } => Some((
                        PerformanceId {
                            placement,
                            instrument,
                        },
                        port.id.clone(),
                        slot,
                    )),
                    _ => None,
                })
                .map(|(performance, port, slot)| {
                    let index = *self
                        .nodes
                        .inserts
                        .get(&NodeOwner::Output(performance, port))
                        .ok_or_else(bad)?;
                    at_effect_slot(Owner::Bus(index), &output.buses[index].effects, slot)
                })
                .filter_map(Result::transpose)
                .collect::<Result<_>>()?,
            Address::ClipParameter {
                clip,
                instrument: name,
                ..
            } => tracks(clip, name)?
                .iter()
                .map(|receiver| instrument(receiver.index))
                .collect::<Result<_>>()?,
            Address::PresetParameter { preset, .. } => self
                .preset_receivers()
                .get(preset.as_str())
                .ok_or_else(bad)?
                .iter()
                .map(|receiver| instrument(receiver.index))
                .collect::<Result<_>>()?,
            Address::PresetOutputEffect {
                preset,
                output: selector,
                effect: fx,
                ..
            } => {
                let receivers = self
                    .preset_receivers()
                    .get(preset.as_str())
                    .ok_or_else(bad)?;
                // Each receiver was resolved by the scheduler against this
                // preset name. Preview keeps the original preset declarations.
                let preset = &receivers.first().ok_or_else(bad)?.instance.preset;
                let port = self
                    .lookup
                    .catalog()
                    .resolve(preset.id, selector)
                    .map_err(|_| gap(selector.canonical_text(), PlaybackGap::OutputSelector))?;
                if port.support == routing::PortSupport::NeedsFacts {
                    return Err(gap(selector.canonical_text(), PlaybackGap::OutputSelector));
                }
                receivers
                    .iter()
                    .map(|receiver| NodeOwner::Output(receiver.instance.id, port.id.clone()))
                    .filter(|key| self.nodes.inserts.contains_key(key))
                    .map(|key| effect(Some(key), fx))
                    .filter_map(Result::transpose)
                    .collect::<Result<_>>()?
            }
            Address::BusMix {
                bus,
                control: MixControl::Vol,
            } => {
                let key = NodeOwner::Bus(bus.clone());
                if self.nodes.silent.contains(&key) {
                    return Err(gap(a.canonical_text(), PlaybackGap::ClipMix));
                }
                vec![gain(Owner::Bus(
                    *self.nodes.faders.get(&key).ok_or_else(bad)?,
                ))]
            }
            Address::MasterMix { .. } => vec![gain(Owner::Master)],
            Address::ClipMix {
                clip,
                instrument: Some(name),
                control: MixControl::Vol,
                output: selector,
            } => {
                let selector = selector.as_ref().unwrap_or(&OutputSelector::Main);
                let mut bindings = Vec::new();
                for receiver in tracks(clip, name)? {
                    let instance = receiver.instance;
                    let port = self
                        .lookup
                        .catalog()
                        .resolve(instance.preset.id, selector)
                        .map_err(|_| gap(selector.canonical_text(), PlaybackGap::OutputSelector))?;
                    if port.support == routing::PortSupport::NeedsFacts {
                        return Err(gap(selector.canonical_text(), PlaybackGap::OutputSelector));
                    }
                    let aux = port.number != Some(1);
                    let key = NodeOwner::Output(instance.id, port.id);
                    if aux && !self.nodes.faders.contains_key(&key) {
                        return Err(bad());
                    }
                    if self.nodes.silent.contains(&key) {
                        return Err(gap(a.canonical_text(), PlaybackGap::ClipMix));
                    }
                    bindings.push(gain(
                        self.nodes
                            .faders
                            .get(&key)
                            .copied()
                            .map_or(Owner::Track(receiver.index), Owner::Bus),
                    ));
                }
                bindings
            }
            _ => return Err(bad()),
        })
    }
}

struct Write {
    placement: PlacementId,
    clip: ClipId,
    window: Window,
    lane: AutomationLane,
}

fn range(start: Rational, end: Rational) -> TimeRange {
    TimeRange {
        start: Position::from_quarters(start),
        end: Position::from_quarters(end),
    }
}

fn prepare(
    clock: &Clock,
    c: &AutomationClip,
    pass: &Occurrence,
    patch: Option<&patch::PatchControl<'_>>,
    hosted: bool,
) -> Result<AutomationLane> {
    let discrete = patch.is_some_and(patch::PatchControl::discrete);
    let clip_held_insert = hosted
        && c.hold
        && c.target.effect_selector().is_some()
        && c.target
            .parameter_identity()
            .is_some_and(ParameterIdentity::is_hosted);
    let bad = || gap(c.target.canonical_text(), PlaybackGap::AutomationWindow);
    let w = pass.window;
    let mut cursor = w.origin;
    let mut points = Vec::new();
    for p in &c.points {
        let q = match &p.position {
            Some(pos) => clock.local(w.origin, pos)?,
            None => cursor,
        };
        cursor = super::super::resolve::advance(c.step, q, q)?;
        let curve = p.playback_curve().map_err(|_| bad())?;
        if (q.is_negative() && !discrete && !clip_held_insert)
            || (discrete && matches!(curve, Curve::Bezier(_)))
        {
            return Err(bad());
        }
        points.push((
            q,
            score::AutomationPoint {
                position: Position::from_quarters(if discrete { q.max(w.start) } else { q }),
                value: match patch {
                    Some(control) => control.point(control.native(&p.value)?)?,
                    None if hosted => {
                        ParamValue::Number(normalized_automation_value(&p.value).ok_or_else(bad)?)
                    }
                    None => score_adapter::value(&p.value)?,
                },
                curve,
                tension: p.tension,
                curvature: p.curvature,
            },
        ))
    }
    points.sort_by_key(|p| p.0);
    if points.is_empty() {
        return Err(bad());
    }
    if discrete {
        // Discrete patch receivers use the earliest in-window message at
        // entry. Carry the last earlier anchor to the head unless an exact
        // write is already there. A held terminal is audible only if
        // the final half-open range extends past the written end.
        let head = points.partition_point(|(at, _)| *at < w.start);
        let exact = points.get(head).is_some_and(|(at, _)| *at == w.start);
        let keep = if exact { head } else { head.saturating_sub(1) };
        points.drain(..keep);
        points.retain(|(at, _)| *at < w.end || (c.hold && *at == w.end));
        if points.is_empty() || points[0].0 > w.start {
            return Err(bad());
        }
    }
    if clip_held_insert {
        held_curve::clip_points(clock, w, &mut points).ok_or_else(bad)?;
    } else if c.hold && points.last().is_some_and(|(q, _)| *q > w.end) {
        return Err(bad());
    }
    let mut lfo = score::LaneLfo::default();
    if let Some(settings) = c.lfo {
        let unsupported = || gap(c.target.canonical_text(), PlaybackGap::LfoSettings);
        for (present, field) in [
            (settings.random.is_some(), PlaybackGap::LfoRandom),
            (settings.retrigger.is_some(), PlaybackGap::LfoRetrigger),
            (settings.clock.is_some(), PlaybackGap::LfoClock),
            (c.hold, PlaybackGap::LfoHold),
            (pass.placement.offset.is_some(), PlaybackGap::LfoOffset),
        ] {
            if present {
                return Err(gap(c.target.canonical_text(), field));
            }
        }
        if let Some(phase) = settings.phase_degrees {
            // Exact wrapping preserves the remainder of a large authored angle.
            let turn = 360 * 10_i128.pow(phase.scale());
            lfo.phase_cycles = (phase.mantissa().rem_euclid(turn) as f64 / turn as f64).fract();
        }
        lfo.speed = match settings.speed {
            LfoSpeed::Hertz(hz) => score::LfoSpeed::Hz { hz },
            LfoSpeed::Period(q) => {
                let length = q.checked_div(Rational::from_i128(4))?;
                score::LfoSpeed::Note {
                    numerator: length.numerator().try_into().map_err(|_| unsupported())?,
                    denominator: length.denominator().try_into().map_err(|_| unsupported())?,
                }
            }
        };
        lfo.amount = match c.amount {
            Some(Value::Number(n)) => n,
            Some(Value::Level(Level::Percent(n))) => n / 100.0,
            None => lfo.amount,
            _ => return Err(unsupported()),
        };
    } else if c.amount.is_some() {
        return Err(bad());
    }
    Ok(AutomationLane {
        param: String::new(),
        address: None,
        playlist_lane: None,
        time_range: Some(range(w.start, w.end)),
        muted: false,
        ppq: 0,
        hold: c.hold,
        mode: c.mode.unwrap_or_default(),
        lfo,
        smoothing_ms: c.smoothing.map_or(0.0, |t| t.to_f64() * 1000.0),
        preserve_discontinuities: false,
        continuous_pitch: false,
        value_mapping: c.value_mapping,
        points: points.into_iter().map(|(_, p)| p).collect(),
    })
}

pub(super) struct Projection<'a> {
    pub nodes: &'a mixer::Nodes,
    pub lookup: &'a routing::OutputLookup<'a>,
    pub capabilities: &'a validation::Capabilities,
    pub purpose: ScorePurpose,
    pub preview: Option<&'a projection::Scope<'a>>,
    /// The caller's proof that validation with these capabilities found no error.
    pub validated: bool,
    pub reads: Option<&'a mut ReadIndex>,
}

pub(super) fn project(
    input: &Project,
    plan: &mut Schedule,
    output: &mut score::Project,
    clock: &Clock,
    options: Projection<'_>,
) -> Result<()> {
    let Projection {
        nodes,
        lookup,
        capabilities,
        purpose,
        preview,
        validated,
        reads,
    } = options;
    let (input, horizon) = preview.map_or((input, plan.horizon), |scope| {
        (scope.original, scope.omitted_end.max(plan.horizon))
    });
    let targets = Targets {
        project: input,
        instances: &plan.instances,
        nodes,
        lookup,
        clip_receivers: Default::default(),
        preset_receivers: Default::default(),
    };
    let mut groups = BTreeMap::<Binding, Vec<Write>>::new();
    // Direct callers of lower() need not have validated the document.
    // Check references, effect selectors and point domains before treating
    // an absent receiver as dormant. Do this at most once per lowering.
    let valid = std::cell::LazyCell::new(|| {
        preview.is_some()
            || validated
            || input
                .validate_with(capabilities)
                .iter()
                .all(|finding| finding.severity() != validation::Severity::Error)
    });
    for pass in &plan.occurrences {
        let ClipContent::Automation(c) = &pass.clip.content else {
            continue;
        };
        if !c.has_valid_receiver_target() {
            return Err(LowerError::InvalidProject);
        }
        if !lookup.accepts_automation_receiver(c) {
            continue;
        }
        if purpose == ScorePurpose::Midi
            && !c.target.parameter_identity().is_some_and(|parameter| {
                matches!(parameter, ParameterIdentity::SchemaPath(path) if is_pitch_bend_lane(&path.joined()))
                    && matches!(c.target, Address::ClipParameter { .. } | Address::PresetParameter { .. })
            })
        {
            continue;
        }
        if c.lfo.is_some() && pass.index != 0 {
            continue;
        }
        if targets.without_instruments(&c.target) {
            if !*valid {
                return Err(LowerError::InvalidProject);
            }
            continue;
        }
        let mut w = pass.window;
        if c.lfo.is_some() {
            let (_, _, total) = clock.span(pass.placement)?;
            w.end = w.start.checked_add(total)?;
        }
        if let Some(receivers) = c
            .target
            .preset_name()
            .and_then(|n| targets.preset_receivers().get(n))
        {
            let bytes = c
                .target
                .canonical_text()
                .len()
                .checked_mul(receivers.len())
                .ok_or(LowerError::Limit)?;
            plan.budget.payload(bytes)?;
        }
        let receivers = targets.resolve(c, output)?;
        for binding in receivers {
            plan.budget.charge(c.points.len() + 1)?;
            let owner_len = match binding.owner {
                Owner::Track(i) => output.tracks[i].name.len(),
                Owner::Bus(i) => output.buses[i].name.len(),
                Owner::Master => 0,
            };
            plan.budget
                .payload((owner_len + binding.parameter.len()) * 2)?;
            // A projected write can add a base reset. For n previous
            // writes the new pair checks cost at most 2*(2*n)+1.
            let prior = groups.get(&binding).map_or(0, Vec::len);
            plan.budget.charge(4 * prior + 1)?;
            for p in &c.points {
                if let Value::Text(text) | Value::Symbol(text) = &p.value {
                    plan.budget.payload(text.len())?;
                }
            }
            if binding.hosted && !c.supports_hosted_playback() {
                return Err(gap(
                    c.target.canonical_text(),
                    PlaybackGap::AutomationWindow,
                ));
            }
            let name = (!binding.hosted)
                .then(|| crate::automation::decode_plugin_automation_param(&binding.parameter))
                .flatten();
            let patch = name.as_deref().map(patch::PatchControl::new).transpose()?;
            let mut lane = prepare(clock, c, pass, patch.as_ref(), binding.hosted)?;
            lane.param.clone_from(&binding.parameter);
            groups.entry(binding).or_default().push(Write {
                window: w,
                placement: pass.placement.id,
                clip: pass.clip.id,
                lane,
            });
        }
    }
    let mut readback = reads
        .filter(|_| !groups.is_empty())
        .map(|index| readback::Writers::new(index, input, plan, nodes, groups.keys()));
    for (binding, mut writes) in groups {
        writes.sort_by_key(|w| w.window.start);
        let mut writes = writes.into_iter().peekable();
        while let Some(mut w) = writes.next() {
            let next = writes.peek();
            if let Some(other) = next
                && w.window.end > other.window.start
            {
                return Err(LowerError::Overlap {
                    first: w.placement,
                    second: other.placement,
                    parameter: binding.parameter.clone(),
                });
            }
            let stop = next.map_or(horizon, |other| other.window.start);
            let end = if w.lane.hold { stop } else { w.window.end };
            w.lane.time_range = Some(range(w.window.start, end));
            if let Some(readback) = &mut readback {
                readback.record(output, &binding, &w, end);
            }
            if binding.parameter.is_empty() {
                gain(output, binding.owner, w.lane)?;
                continue;
            }
            match binding.owner {
                Owner::Bus(i) => {
                    let b = &mut output.buses[i];
                    effect_lane(&b.effects, &mut b.automation, w.lane, end, stop)?;
                }
                Owner::Master => {
                    let m = output.master.as_mut().ok_or(LowerError::InvalidProject)?;
                    effect_lane(&m.effects, &mut m.automation, w.lane, end, stop)?;
                }
                Owner::Track(i) => {
                    if w.lane.is_lfo() || w.lane.smoothing_ms != 0.0 {
                        return Err(gap(&binding.parameter, PlaybackGap::AutomationWindow));
                    }
                    if is_pitch_bend_lane(&binding.parameter) {
                        if w.lane.value_mapping.is_some() {
                            return Err(gap(&binding.parameter, PlaybackGap::AutomationWindow));
                        }
                        w.lane.continuous_pitch = true;
                        if end < stop {
                            let mut reset = w.lane.clone();
                            reset.time_range = Some(range(end, stop));
                            reset.mode = LaneMode::Envelope;
                            reset.lfo = Default::default();
                            reset.smoothing_ms = 0.0;
                            reset.value_mapping = None;
                            reset.points = vec![point(end, ParamValue::Cents(0.0))];
                            output.tracks[i].push_automation(w.lane);
                            output.tracks[i].push_automation(reset);
                        } else {
                            output.tracks[i].push_automation(w.lane);
                        }
                    } else if end < stop {
                        // The patch writer keeps its last value. An
                        // ordinary end needs a reproducible base write.
                        let name =
                            crate::automation::decode_plugin_automation_param(&binding.parameter)
                                .ok_or(LowerError::InvalidProject)?;
                        let base = output.presets[i]
                            .params
                            .iter()
                            .find(|(key, _)| *key == name)
                            .ok_or_else(|| gap(&name, PlaybackGap::AutomationWindow))?;
                        let mut reset = w.lane.clone();
                        reset.time_range = Some(range(end, stop));
                        let native = base
                            .1
                            .as_f64()
                            .ok_or_else(|| gap(&name, PlaybackGap::ParameterValue))?;
                        reset.points =
                            vec![point(end, patch::PatchControl::new(&name)?.point(native)?)];
                        output.tracks[i].push_automation(w.lane);
                        output.tracks[i].push_automation(reset);
                    } else {
                        output.tracks[i].push_automation(w.lane)
                    }
                }
            }
        }
    }
    Ok(())
}

fn point(q: Rational, value: ParamValue) -> score::AutomationPoint {
    score::AutomationPoint {
        position: Position::from_quarters(q),
        value,
        curve: Curve::Linear,
        tension: None,
        curvature: None,
    }
}

fn effect_lane(
    chain: &[score::Effect],
    lanes: &mut Vec<AutomationLane>,
    lane: AutomationLane,
    end: Rational,
    stop: Rational,
) -> Result<()> {
    use oc_device_schema::effect_slot::SlotControl;
    if end < stop {
        // The device retains its last write even outside a scoped lane.
        // Emit one explicit base interval up to the next writer.
        let bad = || gap(&lane.param, PlaybackGap::AutomationWindow);
        let (selector, key) = lane.effect_lane().ok_or_else(bad)?;
        let effect =
            &chain[crate::automation::resolve_effect(chain, selector).map_err(|_| bad())?];
        let base = if let Some((_, value)) = effect.params.iter().find(|(k, _)| k == key) {
            value.clone()
        } else {
            match SlotControl::from_id(key) {
                Some(SlotControl::Enabled) => ParamValue::Bool(!effect.bypass),
                Some(SlotControl::Wet) => ParamValue::Number(SlotControl::DEFAULT_WET),
                None => ParamValue::Number(
                    effect
                        .effect_type
                        .device_id()
                        .and_then(oc_device_schema::find_device)
                        .and_then(|d| d.params.iter().find(|p| p.id == key))
                        .ok_or_else(bad)?
                        .default,
                ),
            }
        };
        let mut reset = lane.clone();
        reset.time_range = Some(range(end, stop));
        reset.mode = LaneMode::Envelope;
        reset.lfo = Default::default();
        reset.smoothing_ms = 0.0;
        // The saved base is already in the receiver's unit.
        reset.value_mapping = None;
        reset.points = vec![point(end, base)];
        lanes.push(lane);
        lanes.push(reset);
    } else {
        lanes.push(lane)
    }
    Ok(())
}

fn gain(output: &mut score::Project, owner: Owner, lane: AutomationLane) -> Result<()> {
    let bad = || gap("volume", PlaybackGap::ClipMix);
    if lane.is_lfo() || lane.smoothing_ms != 0.0 {
        return Err(bad());
    }
    let (base, clips) = match owner {
        Owner::Track(i) => {
            let t = &mut output.tracks[i];
            if t.mix.sends.iter().any(|s| s.pre_fader) {
                return Err(bad());
            }
            (t.mix.volume_db, &mut t.gain_automation)
        }
        Owner::Bus(i) => (
            output.buses[i].volume_db,
            &mut output.buses[i].gain_automation,
        ),
        Owner::Master => {
            // The master fader exists even without an explicit @master.
            let m = output.master.get_or_insert_default();
            (m.volume_db, &mut m.gain_automation)
        }
    };
    // The score gain envelope interpolates linear amplitude multipliers.
    // Convert each absolute dB or percent anchor before interpolation.
    let mut points = lane.points;
    for p in &mut points {
        let level = match p.value {
            ParamValue::Db(n) => Level::Db(n),
            ParamValue::Percentage(n) => Level::Percent(n),
            _ => return Err(bad()),
        };
        p.value = ParamValue::Number(mixer::amount(Some(level))? / 10.0_f64.powf(base / 20.0));
    }
    clips.push(score::GainAutomation {
        time_range: lane.time_range.ok_or_else(bad)?,
        ppq: oc_device_schema::automation_curves::DEFAULT_GAIN_PPQ,
        interpolation: score::GainInterpolation::Segments,
        points,
        playlist_lane: None,
        value_mapping: None,
        preserve_discontinuities: false,
    });
    Ok(())
}

#[cfg(test)]
mod lfo_tests {
    use crate::ast::Project;
    use crate::automation::value_at;
    use crate::timing::ProjectClock;

    fn phased_lane(speed: &str, phase: &str) -> Project {
        crate::authored::parse(&format!(
            r#"@project
  tempo: 120
    @2:1 60
@bus b
  effects:
    - gain: factor=1
@clip wobble | automation: bus(b).fx1.factor, mode: lfo, {speed}{phase}
  @0 0.5
  @1 1
@track modulation
  clip: wobble [2 - 5.25], x2
"#
        ))
        .unwrap()
        .lower()
        .unwrap()
    }

    #[test]
    fn authored_lfo_phase_preserves_gate_and_cycle_through_tempo_and_repeat_edges() {
        for (speed, after_tempo_change) in [("period: q", 0.75), ("rate: 2Hz", 0.875)] {
            let score = phased_lane(speed, ", phase: 90deg");
            let lanes = &score.buses[0].automation;
            assert_eq!(lanes.len(), 1);
            let lane = &lanes[0];
            let clock = ProjectClock::new(&score.properties).unwrap();
            let value = |quarter| {
                value_at(lane, &clock, 48_000, quarter, |value| {
                    Ok(value.as_f64().unwrap())
                })
                .unwrap()
            };
            assert_eq!(value(1.75), None);
            assert_eq!(value(2.0), Some(0.625));
            assert_eq!(value(2.25), Some(0.75));
            assert_eq!(value(2.75), Some(0.5));
            assert_eq!(value(4.25), Some(after_tempo_change));
            assert_eq!(value(5.25), Some(after_tempo_change));
            assert_eq!(value(8.5), None);
        }
    }

    #[test]
    fn authored_lfo_phase_wraps_exact_angles_and_survives_score_round_trip() {
        for (setting, cycles) in [
            ("", 0.0),
            (", phase: 0.25cycles", 0.25),
            (", phase: -90deg", 0.75),
            (", phase: 360000000000000000000000000090deg", 0.25),
            (", phase: 1cycles", 0.0),
        ] {
            let score = phased_lane("period: q", setting);
            let lane = &score.buses[0].automation[0];
            assert_eq!(lane.lfo.phase_cycles, cycles);
            let text = crate::serialize(&score);
            assert_eq!(text.contains(" phase="), cycles != 0.0);
            let reparsed = crate::parse(&text).unwrap();
            assert_eq!(reparsed.buses[0].automation[0].lfo.phase_cycles, cycles);
            let json = serde_json::to_value(lane.lfo).unwrap();
            assert_eq!(json.get("phase_cycles").is_some(), cycles != 0.0);
            let json_round_trip: crate::ast::LaneLfo = serde_json::from_value(json).unwrap();
            assert_eq!(json_round_trip, lane.lfo);
        }
    }
}

#[cfg(test)]
mod hosted_tests {
    use super::*;

    const SOURCE: &str = r##"
@preset Keys | source: clap, plugin: "org.opencompose.fixture"
@clip music
  - voice | preset: Keys
    @0 C4 q
@clip early | automation: clip(music).voice."Original title"#7, receiver: "clap:org.opencompose.fixture", hold, length: q
  @0 25%
@clip later | automation: clip(music).voice."New title"#7, receiver: "clap:org.opencompose.fixture", hold, length: q
  @0 0.75
@track Score
  clip: music [0 - 4]
@track Automation
  clip: early [0 - 1]
  clip: later [2 - 3]
"##;

    #[test]
    fn hosted_controls_lower_by_native_id_and_remain_held_through_the_gap() {
        let project = crate::authored::parse(SOURCE).unwrap();
        let (_, reopened) =
            crate::authored::serialize_and_reopen(&project, Default::default()).unwrap();
        assert_eq!(reopened, project);
        let score = project.lower().unwrap();
        let lanes: Vec<_> = score.tracks[0].automation().collect();
        assert_eq!(lanes.len(), 2);
        assert_eq!(lanes[0].param, lanes[1].param);
        let native = crate::automation::decode_plugin_automation_param(&lanes[0].param).unwrap();
        assert_eq!(
            crate::automation::clap_automation_id(&native, "org.opencompose.fixture"),
            Some(7)
        );
        assert_eq!(
            lanes[0].time_range,
            Some(range(Rational::zero(), Rational::from_i128(2)))
        );
        assert_eq!(lanes[0].points[0].value, ParamValue::Number(0.25));
        assert_eq!(
            lanes[1].time_range,
            Some(range(Rational::from_i128(2), Rational::from_i128(4)))
        );
    }

    #[test]
    fn hosted_capture_receiver_change_keeps_source_and_disables_writes() {
        let source = SOURCE.replacen(
            "plugin: \"org.opencompose.fixture\"",
            "plugin: \"org.opencompose.another\"",
            1,
        );
        let project = crate::authored::parse(&source).unwrap();
        let findings = project.validate();
        assert_eq!(
            findings
                .iter()
                .filter(|finding| {
                    finding.code() == "authored.hosted_receiver_changed"
                        && finding.severity() == validation::Severity::Warning
                })
                .count(),
            2
        );
        assert!(
            project.lower().unwrap().tracks[0]
                .automation()
                .next()
                .is_none()
        );
        assert!(
            crate::authored::serialize(&project)
                .contains("receiver: \"clap:org.opencompose.fixture\"")
        );
        assert!(
            crate::authored::parse(&SOURCE.replace(".\"Original title\"#7", ".filter.cutoff"))
                .is_err()
        );
        assert!(
            crate::authored::parse(
                &SOURCE.replace("clap:org.opencompose.fixture", "Friendly Name")
            )
            .is_err()
        );
    }
    #[test]
    fn hosted_vst3_capture_keeps_the_class_and_installation_pin() {
        let class = "vst3:cid:00112233445566778899AABBCCDDEEFF";
        let bound = format!("{class}#{}", "a".repeat(64));
        let source = SOURCE
            .replace(
                "clap, plugin: \"org.opencompose.fixture\"",
                &format!("vst3, plugin: \"{bound}\""),
            )
            .replace("clap:org.opencompose.fixture", &bound);
        let project = crate::authored::parse(&source).unwrap();
        let score = project.lower().unwrap();
        let lane = score.tracks[0].automation().next().unwrap();
        let key = crate::automation::decode_plugin_automation_param(&lane.param).unwrap();
        let expected = if cfg!(windows) {
            "native_vst3_33221100554477668899aabbccddeeff_7_"
        } else {
            "native_vst3_00112233445566778899aabbccddeeff_7_"
        };
        assert_eq!(key, expected);
        let moved = source.replacen(&bound, &format!("{class}#{}", "b".repeat(64)), 1);
        let moved = crate::authored::parse(&moved).unwrap();
        assert!(
            moved.lower().unwrap().tracks[0]
                .automation()
                .next()
                .is_none()
        );
    }
}
