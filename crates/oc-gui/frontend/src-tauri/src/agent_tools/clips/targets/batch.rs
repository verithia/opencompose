//! Structural DSL operations share one base. Resolve targets before splicing
//! so forward references and simultaneous renames never expose a partial graph.
use super::{super::projection::TOO_LARGE, *};
use crate::{
    commands::clip_local::{DeclarationChange, range_write},
    state::clip_document::{
        selector::{ResolvedRoot, Selector},
        splice,
    },
    tool_registry::arguments::within_json_budget,
};

mod arrangement;

pub(super) fn scope() -> Issue {
    Issue::refusal(
        "clip.scope",
        "Select a whole declaration, or replace the event rows of one instrument in an onset range or placement pass.",
    )
}

pub(super) fn owner(
    document: &ClipDocument,
    source: &str,
    target: &crate::state::clip_document::selector::ResolvedSelector<'_>,
) -> Result<EditRegion, Issue> {
    if target.range.is_some() {
        return Err(scope());
    }
    let slot = match target.root {
        ResolvedRoot::Track { row, .. } => Slot::Track(row),
        ResolvedRoot::Bus(i) => Slot::Bus(i),
        ResolvedRoot::Preset(i) => Slot::Preset(i),
        ResolvedRoot::Clip(definition @ DefinitionSlot::TopLevel { .. }) => {
            match target.instrument_slot() {
                Some(index) => Slot::Instrument(definition.into(), index),
                None => Slot::Clip(definition.into()),
            }
        }
        ResolvedRoot::Placement {
            row,
            slot,
            pass: None,
            ..
        } if target.instrument_id().is_none() => Slot::Placement(row, slot),
        _ => return Err(scope()),
    };
    let reader = document
        .session
        .as_ref()
        .and_then(|s| s.readback(source))
        .ok_or_else(missing)?;
    let (target, local_id) =
        matching_target(slot, &document.project, reader.project()).ok_or_else(missing)?;
    let bytes = indexed_range(slot, reader, local_id).ok_or_else(missing)?;
    Ok(EditRegion {
        bytes,
        id: target.id,
        slot,
    })
}

pub(super) fn removal_range(source: &str, bytes: Range<usize>) -> Range<usize> {
    let start = bytes.start;
    let indent = source[..start].rsplit('\n').next().unwrap_or_default();
    let end = splice::declaration_range(source, bytes, indent).end;
    start - indent.len()..end
}

fn form_replacement(owner: authored::FormOwner, text: &str, source: &str) -> Result<String, Issue> {
    use authored::FormOwner::*;
    let expected = match owner {
        Header => "@project",
        Section(_) => "@section",
        Marker(_) => "@marker",
    };
    let text = text.trim();
    let parsed = authored::scan_source(text).map_err(|e| Issue::from(e).located(text))?;
    let [line] = parsed.blocks.as_slice() else {
        return Err(scope());
    };
    if line.span.start() != 0 || line.text.split_whitespace().next() != Some(expected) {
        return Err(Issue::refusal(
            "clip.scope",
            format!("Supply exactly one {expected} declaration."),
        ));
    }
    Ok(text
        .replace("\r\n", "\n")
        .replace('\n', splice::newline(source)))
}

fn replacement_header(slot: Slot, text: &str) -> Result<(), Issue> {
    let keyword = match slot {
        Slot::Track(_) => "@track",
        Slot::Bus(_) => "@bus",
        Slot::Preset(_) => "@preset",
        Slot::Clip(_) => "@clip",
        Slot::Placement(..) => "clip:",
        Slot::Instrument(..) => "-",
        _ => return Err(scope()),
    };
    if text.split_whitespace().next() != Some(keyword) {
        return Err(Issue::refusal(
            "clip.scope",
            format!("Expected a {keyword} replacement."),
        ));
    }
    Ok(())
}

pub(in crate::agent_tools::clips) struct Batch {
    pub candidate: Option<Candidate>,
    pub created: Vec<Hit>,
    pub created_total: usize,
    pub transform_count: usize,
    pub macro_results: Vec<crate::commands::MacroLearnResult>,
}

impl Batch {
    pub(in crate::agent_tools::clips) fn staged(
        candidate: Candidate,
        name: &str,
    ) -> Result<Self, Issue> {
        let preset =
            &candidate.document.project.presets[candidate.document.named_preset_slot(name)?];
        let hit = Hit::new("preset", preset.id.0, &preset.name, 0);
        Ok(Self {
            candidate: Some(candidate),
            created: vec![hit],
            created_total: 1,
            transform_count: 0,
            macro_results: Vec::new(),
        })
    }
}

pub(in crate::agent_tools::clips) fn finish_preset_unique(
    mut candidate: Candidate,
    name: &str,
    changes: &[DeclarationChange],
    media: Option<&crate::commands::shared::ProjectMedia>,
) -> Result<Batch, Issue> {
    let unsupported = || {
        Issue::refusal(
            "clip.preset_unique",
            "Follow make_preset_unique with at most one randomize_preset or macro_learn operation on the new preset.",
        )
    };
    let ([DeclarationChange::RandomizePreset { selector, .. }]
    | [DeclarationChange::MacroLearn { selector, .. }]) = changes
    else {
        return Err(unsupported());
    };
    let target = Selector::parse(selector)?.resolve(&candidate.document)?;
    let slot = candidate.document.named_preset_slot(name)?;
    if !matches!(target.root, ResolvedRoot::Preset(index) if index == slot)
        || target.range.is_some()
    {
        return Err(unsupported());
    }
    let staged = declarations(&candidate.document, &candidate.source, changes, media)?;
    if let Some(mut edited) = staged.candidate {
        edited.warnings.extend(
            candidate
                .warnings
                .into_iter()
                .filter(|warning| warning.code == "clip.preset_automation_lost"),
        );
        candidate = edited;
    }
    let mut result = Batch::staged(candidate, name)?;
    result.macro_results = staged.macro_results;
    Ok(result)
}

