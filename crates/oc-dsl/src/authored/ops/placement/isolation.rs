//! Stage the bounded arrangement change for a content edit with local scope.
use super::*;
use crate::authored::session::check_placement_lengths;

/// The placement and definition slots resolved on the checked edit base.
pub struct PlacementIsolation {
    pub row: usize,
    pub slot: usize,
    pub id: PlacementId,
    pub definition: DefinitionSlot,
    pub pass: Option<u32>,
    pub make_unique: bool,
    pub identity_floor: u64,
}

#[derive(Debug)]
pub struct IsolatedPlacement {
    pub placement: PlacementId,
    pub clip: ClipId,
    pub created_placements: Vec<PlacementId>,
    definition: DefinitionSlot,
    witness: Option<IsolationWitness>,
}

#[derive(Debug)]
struct IsolationWitness {
    base: Weak<Project>,
    row: usize,
    changed: Shared<TrackRow>,
    added: Vec<Shared<ClipDefinition>>,
    ids: u64,
}

impl IsolatedPlacement {
    pub(in crate::authored) fn definition(&self) -> DefinitionSlot {
        self.definition
    }

    pub(in crate::authored) fn covered_ids(
        &self,
        project: &Project,
        proof: &SessionProof,
    ) -> Option<u64> {
        let witness = self.witness.as_ref()?;
        proof
            .covers_isolation(
                project,
                &witness.base,
                witness.row,
                &witness.changed,
                &witness.added,
            )
            .then_some(witness.ids)
    }
}

fn blocked(value: Dependency) -> EditError {
    EditError::Dependency(Box::new(value))
}

pub(super) fn has_detector_send(content: &ClipContent) -> bool {
    let has_detector = |mix: &OutputMix| {
        matches!(&mix.routes, AuthoredRoutes::Explicit(routes) if routes.iter().any(|r|
            matches!(r.destination, RouteDestination::Sidechain { .. })))
    };
    match content {
        ClipContent::Instrument(clip) => clip
            .instruments
            .iter()
            .filter_map(|part| part.main_mix.as_ref())
            .chain(clip.outputs.iter().map(|output| &output.mix))
            .any(has_detector),
        ClipContent::Sample(clip) => has_detector(&clip.mix),
        ClipContent::Automation(_) => false,
    }
}

