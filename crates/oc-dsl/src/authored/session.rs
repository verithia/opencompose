//! Session snapshots can carry IDs from any revision. Validate links before
//! exposing them to editors or resolving a name for the canonical writer.
use super::*;
use crate::{ast::PitchBendValue, midi};
use std::collections::{HashMap, HashSet};

pub(super) type Check = Result<(), &'static str>;

#[derive(Default)]
struct Ids(HashSet<u64>);
impl Ids {
    fn add(&mut self, id: u64) -> Check {
        self.0
            .insert(id)
            .then_some(())
            .ok_or("duplicate object identity")
    }
}

fn name(n: &str) -> Check {
    if n.is_empty() || n.chars().any(char::is_control) {
        return Err("invalid name");
    }
    Ok(())
}
fn output(s: &OutputSelector) -> Check {
    if let OutputSelector::Port(n) = s {
        name(n)?;
    }
    if matches!(s, OutputSelector::Output(0)) {
        return Err("zero output number");
    }
    Ok(())
}

fn check_parameter(key: &ParameterIdentity) -> Check {
    let token = key.canonical_text();
    // The line scanner terminates a bare token at a comment. Inside a
    // quoted hosted label the same characters are ordinary display text.
    if (!key.is_hosted() && token.contains("//"))
        || crate::address::parameter_identity(&token).as_ref().ok() != Some(key)
    {
        return Err("invalid parameter identity");
    }
    Ok(())
}

fn check_parameters(parameters: &[(ParameterIdentity, Value)], lengths: &LengthSpellings) -> Check {
    let mut names = HashSet::new();
    for (key, value) in parameters {
        check_parameter(key)?;
        if !names.insert(key.canonical_parameter()) {
            return Err("duplicate parameter identity");
        }
        lengths.value(value)?;
    }
    Ok(())
}

fn check_address(a: &Address) -> Check {
    if let Some(key) = a.parameter_identity() {
        check_parameter(key)?;
    }
    if crate::address::parse_address(&a.canonical_text())
        .as_ref()
        .ok()
        != Some(a)
    {
        return Err("invalid address");
    }
    if let Some(selector) = a.output_selector() {
        output(selector)?
    }
    if matches!(
        a.effect_selector(),
        Some(crate::address::EffectSelector::Position(0))
    ) {
        return Err("zero insert number");
    }
    Ok(())
}