fn overlapping() -> Issue {
    Issue::refusal(
        "clip.overlapping_owners",
        "Operations overlap. Combine changes to the same events or placement in one operation.",
    )
}

fn effect_order(
    document: &ClipDocument,
    selector: &str,
    output: Option<u32>,
    from: usize,
    to: Option<usize>,
) -> Result<authored::EffectOrder, Issue> {
    use authored::{EffectChain, OutputSelector};
    let bad = || {
        Issue::refusal(
            "clip.fx_target",
            "Use master, bus(name) or preset(name), with one-based insert positions. Only preset accepts a one-based output.",
        )
    };
    let chain = if selector == "master" && output.is_none() {
        EffectChain::Master
    } else {
        let target = Selector::parse(selector)?.resolve(document)?;
        if target.range.is_some() {
            return Err(bad());
        }
        match target.root {
            ResolvedRoot::Bus(i) if output.is_none() => EffectChain::Bus(i),
            ResolvedRoot::Preset(i) if output != Some(0) => crate::commands::preset_chain(
                &document.project,
                i,
                output.map(OutputSelector::Output).as_ref(),
            )?,
            _ => return Err(bad()),
        }
    };
    let slot = |n: usize| n.checked_sub(1).ok_or_else(bad);
    Ok(authored::EffectOrder {
        chain,
        from: slot(from)?,
        to: to.map(slot).transpose()?,
    })
}

