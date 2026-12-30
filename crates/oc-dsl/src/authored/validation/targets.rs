use super::*;
use crate::address::{
    CanonicalEffect, CanonicalOwner, CanonicalParameter, CanonicalPoint, CanonicalTarget,
    MixCanonical, MixControl,
};
use crate::automation;
use FindingKind as F;
use synth_control::SynthControl;
use values::ValueRule;

use crate::authored::{
    hosted_receiver::HostedInsertParameter,
    routing::{OutputLookup, RouteIssue, resolve_effect as effect},
};

fn has_send(mix: Option<&OutputMix>, control: &MixControl) -> bool {
    let MixControl::To { destination } = control else {
        return true;
    };
    let Some(AuthoredRoutes::Explicit(routes)) = mix.map(|m| &m.routes) else {
        return destination == "master";
    };
    routes
        .iter()
        .filter(|r| match &r.destination {
            RouteDestination::Master => destination == "master",
            RouteDestination::Bus(b) => b == destination,
            _ => false,
        })
        .count()
        == 1
}

/// Account for owned strings without relying on a source span. In particular,
/// a typed edit can expand one long parameter key into many receiver keys.
fn payload(target: &CanonicalTarget) -> usize {
    let param = |p: &CanonicalParameter| match p {
        CanonicalParameter::Schema(s) | CanonicalParameter::Legacy(s) => s.len(),
        CanonicalParameter::Hosted(_) | CanonicalParameter::Controller(_) => 0,
    };
    let port = match &target.output {
        CanonicalOutput::Port(_) => 0,
        CanonicalOutput::Named(s) => s.len(),
    };
    let point = match &target.point {
        CanonicalPoint::EffectParameter { effect, parameter } => {
            let label = match effect {
                CanonicalEffect::Label(label) => label.len(),
                CanonicalEffect::Resolved(_) | CanonicalEffect::Position(_) => 0,
            };
            label + param(parameter)
        }
        CanonicalPoint::InstrumentParameter { parameter } => param(parameter),
        CanonicalPoint::Mix(MixCanonical::To(s))
        | CanonicalPoint::LegacyControlLane { parameter: s } => s.len(),
        CanonicalPoint::Mix(MixCanonical::Pan | MixCanonical::Vol)
        | CanonicalPoint::MasterMix(_) => 0,
    };
    port + point
}

struct EqTarget {
    band_key: CanonicalTarget,
    control: automation::DynamicEqLaneControl,
    kind: usize,
    width: f64,
}

impl EqTarget {
    fn new(target: &CanonicalTarget, fx: &Effect) -> Option<Self> {
        if fx.device != EffectType::DynamicEq {
            return None;
        }
        let CanonicalPoint::EffectParameter {
            effect,
            parameter: CanonicalParameter::Schema(parameter),
        } = &target.point
        else {
            return None;
        };
        let (band, control) = automation::dynamic_eq_lane_control(parameter)?;
        let field = |suffix| {
            let name = format!("{band}_{suffix}");
            fx.attributes.iter().find_map(|(id, value)| {
                let ParameterIdentity::SchemaPath(path) = id else {
                    return None;
                };
                (path.parts().len() == 1 && path.parts()[0] == name).then_some(value)
            })
        };
        let width = field("width").and_then(eq_width).unwrap_or_default();
        let kind = match field("type") {
            Some(Value::Text(label) | Value::Symbol(label)) => {
                oc_device_schema::dynamic_eq_band_code(label).unwrap_or_default()
            }
            _ => 0,
        };
        let mut band_key = target.clone();
        band_key.point = CanonicalPoint::EffectParameter {
            effect: effect.clone(),
            parameter: CanonicalParameter::Schema(band.to_owned()),
        };
        Some(Self {
            band_key,
            control,
            kind,
            width,
        })
    }
}