impl Project {
    pub(super) fn check_session(&self) -> Check {
        self.checked_last_id().map(|_| ())
    }
    /// Check session identities and return their high-water mark. Editors
    /// allocate above this value with checked arithmetic before publication.
    pub fn checked_last_id(&self) -> Result<u64, &'static str> {
        self.walk_ids().map(|ids| ids.max(self.identity_high_water))
    }

    /// Like [`Self::checked_last_id`], but reuse a proof that still covers
    /// this project instead of walking it again.
    pub fn checked_last_id_with(&self, proof: Option<&SessionProof>) -> Result<u64, &'static str> {
        match proof.and_then(|proof| proof.last_id_for(self)) {
            Some(last_id) => Ok(last_id),
            None => self.checked_last_id(),
        }
    }

    /// Walk every session identity and return the largest one in use.
    pub(crate) fn walk_ids(&self) -> Result<u64, &'static str> {
        crate::probe::record(crate::probe::Stage::IdentityWalk);
        self.check_clock()?;
        let mut positions = read::LocalPositions::default();
        let lengths = &self.length_spellings;
        let mut ids = Ids::default();
        let mut names = HashSet::new();
        let mut placed = HashSet::new();
        let shared = self
            .clips
            .iter()
            .map(|c| (&c.name, c.id))
            .collect::<HashMap<_, _>>();
        for track in &self.tracks {
            ids.add(track.id.0)?;
            name(&track.name)?;
            for p in &track.placements {
                ids.add(p.id.0)?;
                if let Some(n) = &p.name {
                    name(n)?;
                }
                if let PlacedContent::Shared(r) = &p.content {
                    name(&r.name)?;
                }
                if let Some(n) = &p.name {
                    if !names.insert(n) {
                        return Err("duplicate placement name");
                    }
                    placed.insert(p.id);
                }
                if let PlacedContent::Shared(r) = &p.content
                    && r.id != shared.get(&r.name).copied()
                {
                    return Err("mismatched shared clip identity");
                }
                match p.loop_length {
                    Some(PlaybackLength::Quarters(q))
                        if !q.is_positive() || !lengths.supports_musical(q) =>
                    {
                        return Err("invalid loop length");
                    }
                    Some(PlaybackLength::Seconds(t))
                        if t.is_negative() || t.is_zero() || !lengths.supports_seconds(t) =>
                    {
                        return Err("invalid loop length");
                    }
                    _ => {}
                }
                for offset in [
                    p.offset,
                    p.fades.fade_in,
                    p.fades.fade_out,
                    p.fades.crossfade,
                ]
                .into_iter()
                .flatten()
                {
                    let valid = match offset {
                        ClipOffset::Quarters(q) => !q.is_negative() && lengths.supports_musical(q),
                        ClipOffset::Seconds(t) => !t.is_negative() && lengths.supports_seconds(t),
                    };
                    if !valid {
                        return Err("invalid offset");
                    }
                }
                if p.stereo_offset
                    .is_some_and(|t| !lengths.supports_seconds(t))
                {
                    return Err("invalid stereo offset");
                }
            }
        }
        names.clear();
        for group in &self.placement_groups {
            ids.add(group.id.0)?;
            name(&group.name)?;
            if !names.insert(&group.name) {
                return Err("duplicate group name");
            }
            if !group.linked_operations.contains(&GroupOperation::Selection) {
                return Err("group selection missing");
            }
            let mut members = HashSet::new();
            for id in &group.members {
                if !placed.contains(id) || !members.insert(id) {
                    return Err("invalid group member");
                }
            }
        }
        names.clear();
        for c in self.definitions() {
            ids.add(c.id.0)?;
            name(&c.name)?;
            if let Some(q) = c.authored_length {
                lengths.positive(q)?;
            }
            if !names.insert(&c.name) {
                return Err("duplicate clip name");
            }
            match &c.content {
                ClipContent::Instrument(i) => {
                    lengths.step(i.step)?;
                    let mut instruments = HashSet::new();
                    let mut instrument_names = HashSet::new();
                    let mut ports = HashSet::new();
                    for d in &i.instruments {
                        ids.add(d.id.0)?;
                        instruments.insert(d.id);
                        name(&d.name)?;
                        name(&d.preset)?;
                        if !instrument_names.insert(&d.name) {
                            return Err("duplicate instrument");
                        }
                        if let Some(main) = &d.main_mix {
                            if *main == OutputMix::default() {
                                return Err("missing explicit main mix properties");
                            }
                            mix(main)?;
                        }
                        for event in &d.events {
                            ids.add(event.id.0)?;
                            if let Some(p) = &event.position {
                                positions.check(p)?;
                            }
                            lengths.event_fields(event)?;
                        }
                    }
                    for o in &i.outputs {
                        ids.add(o.id.0)?;
                        output(&o.selector)?;
                        mix(&o.mix)?;
                        if !ports.insert((o.instrument, &o.selector)) {
                            return Err("duplicate output");
                        }
                        if o.selector.is_main_port() || !instruments.contains(&o.instrument) {
                            return Err("invalid output owner");
                        }
                    }
                }
                ClipContent::Automation(a) => {
                    check_address(&a.target)?;
                    if !a.has_valid_receiver_target() {
                        return Err(
                            "receiver requires a hosted clip instrument or labelled main insert",
                        );
                    }
                    a.mapped_bounds()
                        .map_err(|_| "invalid automation mapping")?;
                    if (a.mode == Some(LaneMode::Lfo)) != a.lfo.is_some() {
                        return Err("inconsistent LFO mode");
                    }
                    if let Some(lfo) = a.lfo {
                        match lfo.speed {
                            LfoSpeed::Period(q) => lengths.positive(q)?,
                            LfoSpeed::Hertz(hz) if !hz.is_finite() || hz <= 0.0 => {
                                return Err("invalid LFO rate");
                            }
                            _ => {}
                        }
                    }
                    if let Some(v) = &a.amount {
                        lengths.numeric(v)?;
                    }
                    lengths.step(a.step)?;
                    if let Some(t) = a.smoothing {
                        lengths.elapsed(t)?;
                    }
                    for point in &a.points {
                        ids.add(point.id.0)?;
                        if let Some(p) = &point.position {
                            positions.check(p)?;
                        } else if a.step == StepMode::Follow {
                            return Err("automation point without position or step");
                        }
                        lengths.numeric(&point.value)?;
                    }
                }
                ClipContent::Sample(s) => {
                    mix(&s.mix)?;
                    lengths.sample(s)?;
                }
            }
            let extent = c.extent().map_err(|_| "invalid extent")?;
            if matches!(extent, Extent::Musical(q) | Extent::Seconds(q) if !q.is_positive()) {
                return Err("empty clip extent");
            }
        }
        names.clear();
        for p in &self.presets {
            ids.add(p.id.0)?;
            name(&p.name)?;
            if let PresetSource::Kit { pads, .. } = &p.source {
                for pad in pads {
                    if let Some(t) = pad.decay {
                        lengths.elapsed(t)?;
                    }
                }
            }
            check_parameters(&p.params, lengths)?;
            if !names.insert(&p.name) {
                return Err("duplicate preset name");
            }
            for group in &p.effects {
                output(&group.selector)?;
                for e in &group.chain {
                    ids.add(e.id.0)?;
                    check_parameters(&e.attributes, lengths)?;
                }
            }
        }
        for b in &self.buses {
            ids.add(b.id.0)?;
            name(&b.name)?;
            mix(&b.mix)?;
            for e in &b.effects {
                ids.add(e.id.0)?;
                check_parameters(&e.attributes, lengths)?;
            }
        }
        if let Some(m) = &self.master {
            for e in &m.effects {
                ids.add(e.id.0)?;
                check_parameters(&e.attributes, lengths)?;
            }
        }
        for s in &self.controls.sources {
            let ControlTapAddress::Clip {
                output: selector, ..
            } = &s.from;
            output(selector)?;
            for t in [s.attack, s.release].into_iter().flatten() {
                lengths.elapsed(t)?;
            }
        }
        for l in &self.controls.links {
            if let LinkSource::MidiCc { controller, .. } = l.from
                && !crate::midi::is_seven_bit(controller)
            {
                return Err("invalid MIDI controller");
            }
            for t in &l.targets {
                check_address(&t.target)?;
                if let Some(v) = &t.amount {
                    lengths.numeric(v)?;
                }
                if let Some(v) = t.smoothing {
                    lengths.elapsed(v)?;
                }
            }
        }
        Ok(ids.0.into_iter().max().unwrap_or_default())
    }
}