pub(in crate::agent_tools::clips) fn declarations(
    document: &ClipDocument,
    source: &str,
    changes: &[DeclarationChange],
    media: Option<&crate::commands::shared::ProjectMedia>,
) -> Result<Batch, Issue> {
    if changes.iter().any(DeclarationChange::is_arrangement) {
        return arrangement::stage(document, source, changes);
    }
    let mut macro_results = Vec::new();
    let mut owners: Vec<(usize, EditRegion)> = Vec::with_capacity(changes.len());
    let mut orders = Vec::new();
    let mut form = Vec::new();
    let mut insertions = std::collections::BTreeMap::<usize, Vec<&str>>::new();
    let mut transforms = Vec::new();
    for (index, change) in changes.iter().enumerate() {
        let region = match change {
            DeclarationChange::MoveRange { .. }
            | DeclarationChange::DuplicateRange { .. }
            | DeclarationChange::InsertBars { .. }
            | DeclarationChange::DeleteBars { .. } => {
                unreachable!("arrangement changes are staged above")
            }
            DeclarationChange::CopyPreset { .. } => {
                return Err(Issue::refusal(
                    "clip.copy_preset",
                    "Use copy_preset alone in its own batch.",
                ));
            }
            DeclarationChange::MakePresetUnique { .. } => {
                return Err(Issue::refusal(
                    "clip.preset_unique",
                    "The batch must start with one make_preset_unique operation.",
                ));
            }
            DeclarationChange::Consolidate { .. } | DeclarationChange::Bounce { .. } => {
                return Err(Issue::refusal(
                    "clip.print",
                    "Use a single consolidate or bounce change in its own batch.",
                ));
            }
            DeclarationChange::MoveEffect {
                selector,
                output,
                from,
                to,
            } => {
                orders.push(effect_order(document, selector, *output, *from, Some(*to))?);
                continue;
            }
            DeclarationChange::RemoveEffect {
                selector,
                output,
                index,
            } => {
                orders.push(effect_order(document, selector, *output, *index, None)?);
                continue;
            }
            DeclarationChange::MacroLearn { selector, .. }
            | DeclarationChange::RandomizePreset { selector, .. } => {
                let target = Selector::parse(selector)?.resolve(document)?;
                if !matches!(target.root, ResolvedRoot::Preset(_)) {
                    return Err(Issue::refusal("clip.preset", "Choose preset(name)."));
                }
                owner(document, source, &target)?
            }
            DeclarationChange::Replace { selector, .. }
            | DeclarationChange::Remove { selector, .. } => {
                let target = Selector::parse(selector)?.resolve(document)?;
                if let DeclarationChange::Replace { make_unique, .. } = change {
                    if range_write::is_local(&target) {
                        transforms.push(change);
                        continue;
                    }
                    if *make_unique {
                        return Err(scope());
                    }
                }
                if let ResolvedRoot::Form(part) = target.root {
                    let range = document
                        .session
                        .as_ref()
                        .and_then(|s| s.readback(source))
                        .and_then(|r| r.form_range(part))
                        .ok_or_else(missing)?;
                    if form.iter().any(|(prior, _)| prior == &range) {
                        return Err(overlapping());
                    }
                    let replacement = match change {
                        DeclarationChange::Replace { dsl, .. } => {
                            form_replacement(part, dsl, source)?
                        }
                        _ if part == authored::FormOwner::Header => {
                            return Err(Issue::refusal(
                                "clip.scope",
                                "Replace the project header explicitly. It cannot be deleted.",
                            ));
                        }
                        _ => String::new(),
                    };
                    form.push((range, replacement));
                    continue;
                }
                owner(document, source, &target)?
            }
            DeclarationChange::CompTake { .. }
            | DeclarationChange::SampleSettings { .. }
            | DeclarationChange::TransformNotes { .. }
            | DeclarationChange::TransformPoints { .. } => {
                transforms.push(change);
                continue;
            }
            DeclarationChange::Insert { dsl, after, .. } => {
                let at = match after {
                    Some(selector) => super::witness::insert_after(document, source, selector)?,
                    None => source.len(),
                };
                insertions.entry(at).or_default().push(dsl.as_str());
                continue;
            }
        };
        if let Some((other, _)) = owners.iter().find(|(_, previous)| {
            previous.bytes.start < region.bytes.end && region.bytes.start < previous.bytes.end
        }) {
            return Err(Issue::refusal(
                "clip.overlapping_owners",
                format!(
                    "Declaration changes {} and {} target overlapping source. Use one change for the containing declaration.",
                    other + 1,
                    index + 1,
                ),
            ));
        }
        owners.push((index, region));
    }

    let mut edits = form;
    let mut ordered_base = None;
    if !orders.is_empty() {
        let rewritten: Vec<_> = owners
            .iter()
            .map(|(_, region)| region.bytes.clone())
            .collect();
        let authored::InsertPlan {
            project: next,
            patches,
            guard,
        } = crate::commands::plan_insert_edits(
            document.project.clone(),
            document.session.as_ref(),
            source,
            &orders,
            &rewritten,
        )?;
        if orders.len() == changes.len() && !patches.is_empty() {
            let text = splice::render_splices(source, patches)?;
            let candidate =
                Candidate::from_splice_reusing(next, document.session.as_deref(), text)?;
            return checked_receipt(candidate, Vec::new(), 0, macro_results);
        }
        edits.extend(patches);
        ordered_base = Some((next, guard));
    }
    let mut pending = Vec::new();
    let mut warnings = Vec::new();
    let transform_count = transforms.len();
    let mut isolated = HashSet::new();
    // A tiny selector can duplicate an entire clip. Bound intermediate
    // expansion as the copies are made, before building the combined source.
    let limits = oc_dsl::source_map::SourceLimits::default();
    let mut remaining_bytes = limits.max_source_bytes();
    let mut remaining_edits = limits.max_index_entries;
    for change in transforms {
        let transform = change.transform(document, source, media)?;
        let patches = transform.patches;
        let expanded =
            || Issue::refusal(TOO_LARGE, "The expanded batch exceeds the source limits.");
        remaining_edits = remaining_edits
            .checked_sub(patches.edits.len())
            .ok_or_else(expanded)?;
        for bytes in patches
            .edits
            .iter()
            .map(|(_, s)| s.len())
            .chain(patches.added.iter().map(|c| c.source.len()))
        {
            remaining_bytes = remaining_bytes.checked_sub(bytes).ok_or_else(expanded)?;
        }
        // An occurrence edit can write to its definition. Its placement must
        // still exist after other changes, even when the byte spans differ.
        if let Some((track, id)) = transform.placement
            && (owners.iter().any(|(_, r)| match r.slot {
                Slot::Track(_) => r.id == track.0,
                Slot::Placement(..) => r.id == id.0,
                _ => false,
            }) || (patches.added.is_some() && !isolated.insert(id)))
        {
            return Err(overlapping());
        }
        edits.extend(patches.edits);
        warnings.extend(patches.warnings);
        pending.extend(patches.added);
    }
    let eol = std::cell::LazyCell::new(|| {
        document
            .session
            .as_ref()
            .and_then(|session| session.readback(source))
            .map_or_else(
                || splice::newline(source),
                authored::OwnedEditSession::newline,
            )
    });
    let mut replacements = HashMap::new();
    for (index, mut region) in owners {
        match &changes[index] {
            DeclarationChange::Replace { dsl, .. } => {
                replacement_header(region.slot, dsl)?;
                if changes.len() == 1 {
                    let target = region.slot.target(&document.project).ok_or_else(missing)?;
                    let path = format!("{}:{}", target.kind, target.id);
                    let (next, _, created) =
                        replacement_with_created(document, source, &path, dsl)?;
                    return checked_receipt(next, created, 0, macro_results);
                }
                let lowered = lower_region(document, &region, dsl, &pending)?;
                let text = replacement_text(source, &mut region.bytes, &lowered.source, *eol)?;
                replacements.insert(region.bytes.clone(), (region.slot, region.id));
                edits.push((region.bytes, text.into_owned()));
                pending.extend(lowered.declarations);
            }
            DeclarationChange::RandomizePreset { seed, .. } => {
                let Slot::Preset(preset) = region.slot else {
                    return Err(scope());
                };
                edits.extend(preset_actions::randomize(document, source, preset, *seed)?);
            }
            DeclarationChange::MacroLearn {
                macro_index,
                control,
                ..
            } => {
                let Slot::Preset(preset) = region.slot else {
                    return Err(scope());
                };
                let root = media
                    .and_then(|entry| entry.path.as_deref())
                    .and_then(std::path::Path::parent);
                let (patches, result) = preset_actions::macro_learn(
                    document,
                    source,
                    preset,
                    *macro_index,
                    control,
                    root,
                )?;
                edits.extend(patches);
                macro_results.push(result);
            }
            DeclarationChange::Remove { .. } => {
                edits.push((removal_range(source, region.bytes), String::new()));
            }
            _ => unreachable!("only whole declarations have an owner here"),
        }
    }
    // Normalize additions at the same anchor together. Materialized names
    // from an earlier anchor also reserve their place in this batch.
    let mut blocks = String::new();
    for (at, snippets) in insertions {
        let snippet = snippets
            .into_iter()
            .map(insertion_text)
            .collect::<Result<Vec<_>, _>>()?
            .join(*eol);
        let normalized = authored::lower_shorthand(
            &snippet,
            ShorthandScope::Blocks,
            document
                .project
                .definitions()
                .map(|clip| clip.name.as_str())
                .chain(pending.iter().map(|clip| clip.name.as_str())),
        )
        .map_err(|d| Issue::from(d).located(&snippet))?;
        if at == source.len() {
            blocks = normalized.source;
        } else {
            edits.push((
                at..at,
                insertion_block(&source[..at], &normalized.source, *eol),
            ));
        }
        pending.extend(normalized.declarations);
    }
    let appended = merge_declarations(blocks, &pending)?;
    if !appended.is_empty() {
        edits.push((
            source.len()..source.len(),
            insertion_block(source, &appended, *eol),
        ));
    }
    if edits.is_empty() {
        return Ok(Batch {
            candidate: None,
            created: Vec::new(),
            created_total: 0,
            transform_count,
            macro_results,
        });
    }
    // Distinguish conflicting operations from a missing source-map owner.
    if transform_count > 0 || !orders.is_empty() {
        edits.sort_by_key(|(r, _)| r.start);
        if edits.windows(2).any(|w| w[1].0.start < w[0].0.end) {
            return Err(overlapping());
        }
    }
    // A batch of disjoint event rows can still belong to one definition.
    // The installed reader proves that scope or falls back to structural
    // reconciliation. No clock, use-set or identity guesses from the caller.
    let prior = document
        .session
        .as_ref()
        .and_then(|session| session.readback(source));
    let one_owner = prior
        .and_then(|reader| reader.declaration_range_at(edits[0].0.start))
        .is_some_and(|owner| {
            edits.iter().all(|(span, _)| {
                owner.start <= span.start && span.start < owner.end && span.end <= owner.end
            })
        });
    let mut candidate = if changes.len() == transform_count && pending.is_empty() && one_owner {
        let patch = splice::SourcePatch::new(source, edits).ok_or_else(missing)?;
        Candidate::parse_edit_in_session(
            patch,
            document,
            source,
            |reader, owner| {
                if let authored::EditOwner::Track(index) = owner {
                    let old = document.project.tracks.get(index)?;
                    let local = reader.project().tracks.get(index)?;
                    return (old.name == local.name)
                        .then_some((authored::IdentityAnchor::Track(old.id, local.id), None));
                }
                let authored::EditOwner::Clip(index) = owner else {
                    return None;
                };
                let old = document.project.clips.get(index)?.id;
                let local = reader.project().clips.get(index)?.id;
                Some((authored::IdentityAnchor::Clip(old, local), None))
            },
            |_| Ok(None),
        )?
    } else {
        // Resolve identical inserts against their actual permutation. The source
        // alone cannot tell us which of two identical devices the user moved.
        let base = ordered_base
            .as_ref()
            .map_or(&document.project, |(project, _)| project);
        let mut starts = HashMap::new();
        let (readback, ranges) =
            splice::batch_readback_with_ranges(source, prior, edits, |span, offset| {
                if let Some(binding) = replacements.remove(span) {
                    starts.insert(offset, binding);
                }
            })?;
        let locate = |parsed: &authored::Document<'_>| {
            let mut anchors = Vec::with_capacity(starts.len());
            if starts.is_empty() {
                return Ok(anchors);
            }
            // Parser IDs index the line table, not document order. A sibling
            // deletion can shift both the byte offset and the row number.
            for (index, line) in parsed.lines.iter().enumerate() {
                if line.start() != line.end()
                    && let Some((slot, id)) = starts.remove(&line.start())
                {
                    anchors.push(slot.anchor(id, index as u64 + 1));
                    if starts.is_empty() {
                        break;
                    }
                }
            }
            if !starts.is_empty() {
                return Err(scope());
            }
            Ok(anchors)
        };
        let mut candidate = match readback {
            splice::BatchReadback::Indexed(reader) => {
                Candidate::read_replacement(reader, base, document.session.as_deref(), locate)
            }
            splice::BatchReadback::Text(text) => Candidate::parse_batch(text, base, locate),
        }?;
        candidate.retain_structural_ranges(prior, ranges);
        validate_form(&document.project, &candidate.document.project)?;
        if let Some((_, guard)) = ordered_base {
            guard.check(&candidate.document.project)?;
        }
        candidate
    };
    candidate.warnings.extend(warnings);
    let created = materialized_hits(&candidate.document, &pending, true);
    checked_receipt(candidate, created, transform_count, macro_results)
}

