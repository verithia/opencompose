//! Project route taps onto the score graph. A bus chain has a single
//! post-fader fan-out. Separate its input, insert and fader only when a
//! branch needs another tap.
use super::*;
use crate::{
    address::{EffectSelector, RouteEntry, SidechainOwner},
    ast::ParamValue,
};
use score_adapter::params;

pub(super) fn effects(chain: &[Effect], budget: &mut Budget) -> Result<Vec<score::Effect>> {
    budget.charge(chain.len())?;
    chain
        .iter()
        .map(|e| {
            if let EffectType::Plugin(id) = &e.device {
                budget.payload(id.len())?;
            }
            budget.payload(e.label.as_ref().map_or(0, String::len))?;
            if e.invalid_eq_widths().next().is_some() {
                return Err(LowerError::InvalidProject);
            }
            let mut attributes = params(&e.attributes, budget)?;
            let mut bypass = false;
            if let Some(i) = attributes.iter().position(|(name, _)| name == "bypass") {
                let ParamValue::Bool(b) = attributes.remove(i).1 else {
                    return Err(gap("bypass", PlaybackGap::ParameterValue));
                };
                bypass = b;
            }
            Ok(score::Effect {
                label: e.label.clone(),
                effect_type: e.device.clone(),
                params: attributes,
                bypass,
                sidechain_source: None,
            })
        })
        .collect()
}

pub(super) fn db(level: Option<Level>) -> Result<f64> {
    let n = match level {
        Some(Level::Db(n)) => n,
        Some(Level::Percent(n)) => 20.0 * (n / 100.0).log10(),
        None => 0.0,
        Some(Level::Silence) => f64::NEG_INFINITY,
    };
    if !n.is_finite() {
        return Err(gap("level", PlaybackGap::ParameterValue));
    }
    Ok(n)
}

pub(super) fn amount(level: Option<Level>) -> Result<f64> {
    let value = match level {
        Some(Level::Percent(n)) => n / 100.0,
        Some(Level::Silence) => 0.0,
        _ => 10.0_f64.powf(db(level)? / 20.0),
    };
    if !(0.0..=4.0).contains(&value) {
        return Err(gap("route level", PlaybackGap::ParameterValue));
    }
    Ok(value)
}

fn balance(pan: f64) -> score::Effect {
    use oc_device_schema::stereo_matrix::{LEFT_FROM_LEFT, RIGHT_FROM_RIGHT};
    score::Effect {
        label: None,
        effect_type: EffectType::StereoMatrix,
        params: vec![
            (
                LEFT_FROM_LEFT.id.into(),
                ParamValue::Percentage((1.0 - pan.max(0.0)) * 100.0),
            ),
            (
                RIGHT_FROM_RIGHT.id.into(),
                ParamValue::Percentage((1.0 + pan.min(0.0)) * 100.0),
            ),
        ],
        bypass: false,
        sidechain_source: None,
    }
}

// A user bus may legally have the same spelling as a rendered source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum NodeOwner {
    Bus(String),
    Instrument(String),
    Stage(usize),
}
#[derive(Default)]
pub(super) struct Nodes {
    pub inserts: BTreeMap<NodeOwner, usize>,
    pub faders: BTreeMap<NodeOwner, usize>,
    pub silent: BTreeSet<NodeOwner>,
}

#[derive(Default)]
struct Mixer<'a> {
    dormant: BTreeMap<String, &'a PresetDefinition>,
    buses: Vec<score::Bus>,
    by_name: BTreeMap<String, usize>,
    nodes: Nodes,
    keys: BTreeMap<(usize, usize), usize>,
    sink: Option<usize>,
    master: Option<usize>,
}

