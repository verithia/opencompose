//! Resolve addresses before grouping curves. A held tail ends at the next
//! writer, even when that writer later releases to the base value.
use super::mixer::NodeOwner;
use super::*;
use crate::{
    address::{EffectSelector, MixControl},
    ast::{AutomationLane, ParamValue, TimeRange},
    automation::{encode_plugin_automation_param, is_pitch_bend_lane, resolve_effect_selector},
};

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
}

struct Targets<'a> {
    tracks: BTreeMap<&'a str, BTreeMap<&'a str, Vec<usize>>>,
    nodes: &'a mixer::Nodes,
    ids: Vec<PerformanceId>,
    lookup: &'a routing::OutputLookup<'a>,
    catalog: &'a routing::PortCatalog,
    presets: BTreeMap<&'a str, PresetId>,
    preset_ids: Vec<PresetId>,
    inherited: BTreeMap<&'a str, Vec<usize>>,
}
impl Targets<'_> {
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
                .tracks
                .get(clip.as_str())
                .is_none_or(|entries| !entries.contains_key(instrument.as_str())),
            Address::PresetParameter { preset, .. }
            | Address::PresetOutputEffect { preset, .. } => self
                .inherited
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
            let mut name = parameter()?;
            let parameter = if is_pitch_bend_lane(&name) {
                "pitch_bend".to_owned()
            } else {
                if !synth_control::bind(&mut name)
                    || output.presets[index].plugin.as_deref()
                        != Some(oc_device_schema::synth::SYNTH_PLUGIN_ID)
                {
                    return Err(bad());
                }
                encode_plugin_automation_param(&name)
            };
            Ok(Binding {
                owner: Owner::Track(index),
                parameter,
            })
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
            let parameter = parameter()?;
            if let Some(bounds) = mapped {
                mapping::check_receiver(&chain[slot].effect_type, &parameter, bounds)
                    .map_err(|_| bad())?;
            }
            Ok(Binding {
                owner,
                parameter: format!("fx{}.{}", slot + 1, parameter),
            })
        };
        let resolved_effect = |index: usize, slot: usize| {
            let parameter = parameter()?;
            if let Some(bounds) = mapped {
                let device = &output.buses[index].effects[slot].effect_type;
                mapping::check_receiver(device, &parameter, bounds).map_err(|_| bad())?;
            }
            Ok(Binding {
                owner: Owner::Bus(index),
                parameter: format!("fx{}.{}", slot + 1, parameter),
            })
        };
        let gain = |owner| Binding {
            owner,
            parameter: String::new(),
        };
        // A definition-level address reaches every performance of the
        // definition. Each performance owns its own fader, inserts and tail.
        let tracks = |clip: &str, name: &str| {
            self.tracks
                .get(clip)
                .and_then(|entries| entries.get(name))
                .ok_or_else(bad)
        };
        Ok(match a {
            Address::BusEffect {
                bus, effect: fx, ..
            } => vec![effect(Some(NodeOwner::Bus(bus.clone())), fx)?],
            Address::MasterEffect { effect: fx, .. } => vec![effect(None, fx)?],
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
                    resolved_effect(index, slot)
                })
                .collect::<Result<_>>()?,
            Address::ClipParameter {
                clip,
                instrument: name,
                ..
            } => tracks(clip, name)?
                .iter()
                .map(|&i| instrument(i))
                .collect::<Result<_>>()?,
            Address::PresetParameter { preset, .. } => self
                .inherited
                .get(preset.as_str())
                .ok_or_else(bad)?
                .iter()
                .map(|&i| instrument(i))
                .collect::<Result<_>>()?,
            Address::PresetOutputEffect {
                preset,
                output: selector,
                effect: fx,
                ..
            } => {
                let id = *self.presets.get(preset.as_str()).ok_or_else(bad)?;
                let port = self
                    .catalog
                    .resolve(id, selector)
                    .map_err(|_| gap(selector.canonical_text(), PlaybackGap::OutputSelector))?;
                if port.support == routing::PortSupport::NeedsFacts {
                    return Err(gap(selector.canonical_text(), PlaybackGap::OutputSelector));
                }
                self.inherited
                    .get(preset.as_str())
                    .ok_or_else(bad)?
                    .iter()
                    .map(|&i| NodeOwner::Output(self.ids[i], port.id.clone()))
                    .filter(|key| self.nodes.inserts.contains_key(key))
                    .map(|key| effect(Some(key), fx))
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
            Address::MasterMix { .. } if output.master.is_some() => vec![gain(Owner::Master)],
            Address::ClipMix {
                clip,
                instrument: Some(name),
                control: MixControl::Vol,
                output: selector,
            } => {
                let selector = selector.as_ref().unwrap_or(&OutputSelector::Main);
                let mut bindings = Vec::new();
                for &i in tracks(clip, name)? {
                    let port = self
                        .catalog
                        .resolve(self.preset_ids[i], selector)
                        .map_err(|_| gap(selector.canonical_text(), PlaybackGap::OutputSelector))?;
                    if port.support == routing::PortSupport::NeedsFacts {
                        return Err(gap(selector.canonical_text(), PlaybackGap::OutputSelector));
                    }
                    let aux = port.number != Some(1);
                    let key = NodeOwner::Output(self.ids[i], port.id);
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
                            .map_or(Owner::Track(i), Owner::Bus),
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
) -> Result<AutomationLane> {
    let discrete = patch.is_some_and(patch::PatchControl::discrete);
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
        if (q.is_negative() && !discrete) || p.bezier.is_some() {
            return Err(bad());
        }
        points.push((
            q,
            score::AutomationPoint {
                position: Position::from_quarters(if discrete { q.max(w.start) } else { q }),
                value: match patch {
                    Some(control) => control.point(control.native(&p.value)?)?,
                    None => score_adapter::value(&p.value)?,
                },
                curve: p.curve.unwrap_or_default(),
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
    if c.hold && points.last().is_some_and(|(q, _)| *q > w.end) {
        return Err(bad());
    }
    let mut lfo = score::LaneLfo::default();
    if let Some(settings) = c.lfo {
        let unsupported = || gap(c.target.canonical_text(), PlaybackGap::LfoSettings);
        for (present, field) in [
            (settings.phase_degrees.is_some(), PlaybackGap::LfoPhase),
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
        value_mapping: c.value_mapping,
        points: points.into_iter().map(|(_, p)| p).collect(),
    })
}

pub(super) struct Projection<'a> {
    pub nodes: &'a mixer::Nodes,
    pub lookup: &'a routing::OutputLookup<'a>,
    pub capabilities: &'a validation::Capabilities,
    pub purpose: ScorePurpose,
}

pub(super) fn project(
    input: &Project,
    plan: &mut Schedule,
    output: &mut score::Project,
    options: Projection<'_>,
) -> Result<()> {
    let Projection {
        nodes,
        lookup,
        capabilities,
        purpose,
    } = options;
    let local = input
        .definitions()
        .filter_map(|c| match &c.content {
            ClipContent::Automation(a) => match &a.target {
                Address::ClipParameter {
                    clip, instrument, ..
                } => Some((clip.as_str(), instrument.as_str())),
                _ => None,
            },
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let mut targets = Targets {
        tracks: BTreeMap::new(),
        nodes,
        catalog: lookup.catalog(),
        lookup,
        presets: input
            .presets
            .iter()
            .map(|preset| (preset.name.as_str(), preset.id))
            .collect(),
        preset_ids: plan
            .instances
            .values()
            .map(|instance| instance.preset.id)
            .collect(),
        ids: plan.instances.keys().copied().collect(),
        inherited: BTreeMap::new(),
    };
    for (i, instance) in plan.instances.values().enumerate() {
        let key = (
            instance.clip.name.as_str(),
            instance.instrument.name.as_str(),
        );
        targets
            .tracks
            .entry(key.0)
            .or_default()
            .entry(key.1)
            .or_default()
            .push(i);
        let ids = targets.inherited.entry(&instance.preset.name).or_default();
        if !local.contains(&key) {
            ids.push(i)
        }
    }
    let clock = Clock::new(&output.properties)?;
    let mut groups = BTreeMap::<Binding, Vec<Write>>::new();
    // Direct callers of lower() need not have validated the document.
    // Check references, effect selectors and point domains before treating
    // an absent receiver as dormant. Do this at most once per lowering.
    let valid = std::cell::LazyCell::new(|| {
        input
            .validate_with(capabilities)
            .iter()
            .all(|finding| finding.severity() != validation::Severity::Error)
    });
    let mut horizon = Rational::zero();
    for pass in &plan.occurrences {
        horizon = horizon.max(pass.window.end);
        let ClipContent::Automation(c) = &pass.clip.content else {
            continue;
        };
        if purpose == ScorePurpose::Midi && !c.target.parameter_identity().is_some_and(|parameter| {
            matches!(parameter, ParameterIdentity::SchemaPath(path) if is_pitch_bend_lane(&path.joined()))
                && matches!(c.target, Address::ClipParameter { .. } | Address::PresetParameter { .. })
        }) {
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
            .and_then(|n| targets.inherited.get(n))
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
            if !is_pitch_bend_lane(&binding.parameter) {
                plan.budget.charge(4 * prior + 1)?;
            }
            for p in &c.points {
                if let Value::Text(text) | Value::Symbol(text) = &p.value {
                    plan.budget.payload(text.len())?;
                }
            }
            let name = crate::automation::decode_plugin_automation_param(&binding.parameter);
            let patch = name.as_deref().map(patch::PatchControl::new).transpose()?;
            let mut lane = prepare(&clock, c, pass, patch.as_ref())?;
            lane.param.clone_from(&binding.parameter);
            groups.entry(binding).or_default().push(Write {
                window: w,
                placement: pass.placement.id,
                lane,
            });
        }
    }
    for (binding, mut writes) in groups {
        writes.sort_by_key(|w| w.window.start);
        let mut writes = writes.into_iter().peekable();
        let mut bends = Vec::new();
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
                        pitch(&mut bends, w, stop)?;
                    } else {
                        if end < stop {
                            // The patch writer keeps its last value. An
                            // ordinary end needs a reproducible base write.
                            let name = crate::automation::decode_plugin_automation_param(
                                &binding.parameter,
                            )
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
        if let Owner::Track(i) = binding.owner
            && !bends.is_empty()
        {
            output.tracks[i].push_automation(AutomationLane {
                param: binding.parameter,
                address: None,
                playlist_lane: None,
                time_range: None,
                muted: false,
                ppq: 0,
                hold: false,
                mode: LaneMode::Envelope,
                lfo: Default::default(),
                smoothing_ms: 0.0,
                preserve_discontinuities: false,
                value_mapping: None,
                points: bends,
            });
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

fn pitch(bends: &mut Vec<score::AutomationPoint>, write: Write, next: Rational) -> Result<()> {
    let w = write.window;
    // Wheel messages in this adapter hold until the next write. Include
    // the right endpoint when deciding whether the segment needs a ramp.
    if write
        .lane
        .points
        .windows(2)
        .any(|pair| pair[0].value != pair[1].value && pair[0].curve != Curve::Stairs)
    {
        return Err(gap(&write.lane.param, PlaybackGap::PitchRamp));
    }
    let start = bends.len();
    let first = write
        .lane
        .points
        .first()
        .ok_or(LowerError::InvalidProject)?;
    bends.push(point(w.start, first.value.clone()));
    for p in write.lane.points {
        let t = p
            .position
            .exact()
            .ok_or(LowerError::InvalidProject)?
            .musical;
        if t <= w.start {
            bends[start].value = p.value
        } else if t < w.end || (write.lane.hold && t == w.end && t < next) {
            bends.push(point(t, p.value));
        }
    }
    if !write.lane.hold && w.end < next {
        bends.push(point(w.end, ParamValue::Cents(0.0)))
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
            let m = output.master.as_mut().ok_or_else(bad)?;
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