// Check names on the final graph so simultaneous renames can exchange names.
// An unchanged legacy ambiguity must not block an unrelated edit.
fn validate_form(original: &authored::Project, next: &authored::Project) -> Result<(), Issue> {
    use authored::ClockEdit;
    fn names<'a>(kind: &str, entries: impl Iterator<Item = &'a str>) -> Result<(), Issue> {
        let mut seen = HashSet::new();
        for name in entries {
            if name.trim().is_empty() || !seen.insert(name) {
                return Err(Issue::refusal(
                    "clip.form_name",
                    format!("Supply distinct nonempty {kind} names."),
                ));
            }
        }
        Ok(())
    }
    if original.sections != next.sections {
        names("section", next.sections.iter().map(|row| row.name.as_str()))?;
    }
    if original.markers != next.markers {
        names("marker", next.markers.iter().map(|row| row.name.as_str()))?;
    }
    let a = &original.clock;
    let b = &next.clock;
    let defaults = oc_dsl::ast::ProjectProperties::default();
    let check = |edit| match crate::commands::base_status(next, edit) {
        Ok((true, false)) => Err(Issue::refusal(
            "clip.mapped",
            "Edit the first map point at the origin instead of the hidden starting value.",
        )),
        Ok(_) => Ok(()),
        Err(_) => Err(Issue::refusal(
            "clip.position",
            "Cannot resolve the project clock.",
        )),
    };
    if a.tempo != b.tempo && a.tempo_map.first() == b.tempo_map.first() {
        check(ClockEdit::Tempo {
            tempo: a.tempo.unwrap_or(defaults.tempo),
        })?;
    }
    if a.time_signature != b.time_signature && a.time_sig_map.first() == b.time_sig_map.first() {
        let meter = a.time_signature.unwrap_or(defaults.time_signature);
        check(ClockEdit::Meter {
            numerator: meter.numerator,
            denominator: meter.denominator,
        })?;
    }
    Ok(())
}

fn checked_receipt(
    candidate: Candidate,
    created: Vec<Hit>,
    transform_count: usize,
    macro_results: Vec<crate::commands::MacroLearnResult>,
) -> Result<Batch, Issue> {
    const MAX_CREATED: usize = 64;
    const MAX_CREATED_BYTES: usize = 64 * 1024;
    // Bound the encoded names and leave space for warnings and the outer receipt.
    if created.len() > MAX_CREATED || !within_json_budget([&created], MAX_CREATED_BYTES) {
        return Err(Issue::refusal(
            TOO_LARGE,
            "The generated clip list exceeds 64 entries or 64 KiB. Split the declaration changes into smaller batches.",
        ));
    }
    Ok(Batch {
        candidate: Some(candidate),
        created_total: created.len(),
        created,
        transform_count,
        macro_results,
    })
}

