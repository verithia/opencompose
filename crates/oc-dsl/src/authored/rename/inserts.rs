//! Plan an insert edit from the installed syntax and its resolved receiver IDs.
//! The parser and live project share ordinals, not necessarily numeric IDs.
use super::*;
use crate::address::EffectSelector;
use InsertEditError::*;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

/// One insert chain on a checked document. Indices are zero based.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffectChain {
    Preset { preset: usize, group: usize },
    Bus(usize),
    Master,
}

impl EffectChain {
    pub fn effects(self, project: &Project) -> Option<&[Effect]> {
        match self {
            Self::Preset { preset, group } => {
                Some(&project.presets.get(preset)?.effects.get(group)?.chain)
            }
            Self::Bus(index) => Some(&project.buses.get(index)?.effects),
            Self::Master => Some(&project.master.as_ref()?.effects),
        }
    }

    pub fn effects_mut(self, project: &mut Project) -> Option<&mut Vec<Effect>> {
        match self {
            Self::Preset { preset, group } => Some(
                &mut project
                    .presets
                    .get_mut(preset)?
                    .make_mut()
                    .effects
                    .get_mut(group)?
                    .chain,
            ),
            Self::Bus(index) => Some(&mut project.buses.get_mut(index)?.make_mut().effects),
            Self::Master => Some(&mut project.master.as_mut()?.effects),
        }
    }
}

/// A destination of None removes an insert. All ordinals refer to the same base.
#[derive(Clone, Copy, Debug)]
pub struct EffectOrder {
    pub chain: EffectChain,
    pub from: usize,
    pub to: Option<usize>,
}

#[derive(Debug, thiserror::Error)]
pub enum InsertEditError {
    #[error("The selected effect or source position is no longer available")]
    MissingSlot,
    #[error("Edit each insert chain once per batch")]
    DuplicateChain,
    #[error("Remove or retarget the automation, control link or detector when deleting its insert")]
    Referenced,
    #[error(
        "A rewritten declaration still uses the old effect slot. Detach or retarget the reference."
    )]
    Retained,
    #[error("Cannot prove the receiver of an effect reference")]
    Unresolved,
}

type Patch = (Range<usize>, String);
#[derive(Clone, Copy)]
enum ReceiverChange {
    Deleted,
    Reindexed(usize),
}
impl ReceiverChange {
    fn position(self) -> Result<usize, InsertEditError> {
        match self {
            Self::Deleted => Err(Referenced),
            Self::Reindexed(n) => Ok(n),
        }
    }
}
type Positions = HashMap<EffectId, ReceiverChange>;

/// A typed base for subsequent structural reconciliation, including moves
/// between indistinguishable devices. Check deferred references before publishing.
pub struct InsertPlan {
    pub project: Project,
    pub patches: Vec<Patch>,
    pub guard: InsertGuard,
}

/// Whole-owner rewrites supply their own addresses. A still-present address
/// must not silently bind to the device that inherited the old ordinal.
#[derive(Default)]
pub struct InsertGuard {
    lanes: HashMap<ClipId, Address>,
    routes: HashMap<u64, HashSet<RouteDestination>>,
}

impl InsertGuard {
    pub fn check(&self, next: &Project) -> Result<(), InsertEditError> {
        if !self.lanes.is_empty() {
            for clip in next.definitions() {
                if let ClipContent::Automation(lane) = &clip.content
                    && self.lanes.get(&clip.id) == Some(&lane.target)
                {
                    return Err(Retained);
                }
            }
        }
        if !self.routes.is_empty() {
            let mixes = identity::references::mixes(next);
            for (owner, previous) in &self.routes {
                if let Some(AuthoredRoutes::Explicit(routes)) = mixes.get(owner)
                    && routes.iter().any(|r| previous.contains(&r.destination))
                {
                    return Err(Retained);
                }
            }
        }
        Ok(())
    }
}

fn position(
    positions: &Positions,
    receiver: Option<EffectId>,
    selector: &EffectSelector,
) -> Result<Option<ReceiverChange>, InsertEditError> {
    match positions.get(&receiver.ok_or(Unresolved)?) {
        Some(ReceiverChange::Deleted) => Ok(Some(ReceiverChange::Deleted)),
        Some(change) if matches!(selector, EffectSelector::Position(_)) => Ok(Some(*change)),
        _ => Ok(None),
    }
}