/// The result of one session identity walk, kept with a copy of the
/// declarations it checked. Copies share declarations, so keeping one costs
/// a handle per declaration, and deciding whether a later project still has
/// exactly those declarations compares handles before values. The revision
/// and allocation watermark may change without invalidating the walk.
#[derive(Clone)]
pub struct SessionProof {
    checked: Project,
    ids: u64,
    /// Instrument performances lowered for the checked declarations.
    pub(crate) lowering: super::lowering::LoweringCache,
}

impl std::fmt::Debug for SessionProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionProof")
            .field("ids", &self.ids)
            .field("performances", &self.lowering.len())
            .finish_non_exhaustive()
    }
}

/// The only shared declaration that a local edit is allowed to replace.
#[derive(Clone, Copy, Debug)]
pub enum EditOwner {
    Clip(usize),
    Track(usize),
}

impl SessionProof {
    /// Require the original handles outside the edited slot. Value equality
    /// alone would admit other edits such as a change from 0 to -0.
    pub fn covers_local_edit(&self, project: &Project, owner: EditOwner) -> bool {
        fn retained<T>(old: &[Shared<T>], new: &[Shared<T>], slot: Option<usize>) -> bool {
            old.len() == new.len()
                && slot.is_none_or(|i| i < old.len())
                && old
                    .iter()
                    .zip(new)
                    .enumerate()
                    .all(|(i, (a, b))| Some(i) == slot || Shared::ptr_eq(a, b))
        }
        let (clip, track) = match owner {
            EditOwner::Clip(i) => (Some(i), None),
            EditOwner::Track(i) => (None, Some(i)),
        };
        let a = &self.checked;
        a.same_unshared(project)
            && a.same_metadata_spelling(project)
            && retained(&a.clips, &project.clips, clip)
            && retained(&a.tracks, &project.tracks, track)
            && retained(&a.presets, &project.presets, None)
            && retained(&a.buses, &project.buses, None)
    }

    /// Walk the project once.
    pub fn new(project: &Project) -> Result<Self, &'static str> {
        let ids = project.walk_ids()?;
        Ok(Self::from_walk(project, ids))
    }

    pub(crate) fn from_walk(project: &Project, ids: u64) -> Self {
        Self {
            checked: project.clone(),
            ids,
            lowering: Default::default(),
        }
    }

    /// The validated allocation watermark, if `project` has exactly the
    /// declarations this walk checked.
    pub fn last_id_for(&self, project: &Project) -> Option<u64> {
        self.covered_ids(project)
            .map(|ids| ids.max(project.identity_high_water))
    }

    pub(crate) fn covered_ids(&self, project: &Project) -> Option<u64> {
        self.covers(project).then_some(self.ids)
    }

    fn covers(&self, project: &Project) -> bool {
        self.checked.same_declarations(project)
    }
}