#[test]
fn disjoint_event_splices_reuse_the_installed_definition_reader() {
    let mut source = crate::commands::clip_local::fixture::passage();
    for i in 0..64 {
        source.push_str(&format!("@track unrelated_{i}\n  clip: line [0q - 4q]\n"));
    }
    let original = Candidate::parse(source.clone()).unwrap();
    let changes = ["0q,1/16q","8q,9q"].map(|window|
        serde_json::from_value(serde_json::json!({
            "op":"transform_notes", "selector":format!("clip(line).instrument(voice).range({window})"),
            "changes":[{"op":"scale_velocity","factor":0.5}]
        })).unwrap()
    );
    let work = oc_dsl::probe::scope();
    let batch = declarations(&original.document, &source, &changes, None).unwrap();
    let next = batch.candidate.unwrap();
    assert!(next.document.local_edit_from(&original.document).is_some());
    assert_eq!(work.counts().identity_walks, 0);
    drop(work);
    let cold = Candidate::parse_edit(next.source.to_string(), &original.document.project).unwrap();
    assert_eq!(next.document.project, cold.document.project);
    assert_eq!(next.prepared_score(), cold.prepared_score());
}

#[test]
fn mixed_insert_batch_tracks_both_receivers_and_rejects_intersecting_owners() {
    let source = "@project\n@bus b\n  effects:\n    - compression: ratio=2:1\n    - compression: ratio=2:1 // B\n@clip lane | automation: bus(b).fx1.ratio, length: 4q\n  @0 40%\n@track T\n  clip: lane [0 - 4]\n";
    let base = Candidate::parse(source.into()).unwrap();
    let order = || DeclarationChange::MoveEffect {
        selector: "bus(b)".into(),
        from: 1,
        to: 2,
        output: None,
    };
    let changes = [
        order(),
        DeclarationChange::Insert {
            after: None,
            declaration_base: None,
            dsl: "@bus new_return".into(),
        },
    ];
    let result = declarations(&base.document, source, &changes, None)
        .unwrap()
        .candidate
        .unwrap();
    assert!(result.source.contains("bus(b).fx2.ratio"));
    assert!(result.source.contains("@bus new_return"));
    assert_eq!(
        base.document.project.buses[0].effects[0].id,
        result.document.project.buses[0].effects[1].id
    );
    let conflict = [
        order(),
        DeclarationChange::Remove {
            declaration_base: None,
            selector: "bus(b)".into(),
        },
    ];
    assert!(
        matches!(declarations(&base.document,source,&conflict,None),Err(error) if error.code=="clip.overlapping_owners")
    );
}

#[test]
fn mixed_insert_removal_checks_surviving_receivers_in_the_final_document() {
    let source = "@project\n@bus b\n  effects:\n    - compression: ratio=2:1 // A\n    - compression: ratio=2:1 // B\n@bus key | routes: [bus(b).fx1.sidechain1]\n@clip lane | automation: bus(b).fx1.ratio, length: 4q\n  @0 40%\n";
    let base = Candidate::parse(source.into()).unwrap();
    let remove = || DeclarationChange::RemoveEffect {
        selector: "bus(b)".into(),
        index: 1,
        output: None,
    };
    let route = |target: &str| DeclarationChange::Replace {
        make_unique: false,
        event_base: None,
        declaration_base: None,
        selector: "bus(key)".into(),
        dsl: format!("@bus key | routes: [{target}]"),
    };
    let lane = |target: &str| DeclarationChange::Replace {
        make_unique: false,
        event_base: None,
        declaration_base: None,
        selector: "clip(lane)".into(),
        dsl: format!("@clip lane | automation: {target}, length: 4q\n  @0 60%"),
    };
    let apply = |changes: &[DeclarationChange]| declarations(&base.document, source, changes, None);
    for changes in [
        [remove(), route("master"), lane("master.vol")],
        [lane("master.vol"), route("master"), remove()],
    ] {
        let next = apply(&changes).unwrap().candidate.unwrap();
        assert_eq!(
            next.document.project.buses[0].effects[0].id,
            base.document.project.buses[0].effects[1].id
        );
        assert!(next.source.contains("// B"));
        assert!(!next.source.contains("bus(b).fx1"));
    }
    for changes in [
        vec![remove(), route("master")],
        vec![remove(), lane("master.vol")],
        vec![remove(), route("master"), lane("bus(b).fx1.ratio")],
        vec![
            remove(),
            lane("master.vol"),
            route("bus(b).fx1.sidechain1: {name: changed}"),
        ],
    ] {
        assert!(matches!(apply(&changes),Err(error) if error.code=="clip.fx_order"));
    }
}