impl EffectOrder {
    fn plan(
        self,
        reader: &OwnedEditSession,
        live: &mut Project,
        positions: &mut Positions,
        edits: &mut Vec<Patch>,
    ) -> Result<(), InsertEditError> {
        let original = self.chain.effects(reader.project()).ok_or(MissingSlot)?;
        let effects = self.chain.effects_mut(live).ok_or(MissingSlot)?;
        if effects.len() != original.len() || self.from >= original.len() {
            return Err(MissingSlot);
        }
        let span = |index: usize| {
            let row = reader.line_span(original[index].id.0).ok_or(MissingSlot)?;
            // Move the trailing comment with its device, leaving indentation and CRLF in place.
            let tail = &reader.text()[row.end()..];
            Ok(row.start()..row.end() + tail.find(['\r', '\n']).unwrap_or(tail.len()))
        };
        let removed = effects.remove(self.from);
        if let Some(to) = self.to {
            if to >= original.len() {
                return Err(MissingSlot);
            }
            effects.insert(to, removed);
            for index in self.from.min(to)..=self.from.max(to) {
                let old = if index == to {
                    self.from
                } else if self.from < to {
                    index + 1
                } else {
                    index - 1
                };
                if index != old {
                    positions.insert(original[old].id, ReceiverChange::Reindexed(index + 1));
                    edits.push((span(index)?, reader.text()[span(old)?].to_owned()));
                }
            }
        } else {
            positions.insert(original[self.from].id, ReceiverChange::Deleted);
            for (i, fx) in original.iter().enumerate().skip(self.from + 1) {
                positions.insert(fx.id, ReceiverChange::Reindexed(i));
            }
            let row = reader
                .line_span(original[self.from].id.0)
                .ok_or(MissingSlot)?;
            let range = row.start()..row.end();
            if effects.is_empty() {
                // Remove empty out(...) and effects: headers along with their final row.
                let sole = if let EffectChain::Preset { preset, group } = self.chain {
                    let groups = &mut live.presets[preset].make_mut().effects;
                    groups.remove(group);
                    groups.is_empty()
                } else {
                    true
                };
                edits.extend(
                    reader
                        .empty_insert_headers(original[self.from].id.0, sole)
                        .ok_or(MissingSlot)?
                        .into_iter()
                        .map(|r| (r, String::new())),
                );
            }
            edits.push((range, String::new()));
        }
        Ok(())
    }
}

impl RouteOwner {
    fn syntax_id(self, parsed: &Project) -> Option<u64> {
        match self {
            Self::Bus(index) => Some(parsed.buses.get(index)?.id.0),
            Self::Clip(slot, mix) => {
                let def = slot.at_ordinal(parsed)?;
                match (&def.content, mix) {
                    (ClipContent::Sample(_), ClipMixSlot::Sample) => Some(def.id.0),
                    (ClipContent::Instrument(c), ClipMixSlot::Main(i)) => {
                        Some(c.instruments.get(i)?.id.0)
                    }
                    (ClipContent::Instrument(c), ClipMixSlot::Output(i)) => {
                        Some(c.outputs.get(i)?.id.0)
                    }
                    _ => None,
                }
            }
        }
    }
}

fn link_target(line: &Line<'_>) -> Option<Range<usize>> {
    let body = line.text.strip_prefix("->")?.trim();
    if let Some(value) = syntax::Fields::new(Some(body)).ok()?.take("target").ok()? {
        return Some(line.token_range(value));
    }
    line.children.iter().find_map(|row| {
        let value = syntax::Fields::new(Some(row.text))
            .ok()?
            .take("target")
            .ok()??;
        Some(row.token_range(value))
    })
}