impl Mixer<'_> {
    fn add(&mut self, name: String) -> Result<usize> {
        let id = self.buses.len();
        if name == "master" || self.by_name.insert(name.clone(), id).is_some() {
            return Err(LowerError::InvalidProject);
        }
        self.buses.push(score::Bus {
            name,
            routes_explicit: true,
            route_entries: vec![],
            effects: vec![],
            gain_automation: vec![],
            automation: vec![],
            volume_db: 0.0,
            mute: false,
            solo: false,
            input_routes: vec![],
        });
        Ok(id)
    }
    fn stage(&mut self) -> Result<usize> {
        // Session names cannot contain control characters.
        self.add(format!("\u{1f}stage.{}", self.buses.len()))
    }
    fn connect(&mut self, from: usize, to: &str) {
        self.buses[from]
            .route_entries
            .push(RouteEntry::plain_name(to));
    }
    fn through(&mut self, from: usize) -> Result<usize> {
        let dst = self.stage()?;
        self.connect(from, &self.buses[dst].name.clone());
        Ok(dst)
    }
    fn sink(&mut self) -> Result<String> {
        if self.sink.is_none() {
            let sink = self.stage()?;
            self.buses[sink].mute = true;
            self.connect(sink, "master");
            self.sink = Some(sink);
        }
        Ok(self.buses[self.sink.unwrap()].name.clone())
    }
    fn master(&mut self) -> Result<String> {
        if self.master.is_none() {
            let send = self.stage()?;
            self.connect(send, "master");
            self.master = Some(send);
        }
        Ok(self.buses[self.master.unwrap()].name.clone())
    }
    fn detector(
        &mut self,
        owner: &SidechainOwner,
        selector: &EffectSelector,
        input: u32,
        budget: &mut Budget,
    ) -> Result<String> {
        let key = match owner {
            SidechainOwner::Bus(name) => NodeOwner::Bus(name.clone()),
            SidechainOwner::Clip {
                clip,
                instrument,
                output,
            } if output.is_main_port() => NodeOwner::Instrument(instance_key(clip, instrument)),
            _ => return Err(gap(selector.canonical_text(), PlaybackGap::OutputSelector)),
        };
        let unsupported = || {
            gap(
                RouteDestination::Sidechain {
                    owner: owner.clone(),
                    effect: selector.clone(),
                    input,
                }
                .canonical_text(),
                PlaybackGap::SidechainSend,
            )
        };
        let receiver = self.nodes.inserts.get(&key).copied();
        let dormant;
        let effects = if let Some(receiver) = receiver {
            &self.buses[receiver].effects
        } else if let NodeOwner::Instrument(name) = &key
            && let Some(preset) = self.dormant.get(name)
        {
            dormant = chain(preset, &OutputSelector::Main, budget)?;
            &dormant
        } else {
            return Err(unsupported());
        };
        let slot = crate::automation::resolve_effect_selector(effects, selector)
            .map_err(|_| unsupported())?;
        if input != 1
            || !crate::validator::accepts_sidechain_input(&effects[slot], input)
            || effects[slot].effect_type.device_id().is_none()
        {
            return Err(unsupported());
        }
        if let Some(receiver) = receiver
            && let Some(&index) = self.keys.get(&(receiver, slot))
        {
            return Ok(self.buses[index].name.clone());
        }
        // Dormant keys still need distinct destinations when multiple
        // definition-wide sends leave the same bus. None has a return.
        let key = self.stage()?;
        let sink = self.sink()?;
        self.connect(key, &sink);
        if let Some(receiver) = receiver {
            self.buses[receiver].effects[slot].sidechain_source =
                Some(self.buses[key].name.clone());
            self.keys.insert((receiver, slot), key);
        }
        Ok(self.buses[key].name.clone())
    }
    fn destination(&mut self, r: &Route, budget: &mut Budget) -> Result<String> {
        if r.layout.is_some() {
            return Err(gap(
                r.destination.canonical_text(),
                PlaybackGap::SendRouteLayout,
            ));
        }
        if matches!(r.scope, Some(RouteScope::Placement(_))) {
            return Err(gap(
                r.destination.canonical_text(),
                PlaybackGap::BusRouteScope,
            ));
        }
        match &r.destination {
            RouteDestination::Master => Ok("master".into()),
            RouteDestination::Bus(n) if self.by_name.contains_key(n) => Ok(n.clone()),
            RouteDestination::Bus(n) => Err(LowerError::UnknownBus(n.clone())),
            RouteDestination::Sidechain {
                owner,
                effect,
                input,
            } => self.detector(owner, effect, *input, budget),
        }
    }
    fn begin(
        &mut self,
        owner: &NodeOwner,
        input: usize,
        mix: &OutputMix,
        fx: Vec<score::Effect>,
    ) -> Result<()> {
        let slot = if matches!(&mix.routes,AuthoredRoutes::Explicit(routes) if routes.iter().any(|r|r.tap==Some(RouteTap::PreFx)))
        {
            self.through(input)?
        } else {
            input
        };
        self.buses[slot].effects = fx;
        if self.nodes.inserts.insert(owner.to_owned(), slot).is_some() {
            return Err(LowerError::InvalidProject);
        }
        Ok(())
    }
    fn finish(
        &mut self,
        owner: &NodeOwner,
        input: usize,
        mix: &OutputMix,
        budget: &mut Budget,
    ) -> Result<()> {
        let insert = self.nodes.inserts[owner];
        let fader = if matches!(&mix.routes,AuthoredRoutes::Explicit(routes) if routes.iter().any(|r|r.tap==Some(RouteTap::Pre)))
        {
            self.through(insert)?
        } else {
            insert
        };
        self.nodes.faders.insert(owner.to_owned(), fader);
        let pan = mix.pan.unwrap_or_default();
        if pan != 0.0 {
            self.buses[fader].effects.push(balance(pan))
        }
        if matches!(mix.gain, Some(Level::Percent(0.0) | Level::Silence)) {
            self.nodes.silent.insert(owner.to_owned());
            self.buses[fader].mute = true
        } else {
            self.buses[fader].volume_db = db(mix.gain)?
        }
        match &mix.routes {
            AuthoredRoutes::Omitted => self.connect(fader, "master"),
            AuthoredRoutes::Explicit(routes) => {
                for route in routes {
                    let dest = self.destination(route, budget)?;
                    let mut stage = match route.tap.unwrap_or_default() {
                        RouteTap::Post => fader,
                        RouteTap::Pre => insert,
                        RouteTap::PreFx => input,
                    };
                    let pan = route.pan.unwrap_or_default();
                    let gain = amount(route.level)?;
                    if gain != 1.0 || pan != 0.0 || route.name.is_some() {
                        stage = self.through(stage)?;
                        if gain == 0.0 {
                            self.buses[stage].mute = true
                        } else {
                            self.buses[stage].volume_db = db(route.level)?
                        }
                        if pan != 0.0 {
                            self.buses[stage].effects.push(balance(pan))
                        }
                    }
                    self.connect(stage, &dest)
                }
                if self.buses[fader].route_entries.is_empty() {
                    let sink = self.sink()?;
                    self.connect(fader, &sink);
                }
            }
        }
        Ok(())
    }
}