#[test]
fn sample_batch_isolates_one_pass_and_preserves_the_original_playback() {
    let source = "@project\n@clip hit | sample: \"beat.wav\", speed: 1.25 // time\n  gain: 80% // level\n  source_tempo: 96\n@track drums\n  clip: hit [0 - 2], name: repeat, x2\n  clip: hit [4 - 6], name: other\n";
    let base = Candidate::parse(source.into()).unwrap();
    let op = |selector: &str, make_unique: bool, changes: serde_json::Value| {
        serde_json::from_value::<DeclarationChange>(serde_json::json!({
            "op":"sample_settings","selector":selector, "make_unique":make_unique, "changes":changes
        }))
        .unwrap()
    };
    let apply = |change| declarations(&base.document, source, &[change], None);
    let select = "placement(repeat).pass(2)";
    let values = serde_json::json!({"speed":1.5,"keep_pitch":false,"gain_db":0,"reverse":true,"source_tempo":null});
    assert!(
        matches!(apply(op(select,false,values.clone())),Err(issue) if issue.code=="clip.isolation_required")
    );
    assert!(
        apply(op(select, false, serde_json::json!({"speed":1.25})))
            .unwrap()
            .candidate
            .is_none()
    );
    for (selector, unique) in [
        ("clip(hit)", true),
        ("track(drums)", false),
        ("clip(hit).range(0,1)", false),
    ] {
        assert!(apply(op(selector, unique, values.clone())).is_err());
    }
    let changed = apply(op(select, true, values)).unwrap().candidate.unwrap();
    let project = &changed.document.project;
    assert_eq!(project.clips.len(), 2);
    assert_eq!(project.tracks[0].placements.len(), 3);
    let ids: Vec<_> = (0..3)
        .map(|slot| {
            project
                .placed_clip_slot(0, slot, None)
                .unwrap()
                .get(project)
                .unwrap()
                .id
        })
        .collect();
    assert_eq!(ids[0], ids[2]);
    assert_ne!(ids[0], ids[1]);
    let authored::ClipContent::Sample(sample) = &project.clips[1].content else {
        panic!()
    };
    assert_eq!(sample.source_tempo, None);
    assert_eq!(sample.keep_pitch, Some(false));
    assert_eq!(sample.reverse, Some(true));
    assert_eq!(sample.speed, Some(1.5));
    assert!(matches!(sample.gain, Some(authored::Level::Db(0.0))));
    assert!(
        changed
            .source
            .starts_with(source.split("@track").next().unwrap())
    );
}

#[test]
fn sample_batch_fit_uses_crop_then_speed_then_offset_without_moving_neighbors() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("pulse.wav");
    let mut wav = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for _ in 0..144000 {
        wav.write_sample(100_i16).unwrap();
    }
    wav.finalize().unwrap();
    let source = format!(
        r#"@project
  tempo: 120
@clip hit | sample: "{}", source_range: [0.5s - 2.5s]
@track drums
  clip: hit [0 - 4], name: repeated, x3, offset: 0.25s // untouched
  clip: hit [12 - 16], name: other
"#,
        path.display()
    );
    let base = Candidate::parse(source.clone()).unwrap();
    let apply = |selector: &str, fit: bool, changes: serde_json::Value| {
        let change = serde_json::from_value::<DeclarationChange>(serde_json::json!({
            "op":"sample_settings","selector":selector,"make_unique":true,
            "fit_placement":fit,"changes":changes
        }))
        .unwrap();
        declarations(&base.document, &source, &[change], None)
    };
    let selector = "placement(repeated).pass(2)";
    let changes = serde_json::json!({"speed":2.0, "reverse":true});
    let windows = |c: &Candidate| {
        let p = &c.document.project;
        let clock = p.prepared_clock().unwrap();
        p.tracks[0]
            .placements
            .iter()
            .map(|item| {
                let (a, b) = clock.placement_window(item).unwrap();
                (a.to_f64(), b.to_f64())
            })
            .collect::<Vec<_>>()
    };
    let kept = apply(selector, false, changes.clone())
        .unwrap()
        .candidate
        .unwrap();
    assert!(kept.warnings.iter().any(|w| w.code == "clip.sample_length"));
    assert_eq!(windows(&kept), [(0., 4.), (4., 8.), (8., 12.), (12., 16.)]);
    let fitted = apply(selector, true, changes.clone())
        .unwrap()
        .candidate
        .unwrap();
    assert_eq!(
        windows(&fitted),
        [(0., 4.), (4., 5.5), (8., 12.), (12., 16.)]
    );
    assert!(fitted.source.contains("// untouched"));
    let direct = apply("placement(other)", true, serde_json::json!({})).unwrap();
    assert!(direct.candidate.is_none());
    let tempo = apply(
        "placement(other)",
        true,
        serde_json::json!({"source_tempo":90,"tempo_follow":true}),
    )
    .unwrap()
    .candidate
    .unwrap();
    assert_eq!(windows(&tempo), [(0., 12.), (12., 15.)]);
    let bypass = apply(
        selector,
        true,
        serde_json::json!({"speed":2.0,"bypass_processing":true}),
    )
    .unwrap()
    .candidate
    .unwrap();
    assert_eq!(windows(&bypass)[1], (4., 7.5));
    let fit_only = apply(selector, true, serde_json::json!({}))
        .unwrap()
        .candidate
        .unwrap();
    assert_eq!(windows(&fit_only)[1], (4., 7.5));
    assert!(apply("placement(repeated)", true, changes.clone()).is_err());
    std::fs::remove_file(path).unwrap();
    assert!(matches!(apply(selector,true,changes),Err(e) if e.code=="clip.sample_duration"));
}