impl OwnedEditSession {
    /// Return the edited tree with stable live IDs and only the changed source ranges.
    /// Caller verifies that applying the ranges reopens to this tree before publication.
    pub fn order_inserts(
        &self,
        mut live: Project,
        orders: &[EffectOrder],
        rewritten: &[Range<usize>],
    ) -> Result<InsertPlan, InsertEditError> {
        let mut guard = InsertGuard::default();
        let covered = |span: &Range<usize>| {
            rewritten
                .iter()
                .any(|r| r.start <= span.start && span.end <= r.end)
        };
        let mut positions = Positions::new();
        let mut edits = Vec::new();
        let mut seen = HashSet::new();
        let mut orders = orders.to_vec();
        // Deleting a last insert can remove its group. Work from the last group back.
        orders.sort_by_key(|op| {
            std::cmp::Reverse(match op.chain {
                EffectChain::Preset { group, .. } => group,
                _ => 0,
            })
        });
        for op in orders {
            if !seen.insert(op.chain) {
                return Err(DuplicateChain);
            }
            op.plan(self, &mut live, &mut positions, &mut edits)?;
        }
        if positions.is_empty() {
            return Ok(InsertPlan {
                project: live,
                patches: edits,
                guard,
            });
        }
        let parsed = self.project();
        let caps = validation::Capabilities::default();
        let catalog = routing::PortCatalog::new(parsed, &caps);
        let index = identity::references::Index::new(parsed, &catalog, &caps);
        let address = |a: &Address| match a.effect_selector() {
            None => Ok(None),
            Some(selector) => position(&positions, index.effect_id(a), selector),
        };
        let mut routes = Vec::new();
        let mut collect = |slot: RouteSlot, route: &Route| {
            if let RouteDestination::Sidechain { effect, .. } = &route.destination {
                match position(&positions, index.detector_id(route), effect) {
                    Ok(None) => {}
                    decision => routes.push((slot, decision)),
                }
            }
        };
        for (i, def) in parsed.clips.iter().enumerate() {
            if let ClipContent::Automation(lane) = &def.content
                && let Some(decision) = address(&lane.target)?
            {
                let range = self.property(def.id.0, "automation").ok_or(MissingSlot)?;
                let clip = live.clips.get_mut(i).ok_or(MissingSlot)?;
                if covered(&range) {
                    guard.lanes.insert(clip.id, lane.target.clone());
                } else {
                    let n = decision.position()?;
                    let ClipContent::Automation(current) = &mut clip.make_mut().content else {
                        return Err(MissingSlot);
                    };
                    *current.target.effect_selector_mut().ok_or(MissingSlot)? =
                        EffectSelector::Position(n);
                    edits.push((range, current.target.canonical_text()));
                }
            }
            let slot = DefinitionSlot::TopLevel {
                index: i,
                id: live.clips.get(i).ok_or(MissingSlot)?.id,
            };
            RouteSlot::visit_clip(slot, &def.content, &mut collect);
        }
        RouteSlot::visit_buses(parsed, &mut collect);
        let mut spans = HashMap::new();
        for (slot, decision) in routes {
            let decision = decision?.ok_or(Unresolved)?;
            let id = slot.owner.syntax_id(parsed).ok_or(MissingSlot)?;
            let ranges = spans.entry(id).or_insert_with(|| self.route_ranges(id));
            let range = ranges
                .as_ref()
                .and_then(|r| r.get(slot.index))
                .ok_or(MissingSlot)?;
            if covered(range) {
                let owner = slot.owner.syntax_id(&live).ok_or(MissingSlot)?;
                let route = slot.get_mut(&mut live).ok_or(MissingSlot)?;
                guard
                    .routes
                    .entry(owner)
                    .or_default()
                    .insert(route.destination.clone());
                continue;
            }
            let n = decision.position()?;
            let route = slot.get_mut(&mut live).ok_or(MissingSlot)?;
            let RouteDestination::Sidechain { effect, .. } = &mut route.destination else {
                return Err(MissingSlot);
            };
            *effect = EffectSelector::Position(n);
            edits.push((range.clone(), route.destination.canonical_text()));
        }
        if !parsed.controls.links.is_empty() {
            for (i, line) in self.control_link_blocks() {
                let mut rows = line
                    .children
                    .iter()
                    .filter(|row| row.text.starts_with("->"));
                for (j, target) in parsed.controls.links[i].targets.iter().enumerate() {
                    let row = rows.next().ok_or(MissingSlot)?;
                    let Some(change) = address(&target.target)? else {
                        continue;
                    };
                    let n = change.position()?;
                    let a = &mut live
                        .controls
                        .links
                        .get_mut(i)
                        .and_then(|link| link.targets.get_mut(j))
                        .ok_or(MissingSlot)?
                        .target;
                    *a.effect_selector_mut().ok_or(MissingSlot)? = EffectSelector::Position(n);
                    edits.push((link_target(row).ok_or(MissingSlot)?, a.canonical_text()));
                }
            }
        }
        Ok(InsertPlan {
            project: live,
            patches: edits,
            guard,
        })
    }

