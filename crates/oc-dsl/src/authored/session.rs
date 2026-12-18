//! Session snapshots can carry IDs from any revision. Validate links before
//! exposing them to editors or resolving a name for the canonical writer.
use super::*;
use crate::{ast::PitchBendValue, midi, probe};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Weak},
};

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

fn check_track<'a>(
    track: &'a TrackRow,
    lengths: &LengthSpellings,
    shared: &HashMap<&String, ClipId>,
    names: &mut HashSet<&'a str>,
    placed: &mut HashSet<PlacementId>,
    ids: &mut Ids,
) -> Check {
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
            if !names.insert(n.as_str()) {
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
    Ok(())
}

fn check_definition<'a>(
    c: &'a ClipDefinition,
    lengths: &LengthSpellings,
    names: &mut HashSet<&'a str>,
    positions: &mut read::LocalPositions<'a>,
    ids: &mut Ids,
) -> Check {
    ids.add(c.id.0)?;
    name(&c.name)?;
    if let Some(q) = c.authored_length {
        lengths.positive(q)?;
    }
    if !names.insert(c.name.as_str()) {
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
                return Err("receiver requires a hosted clip instrument or labelled insert");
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
    Ok(())
}

fn definition_ids(clip: &ClipDefinition, lengths: &LengthSpellings) -> Result<Ids, &'static str> {
    let mut ids = Ids::default();
    check_definition(
        clip,
        lengths,
        &mut HashSet::new(),
        &mut read::LocalPositions::default(),
        &mut ids,
    )?;
    Ok(ids)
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

    /// Validate one changed declaration after the caller preserves the rest
    /// of the checked identity graph and assigns IDs above its watermark.
    pub(super) fn check_reconciled_owner(&self, owner: EditOwner) -> Check {
        self.checked_owner_ids(owner).map(drop)
    }

    fn checked_owner_ids(&self, owner: EditOwner) -> Result<Ids, &'static str> {
        let mut ids = Ids::default();
        let mut names = HashSet::new();
        let mut positions = read::LocalPositions::default();
        let lengths = &self.length_spellings;
        match owner {
            EditOwner::Clip(index) => {
                let clip = self.clips.get(index).ok_or("missing clip owner")?;
                return definition_ids(clip, lengths);
            }
            EditOwner::Track(index) => {
                let row = self.tracks.get(index).ok_or("missing track owner")?;
                let clip_ids = self.clips.iter().map(|c| (&c.name, c.id)).collect();
                check_track(
                    row,
                    lengths,
                    &clip_ids,
                    &mut names,
                    &mut HashSet::new(),
                    &mut ids,
                )?;
                names.clear();
                for placement in &row.placements {
                    if let PlacedContent::Inline(clip) = &placement.content {
                        check_definition(clip, lengths, &mut names, &mut positions, &mut ids)?;
                    }
                }
            }
            EditOwner::Bus(index) => {
                let bus = self.buses.get(index).ok_or("missing bus owner")?;
                check_bus(bus, lengths, &mut ids)?;
            }
            EditOwner::Tracks(..) => return Err("expected one edit owner"),
        }
        Ok(ids)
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
            check_track(track, lengths, &shared, &mut names, &mut placed, &mut ids)?;
        }
        names.clear();
        for group in &self.placement_groups {
            ids.add(group.id.0)?;
            name(&group.name)?;
            if !names.insert(group.name.as_str()) {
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
            check_definition(c, lengths, &mut names, &mut positions, &mut ids)?;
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
            if !names.insert(p.name.as_str()) {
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
            check_bus(b, lengths, &mut ids)?;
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
    checked: Arc<Project>,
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

/// The shared declarations that a local edit is allowed to replace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditOwner {
    /// A move between distinct rows, ordered by row index in both directions.
    Tracks(usize, usize),
    Clip(usize),
    Track(usize),
    Bus(usize),
}

pub(super) type TrackMoveSlots = ((usize, usize), (usize, usize));

/// Evidence tied to one immutable base and one checked candidate. A weak
/// reference identifies the allocation without retaining a project version.
#[derive(Debug)]
pub(super) struct SubtreeProof {
    base: Weak<Project>,
    owner: EditOwner,
    pub(super) transfer: Option<TrackMoveSlots>,
}

impl SubtreeProof {
    pub(super) fn matches(&self, base: &SessionProof, owner: EditOwner) -> bool {
        self.owner == owner && base.matches_base(&self.base)
    }
}

impl SessionProof {
    pub(super) fn base_handle(&self) -> Weak<Project> {
        Arc::downgrade(&self.checked)
    }

    fn matches_base(&self, base: &Weak<Project>) -> bool {
        std::ptr::eq(base.as_ptr(), Arc::as_ptr(&self.checked))
    }

    /// A bound editor snapshot preserves the declarations this proof checks.
    /// Other snapshots must supply the exact original handles and spelling.
    pub(super) fn editor_base_ids(
        &self,
        project: &Project,
        bound: Option<&Weak<Project>>,
    ) -> Option<u64> {
        if bound.is_some_and(|base| self.matches_base(base)) {
            return Some(self.ids);
        }
        probe::record(probe::Stage::SessionBase);
        self.retains_owners(project, &[], &[], &[])
            .then_some(self.ids)
    }

    pub(super) fn subtree_proof(&self, owner: EditOwner) -> SubtreeProof {
        SubtreeProof {
            base: self.base_handle(),
            owner,
            transfer: None,
        }
    }

    /// Bind a known mutation of one placement after admitting its exact base.
    pub(super) fn placement_scope(&self, from: (usize, usize), to: (usize, usize)) -> SubtreeProof {
        if from.0 == to.0 {
            return self.subtree_proof(EditOwner::Track(from.0));
        }
        let mut scope = self.subtree_proof(EditOwner::Tracks(from.0.min(to.0), from.0.max(to.0)));
        scope.transfer = Some((from, to));
        scope
    }

    /// Reconciliation copies this exact base and replaces only its named
    /// owner. Check the retained declarations here, while the owner is intact.
    pub(super) fn reconciliation_base(
        &self,
        previous: &Project,
        owner: EditOwner,
    ) -> Option<(u64, SubtreeProof)> {
        self.covers_retained_owners(previous, &[], &[], &[])
            .then(|| (self.ids, self.subtree_proof(owner)))
    }

    /// Require the original handles outside the edited slots. Value equality
    /// alone would admit other edits such as a change from 0 to -0.
    pub fn covers_local_edit(&self, project: &Project, owner: EditOwner) -> bool {
        match owner {
            EditOwner::Clip(i) => self.covers_retained_owners(project, &[i], &[], &[]),
            EditOwner::Track(i) => self.covers_retained_owners(project, &[], &[i], &[]),
            EditOwner::Bus(i) => self.covers_retained_owners(project, &[], &[], &[i]),
            EditOwner::Tracks(first, second) => {
                self.covered_track_move(project, first, second).is_some()
            }
        }
    }

    fn covers_retained_owners(
        &self,
        project: &Project,
        clips: &[usize],
        tracks: &[usize],
        buses: &[usize],
    ) -> bool {
        probe::record(probe::Stage::RetainedOwners);
        self.retains_owners(project, clips, tracks, buses)
    }

    fn retains_owners(
        &self,
        project: &Project,
        clips: &[usize],
        tracks: &[usize],
        buses: &[usize],
    ) -> bool {
        fn retained<T>(old: &[Shared<T>], new: &[Shared<T>], slots: &[usize]) -> bool {
            old.len() == new.len()
                && slots.iter().all(|&i| i < old.len())
                && old
                    .iter()
                    .zip(new)
                    .enumerate()
                    .all(|(i, (a, b))| slots.contains(&i) || Shared::ptr_eq(a, b))
        }
        let a = &self.checked;
        a.same_unshared(project, ProjectClockSpec::same_spelling)
            && a.same_metadata_spelling(project)
            && retained(&a.clips, &project.clips, clips)
            && retained(&a.tracks, &project.tracks, tracks)
            && retained(&a.presets, &project.presets, &[])
            && retained(&a.buses, &project.buses, buses)
    }

    fn covered_track_move(
        &self,
        project: &Project,
        first: usize,
        second: usize,
    ) -> Option<TrackMoveSlots> {
        if !self.covers_retained_owners(project, &[], &[first, second], &[]) {
            return None;
        }
        track_move_slots(&self.checked, project, first, second)
    }

    pub(super) fn track_transfer_scope(
        &self,
        project: &Project,
        first: usize,
        second: usize,
    ) -> Option<SubtreeProof> {
        let (from, to) = self.covered_track_move(project, first, second)?;
        Some(self.placement_scope(from, to))
    }

    pub(super) fn track_transfer_ids(
        &self,
        project: &Project,
        first: usize,
        second: usize,
    ) -> Option<(u64, SubtreeProof)> {
        let scope = self.track_transfer_scope(project, first, second)?;
        let (_, (row, slot)) = scope.transfer?;
        let placement = project.tracks.get(row)?.placements.get(slot)?;
        project.placement_pass_checker()(&placement.pass).ok()?;
        (project.identity_high_water.max(self.ids) >= self.checked.identity_high_water)
            .then_some((self.ids, scope))
    }

    /// Walk the project once.
    pub fn new(project: &Project) -> Result<Self, &'static str> {
        let ids = project.walk_ids()?;
        Ok(Self::from_walk(project, ids))
    }

    pub(crate) fn from_walk(project: &Project, ids: u64) -> Self {
        Self {
            checked: Arc::new(project.clone()),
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
        probe::record(probe::Stage::SessionBase);
        self.covers(project).then_some(self.ids)
    }

    pub(super) fn clip_edit_ids(&self, project: &Project, index: usize) -> Option<u64> {
        let old = self.checked.clips.get(index)?;
        let new = project.clips.get(index)?;
        // References outside the clip resolve by name and top-level ID.
        if old.id != new.id || old.name != new.name {
            return None;
        }
        let owner = EditOwner::Clip(index);
        let ids = self.reconciled_owner_ids(project, owner)?;
        self.covers_local_edit(project, owner).then_some(ids)
    }

    pub(super) fn bus_edit_ids(&self, project: &Project, index: usize) -> Option<u64> {
        let owner = EditOwner::Bus(index);
        let old = self.checked.buses.get(index)?;
        let new = project.buses.get(index)?;
        if !same_bus_dependencies(old, new) {
            return None;
        }
        let ids = self.reconciled_owner_ids(project, owner)?;
        self.covers_local_edit(project, owner).then_some(ids)
    }

    /// Check remapped IDs after the caller proves the other declarations
    /// and the external bindings of the edited owner are retained.
    pub(super) fn reconciled_owner_ids(&self, project: &Project, owner: EditOwner) -> Option<u64> {
        if let EditOwner::Bus(index) = owner {
            mix(&project.buses.get(index)?.mix).ok()?;
            return (project.identity_high_water.max(self.ids) >= self.checked.identity_high_water)
                .then_some(self.ids);
        }
        let after = project.checked_owner_ids(owner).ok()?;
        let before = self.checked.checked_owner_ids(owner).ok()?;
        self.reconciled_ids(before, after, project.identity_high_water)
    }

    fn reconciled_ids(&self, before: Ids, after: Ids, high_water: u64) -> Option<u64> {
        let watermark = self.ids.max(self.checked.identity_high_water);
        if after.0.difference(&before.0).any(|id| *id <= watermark) {
            return None;
        }
        let largest_owned = after.0.into_iter().max()?;
        let ids = if largest_owned >= self.ids || !before.0.contains(&self.ids) {
            self.ids.max(largest_owned)
        } else {
            // If every identity above the retained maximum was owned here,
            // there is no larger identity in another declaration. A gap
            // sends the caller to the complete walk.
            let retired = before.0.iter().filter(|id| **id > largest_owned).count() as u64;
            (retired == self.ids - largest_owned).then_some(largest_owned)?
        };
        (ids.max(high_water) >= watermark).then_some(ids)
    }

    pub(super) fn track_header_ids(&self, project: &Project, row: usize) -> Option<u64> {
        self.track_ids(project, row, same_placement_before_mute)
    }

    // A row edit can change passes and replace one inline instrument's body.
    // The placement bindings and every other inline definition stay intact.
    pub(super) fn track_edit_ids(&self, project: &Project, row: usize) -> Option<u64> {
        let mut check_pass = project.placement_pass_checker();
        let mut inline_ids = None;
        self.track_ids(project, row, |a, b| {
            let same_pass = a.pass.same_spelling(&b.pass);
            if !same_placement_fields(a, b) || (!same_pass && check_pass(&b.pass).is_err()) {
                return false;
            }
            if same_placed_content(&a.content, &b.content) {
                return true;
            }
            if inline_ids.is_some() || !same_pass || a.muted != b.muted {
                return false;
            }
            inline_ids = self.inline_edit_ids(project, &a.content, &b.content);
            inline_ids.is_some()
        })?;
        Some(inline_ids.unwrap_or(self.ids))
    }

    fn inline_edit_ids(
        &self,
        project: &Project,
        old: &PlacedContent,
        new: &PlacedContent,
    ) -> Option<u64> {
        let (PlacedContent::Inline(old), PlacedContent::Inline(new)) = (old, new) else {
            return None;
        };
        if old.id != new.id
            || old.name != new.name
            || old.color != new.color
            || old.authored_length != new.authored_length
            || !matches!(
                (&old.content, &new.content),
                (ClipContent::Instrument(_), ClipContent::Instrument(_))
            )
        {
            return None;
        }
        let before = definition_ids(old, &self.checked.length_spellings).ok()?;
        let after = definition_ids(new, &project.length_spellings).ok()?;
        self.reconciled_ids(before, after, project.identity_high_water)
    }

    fn track_ids(
        &self,
        project: &Project,
        row: usize,
        mut retains: impl FnMut(&Placement, &Placement) -> bool,
    ) -> Option<u64> {
        let old = self.checked.tracks.get(row)?;
        let new = project.tracks.get(row)?;
        name(&new.name).ok()?;
        (project.identity_high_water.max(self.ids) >= self.checked.identity_high_water
            && old.id == new.id
            && old.placements.len() == new.placements.len()
            && old
                .placements
                .iter()
                .zip(&new.placements)
                .all(|(a, b)| retains(a, b))
            && self.covers_local_edit(project, EditOwner::Track(row)))
        .then_some(self.ids)
    }

    fn covers(&self, project: &Project) -> bool {
        self.checked.same_declarations(project)
    }
}

/// Find the source and destination `(row, placement)` slots for a single
/// move between these two rows. Only the moved placement's pass may change.
pub fn track_move_slots(
    old: &Project,
    new: &Project,
    first: usize,
    second: usize,
) -> Option<((usize, usize), (usize, usize))> {
    if first >= second {
        return None;
    }
    let pair = |i: usize| {
        let a = &**old.tracks.get(i)?;
        let b = &**new.tracks.get(i)?;
        (a.id == b.id && a.name == b.name && a.color == b.color && a.muted == b.muted)
            .then_some((a, b))
    };
    let (a, b) = (pair(first)?, pair(second)?);
    let (from, to, (source, after_source), (destination, after_destination)) =
        if a.0.placements.len().checked_sub(1) == Some(a.1.placements.len()) {
            (first, second, a, b)
        } else {
            (second, first, b, a)
        };
    let (source, after_source) = (&source.placements, &after_source.placements);
    let (destination, after_destination) = (&destination.placements, &after_destination.placements);
    if source.len().checked_sub(1) != Some(after_source.len())
        || after_destination.len().checked_sub(1) != Some(destination.len())
    {
        return None;
    }
    let from_slot = source
        .iter()
        .zip(after_source)
        .position(|(a, b)| a.id != b.id)
        .unwrap_or(after_source.len());
    let before = source.get(from_slot)?;
    let to_slot = after_destination.iter().position(|p| p.id == before.id)?;
    let after = after_destination.get(to_slot)?;
    let retained = |before: &[Placement], after: &[Placement], slot: usize| {
        before
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != slot)
            .map(|(_, p)| p)
            .zip(after)
            .all(|(a, b)| a.muted == b.muted && same_placement_before_mute(a, b))
    };
    if before.muted != after.muted
        || !same_placement_outside_pass(before, after)
        || !retained(source, after_source, from_slot)
        || !retained(after_destination, destination, to_slot)
    {
        return None;
    }
    Some(((from, from_slot), (to, to_slot)))
}

fn same_placement_before_mute(a: &Placement, b: &Placement) -> bool {
    same_placement_outside_pass(a, b) && a.pass.same_spelling(&b.pass)
}

impl ProjectRange {
    pub(super) fn same_spelling(&self, other: &Self) -> bool {
        self.start.same_spelling(&other.start) && self.end.same_spelling(&other.end)
    }
}

fn same_placement_outside_pass(a: &Placement, b: &Placement) -> bool {
    same_placement_fields(a, b) && same_placed_content(&a.content, &b.content)
}

fn same_placed_content(a: &PlacedContent, b: &PlacedContent) -> bool {
    match (a, b) {
        (PlacedContent::Shared(a), PlacedContent::Shared(b)) => a == b,
        (PlacedContent::Inline(a), PlacedContent::Inline(b)) => Shared::ptr_eq(a, b),
        _ => false,
    }
}

fn same_placement_fields(a: &Placement, b: &Placement) -> bool {
    let Placement {
        id,
        name,
        content: _,
        pass: _,
        offset,
        loop_length,
        fades,
        trim,
        take_group,
        take,
        stereo_offset,
        muted: _,
    } = a;
    let curve = |value: Option<Bezier>| value.map(|Bezier(v)| v.map(f64::to_bits));
    let sign = |value: Option<Level>| match value {
        Some(Level::Db(v) | Level::Percent(v)) => v.is_sign_negative(),
        Some(Level::Silence) | None => false,
    };
    *id == b.id
        && *name == b.name
        && *offset == b.offset
        && *loop_length == b.loop_length
        && *fades == b.fades
        && curve(fades.fade_in_curve) == curve(b.fades.fade_in_curve)
        && curve(fades.fade_out_curve) == curve(b.fades.fade_out_curve)
        && *trim == b.trim
        && sign(*trim) == sign(b.trim)
        && *take_group == b.take_group
        && *take == b.take
        && *stereo_offset == b.stereo_offset
}

impl ProjectClockSpec {
    /// Compare the authored coordinates that determine timing under this meter.
    pub(super) fn same_spelling(&self, other: &Self) -> bool {
        let Self {
            tempo,
            time_signature,
            key,
            swing,
            swing_subdivision,
            tempo_map,
            time_sig_map,
            key_map,
        } = self;
        // Preserve ordinary equality's rejection of NaN while comparing signed zeros.
        let exact = |a: f64, b: f64| !a.is_nan() && a.to_bits() == b.to_bits();
        let optional = |a, b| match (a, b) {
            (Some(a), Some(b)) => exact(a, b),
            (None, None) => true,
            _ => false,
        };
        optional(*tempo, other.tempo)
            && *time_signature == other.time_signature
            && *key == other.key
            && optional(*swing, other.swing)
            && *swing_subdivision == other.swing_subdivision
            && tempo_map.len() == other.tempo_map.len()
            && tempo_map.iter().zip(&other.tempo_map).all(|(a, b)| {
                a.position.same_spelling(&b.position)
                    && exact(a.offset_quarters, b.offset_quarters)
                    && exact(a.bpm, b.bpm)
            })
            && time_sig_map.len() == other.time_sig_map.len()
            && time_sig_map.iter().zip(&other.time_sig_map).all(|(a, b)| {
                a.position.same_spelling(&b.position)
                    && a.numerator == b.numerator
                    && a.denominator == b.denominator
            })
            && key_map.len() == other.key_map.len()
            && key_map
                .iter()
                .zip(&other.key_map)
                .all(|(a, b)| a.position.same_spelling(&b.position) && a.key == b.key)
    }
}

impl Project {
    /// Compare declaration values, sharing the handle fast path. Equality
    /// can equate different spellings, such as signed zeros or position aliases.
    /// Revision and the allocation watermark are excluded.
    pub fn same_declarations(&self, project: &Project) -> bool {
        self.same_unshared(project, PartialEq::eq)
            && self.clips == project.clips
            && self.tracks == project.tracks
            && self.presets == project.presets
            && self.buses == project.buses
    }

    // The caller has checked the clock and ordinary declaration equality.
    // Check the remaining metadata for position aliases and signed zero.
    fn same_metadata_spelling(&self, other: &Self) -> bool {
        self.sections
            .iter()
            .zip(&other.sections)
            .all(|(a, b)| a.pass.same_spelling(&b.pass))
            && self
                .markers
                .iter()
                .zip(&other.markers)
                .all(|(a, b)| a.position.same_spelling(&b.position))
            && self.master.iter().zip(&other.master).all(|(a, b)| {
                a.loudness.map(f64::to_bits) == b.loudness.map(f64::to_bits)
                    && a.gain.map(level_sign) == b.gain.map(level_sign)
                    && same_effect_signs(&a.effects, &b.effects)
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

    fn same_unshared(
        &self,
        project: &Project,
        same_clock: impl FnOnce(&ProjectClockSpec, &ProjectClockSpec) -> bool,
    ) -> bool {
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
            && same_clock(clock, &project.clock)
            && *export == project.export
            && *sections == project.sections
            && *markers == project.markers
            && *placement_groups == project.placement_groups
            && *master == project.master
            && *controls == project.controls
            && *length_spellings == project.length_spellings
    }
}

fn check_bus(bus: &Bus, lengths: &LengthSpellings, ids: &mut Ids) -> Check {
    ids.add(bus.id.0)?;
    name(&bus.name)?;
    mix(&bus.mix)?;
    for effect in &bus.effects {
        ids.add(effect.id.0)?;
        check_parameters(&effect.attributes, lengths)?;
    }
    Ok(())
}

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
        Value::Seconds(_) | Value::Bool(_) | Value::Symbol(_) | Value::Text(_) => (false, false),
    }
}

// Derived equality on f64 ignores the sign of zero. A bus mix delta
// does not carry effects, so their canonical spelling must also match.
fn same_effect_signs(a: &[Effect], b: &[Effect]) -> bool {
    a.iter().zip(b).all(|(a, b)| {
        a.attributes
            .iter()
            .zip(&b.attributes)
            .all(|(a, b)| signs(&a.1) == signs(&b.1))
    })
}

#[test]
fn mix_only_changes_cannot_discard_effect_spelling() {
    let bus = |value| Bus {
        id: BusId(1),
        name: "room".into(),
        muted: false,
        mix: OutputMix::default(),
        effects: vec![Effect {
            id: EffectId(2),
            label: None,
            device: EffectType::Compression,
            attributes: vec![(
                ParameterIdentity::Hosted {
                    label: "trim".into(),
                    id: 1,
                },
                Value::Number(value),
            )],
        }],
    };
    assert!(same_bus_dependencies(&bus(0.0), &bus(0.0)));
    assert!(!same_bus_dependencies(&bus(0.0), &bus(-0.0)));
}

pub(super) fn same_bus_dependencies(a: &Bus, b: &Bus) -> bool {
    let Bus {
        id,
        name,
        muted,
        mix,
        effects,
    } = a;
    *id == b.id
        && *name == b.name
        && *muted == b.muted
        && *effects == b.effects
        && same_effect_signs(effects, &b.effects)
        && same_mix_dependencies(mix, &b.mix)
}

// Levels and pan leave output and send selection, graph edges and automation
// bindings unchanged.
pub(super) fn same_mix_dependencies(a: &OutputMix, b: &OutputMix) -> bool {
    let OutputMix {
        gain: _,
        pan: _,
        routes,
    } = a;
    match (routes, &b.routes) {
        (AuthoredRoutes::Omitted, AuthoredRoutes::Omitted) => true,
        (AuthoredRoutes::Explicit(a), AuthoredRoutes::Explicit(b)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| {
                    let Route {
                        destination,
                        level: _,
                        pan: _,
                        tap,
                        scope,
                        layout,
                        name,
                    } = a;
                    *destination == b.destination
                        && *tap == b.tap
                        && *scope == b.scope
                        && *layout == b.layout
                        && *name == b.name
                })
        }
        _ => false,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_owners_require_exact_clock_spelling() {
        let base = parse(concat!(
            "@project\n  time_signature: 3/4\n  tempo: 120\n    @2:1 60\n",
            "@clip c | length: q\n@track row\n  clip: c [0 - 1]",
        ))
        .unwrap();
        let proof = SessionProof::new(&base).unwrap();
        let owner = EditOwner::Track(0);
        assert!(proof.covers_local_edit(&base, owner));

        let mut alias = base.clone();
        alias.clock.tempo_map[0].position = Position::from_quarters(Rational::from_i128(4));
        assert!(base.same_declarations(&alias));
        assert!(!proof.covers_local_edit(&alias, owner));

        let mut signed_zero = base.clone();
        signed_zero.clock.tempo_map[0].offset_quarters = -0.0;
        assert!(base.same_declarations(&signed_zero));
        assert!(!proof.covers_local_edit(&signed_zero, owner));
    }

    #[test]
    fn subtree_proof_requires_its_base_and_owner_and_reuses_the_sibling_check() {
        use crate::probe::{self, Stage};
        use lowering::Checked;

        let base = parse("@clip c | length: q\n@track row\n  clip: c [0 - 1]").unwrap();
        let proof = SessionProof::new(&base).unwrap();
        let independent = SessionProof::new(&base).unwrap();
        let owner = EditOwner::Clip(0);
        let mut candidate = base.clone();
        candidate.clips[0].make_mut().color = Some("red".into());

        let work = probe::scope();
        let checked = Checked::from_subtree(candidate.clone(), &proof, owner).unwrap();
        assert!(checked.covers_subtree(&proof.clone(), owner));
        assert!(!checked.covers_subtree(&independent, owner));
        assert_eq!(
            work.work(Stage::RetainedOwners),
            usize::from(probe::ENABLED)
        );
        assert_eq!(work.counts().identity_walks, 0);
        drop(work);

        let unchanged = Checked::from_subtree(base.clone(), &proof, owner).unwrap();
        assert!(proof.covers_local_edit(&base, EditOwner::Track(0)));
        assert!(!unchanged.covers_subtree(&proof, EditOwner::Track(0)));

        candidate.tracks[0].make_mut().muted = true;
        let candidate = Checked::from_subtree(candidate, &proof, owner).unwrap_err();
        let checked = Checked::new(*candidate).unwrap();
        assert!(!checked.covers_subtree(&proof, owner));
    }

    #[test]
    fn local_clip_ids_reject_external_changes_and_colliding_ids() {
        let project = parse(
            "@preset p | source: builtin\n@clip c\n  - d | preset: p\n    C4 q\n    D4 q\n@track t\n  clip: c [0 - 1]",
        ).unwrap();
        let proof = SessionProof::new(&project).unwrap();
        let mut changed = project.clone();
        let ClipContent::Instrument(body) = &mut changed.clips[0].make_mut().content else {
            panic!()
        };
        body.instruments[0].events.swap(0, 1);
        let counted = crate::probe::scope();
        let checked = lowering::Checked::from_clip_edit(changed.clone(), &proof, 0).unwrap();
        assert_eq!(counted.counts().identity_walks, 0);
        assert_eq!(checked.last_id(), changed.checked_last_id().unwrap());
        let mut bad = changed.clone();
        bad.clips[0].make_mut().name = "renamed".into();
        assert!(lowering::Checked::from_clip_edit(bad, &proof, 0).is_err());
        let mut bad = changed.clone();
        bad.tracks[0].make_mut().muted = true;
        assert!(lowering::Checked::from_clip_edit(bad, &proof, 0).is_err());
        let ClipContent::Instrument(body) = &mut changed.clips[0].make_mut().content else {
            panic!()
        };
        body.instruments[0].events[0].id.0 = project.tracks[0].id.0;
        assert!(lowering::Checked::from_clip_edit(changed, &proof, 0).is_err());
    }

    #[test]
    fn local_clip_ids_accept_fresh_events_and_retire_a_consecutive_tail() {
        let mut project = parse(
            "@preset p | source: builtin\n@clip c\n  - d | preset: p\n    C4 q\n    D4 q\n    E4 q",
        )
        .unwrap();
        let retained_maximum = project.walk_ids().unwrap();
        let largest = retained_maximum + 2;
        let ClipContent::Instrument(body) = &mut project.clips[0].make_mut().content else {
            panic!()
        };
        body.instruments[0].events[1].id.0 = largest - 1;
        body.instruments[0].events[2].id.0 = largest;
        project.identity_high_water = largest + 7;
        let proof = SessionProof::new(&project).unwrap();

        let mut added = project.clone();
        let ClipContent::Instrument(body) = &mut added.clips[0].make_mut().content else {
            panic!()
        };
        let events = &mut body.instruments[0].events;
        let mut new = events.last().unwrap().clone();
        assert_eq!(new.id.0, largest);
        new.id.0 = project.identity_high_water + 1;
        events.push(new);

        let counted = crate::probe::scope();
        let checked = lowering::Checked::from_clip_edit(added, &proof, 0).unwrap();
        assert_eq!(counted.counts().identity_walks, 0);
        assert_eq!(checked.last_id(), project.identity_high_water + 1);
        assert_eq!(
            checked.proof().covered_ids(checked.project()),
            Some(checked.last_id())
        );
        drop(counted);
        assert_eq!(checked.project().walk_ids(), Ok(checked.last_id()));

        let mut deleted = project.clone();
        let ClipContent::Instrument(body) = &mut deleted.clips[0].make_mut().content else {
            panic!()
        };
        body.instruments[0].events.truncate(1);

        let counted = crate::probe::scope();
        let checked = lowering::Checked::from_clip_edit(deleted, &proof, 0).unwrap();
        assert_eq!(counted.counts().identity_walks, 0);
        assert_eq!(checked.last_id(), project.identity_high_water);
        assert_eq!(
            checked.proof().covered_ids(checked.project()),
            Some(retained_maximum)
        );
        drop(counted);
        assert_eq!(checked.project().walk_ids(), Ok(retained_maximum));

        let proof = checked.proof();
        let mut reinserted = checked.into_project();
        let ClipContent::Instrument(body) = &mut reinserted.clips[0].make_mut().content else {
            panic!()
        };
        let events = &mut body.instruments[0].events;
        let mut reused = events[0].clone();
        reused.id.0 = largest;
        events.push(reused);
        assert!(lowering::Checked::from_clip_edit(reinserted, &proof, 0).is_err());
    }

    #[test]
    fn local_clip_ids_defer_when_the_new_maximum_could_be_in_another_owner() {
        let mut project = parse(
            "@preset p | source: builtin\n@clip c\n  - d | preset: p\n    C4 q\n    D4 q\n@track t\n  clip: c [0 - 1]",
        )
        .unwrap();
        let other_maximum = project.walk_ids().unwrap();
        project.identity_high_water = other_maximum + 14;
        let ClipContent::Instrument(body) = &mut project.clips[0].make_mut().content else {
            panic!()
        };
        body.instruments[0].events[1].id.0 = other_maximum + 7;
        let proof = SessionProof::new(&project).unwrap();
        let mut deleted = project.clone();
        let ClipContent::Instrument(body) = &mut deleted.clips[0].make_mut().content else {
            panic!()
        };
        body.instruments[0].events.pop();
        let work = crate::probe::scope();
        let Err(deleted) = lowering::Checked::from_clip_edit(deleted, &proof, 0) else {
            panic!("the retained owner may hold the new maximum");
        };
        let checked = lowering::Checked::new(*deleted).unwrap();
        assert!(checked.covers_subtree(&proof, EditOwner::Clip(0)));
        assert_eq!(
            work.work(crate::probe::Stage::RetainedOwners),
            usize::from(crate::probe::ENABLED),
        );
        assert_eq!(checked.last_id(), project.identity_high_water);
        assert_eq!(
            checked.proof().covered_ids(checked.project()),
            Some(other_maximum)
        );
    }

    #[test]
    fn track_header_reuses_identity_walk_only_for_supported_fields() {
        let project = parse(
            "@preset p | source: builtin\n@track t\n  @clip c [0 - 1], name: a\n    - d | preset: p\n      C4 q\n@track other",
        )
        .unwrap();
        let proof = SessionProof::new(&project).unwrap();
        let mut changed = project.clone();
        changed.identity_high_water = project.checked_last_id().unwrap() + 7;
        let row = changed.tracks[0].make_mut();
        row.name = "renamed".into();
        row.color = Some("red".into());
        row.muted = true;
        row.placements[0].muted = true;
        let counted = crate::probe::scope();
        let checked = lowering::Checked::from_track_header(changed.clone(), &proof, 0).unwrap();
        assert_eq!(checked.last_id(), changed.identity_high_water);
        assert_eq!(counted.counts().identity_walks, 0);
        assert_eq!(checked.last_id(), changed.checked_last_id().unwrap());

        let mut invalid = changed.clone();
        invalid.tracks[0].make_mut().name.clear();
        assert!(lowering::Checked::from_track_header(invalid, &proof, 0).is_err());
        let mut invalid = changed.clone();
        invalid.tracks[0].make_mut().placements[0].id = PlacementId(0);
        assert!(lowering::Checked::from_track_header(invalid, &proof, 0).is_err());
        let mut different = changed.clone();
        different.tracks[0].make_mut().placements[0].pass.end =
            Position::from_quarters(Rational::from_i128(8));
        assert!(lowering::Checked::from_track_header(different, &proof, 0).is_err());
        changed.tracks[1].make_mut().muted = true;
        assert!(lowering::Checked::from_track_header(changed, &proof, 0).is_err());
    }

    #[test]
    fn track_subtree_checks_changed_passes_and_preserves_placement_fields() {
        use lowering::Checked;

        let base = parse(concat!(
            "@clip c | length: q\n",
            "@track row\n  clip: c [0 - 1], trim: 0dB\n  clip: c [2 - 3]\n",
        ))
        .unwrap();
        let proof = SessionProof::new(&base).unwrap();
        let owner = EditOwner::Track(0);
        let mut moved = base.clone();
        let slots = &mut moved.tracks[0].make_mut().placements;
        slots[0].pass.end = Position::from_quarters(Rational::from_i128(2));
        slots[1].pass.end = Position::from_quarters(Rational::from_i128(4));
        let expected = moved.checked_last_id().unwrap();
        let work = crate::probe::scope();
        let checked = Checked::from_subtree(moved.clone(), &proof, owner).unwrap();
        assert!(checked.covers_subtree(&proof, owner));
        assert_eq!(checked.last_id(), expected);
        assert_eq!(work.counts().identity_walks, 0);
        drop(work);
        assert!(Checked::from_track_header(moved.clone(), &proof, 0).is_err());

        let mut empty = moved.clone();
        let pass = &mut empty.tracks[0].make_mut().placements[1].pass;
        pass.end = pass.start.clone();
        assert!(Checked::from_subtree(empty, &proof, owner).is_err());

        let mut forged = moved.clone();
        forged.tracks[0].make_mut().placements[1].pass.end.bar += 1;
        assert!(Checked::from_subtree(forged, &proof, owner).is_err());

        moved.tracks[0].make_mut().placements[0].trim = Some(Level::Db(-0.0));
        assert!(Checked::from_subtree(moved, &proof, owner).is_err());
    }

    #[test]
    fn inline_track_subtree_checks_only_the_changed_definition_and_admits_fresh_ids() {
        use lowering::Checked;

        fn events(project: &mut Project, slot: usize) -> &mut Vec<InstrumentEvent> {
            let PlacedContent::Inline(clip) =
                &mut project.tracks[0].make_mut().placements[slot].content
            else {
                panic!("expected an inline clip");
            };
            let ClipContent::Instrument(body) = &mut clip.make_mut().content else {
                panic!("expected an instrument");
            };
            &mut body.instruments[0].events
        }

        let mut base = parse(concat!(
            "@preset p | source: builtin\n@track row\n",
            "  @clip take [0 - 4]\n    - v | preset: p\n      C4 q\n      D4 q\n",
            "  @clip other [4 - 5]\n    - v | preset: p\n      E4 q\n",
            "@clip c | length: q\n@track outside\n  clip: c [0 - 1], trim: 0dB\n",
        ))
        .unwrap();
        base.identity_high_water = base.checked_last_id().unwrap() + 4;
        let proof = SessionProof::new(&base).unwrap();
        let owner = EditOwner::Track(0);
        let mut changed = base.clone();
        let notes = events(&mut changed, 0);
        notes[0].kind = notes[1].kind.clone();
        let mut inserted = changed.clone();
        let notes = events(&mut inserted, 0);
        let mut added = notes[0].clone();
        added.id.0 = base.identity_high_water + 1;
        notes.push(added);
        let mut removed = changed.clone();
        let deleted = events(&mut removed, 0).pop().unwrap();

        for project in [&changed, &inserted, &removed] {
            let expected = project.checked_last_id().unwrap();
            let work = crate::probe::scope();
            let checked = Checked::from_subtree(project.clone(), &proof, owner).unwrap();
            assert_eq!(work.counts().identity_walks, 0);
            assert_eq!(checked.last_id(), expected);
            assert!(checked.covers_subtree(&proof, owner));
            assert!(!checked.covers_subtree(&proof, EditOwner::Track(1)));
        }
        let foreign = SessionProof::new(&base).unwrap();
        let checked = Checked::from_subtree(changed.clone(), &proof, owner).unwrap();
        assert!(!checked.covers_subtree(&foreign, owner));
        assert!(Checked::from_track_header(changed.clone(), &proof, 0).is_err());

        let mut stale = changed.clone();
        stale.tracks[1].make_mut().placements[0].trim = Some(Level::Db(-0.0));
        assert!(Checked::from_subtree(stale, &proof, owner).is_err());
        let mut two = changed.clone();
        events(&mut two, 1)[0].channel = Some(2_u8.try_into().unwrap());
        assert!(Checked::from_subtree(two, &proof, owner).is_err());
        let mut colliding = changed.clone();
        events(&mut colliding, 0)[0].id.0 = base.tracks[1].id.0;
        assert!(Checked::from_subtree(colliding, &proof, owner).is_err());

        let checked = Checked::from_subtree(removed, &proof, owner).unwrap();
        let after_removal = checked.proof();
        let mut restored = checked.into_project();
        events(&mut restored, 0).push(deleted);
        assert!(Checked::from_subtree(restored.clone(), &after_removal, owner).is_err());
        assert!(Checked::new(restored).is_ok());
    }

    #[test]
    fn track_transfer_proves_one_pass_changes_and_checks_its_range() {
        use crate::probe::{self, Stage};
        use lowering::Checked;

        let project = parse(concat!(
            "@preset p | source: builtin\n@clip c\n  - d | preset: p\n    C4 q\n",
            "@track left\n  clip: c [0 - 1], name: from\n",
            "@track right\n  clip: c [2 - 3], name: to, trim: 0dB\n",
            "@track outside\n",
        ))
        .unwrap();
        let proof = SessionProof::new(&project).unwrap();
        let mut moved = project.clone();
        let placement = moved.tracks[0].make_mut().placements.remove(0);
        moved.tracks[1].make_mut().placements.insert(0, placement);
        assert_eq!(
            track_move_slots(&project, &moved, 0, 1),
            Some(((0, 0), (1, 0)))
        );
        assert_eq!(
            track_move_slots(&moved, &project, 0, 1),
            Some(((1, 0), (0, 0)))
        );
        assert_eq!(track_move_slots(&project, &moved, 1, 0), None);
        assert!(proof.covers_local_edit(&moved, EditOwner::Tracks(0, 1)));
        let counted = probe::scope();
        let owner = EditOwner::Tracks(0, 1);
        let mut checked = Checked::from_subtree(moved.clone(), &proof, owner).unwrap();
        assert_eq!(
            checked.track_move_slots(&proof, 0, 1),
            Some(((0, 0), (1, 0))),
        );
        assert!(checked.covers_subtree(&proof, owner));
        assert_eq!(
            counted.work(Stage::RetainedOwners),
            usize::from(probe::ENABLED),
        );
        assert_eq!(counted.counts().identity_walks, 0);

        let mut invalid = moved.clone();
        let pass = &mut invalid.tracks[1].make_mut().placements[0].pass;
        pass.end = pass.start.clone();
        assert!(proof.track_transfer_ids(&invalid, 0, 1).is_none());

        let mut unrelated = moved.clone();
        unrelated.tracks[2].make_mut().muted = true;
        assert!(!proof.covers_local_edit(&unrelated, EditOwner::Tracks(0, 1)));
        moved.tracks[1].make_mut().placements[1].trim = Some(Level::Db(-0.0));
        assert!(!proof.covers_local_edit(&moved, EditOwner::Tracks(0, 1)));
    }
}