#[test]
fn comp_take_resolves_seconds_across_tempo_changes_and_preserves_the_row() {
    let source = r#"@project
  tempo: 120
    @2 60
@clip dry | sample: "dry.wav"
@clip alt | sample: "alternate.wav"
@track Voices
    clip: dry [0 - 5], name: keep, take_group: "lead", take: 1 // first pass
    clip: alt [0 - 5], name: other, take_group: "lead", take: 2, offset: 0.25s, mute // alternate
@track Bed
    clip: dry [1 - 2], name: untouched
"#
    .replace('\n', "\r\n");
    let original = Candidate::parse(source.clone()).unwrap();
    let changes = [DeclarationChange::CompTake {
        selector: "track(Voices).range(1,3,overlap)".into(),
        take_group: "lead".into(),
        take: 2,
        trim_db: None,
        crossfade_ms: 50,
    }];
    let work = oc_dsl::probe::scope();
    let next = declarations(&original.document, &source, &changes, None)
        .unwrap()
        .candidate
        .unwrap();
    let counts = work.counts();
    drop(work);
    assert!(
        next.source
            .lines()
            .find(|s| s.contains("name: other"))
            .unwrap()
            .ends_with("// alternate")
    );
    assert!(!next.source.replace("\r\n", "").contains('\n'));
    let track = &next.document.project.tracks[0];
    let previous = &original.document.project.tracks[0];
    assert_eq!(track.id, previous.id);
    assert_eq!(track.placements[0].id, previous.placements[0].id);
    assert_eq!(track.placements[3].id, previous.placements[1].id);
    assert_eq!(
        next.document.project.tracks[1],
        original.document.project.tracks[1]
    );
    let chosen = &track.placements[4];
    let time = |value| authored::serialize_offset(&next.document.project, value);
    assert_eq!(time(chosen.offset.unwrap()), "0.75s");
    assert_eq!(time(chosen.fades.fade_in.unwrap()), "1/10q");
    assert_eq!(time(chosen.fades.fade_out.unwrap()), "1/20q");
    assert_eq!(time(track.placements[5].offset.unwrap()), "2.25s");
    let cold = Candidate::parse_edit(next.source.to_string(), &original.document.project).unwrap();
    assert_eq!(next.prepared_score(), cold.prepared_score());
    assert_eq!(
        counts.identity_walks, 0,
        "comp should reuse the installed track owner"
    );
    assert_eq!(
        counts.validations, 0,
        "only the affected row needs fresh diagnostics"
    );
    assert_eq!(
        counts.renders, 0,
        "comp should rewrite only the changed headers"
    );
}

#[test]
fn replacements_follow_spliced_starts_when_neighbors_leave_or_names_swap() {
    let source = "@track Discard\r\n@track Red\r\n@track Blue\r\n@track Keep // end\r\n";
    let original = Candidate::parse(source.into()).unwrap();
    let before = &original.document.project.tracks;
    let changes = [
        DeclarationChange::Replace {
            make_unique: false,
            event_base: None,
            declaration_base: None,
            selector: "track(Blue)".into(),
            dsl: "@track Red".into(),
        },
        DeclarationChange::Remove {
            declaration_base: None,
            selector: "track(Discard)".into(),
        },
        DeclarationChange::Replace {
            make_unique: false,
            event_base: None,
            declaration_base: None,
            selector: "track(Red)".into(),
            dsl: "@track Blue".into(),
        },
        DeclarationChange::Insert {
            after: None,
            declaration_base: None,
            dsl: "@track Extra".into(),
        },
    ];
    let next = declarations(&original.document, source, &changes, None)
        .unwrap()
        .candidate
        .unwrap();
    let rows = &next.document.project.tracks;
    assert_eq!(
        rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
        ["Blue", "Red", "Keep", "Extra"]
    );
    for i in 0..3 {
        assert_eq!(rows[i].id, before[i + 1].id);
    }
    assert!(before.iter().all(|row| row.id != rows[3].id));
    assert!(next.source.contains("@track Keep // end\r\n"));
}

#[test]
fn batch_rejects_repeated_or_mistyped_identity_claims() {
    use authored::{ClipId, IdentityAnchor};
    let source = "@track A\n@track B\n";
    let original = Candidate::parse(source.into()).unwrap();
    let p = &original.document.project;
    let reader = original
        .document
        .session
        .as_ref()
        .unwrap()
        .readback(source)
        .unwrap();
    let (a, b) = (p.tracks[0].id, p.tracks[1].id);
    let first = IdentityAnchor::Track(a, a);
    for invalid in [
        vec![first, IdentityAnchor::Track(a, b)],
        vec![first, IdentityAnchor::Track(b, a)],
        vec![IdentityAnchor::Clip(ClipId(a.0), ClipId(a.0))],
    ] {
        assert!(reader.reconcile_checked_with_anchors(p, &invalid).is_err());
    }
}

#[test]
fn local_declaration_batch_parses_only_edited_owners_at_scale() {
    fn run(unrelated_tracks: usize, edit_count: usize) -> (usize, oc_dsl::probe::Counts) {
        let mut source = crate::commands::clip_local::fixture::passage();
        source.push_str("@bus a | vol: -6dB\n@bus b | vol: -8dB\n");
        for i in 0..unrelated_tracks {
            source.push_str(&format!("@track unrelated_{i}\n  clip: line [0q - 4q]\n"));
        }
        let original = Candidate::parse(source.clone()).unwrap();
        let changes = ["a", "b"].map(|name| DeclarationChange::Replace {
            selector: format!("bus({name})"),
            dsl: format!("@bus {name} | vol: -12dB"),
            make_unique: false,
            event_base: None,
            declaration_base: None,
        });
        let work = oc_dsl::probe::scope();
        let next = declarations(&original.document, &source, &changes[..edit_count], None)
            .unwrap()
            .candidate
            .unwrap();
        let counts = work.counts();
        let bytes = work.parsed_bytes();
        drop(work);
        let cold =
            Candidate::parse_edit(next.source.to_string(), &original.document.project).unwrap();
        assert_eq!(next.document.project, cold.document.project);
        assert_eq!(next.prepared_score(), cold.prepared_score());
        assert_eq!(next.source.matches("vol: -12dB").count(), edit_count);
        (bytes, counts)
    }
    for edit_count in 1..=2 {
        let (small, small_work) = run(16, edit_count);
        let (large, large_work) = run(160, edit_count);
        if oc_dsl::probe::ENABLED {
            assert!(small > 0 && small < 256);
            assert_eq!(small, large);
            assert_eq!(small_work.parses, edit_count);
            assert_eq!(small_work.validations, large_work.validations);
            assert_eq!(small_work.lowerings, large_work.lowerings);
        }
    }
}