impl Project {
    /// Whether both projects have the same declarations and spellings, so
    /// they write the same text and check the same identities. Shared
    /// declarations compare by handle first. Revision and allocation
    /// watermark are history, not declarations.
    pub fn same_declarations(&self, project: &Project) -> bool {
        self.same_unshared(project)
            && self.clips == project.clips
            && self.tracks == project.tracks
            && self.presets == project.presets
            && self.buses == project.buses
    }

    // The caller has checked ordinary equality. Only position aliases and
    // signed zero can still change the canonical spelling of these fields.
    fn same_metadata_spelling(&self, other: &Self) -> bool {
        fn level_sign(level: Level) -> bool {
            match level {
                Level::Db(v) | Level::Percent(v) => v.is_sign_negative(),
                Level::Silence => false,
            }
        }
        fn signs(value: &Value) -> (bool, bool) {
            match value {
                Value::Number(n)
                | Value::Cents(n)
                | Value::Hertz(n)
                | Value::Kilohertz(n)
                | Value::Semitones(n)
                | Value::TruePeak(n) => (n.is_sign_negative(), false),
                Value::Level(l) => (level_sign(*l), false),
                Value::Ratio(a, b) => (a.is_sign_negative(), b.is_sign_negative()),
                Value::Band {
                    gain,
                    frequency: BandFrequency::Hertz(v) | BandFrequency::Kilohertz(v),
                } => (level_sign(*gain), v.is_sign_negative()),
                Value::Seconds(_) | Value::Bool(_) | Value::Symbol(_) | Value::Text(_) => {
                    (false, false)
                }
            }
        }
        let a = &self.clock;
        let b = &other.clock;
        a.swing.map(f64::to_bits) == b.swing.map(f64::to_bits)
            && a.tempo.map(f64::to_bits) == b.tempo.map(f64::to_bits)
            && a.tempo_map.iter().zip(&b.tempo_map).all(|(a, b)| {
                a.position.same_spelling(&b.position)
                    && a.offset_quarters.to_bits() == b.offset_quarters.to_bits()
                    && a.bpm.to_bits() == b.bpm.to_bits()
            })
            && a.time_sig_map
                .iter()
                .zip(&b.time_sig_map)
                .all(|(a, b)| a.position.same_spelling(&b.position))
            && a.key_map
                .iter()
                .zip(&b.key_map)
                .all(|(a, b)| a.position.same_spelling(&b.position))
            && self.sections.iter().zip(&other.sections).all(|(a, b)| {
                a.pass.start.same_spelling(&b.pass.start) && a.pass.end.same_spelling(&b.pass.end)
            })
            && self
                .markers
                .iter()
                .zip(&other.markers)
                .all(|(a, b)| a.position.same_spelling(&b.position))
            && self.master.iter().zip(&other.master).all(|(a, b)| {
                a.loudness.map(f64::to_bits) == b.loudness.map(f64::to_bits)
                    && a.gain.map(level_sign) == b.gain.map(level_sign)
                    && a.effects.iter().zip(&b.effects).all(|(a, b)| {
                        a.attributes
                            .iter()
                            .zip(&b.attributes)
                            .all(|(a, b)| signs(&a.1) == signs(&b.1))
                    })
            })
            && self
                .controls
                .links
                .iter()
                .zip(&other.controls.links)
                .all(|(a, b)| {
                    a.targets
                        .iter()
                        .zip(&b.targets)
                        .all(|(a, b)| a.amount.as_ref().map(signs) == b.amount.as_ref().map(signs))
                })
    }

    fn same_unshared(&self, project: &Project) -> bool {
        // Destructure every field so a new one must be considered here.
        let Project {
            revision: _,
            identity_high_water: _,
            version,
            name,
            clock,
            export,
            sections,
            markers,
            clips: _,
            tracks: _,
            placement_groups,
            presets: _,
            buses: _,
            master,
            controls,
            length_spellings,
        } = self;
        *version == project.version
            && *name == project.name
            && *clock == project.clock
            && *export == project.export
            && *sections == project.sections
            && *markers == project.markers
            && *placement_groups == project.placement_groups
            && *master == project.master
            && *controls == project.controls
            && *length_spellings == project.length_spellings
    }
}

fn mix(m: &OutputMix) -> Check {
    let invalid = |v: f64| !valid_pan(v);
    if m.pan.is_some_and(invalid) {
        return Err("invalid pan");
    }
    if let AuthoredRoutes::Explicit(routes) = &m.routes {
        for route in routes {
            let dest = &route.destination;
            if route.pan.is_some_and(invalid)
                || crate::address::parse_route_destination(&dest.canonical_text())
                    .as_ref()
                    .ok()
                    != Some(dest)
            {
                return Err("invalid route");
            }
            if let Some(RouteScope::Placement(n)) = &route.scope {
                name(n)?;
            }
        }
    }
    Ok(())
}