fn send(target: String, source: Option<score::SendSource>) -> score::Send {
    score::Send {
        target,
        amount: 1.0,
        source,
        pre_fader: false,
        pan: 0.0,
        destination: None,
        tap: RouteTap::Post,
        layout: None,
        scope: RouteScope::All,
        name: None,
    }
}

fn has_destination(mix: &OutputMix) -> bool {
    // Omission sends to master. Even a sidechain-only or zero-level send
    // retains the voice, regardless of the current fader or mute state.
    !matches!(&mix.routes, AuthoredRoutes::Explicit(routes) if routes.is_empty())
}

pub(super) fn project(
    input: &Project,
    plan: &mut Schedule,
    output: &mut score::Project,
    samples: &BTreeMap<String, &OutputMix>,
    purpose: ScorePurpose,
) -> Result<Nodes> {
    let mut mixer = Mixer::default();
    let presets = input
        .presets
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect::<BTreeMap<_, _>>();
    for clip in input.definitions() {
        let ClipContent::Instrument(c) = &clip.content else {
            continue;
        };
        let explicit = c
            .outputs
            .iter()
            .map(|o| o.instrument)
            .collect::<BTreeSet<_>>();
        for entry in &c.instruments {
            if entry.main_mix.is_none() && explicit.contains(&entry.id) {
                continue;
            }
            let key = instance_key(&clip.name, &entry.name);
            if !plan.instances.contains_key(&key)
                && let Some(&p) = presets.get(entry.preset.as_str())
            {
                plan.budget.payload(key.len())?;
                mixer.dormant.insert(key, p);
            }
        }
    }
    let mut nodes = Vec::new();
    for b in &input.buses {
        let index = mixer.add(b.name.clone())?;
        mixer.buses[index].mute = b.muted;
        let owner = NodeOwner::Bus(b.name.clone());
        mixer.begin(
            &owner,
            index,
            &b.mix,
            effects(&b.effects, &mut plan.budget)?,
        )?;
        nodes.push((owner, index, &b.mix));
    }
    let default_mix = OutputMix::default();
    for track in &mut output.tracks {
        let key = &track.name;
        let Some(instance) = plan.instances.get_mut(key) else {
            continue;
        };
        let ClipContent::Instrument(c) = &instance.clip.content else {
            unreachable!()
        };
        let mut has_extra = false;
        let mut connected_extra = false;
        for o in c
            .outputs
            .iter()
            .filter(|o| o.instrument == instance.instrument.id)
        {
            has_extra = true;
            connected_extra |= has_destination(&o.mix);
            let unsupported = || gap(o.selector.canonical_text(), PlaybackGap::OutputSelector);
            let OutputSelector::Output(number) = o.selector else {
                return Err(unsupported());
            };
            if number <= 1
                || !matches!(
                    instance.preset.source,
                    PresetSource::Device {
                        kind: DeviceKind::Vst2 | DeviceKind::Vst3 | DeviceKind::Clap,
                        ..
                    }
                )
            {
                return Err(unsupported());
            }
            let source = score::SendSource {
                owner: key.clone(),
                output: number.try_into().map_err(|_| unsupported())?,
            };
            let index = mixer.stage()?;
            let owner = NodeOwner::Stage(index);
            let chain = chain(instance.preset, &o.selector, &mut plan.budget)?;
            mixer.begin(&owner, index, &o.mix, chain)?;
            nodes.push((owner, index, &o.mix));
            track
                .mix
                .sends
                .push(send(mixer.buses[index].name.clone(), Some(source)));
        }
        let main = instance
            .instrument
            .main_mix
            .as_ref()
            .or((!has_extra).then_some(&default_mix));
        if purpose == ScorePurpose::Playback
            && !connected_extra
            && !main.is_some_and(has_destination)
        {
            // Keep the routing graph and automation receivers. Prune both
            // sides of the note-to-span mapping before checking ownership.
            track.phrases[0].events.clear();
            instance.events.clear();
        }
        let Some(mix) = main else {
            track.mix.output = Some(mixer.sink()?);
            continue;
        };
        let chain = chain(instance.preset, &OutputSelector::Main, &mut plan.budget)?;
        if !chain.is_empty() {
            let index = mixer.stage()?;
            let owner = NodeOwner::Instrument(key.clone());
            mixer.begin(&owner, index, mix, chain)?;
            nodes.push((owner, index, mix));
            track.mix.output = Some(mixer.buses[index].name.clone());
        }
    }
    for (owner, index, mix) in nodes {
        mixer.finish(&owner, index, mix, &mut plan.budget)?;
    }
    for track in &mut output.tracks {
        if track.mix.output.is_some() {
            continue;
        }
        let Some(mix) = plan
            .instances
            .get(&track.name)
            .and_then(|i| i.instrument.main_mix.as_ref())
            .or_else(|| samples.get(&track.name).copied())
        else {
            continue;
        };
        let silent = matches!(mix.gain, Some(Level::Silence | Level::Percent(0.0)));
        if silent {
            mixer
                .nodes
                .silent
                .insert(NodeOwner::Instrument(track.name.clone()));
        } else {
            track.mix.volume_db = db(mix.gain)?
        }
        track.mix.pan = mix.pan.unwrap_or_default();
        if let AuthoredRoutes::Explicit(routes) = &mix.routes {
            track.mix.output = Some(mixer.sink()?);
            for r in routes {
                let mut dest = mixer.destination(r, &mut plan.budget)?;
                if dest == "master" {
                    dest = mixer.master()?
                }
                let mut s = send(dest, None);
                s.tap = match r.tap.unwrap_or_default() {
                    RouteTap::PreFx | RouteTap::Pre => RouteTap::Pre,
                    RouteTap::Post => RouteTap::Post,
                };
                s.pre_fader = s.tap == RouteTap::Pre;
                s.amount = if silent && !s.pre_fader {
                    0.0
                } else {
                    amount(r.level)?
                };
                s.pan = r.pan.unwrap_or_default();
                s.name = r.name.clone();
                track.mix.sends.push(s);
            }
        } else if silent {
            track.mix.output = Some(mixer.sink()?)
        }
    }
    output.buses = mixer.buses;
    if let Some(m) = &input.master {
        output.master = Some(score::Master {
            effects: effects(&m.effects, &mut plan.budget)?,
            gain_automation: vec![],
            automation: vec![],
            volume_db: db(m.gain)?,
            loudness_target: m.loudness,
            input_routes: vec![],
        })
    }
    Ok(mixer.nodes)
}

fn chain(
    p: &PresetDefinition,
    output: &OutputSelector,
    budget: &mut Budget,
) -> Result<Vec<score::Effect>> {
    let mut chain = vec![];
    for group in &p.effects {
        if matches!(group.selector, OutputSelector::Port(_)) {
            return Err(gap(
                group.selector.canonical_text(),
                PlaybackGap::OutputSelector,
            ));
        }
        if group.selector == *output || group.selector.is_main_port() && output.is_main_port() {
            chain = effects(&group.chain, budget)?;
        }
    }
    Ok(chain)
}