#[test]
fn onset_replace_keeps_other_voices_held_notes_and_raw_comments() {
    let source = "@project\r\n\
        @preset keys | source: soundfont, program: 0\r\n\
        @clip phrase | length: 4q\r\n  \
        - lead | preset: keys\r\n    \
        @0q C4 2q // held\r\n    \
        @1q E4 q // local\r\n    \
        // intervening\r\n    \
        @2q G4 q // right edge\r\n  \
        - bass | preset: keys\r\n    \
        @1q C3 q // other voice";
    let base = Candidate::parse(source.into()).unwrap();
    let apply = |selector: &str, fragment: &str| {
        let change = DeclarationChange::Replace {
            selector: selector.into(),
            dsl: fragment.into(),
            make_unique: false,
            event_base: None,
            declaration_base: None,
        };
        declarations(&base.document, source, &[change], None)
    };
    let select = "clip(phrase).instrument(lead).range(1q,2q)";
    let next = apply(select, "@1q F4 2q\n@3/2q A4 q")
        .unwrap()
        .candidate
        .unwrap();
    for kept in [
        "@0q C4 2q // held",
        "// intervening",
        "@2q G4 q // right edge",
        "@1q C3 q // other voice",
    ] {
        assert!(
            next.source.contains(kept),
            "missing {kept} in {}",
            next.source
        );
    }
    assert!(
        next.source
            .contains("@1q F4 2q // local\r\n    // intervening\r\n    @3/2q A4 1q")
    );
    assert!(!next.source.ends_with('\n'));
    assert!(next.document.local_edit_from(&base.document).is_some());
    let removed = apply(select, "").unwrap().candidate.unwrap();
    assert!(removed.source.contains("    // local\r\n"));
    assert!(!removed.source.contains("@1q E4"));
    for (selector, fragment, code) in [
        (select, "@2q C4 q", "clip.scope"),
        (select, "@1/2q C4 q", "clip.scope"),
        ("clip(phrase).range(1q,2q)", "@1q C4 q", "clip.scope"),
        (
            "clip(phrase).instrument(lead).range(1q,2q,overlap)",
            "@1q C4 q",
            "clip.scope",
        ),
        (
            "clip(phrase).instrument(lead).range(3q,4q)",
            "@3q C4 q",
            "clip.empty",
        ),
    ] {
        assert!(matches!(apply(selector, fragment), Err(issue) if issue.code == code));
    }
    assert!(apply(select, "@track escaped").is_err());
    assert!(apply(select, "@1q C4 q // payload comment").is_err());
}

#[test]
fn structural_layout_reads_only_the_edited_declarations_as_the_project_grows() {
    use crate::{
        commands::{DocumentBase, install_clip_project},
        state::{AppState, UndoEdit, UndoScope},
    };
    use authored::lowering::ScoreDelta;

    #[derive(Debug, PartialEq, Eq)]
    struct Work {
        parsed_bytes: usize,
        parses: usize,
        lowerings: usize,
        invalidations: usize,
        patch_bytes: usize,
    }
    fn run(unrelated: usize) -> [Work; 3] {
        let mut source = String::from(concat!(
            "@preset tone | source: builtin, plugin: \"builtin.open_synth\"\r\n",
            "@clip phrase | length: 4q\r\n  - voice | preset: tone\r\n    @0q C4 q\r\n",
            "@track anchor\r\n",
            "@track old\r\n  clip: phrase [0q - 4q]\r\n",
            "@track rename\r\n  clip: phrase [0q - 4q]\r\n",
        ));
        for row in 0..unrelated {
            source.push_str(&format!(
                "@track extra_{row}\r\n  clip: phrase [0q - 4q]\r\n"
            ));
        }
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        install_clip_project(
            &mut inner,
            dir.path().join("Structural scope.ocp"),
            Candidate::parse(source).unwrap(),
            true,
        )
        .unwrap();
        [
            serde_json::json!({"op":"insert","after":"track(anchor)","dsl":"@track added\n  clip: phrase [0q - 4q]"}),
            serde_json::json!({"op":"remove","selector":"track(old)"}),
            serde_json::json!({"op":"replace","selector":"track(rename)","dsl":"@track renamed\n  clip: phrase [0q - 4q]"}),
        ].map(|change| {
            let change = serde_json::from_value(change).unwrap();
            let current = inner.authored.as_ref().unwrap();
            let base = DocumentBase::capture(&inner);
            let work = oc_dsl::probe::scope();
            let next = declarations(current, &inner.dsl_source, &[change], None)
                .unwrap().candidate.unwrap();
            let counts = work.counts();
            let parsed_bytes = work.parsed_bytes();
            drop(work);
            let cold = Candidate::parse_edit(next.source.to_string(), &current.project).unwrap();
            assert_eq!(authored::serialize(&next.document.project), authored::serialize(&cold.document.project));
            let rebuilt = next.document.project.clone().prepare_playback().unwrap();
            assert!(next.prepared_score() == &rebuilt, "indexed lowerings differ");
            assert_eq!(next.document.project.tracks.last().unwrap().id, current.project.tracks.last().unwrap().id);
            let delta = ScoreDelta::between(&inner.project, next.prepared_score());
            assert!(!delta.global, "{delta:?}");
            let invalidations = delta.added.len() + delta.removed.len() + delta.changed.len()
                + delta.mix.len() + delta.chains.len();
            let previous = inner.commit_playable_clip(
                next, UndoEdit::new("Edit declaration", UndoScope::Project), base.revision, None, PartialEq::eq,
            ).unwrap().unwrap();
            let patch_bytes = previous.source_edits_for(base, &inner).unwrap().iter()
                .map(|(old, new)| old.len() + new.len()).sum();
            Work { parsed_bytes, parses: counts.parses, lowerings: counts.lowerings, invalidations, patch_bytes }
        })
    }
    let small = run(16);
    let large = run(160);
    if oc_dsl::probe::ENABLED {
        assert_eq!(small, large);
        assert!(
            small[0].parsed_bytes > 0 && small[0].parsed_bytes < 128,
            "{small:?}"
        );
        assert_eq!(small[1].parsed_bytes, 0, "{small:?}");
        assert!(small[2].parsed_bytes < 128, "{small:?}");
        assert!(
            small
                .iter()
                .all(|work| work.invalidations <= 2 && work.patch_bytes < 200),
            "{small:?}"
        );
    }
}