fn eq_width(value: &Value) -> Option<f64> {
    match value {
        Value::Number(value) => Some(*value),
        Value::Text(text) | Value::Symbol(text) => {
            oc_device_schema::ParamUnit::Octaves.parse_suffixed_number(text)
        }
        _ => None,
    }
}

impl<'a> Context<'a> {
    pub(super) fn instrument_preset(&self, clip: &str, name: &str) -> Option<&'a PresetDefinition> {
        let d = self.entries.get(&(clip, name))?;
        self.presets.get(d.preset.as_str()).copied()
    }
    pub(super) fn target(
        &self,
        a: &Address,
        mapped: Option<(f64, f64)>,
    ) -> Result<(CanonicalTarget, Option<ValueRule>), Box<F>> {
        self.resolved_target(a, mapped)
            .map(|(target, rule, _)| (target, rule))
    }

    fn resolved_target(
        &self,
        a: &Address,
        mapped: Option<(f64, f64)>,
    ) -> Result<(CanonicalTarget, Option<ValueRule>, Option<EqTarget>), Box<F>> {
        let bad = || Box::new(F::UnknownTarget { target: a.clone() });
        let binding_error = |error| match error {
            RouteIssue::NeedsOutputFacts => Box::new(F::OutputFacts {
                selector: a.output_selector().cloned().unwrap_or(OutputSelector::Main),
            }),
            _ => bad(),
        };
        let preset = match a {
            Address::PresetOutputEffect { preset, .. }
            | Address::PresetParameter { preset, .. } => {
                Some(*self.presets.get(preset.as_str()).ok_or_else(bad)?)
            }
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
            } => Some(self.instrument_preset(clip, instrument).ok_or_else(bad)?),
            _ => None,
        };
        let mut target = a
            .canonical_target_using(|selector| match preset {
                Some(p) => self.output(p.id, selector),
                None => Ok(crate::address::output_canonical(selector)),
            })
            .map_err(|_| bad())?;
        let mut rule = ValueRule::target(a);
        let mut device = preset.map(|p| Device::Preset(p.id));
        let mut eq = None;
        if let Some(selector) = a.effect_selector() {
            let (index, fx) = match a {
                Address::BusEffect { bus, .. } => self
                    .buses
                    .get(bus.as_str())
                    .and_then(|bus| effect(&bus.effects, selector))
                    .ok_or_else(bad)?,
                Address::MasterEffect { .. } => self
                    .project
                    .master
                    .as_ref()
                    .and_then(|master| effect(&master.effects, selector))
                    .ok_or_else(bad)?,
                _ => self
                    .ports
                    .insert_effect(preset.ok_or_else(bad)?, &target.output, selector)
                    .map_err(binding_error)?,
            };
            device = Some(Device::Effect(fx.id));
            if let CanonicalPoint::EffectParameter { effect, parameter } = &mut target.point {
                *effect = CanonicalEffect::Resolved(index);
                match parameter {
                    CanonicalParameter::Schema(key) => {
                        if key.starts_with(automation::NAMED_INSERT_AUTOMATION_PREFIX)
                            && !automation::named_insert_automation_matches(&fx.device, key)
                        {
                            return Err(Box::new(F::HostedReceiverChanged { target: a.clone() }));
                        }
                        automation::validate_effect_parameter(&fx.device, key).map_err(|_| {
                            if fx.device.parameter_changes_latency(key) {
                                Box::new(F::StaticEffectParameter { target: a.clone() })
                            } else {
                                bad()
                            }
                        })?;
                        if let Some(bounds) = mapped {
                            mapping::check_receiver(&fx.device, key, bounds)
                                .map_err(|reason| Box::new(F::InvalidMapping { reason }))?;
                        } else if let Some(param) = fx
                            .device
                            .scalar_controls()
                            .and_then(|params| params.param(key))
                        {
                            rule = Some(ValueRule::Effect(param));
                        }
                    }
                    CanonicalParameter::Hosted(id) => {
                        if !matches!(fx.device, EffectType::Plugin(_)) {
                            return Err(bad());
                        }
                        let binding =
                            HostedInsertParameter::resolve(&fx.device, *id).ok_or_else(|| {
                                Box::new(F::UnsupportedHostedInsertParameter { target: a.clone() })
                            })?;
                        if matches!(binding, HostedInsertParameter::Vst2 { .. }) {
                            rule = Some(ValueRule::NormalizedHosted);
                        }
                    }
                    _ => {}
                }
            }
            eq = EqTarget::new(&target, fx);
        }
        if let (Some(d), Some(param)) = (device, a.parameter_identity())
            && let Some(issue) = self.missing_id(d, param)
        {
            return Err(Box::new(issue));
        }
        let require_selected_mix = |clip: &str, instrument: &str| {
            let entry = self.entries.get(&(clip, instrument)).ok_or_else(bad)?;
            if let Some(mix) = self.mixes.get(&(entry.id, target.output.clone())) {
                return Ok(*mix);
            }
            let ClipContent::Instrument(content) = &self.clips.get(clip).ok_or_else(bad)?.content
            else {
                return Err(bad());
            };
            self.ports
                .selected_output(content, entry, preset.ok_or_else(bad)?.id, &target.output)
                .map(|output| output.mix)
                .map_err(binding_error)
        };
        match a {
            Address::ClipOutputEffect {
                clip, instrument, ..
            } => {
                require_selected_mix(clip, instrument)?;
            }
            Address::ClipMix {
                clip,
                instrument,
                control,
                ..
            } => {
                let mix = if let Some(name) = instrument {
                    require_selected_mix(clip, name)?
                } else {
                    let ClipContent::Sample(s) =
                        &self.clips.get(clip.as_str()).ok_or_else(bad)?.content
                    else {
                        return Err(bad());
                    };
                    Some(&s.mix)
                };
                if !has_send(mix, control) {
                    return Err(bad());
                }
            }
            Address::BusMix { bus, control } => {
                let bus = self.buses.get(bus.as_str()).ok_or_else(bad)?;
                if !has_send(Some(&bus.mix), control) {
                    return Err(bad());
                }
            }
            Address::ClipParameter { .. } | Address::PresetParameter { .. } => {
                if let CanonicalPoint::InstrumentParameter { parameter } = &mut target.point
                    && let CanonicalParameter::Schema(key) = parameter
                {
                    // The instrument adapter recognizes pitch bend on every
                    // source. Other aliases depend on the receiving device.
                    if automation::is_pitch_bend_lane(key) {
                        *key = "pitch_bend".into();
                    } else if let Some(preset) = preset.filter(|p| p.source.is_open_synth()) {
                        if synth_control::bind(key) {
                            rule = SynthControl::new(key).map(|control| ValueRule::Synth {
                                declares_patch: control.requires_patch_for_some_options()
                                    && preset.declares_synth_patch(),
                                control,
                            });
                        } else if let Some(cc) = automation::automation_param_to_cc(key) {
                            *parameter = CanonicalParameter::Controller(cc);
                        } else {
                            return Err(bad());
                        }
                    }
                }
            }
            _ => {}
        }
        Ok((target, rule, eq))
    }

    /// Whole-preset ownership is authored, including muted local lanes. The
    /// mixer domain does not participate in the inheritance switch.
    pub(super) fn receivers(
        &self,
        target: CanonicalTarget,
        site: Site,
        r: &mut Report,
    ) -> Check<Vec<CanonicalTarget>> {
        let CanonicalOwner::Preset(name) = &target.owner else {
            if let CanonicalOwner::Clip { clip, .. } = &target.owner {
                let Some(clip) = self.clips.get(clip.as_str()) else {
                    return Ok(vec![]);
                };
                if let Some(proof) = &mut r.placements {
                    proof.active.insert(clip.id);
                }
                if !self.active.contains(&clip.id) {
                    return Ok(vec![]);
                }
            }
            return Ok(vec![target]);
        };
        let mut out = vec![];
        r.charge(self.entries.len(), site)?;
        let bytes = payload(&target);
        for (&key @ (clip, instrument), entry) in &self.entries {
            if entry.preset == *name && !self.local.contains(&key) {
                let clip_id = self.clips[clip].id;
                if let Some(proof) = &mut r.placements {
                    proof.active.insert(clip_id);
                }
                if !self.active.contains(&clip_id) {
                    continue;
                }
                if matches!(target.point, CanonicalPoint::EffectParameter { .. }) {
                    if let CanonicalOutput::Named(s) = &target.output {
                        r.reserve(s.len(), site)?;
                    }
                    if !self.mixes.contains_key(&(entry.id, target.output.clone())) {
                        continue;
                    }
                }
                r.expand::<CanonicalTarget>(1, site)?;
                r.reserve(clip.len() + instrument.len() + bytes, site)?;
                out.push(CanonicalTarget {
                    owner: CanonicalOwner::Clip {
                        clip: clip.into(),
                        instrument: Some(instrument.into()),
                    },
                    output: target.output.clone(),
                    point: target.point.clone(),
                });
            }
        }
        Ok(out)
    }

    pub(super) fn automation(&mut self, r: &mut Report) -> Check {
        if self.automation_lanes.is_empty() {
            return Ok(());
        }
        let lookup = OutputLookup::new(self.project, &self.ports, self.caps);
        // An unavailable captured owner does not displace inherited controls.
        self.local = self
            .automation_lanes
            .iter()
            .filter_map(|&(_, lane)| match &lane.target {
                Address::ClipParameter {
                    clip, instrument, ..
                } if lookup.accepts_automation_receiver(lane) => {
                    Some((clip.as_str(), instrument.as_str()))
                }
                _ => None,
            })
            .collect();
        let mut targets = HashMap::new();
        let mut ids = HashMap::new();
        let mut streams = Vec::new();
        let mut modes: HashMap<_, automation::DynamicEqLaneMode> = HashMap::new();
        let mut eq_lanes = Vec::new();
        for &(clip, a) in &self.automation_lanes {
            let site = r
                .site(clip.id.0, &clip.name)
                .at(r.field(clip.id.0, "automation"));
            if !a.has_valid_receiver_target() {
                r.issue(
                    site,
                    F::UnknownTarget {
                        target: a.target.clone(),
                    },
                )?;
                continue;
            }
            if !lookup.accepts_automation_receiver(a) {
                r.issue(
                    site,
                    F::HostedReceiverChanged {
                        target: a.target.clone(),
                    },
                )?;
                continue;
            }
            let mapped = match a.mapped_bounds() {
                Ok(bounds) => bounds,
                Err(reason) => {
                    r.issue(site, F::InvalidMapping { reason })?;
                    continue;
                }
            };
            let (target, rule, eq) = match self.resolved_target(&a.target, mapped) {
                Ok(target) => target,
                Err(error) => {
                    r.issue(site, *error)?;
                    continue;
                }
            };
            if let Some(eq) = eq {
                let bounds = mapped.or_else(|| {
                    if a.mode
                        .is_some_and(|mode| mode != crate::ast::LaneMode::Envelope)
                    {
                        return None;
                    }
                    a.points
                        .iter()
                        .filter_map(|point| eq_width(&point.value))
                        .map(|value| (value, value))
                        .reduce(|(min, max), (value, _)| (min.min(value), max.max(value)))
                });
                modes
                    .entry(eq.band_key.clone())
                    .or_default()
                    .observe(eq.control, bounds);
                eq_lanes.push((site, &a.target, eq, bounds));
            }
            if let Some(rule) = rule {
                if matches!(rule, ValueRule::NormalizedHosted) && !a.supports_hosted_playback() {
                    r.issue(
                        site,
                        F::HostedInsertEnvelope {
                            target: a.target.clone(),
                        },
                    )?;
                    continue;
                }
                let mut warned = false;
                for point in &a.points {
                    let issue = if !rule.accepts(&point.value) {
                        Some(rule.invalid_point(&a.target, point.id, &target.point))
                    } else if !warned {
                        let issue = rule.synth_advisory(&target.point, &point.value);
                        warned = issue.is_some();
                        issue
                    } else {
                        None
                    };
                    if let Some(issue) = issue {
                        let at = r.site(point.id.0, &clip.name).at(r.point_value(point.id));
                        r.issue(at, issue)?;
                    }
                }
            }
            let receivers = self.receivers(target, site, r)?;
            if receivers.is_empty() && a.target.preset_name().is_some() {
                r.issue(
                    site,
                    F::PresetUnused {
                        target: a.target.clone(),
                    },
                )?;
            }
            let mut groups = vec![];
            for receiver in receivers {
                let i = *ids.entry(receiver).or_insert_with(|| {
                    streams.push(Vec::new());
                    streams.len() - 1
                });
                groups.push(i);
            }
            if !groups.is_empty()
                && let Some(proof) = &mut r.placements
            {
                proof.writers.insert(clip.id);
            }
            targets.insert(clip.id, (clip, a, groups));
        }
        for (site, target, eq, bounds) in eq_lanes {
            if let Some(kind) = modes[&eq.band_key].inactive(eq.control, eq.kind, eq.width, bounds)
            {
                r.issue(
                    site,
                    F::InactiveDynamicEq {
                        target: target.clone(),
                        kind,
                    },
                )?;
            }
        }
        for &AutomationPlacement {
            clip,
            row,
            placement: p,
            window: (start, end),
        } in &self.automation_placements
        {
            let Some(&(clip, lane, ref groups)) = targets.get(&clip) else {
                continue;
            };
            r.expand::<Write>(groups.len(), r.site(p.id.0, &clip.name))?;
            for &g in groups {
                streams[g].push(Write {
                    start,
                    end,
                    clip,
                    lane,
                    row,
                    p,
                });
            }
        }
        // Several instruments can inherit the same pair of automation clips.
        // Report one conflict with the two authored owners.
        let mut reported = HashSet::new();
        for mut writes in streams {
            writes.sort_by_key(|w| w.start);
            let mut prior: Option<Write> = None;
            for w in writes {
                if let Some(previous) = prior {
                    let overlap = previous.end > w.start;
                    if (overlap || previous.lane.hold) && reported.insert((previous.p.id, w.p.id)) {
                        let first = previous.writer();
                        let second = w.writer();
                        let target = w.lane.target.clone();
                        let kind = if overlap {
                            F::AutomationOverlap {
                                target,
                                first,
                                second,
                            }
                        } else {
                            F::HoldSuperseded {
                                target,
                                first,
                                second,
                            }
                        };
                        r.related(
                            r.site(w.p.id.0, &w.clip.name),
                            kind,
                            r.line(previous.p.id.0).map(|l| l.span),
                        )?;
                    }
                    if previous.end > w.end {
                        continue;
                    }
                }
                prior = Some(w);
            }
        }
        Ok(())
    }
}

pub(super) struct AutomationPlacement<'a> {
    pub(super) clip: ClipId,
    pub(super) row: &'a TrackRow,
    pub(super) placement: &'a Placement,
    pub(super) window: (Rational, Rational),
}

#[derive(Clone, Copy)]
struct Write<'a> {
    start: Rational,
    end: Rational,
    clip: &'a ClipDefinition,
    lane: &'a AutomationClip,
    row: &'a TrackRow,
    p: &'a Placement,
}
impl Write<'_> {
    fn writer(&self) -> Writer {
        Writer {
            clip: self.clip.name.clone(),
            placement: self.p.id,
            name: self.p.name.clone(),
            track: self.row.name.clone(),
        }
    }
}