impl Project {
    /// Install one edited private definition and at most two new placements
    /// on a staging project. The caller retains the original checked project
    /// and verifies and publishes the finished candidate.
    pub fn isolate_placement_edit(
        &mut self,
        request: PlacementIsolation,
        mut edited: ClipDefinition,
        proof: &SessionProof,
    ) -> Result<IsolatedPlacement> {
        if !request.make_unique {
            return Err(EditError::IsolationRequired);
        }
        let original = self
            .tracks
            .get(request.row)
            .and_then(|track| track.placements.get(request.slot))
            .filter(|placement| placement.id == request.id)
            .ok_or(EditError::Target)?;
        let definition = request.definition.get(self).ok_or(EditError::Target)?;
        let owns = match &original.content {
            PlacedContent::Inline(_) => false,
            PlacedContent::Shared(reference) => {
                matches!(request.definition, DefinitionSlot::TopLevel { .. })
                    && reference.id == Some(definition.id)
                    && reference.name == definition.name
            }
        };
        if !owns || !edited.same_header(definition) {
            return Err(EditError::Target);
        }
        let (mut ids, exact_base) = self.placement_edit_ids(proof, request.identity_floor)?;

        let mut before = None;
        let mut after = None;
        let bounds = match request.pass {
            Some(pass) => {
                let clock = self.prepared_clock().ok_or(EditError::LoopWindow)?;
                let span = clock.placement_span(original)?;
                let window = clock.pass_window(original, span, pass)?;
                (span.start < window.start || window.end < span.end)
                    .then_some((clock, span, window))
            }
            None => None,
        };
        if bounds.is_some() {
            if let Some(group) = self
                .placement_groups
                .iter()
                .find(|group| group.members.contains(&request.id))
            {
                return Err(blocked(Dependency::Group(group.id)));
            }
            if original.take_group.is_some() || original.take.is_some() {
                return Err(blocked(Dependency::Placement(request.id)));
            }
        } else if matches!(request.definition, DefinitionSlot::Inline { .. }) {
            return Err(EditError::Invalid);
        }
        if has_detector_send(&definition.content) || has_detector_send(&edited.content) {
            return Err(blocked(Dependency::Clip(definition.id)));
        }
        // Exact name bindings on the installed clip may require another owner
        // to be changed. Refuse before creating an incomplete private copy.
        let stem = format!("{}_{}", definition.name, request.id.0);
        let mut names: BTreeSet<_> = self
            .definitions()
            .filter(|clip| clip.name.starts_with(&stem))
            .map(|clip| clip.name.clone())
            .collect();
        let mut referenced = false;
        self.visit_clip_references(|name| {
            referenced |= name == definition.name;
            if name.starts_with(&stem) {
                names.insert(name.to_owned());
            }
        });
        if referenced {
            return Err(blocked(Dependency::Clip(definition.id)));
        }
        let name = (0..=names.len())
            .map(|suffix| {
                if suffix == 0 {
                    stem.clone()
                } else {
                    format!("{stem}_{suffix}")
                }
            })
            .find(|name| !names.contains(name))
            .ok_or(EditError::Limit)?;

        let shared = |clip: &ClipDefinition| {
            PlacedContent::Shared(ClipReference {
                id: Some(clip.id),
                name: clip.name.clone(),
            })
        };
        let mut selected = original.clone();
        selected.content = shared(definition);
        if let Some((clock, span, window)) = bounds {
            if span.start < window.start {
                let (left, right) = split_windows(
                    &clock.0,
                    &selected,
                    &position(window.start)?,
                    None,
                    &mut ids,
                )?;
                before = Some(left);
                selected = right;
            }
            if window.end < span.end {
                let (left, right) =
                    split_windows(&clock.0, &selected, &position(window.end)?, None, &mut ids)?;
                selected = left;
                after = Some(right);
            }
            // A single pass can use its actual interval as the natural pass.
            // This includes a final partial pass with no remaining wrap.
            selected.pass.end = position(window.end)?;
            selected.loop_length = None;
        }
        ids.reserve(&edited)?;
        Self::reidentify_clip(&mut edited, &name, &mut ids)?;
        if ids.last >= 1 << 53 {
            return Err(EditError::Limit);
        }
        selected.content = shared(&edited);
        let mut result = IsolatedPlacement {
            placement: selected.id,
            clip: edited.id,
            created_placements: Vec::new(),
            definition: request.definition,
            witness: None,
        };
        let pieces = before.into_iter().chain([selected]).chain(after);
        result.created_placements.extend(
            pieces
                .clone()
                .map(|piece| piece.id)
                .filter(|id| *id != request.id),
        );
        // Original handles, shared references and group membership remain
        // checked. The split keeps the old ID and name on its first piece.
        // Every other placement or definition ID comes from this allocator.
        let exact = exact_base
            && if result.created_placements.is_empty() {
                true
            } else {
                let mut pass = self.placement_pass_checker();
                pieces.clone().all(|piece| {
                    pass(&piece.pass).is_ok()
                        && check_placement_lengths(&piece, &self.length_spellings).is_ok()
                })
            };
        let first = self.clips.len();
        self.clips.push(edited.into());
        self.tracks[request.row]
            .make_mut()
            .placements
            .splice(request.slot..=request.slot, pieces);
        self.identity_high_water = ids.last;
        if exact
            && self
                .check_reconciled_owner(EditOwner::Clip(self.clips.len() - 1))
                .is_ok()
        {
            result.witness = Some(IsolationWitness {
                base: proof.base_handle(),
                row: request.row,
                changed: self.tracks[request.row].clone(),
                added: self.clips[first..].to_vec(),
                ids: ids.last,
            });
        }
        Ok(result)
    }
}

#[test]
fn pass_isolation_refuses_scoped_detector_before_changing_the_project() {
    let source = concat!(
        "@preset p | source: builtin\n",
        "@clip song\n",
        "  - x | preset: p\n",
        "    @2 A4 w\n",
        "@track row\n",
        "  clip: song [0 - 4], name: a, x2\n",
        "@bus b | routes: [clip(song).x.out(main).fx1.sidechain1: {scope: placement(a), name: duck}]",
    );
    let mut project = parse(source).unwrap();
    let definition = project.placed_clip_slot(0, 0, None).unwrap();
    let clip = definition.get(&project).unwrap().clone();
    let request = PlacementIsolation {
        row: 0,
        slot: 0,
        id: project.tracks[0].placements[0].id,
        definition,
        pass: Some(2),
        make_unique: true,
        identity_floor: 0,
    };
    let original = project.clone();
    let proof = SessionProof::new(&project).unwrap();
    let error = project
        .isolate_placement_edit(request, clip.clone().into_inner(), &proof)
        .unwrap_err();
    assert_eq!(error, blocked(Dependency::Clip(clip.id)));
    assert_eq!(project, original);
    assert_eq!(project.identity_high_water, original.identity_high_water);
}