impl LengthSpellings {
    fn positive(&self, q: Rational) -> Check {
        if q.is_positive() && self.supports_musical(q) {
            Ok(())
        } else {
            Err("invalid musical duration")
        }
    }
    fn step(&self, s: StepMode) -> Check {
        if let StepMode::Fixed(q) = s {
            self.positive(q)?;
        }
        Ok(())
    }
    fn elapsed(&self, t: ExactDecimal) -> Check {
        if t.is_negative() || !self.supports_seconds(t) {
            return Err("invalid elapsed time");
        }
        Ok(())
    }
    fn value(&self, v: &Value) -> Check {
        match v {
            Value::Seconds(t) if !self.supports_seconds(*t) => Err("invalid elapsed value"),
            _ => Ok(()),
        }
    }
    fn numeric(&self, v: &Value) -> Check {
        match v {
            Value::Bool(_)
            | Value::Symbol(_)
            | Value::Text(_)
            | Value::Ratio(..)
            | Value::Band { .. } => Err("expected numeric value"),
            _ => self.value(v),
        }
    }
    fn sample(&self, s: &SampleClip) -> Check {
        if let Some(r) = &s.source_range {
            self.elapsed(r.start)?;
            self.elapsed(r.end)?;
            if !r
                .end
                .checked_sub(r.start)
                .is_ok_and(|t| !t.is_negative() && !t.is_zero())
            {
                return Err("invalid source range");
            }
        }
        for w in &s.warp {
            self.elapsed(w.source)?;
            self.elapsed(w.destination)?;
        }
        for e in &s.gain_envelope {
            self.elapsed(e.at)?;
        }
        if let Some(t) = &s.tune {
            for v in [t.max_move, t.settings.retune].into_iter().flatten() {
                self.elapsed(v)?;
            }
            for note in &t.notes {
                self.elapsed(note.at)?;
                if let Some(t) = note.settings.retune {
                    self.elapsed(t)?;
                }
                if note.start.is_some_and(|t| !self.supports_seconds(t)) {
                    return Err("invalid tune note start");
                }
            }
        }
        Ok(())
    }
    fn event_fields(&self, event: &InstrumentEvent) -> Check {
        let duration = match &event.kind {
            EventKind::Notes {
                pitches,
                performance,
            } => {
                if pitches.is_empty() || pitches.iter().any(|p| p.checked_to_midi().is_none()) {
                    return Err("invalid pitch list");
                }
                self.performance(performance)?;
                performance.duration
            }
            EventKind::Hits { pads, performance } => {
                if pads.is_empty() {
                    return Err("empty pad list");
                }
                for pad in pads {
                    name(pad)?;
                }
                self.performance(performance)?;
                performance.duration
            }
            EventKind::Rest { duration } => {
                if event.channel.is_some() {
                    return Err("unexpected rest channel");
                }
                *duration
            }
            EventKind::Controller(c) => {
                let valid = match c {
                    ControllerKind::ControlChange { controller, value } => {
                        midi::is_seven_bit(*controller) && midi::is_seven_bit(*value)
                    }
                    ControllerKind::ChannelPressure { pressure } => midi::is_seven_bit(*pressure),
                    ControllerKind::PolyPressure { note, pressure } => {
                        note.checked_to_midi().is_some() && midi::is_seven_bit(*pressure)
                    }
                    ControllerKind::PitchBend {
                        value: PitchBendValue::Raw { value },
                    } => midi::is_pitch_bend(*value),
                    ControllerKind::PitchBend {
                        value: PitchBendValue::Semitones { semitones },
                    } => semitones.is_finite(),
                };
                if !valid {
                    return Err("invalid controller");
                }
                None
            }
        };
        if duration.is_some_and(|q| !q.is_positive() || !self.supports_event(q)) {
            return Err("invalid event duration");
        }
        Ok(())
    }
    fn performance(&self, p: &Performance) -> Check {
        if p.velocity.is_some_and(|v| v == 0 || !midi::is_seven_bit(v)) {
            return Err("invalid velocity");
        }
        if p.bend
            .as_ref()
            .is_some_and(|v| !matches!(v, Value::Cents(_) | Value::Semitones(_)))
        {
            return Err("invalid bend");
        }
        for e in &p.expression {
            name(&e.parameter)?;
            self.value(&e.from)?;
            if let Some(v) = &e.to {
                self.value(v)?;
            }
        }
        Ok(())
    }
}