    fn route_ranges(&self, id: u64) -> Option<Vec<Range<usize>>> {
        let property = self.property(id, "routes")?;
        syntax::list(&self.text()[property])
            .ok()?
            .map(|item| {
                let dest = syntax::split_tokens(item, ':').next()?;
                let span = syntax::span(self.text(), dest);
                Some(span.start()..span.end())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(source: &str, orders: &[EffectOrder]) -> (String, Project) {
        let reader = OwnedEditSession::open(source, Default::default()).unwrap();
        let InsertPlan {
            project,
            mut patches,
            ..
        } = reader
            .order_inserts(reader.project().clone(), orders, &[])
            .unwrap();
        patches.sort_by_key(|(range, _)| range.start);
        let mut text = source.to_owned();
        for (range, value) in patches.into_iter().rev() {
            text.replace_range(range, &value);
        }
        let reopened = parse(&text).unwrap();
        assert_eq!(serialize(&reopened), serialize(&project));
        (text, project)
    }

    #[test]
    fn identical_inserts_follow_ids_through_controls_lanes_and_multiple_detectors() {
        let source = r#"@project "Order"
@preset p | source: builtin
  effects:
    - compression: ratio=2:1 // A
    - compression: ratio=2:1 // B
@clip tune
  - x | preset: p
    @0 C4 q
@clip a | automation: preset(p).out(main).fx1.ratio, length: 4q
  @0 40%
@clip b | automation: clip(tune).x.out(main).fx2.ratio, length: 4q
  @0 45%
@control_link follow | from: cc(74, 2)
  -> target: bus(mix).fx1.ratio, formula: linear
@bus key
  routes: [bus(mix).fx1.sidechain1: {name: "a:b"}, clip(tune).x.out(main).fx2.sidechain1]
@bus mix
  effects:
    - glue | compression: ratio=2:1
    - compression: ratio=3:1
@bus labelled | routes: [bus(mix).fx(glue).sidechain1]
"#
        .replace('\n', "\r\n");
        let original = parse(&source).unwrap();
        let orders = [
            EffectChain::Preset {
                preset: 0,
                group: 0,
            },
            EffectChain::Bus(1),
        ]
        .map(|chain| EffectOrder {
            chain,
            from: 0,
            to: Some(1),
        });
        let (text, project) = change(&source, &orders);
        assert_eq!(
            project.presets[0].effects[0].chain[1].id,
            original.presets[0].effects[0].chain[0].id
        );
        for token in [
            "preset(p).out(main).fx2.ratio",
            "clip(tune).x.out(main).fx1.ratio",
            "bus(mix).fx2.ratio",
            "fx2.sidechain1: {name: \"a:b\"}",
            "clip(tune).x.out(main).fx1.sidechain1",
            "bus(mix).fx(glue).sidechain1",
        ] {
            assert!(text.contains(token), "{token} in {text}");
        }
        assert!(text.find("// B").unwrap() < text.find("// A").unwrap());
        assert_eq!(change(&text, &orders).0, source);
    }

    #[test]
    fn last_insert_removes_its_group_and_keeps_other_outputs() {
        let source = "@project\n@preset p | source: builtin\n  effects:\n    out(2):\n      - compression: ratio=2:1\n    out(3):\n      - eq: // retained comment\n";
        let remove = EffectOrder {
            chain: EffectChain::Preset {
                preset: 0,
                group: 0,
            },
            from: 0,
            to: None,
        };
        let (text, _) = change(source, &[remove]);
        assert!(!text.contains("out(2)") && text.contains("out(3)"));
        let (text, _) = change(&text, &[remove]);
        assert!(!text.contains("effects:") && text.contains("// retained comment"));
    }
}
