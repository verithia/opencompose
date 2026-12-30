//! Wire types and local transforms. A checked selector identifies the original
//! events before isolation can assign new identities to the same sequence.
pub(crate) mod arrangement;
#[cfg(test)]
pub(crate) mod fixture;
pub(crate) mod range_write;
mod takes;

pub(crate) use super::clip_automation_points::adjacent_points;

use super::{
    clip_automation_points::{self, PointReadback, PointTransform, PointTransformStats},
    clip_notes::{self, EventTransform, TransformStats},
    clip_scoped::{self, pass, target},
};
use crate::{
    state::clip_document::{
        Candidate, ClipDocument, Issue,
        selector::{PlacementReadback, ResolvedRoot, Selector},
    },
    tool_registry::arguments::{MAX_BATCH_OPERATIONS, ProjectRevision, typed_arguments},
};
use oc_dsl::authored::{ClipId, PlacementId, Project};
use oc_dsl::units::Rational;
use schemars::{
    JsonSchema,
    r#gen::SchemaGenerator,
    schema::{ArrayValidation, Schema, SingleOrVec},
};
use std::num::NonZeroU64;

#[derive(Debug, serde::Deserialize, serde::Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueryOp {
    Overview,
    Placements,
    Events,
    Declaration,
    UnusedClips,
    PresetCheck,
    PresetLibrary,
    Form,
    EffectiveAutomation,
    IncomingRoutes,
}

#[derive(Debug, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum EditOp {
    TransformNotes,
    TransformPoints,
    Batch,
}

#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum Changes {
    Notes(Vec<EventTransform>),
    Points(Vec<PointTransform>),
    Declarations(Vec<DeclarationChange>),
}

#[derive(Debug, serde::Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DeclarationChange {
    /// Move exact placement intersections to an exact project position. A track source can specify to_track.
    MoveRange {
        selector: String,
        at: String,
        to_track: Option<String>,
        #[serde(default)]
        make_unique: bool,
    },
    /// Copy exact placement intersections as references to the same definitions. A track source can specify to_track.
    DuplicateRange {
        selector: String,
        at: String,
        to_track: Option<String>,
        #[serde(default)]
        make_unique: bool,
    },
    /// Insert blank whole bars on every track. The project selector supplies the bar count and optional tempo and meter to carry.
    InsertBars {
        selector: String,
        at: String,
        #[serde(default)]
        carry_clock: bool,
        #[serde(default)]
        make_unique: bool,
    },
    /// Delete complete bars across every track. Carry_clock removes the interior tempo and meter and restores the downstream clock at the join.
    DeleteBars {
        selector: String,
        #[serde(default)]
        carry_clock: bool,
        #[serde(default)]
        make_unique: bool,
    },
    /// Copy a preset and its resources from a workspace-relative .ocp file. With selector, also bind it to one instrument and supply source_sha256 from preset_library. Use alone.
    CopyPreset {
        source_project: String,
        preset: String,
        selector: Option<String>,
        source_sha256: Option<String>,
        #[serde(default)]
        make_unique: bool,
        #[serde(default)]
        pad_map: std::collections::BTreeMap<String, String>,
        /// Replace destination host inserts with the source preset's inserts. By default a bind keeps the existing host inserts.
        #[serde(default)]
        replace_effects: bool,
    },
    /// Copy a preset and rebind one whole clip or placement instrument. Use make_unique to authorize isolation of a reused placement.
    MakePresetUnique {
        selector: String,
        name: String,
        #[serde(default)]
        make_unique: bool,
        /// Copy and retarget its preset automation clips and placements.
        #[serde(default)]
        copy_automation: bool,
    },
    /// Generate a repeatable OpenSynth patch on preset(name).
    RandomizePreset { selector: String, seed: u64 },
    /// Toggle one OpenSynth macro binding on preset(name). Use a native control such as filter.cutoff.
    MacroLearn {
        selector: String,
        #[schemars(range(min = 1, max = 8))]
        macro_index: usize,
        control: String,
    },
    /// Select a recorded sample pass inside track(name).range(a,b,overlap). Keep the originals. Optional trim_db replaces its placement trim. Optional crossfade_ms fades at both ends inside the range.
    CompTake {
        selector: String,
        take_group: String,
        #[schemars(range(min = 1))]
        take: u32,
        trim_db: Option<f64>,
        #[serde(default)]
        crossfade_ms: u32,
    },
    /// Use alone in a batch. Print compatible whole sample placements on track(name).range(a,b) to one project WAV. Keep gaps and the common output mix live.
    Consolidate { selector: String },
    /// Print whole placements before the fader onto a new track and mute the originals. For one placement with one source, append .tap(source) or .tap(fx1) to print earlier and keep the remaining inserts live. Use alone. Include release unless cut_exactly is true.
    Bounce {
        selector: String,
        #[serde(default)]
        cut_exactly: bool,
    },
    /// Move one insert within bus(name), master or preset(name). Slots and optional preset output are one-based.
    MoveEffect {
        selector: String,
        #[schemars(range(min = 1))]
        from: usize,
        #[schemars(range(min = 1))]
        to: usize,
        #[schemars(range(min = 1))]
        output: Option<u32>,
    },
    /// Remove an insert after detaching its references in or before this batch. Slots and optional preset output are one-based.
    RemoveEffect {
        selector: String,
        #[schemars(range(min = 1))]
        index: usize,
        #[schemars(range(min = 1))]
        output: Option<u32>,
    },
    /// Replace a whole declaration or write event rows with explicit clip-local positions to an onset range on one instrument or placement pass.
    Replace {
        selector: String,
        dsl: String,
        #[serde(default)]
        make_unique: bool,
        /// Echo the events query witness when every operation in the batch has one.
        event_base: Option<String>,
        /// For a whole declaration, echo declaration_base from a declaration query.
        declaration_base: Option<String>,
    },
    Insert {
        dsl: String,
        /// Insert after this top-level selector. Without an anchor, append to the project.
        after: Option<String>,
        /// Echo insert_base from the declaration query for the after selector.
        declaration_base: Option<String>,
    },
    Remove {
        selector: String,
        /// Echo declaration_base from a declaration query.
        declaration_base: Option<String>,
    },
    /// Edit playback on a whole sample clip or placement pass. Preserve placement duration unless fit_placement is true.
    SampleSettings {
        selector: String,
        changes: super::clip_samples::Changes,
        #[serde(default)]
        fit_placement: bool,
        #[serde(default)]
        make_unique: bool,
    },
    TransformNotes {
        selector: String,
        #[schemars(length(min = 1, max = 256))]
        changes: Vec<EventTransform>,
        #[serde(default)]
        make_unique: bool,
        /// Echo the events query witness when every operation in the batch has one.
        event_base: Option<String>,
    },
    TransformPoints {
        selector: String,
        #[schemars(length(min = 1, max = 256))]
        changes: Vec<PointTransform>,
        #[serde(default)]
        make_unique: bool,
        /// Echo the events query witness when every operation in the batch has one.
        event_base: Option<String>,
    },
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum Stats {
    Notes(TransformStats),
    Points(PointTransformStats),
}

enum Prepared {
    Notes(clip_notes::PreparedTransform),
    Points(clip_automation_points::PreparedPointTransform, Rational),
}
impl Prepared {
    fn stats(&self) -> Stats {
        match self {
            Self::Notes(op) => Stats::Notes(op.stats()),
            Self::Points(op, _) => Stats::Points(op.stats()),
        }
    }
}
impl Stats {
    fn changed(&self) -> bool {
        match self {
            Self::Notes(s) => s.changed_events != 0,
            Self::Points(s) => s.changed_points != 0,
        }
    }
}

fn query_op(generator: &mut SchemaGenerator) -> Schema {
    QueryOp::json_schema(generator)
}
fn edit_op(generator: &mut SchemaGenerator) -> Schema {
    EditOp::json_schema(generator)
}
const MAX_CHANGES: u32 = 256;
const MAX_WRITE_EVENTS: usize = 65_536;
fn changes(generator: &mut SchemaGenerator) -> Schema {
    let mut schema = Vec::<u32>::json_schema(generator).into_object();
    let mut item = schemars::schema::SchemaObject::default();
    let mut alternatives = Vec::new();
    for schema in [
        EventTransform::json_schema(generator),
        PointTransform::json_schema(generator),
        DeclarationChange::json_schema(generator),
    ] {
        // Flatten the internally tagged variants for clients that cannot
        // traverse nested alternatives.
        if let Some(variants) = schema
            .clone()
            .into_object()
            .subschemas
            .and_then(|s| s.one_of)
        {
            alternatives.extend(variants);
        } else {
            alternatives.push(schema);
        }
    }
    item.subschemas().one_of = Some(alternatives);
    schema.array = Some(Box::new(ArrayValidation {
        items: Some(SingleOrVec::Single(Box::new(item.into()))),
        min_items: Some(1),
        max_items: Some(MAX_CHANGES),
        ..Default::default()
    }));
    schema.into()
}

typed_arguments! {
    #[serde(deny_unknown_fields)]
    pub(crate) struct QueryArgs => ClipQuery {
        #[schemars(schema_with="query_op")]
        pub op: QueryOp,
        /// For example track(Keys).range(5:1,7:1,overlap) or placement(first).pass(2).instrument(voice). Selection uses [start,end) and defaults to onset. Use project with unused_clips or form. For one form declaration use header, section(name) or marker(name). Use bus(name), master or placement(name).instrument(name) for effective_automation and incoming_routes.
        pub selector: String,
        /// Exact project position for effective_automation, such as 2:1 or 4q. Use without @.
        pub at: Option<String>,
        /// Only for preset_check. Compare preset(name) against the selected clip or placement instrument.
        pub preset: Option<String>,
        /// Only for preset_library. Choose a workspace-relative .ocp file.
        pub source_project: Option<String>,
        /// Only for preset_library. Echo the source_sha256 from the first page on later reads.
        pub source_sha256: Option<String>,
        /// Include exact source and project times in quarters and adjacent automation anchors for events.
        #[serde(default)]
        pub resolved: bool,
        /// Echo next_cursor with next_offset and the same query and read guards.
        pub cursor: Option<String>,
        pub offset: Option<usize>,
        pub limit: Option<usize>,
        pub document_start: Option<u64>,
        pub expected_revision: Option<ProjectRevision>,
        pub expected_content_epoch: Option<u64>,
    }
    #[serde(deny_unknown_fields)]
    pub(crate) struct EditArgs => ClipEdit {
        #[schemars(schema_with="edit_op")]
        op:EditOp,
        /// Use the selector from query. A clip selector changes its definition for every use.
        selector:String,
        /// Transform all matched events or use op=batch with selector=project for up to 16 disjoint declaration and event operations. Put isolation and witnesses on individual operations.
        #[schemars(schema_with="changes")]
        changes:Changes,
        /// Echo event_base from query to preserve unrelated concurrent changes.
        pub event_base: Option<String>,
        /// Permit splitting and copying a shared placement or pass.
        #[serde(default)]
        make_unique:bool,
        /// Validate without publishing or allocating persistent IDs.
        #[serde(default)]
        pub dry_run:bool,
        pub document_start:u64,
        pub expected_revision:ProjectRevision,
        pub expected_content_epoch:u64,
    }
}

#[derive(serde::Serialize)]
pub(crate) struct TransformSummary {
    dry_run: bool,
    matched_events: usize,
    #[serde(flatten)]
    stats: Stats,
    original_clip: ClipId,
    #[serde(skip_serializing_if = "Option::is_none")]
    clip: Option<ClipId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    placement: Option<PlacementId>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    created_placements: Vec<PlacementId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    readback_selector: Option<String>,
    #[serde(flatten)]
    point_readback: PointReadback,
}
pub(crate) struct Staged {
    pub candidate: Option<Candidate>,
    pub summary: TransformSummary,
    pub warnings: Vec<Issue>,
}

impl EditArgs {
    /// Host notices only keep an argument preview. Keep reproducible seeds
    /// in the receipt even when a variation is the final change of a batch.
    pub(crate) fn variation_seeds(&self) -> Vec<u64> {
        fn seeds(ops: &[EventTransform]) -> impl Iterator<Item = u64> + '_ {
            ops.iter().filter_map(|op| match op {
                EventTransform::Humanize { seed, .. } => Some(u64::from(*seed)),
                _ => None,
            })
        }
        match &self.changes {
            Changes::Notes(ops) => seeds(ops).collect(),
            Changes::Points(_) => Vec::new(),
            Changes::Declarations(ops) => {
                let mut result = Vec::new();
                for op in ops {
                    match op {
                        DeclarationChange::TransformNotes { changes, .. } => {
                            result.extend(seeds(changes))
                        }
                        DeclarationChange::RandomizePreset { seed, .. } => result.push(*seed),
                        _ => {}
                    }
                }
                result
            }
        }
    }

    pub(crate) fn declarations(&self) -> Result<Option<&[DeclarationChange]>, Issue> {
        match (&self.op, &self.changes) {
            (EditOp::Batch, Changes::Declarations(ops))
                if self.selector == "project"
                    && (1..=MAX_BATCH_OPERATIONS).contains(&ops.len())
                    && !self.make_unique
                    && self.event_base.is_none() =>
            {
                Ok(Some(ops))
            }
            (EditOp::Batch, _) | (_, Changes::Declarations(_)) => Err(Issue::refusal(
                "clip.arguments",
                "Use batch with selector project and 1 to 16 operations. Put make_unique and witnesses on individual operations.",
            )),
            _ => Ok(None),
        }
    }

    pub(crate) fn check_batch_base(
        &self,
        changes: &[DeclarationChange],
        document: &ClipDocument,
        source: &str,
        stale: bool,
        check_declaration: impl FnMut(&str, (u64, u64, u64), &str, bool, bool) -> Result<(), Issue>,
    ) -> Result<(), Issue> {
        check_batch_base(
            changes,
            document,
            source,
            (
                self.document_start,
                self.expected_revision.0,
                self.expected_content_epoch,
            ),
            stale,
            check_declaration,
        )
    }

    pub(crate) fn stage(&self, document: &mut ClipDocument, source: &str) -> Result<Staged, Issue> {
        let changes = match (&self.op, &self.changes) {
            (EditOp::TransformNotes, Changes::Notes(items)) => Transform::Notes(items),
            (EditOp::TransformPoints, Changes::Points(items)) => Transform::Points(items),
            _ => {
                return Err(Issue::refusal(
                    "clip.arguments",
                    "Expected matching event changes.",
                ));
            }
        };
        let base = self.event_base.as_deref().map(|value| {
            (
                value,
                (
                    self.document_start,
                    self.expected_revision.0,
                    self.expected_content_epoch,
                ),
            )
        });
        let Plan {
            prepared,
            mut summary,
            readback,
            request,
            ..
        } = prepare(
            document,
            source,
            &self.selector,
            changes,
            self.make_unique,
            self.dry_run,
            base,
        )?;
        let candidate = if !summary.stats.changed() {
            None
        } else {
            let session = document.session.as_ref().ok_or_else(target)?;
            let project = std::mem::take(&mut document.project);
            let apply = |p: &mut _, id, ids: &mut _| {
                prepared.apply(p, id, ids, Some(&mut summary.point_readback))
            };
            if let Some(request) = request {
                let edited =
                    pass::stage(project, session, source, request, apply)?.ok_or_else(target)?;
                if !self.dry_run {
                    summary.clip = Some(edited.clip);
                    summary.placement = Some(edited.placement);
                    summary.readback_selector =
                        readback.and_then(|scope| scope.bind(edited.placement));
                    summary.created_placements = edited.created_placements;
                }
                Some(edited.candidate)
            } else {
                let id = summary.original_clip;
                summary.clip = Some(id);
                clip_scoped::stage(
                    project,
                    Some(session),
                    source,
                    clip_scoped::Target::Definition(id),
                    apply,
                )?
            }
        };
        let mut warnings = Vec::new();
        if let Some(next) = &candidate
            && self.dry_run
        {
            if let Some(gap) = &next.document.playback_gap
                && document.playback_gap.as_ref() != Some(gap)
            {
                return Err(Issue::refusal("clip.playback", gap.message.clone()));
            }
            warnings.clone_from(&next.warnings);
        }
        Ok(Staged {
            candidate,
            summary,
            warnings,
        })
    }
}

enum Transform<'a> {
    Notes(&'a [EventTransform]),
    Points(&'a [PointTransform]),
}

impl Prepared {
    fn apply(
        self,
        project: &mut Project,
        id: ClipId,
        ids: &mut clip_scoped::Ids,
        point_readback: Option<&mut PointReadback>,
    ) -> Result<(), Issue> {
        match self {
            Self::Notes(op) => op.apply(project, id, ids),
            Self::Points(op, origin) => op.apply(project, id, ids, origin, point_readback),
        }
    }
}

struct Plan {
    readback: Option<PlacementReadback>,
    prepared: Prepared,
    summary: TransformSummary,
    request: Option<pass::Request>,
    placement: Option<(oc_dsl::authored::TrackId, PlacementId)>,
}

type EventBase<'a> = (&'a str, (u64, u64, u64));

fn check_event_base(
    document: &ClipDocument,
    source: &str,
    selector: &str,
    (expected, stamp): EventBase<'_>,
    groups: &[crate::state::clip_document::selector::MatchedEvents],
) -> Result<(), Issue> {
    let base = crate::state::clip_document::selector::event_base(
        document, source, selector, stamp, groups,
    )?;
    if base.as_deref() != Some(expected) {
        return Err(Issue::refusal(
            "clip.stale",
            "The selected events or their placement changed. Repeat query.",
        ));
    }
    Ok(())
}

fn prepare(
    document: &ClipDocument,
    source: &str,
    selector: &str,
    changes: Transform<'_>,
    make_unique: bool,
    dry_run: bool,
    base: Option<EventBase<'_>>,
) -> Result<Plan, Issue> {
    let len = match &changes {
        Transform::Notes(items) => items.len(),
        Transform::Points(items) => items.len(),
    };
    if !(1..=MAX_CHANGES as usize).contains(&len) {
        return Err(Issue::refusal("clip.arguments", "Supply 1 to 256 changes."));
    }
    let parsed = Selector::parse(selector)?;
    let resolved = parsed.resolve(document)?;
    if matches!(resolved.root, ResolvedRoot::Clip(_)) && make_unique {
        return Err(Issue::refusal(
            "clip.scope",
            "Use a placement selector to isolate an occurrence.",
        ));
    }
    let groups = resolved.events()?;
    if let Some(base) = base {
        check_event_base(document, source, selector, base, &groups)?;
    }
    let inserting = matches!(&changes, Transform::Points(points)
        if points.iter().any(|op| matches!(op, PointTransform::Insert{..})));
    if inserting
        && !matches!(
            resolved.root,
            ResolvedRoot::Clip(_) | ResolvedRoot::Placement { .. }
        )
    {
        return Err(Issue::refusal(
            "clip.scope",
            "Select an automation clip or placement to insert points.",
        ));
    }
    let mut matches = groups
        .into_iter()
        .filter(|group| inserting || !group.events.is_empty());
    let group = matches
        .next()
        .ok_or_else(|| Issue::refusal("clip.empty", "No events matched the selector."))?;
    // The same source event may be played more than once. A whole
    // placement transform applies to each source ordinal exactly once.
    let whole = matches!(resolved.root, ResolvedRoot::Placement { pass: None, .. })
        && resolved.range.is_none();
    let mut slots = group
        .events
        .iter()
        .map(|event| (event.ordinal, event.source_start))
        .collect::<Vec<_>>();
    if whole
        && matches!(&changes, Transform::Points(items) if items.iter().any(|change| matches!(change, PointTransform::Move { .. })))
        && group.occurrence.is_some()
        && resolved
            .placements()?
            .first()
            .is_some_and(|item| item.pass_count > 1)
    {
        return Err(Issue::refusal(
            "clip.ambiguous",
            "Select one placement pass to move an automation point in a repeat.",
        ));
    }
    for other in matches {
        if !whole || group.clip != other.clip || group.instrument != other.instrument {
            return Err(Issue::refusal(
                "clip.ambiguous",
                "Select one instrument in a clip definition or one placement pass.",
            ));
        }
        slots.extend(
            other
                .events
                .iter()
                .map(|event| (event.ordinal, event.source_start)),
        );
    }
    if whole {
        slots.sort_unstable_by_key(|&(slot, _)| slot);
        // The same elapsed-time position can land on different beats across
        // a tempo change. Do not silently choose one pass for a timed edit.
        if matches!(&changes, Transform::Notes(items) if items.iter().any(EventTransform::uses_clock))
            && slots
                .windows(2)
                .any(|pair| pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1)
        {
            return Err(Issue::refusal(
                "clip.ambiguous",
                "A repeated event has different beat positions across tempo changes. Select one placement pass for a timed edit.",
            ));
        }
        slots.dedup_by_key(|(slot, _)| *slot);
    }
    let definition = group.clip.get(&document.project).ok_or_else(target)?;
    let prepared = match (changes, group.instrument) {
        (Transform::Notes(changes), Some(instrument)) => {
            let prepared = clip_notes::prepare_transform(definition, instrument, &slots, changes)?;
            for start in prepared.changed_attacks() {
                resolved.check_new_onset(
                    group.occurrence,
                    &oc_dsl::position::Position::from_quarters(start),
                )?;
            }
            Prepared::Notes(prepared)
        }
        (Transform::Points(changes), None) => {
            for change in changes {
                if let PointTransform::Insert { position, .. }
                | PointTransform::Move { position, .. } = change
                {
                    resolved.check_new_onset(group.occurrence, position)?;
                }
            }
            let ordinals = slots.iter().map(|&(slot, _)| slot).collect::<Vec<_>>();
            let prepared =
                clip_automation_points::prepare_point_transform(definition, &ordinals, changes)?;
            Prepared::Points(
                prepared,
                group.occurrence.map_or(Rational::zero(), |o| o.origin),
            )
        }
        _ => {
            return Err(Issue::refusal(
                "clip.arguments",
                "Use transform_notes with note changes or transform_points with automation point changes.",
            ));
        }
    };
    let summary = TransformSummary {
        dry_run,
        matched_events: slots.len(),
        stats: prepared.stats(),
        original_clip: definition.id,
        clip: None,
        placement: None,
        created_placements: Vec::new(),
        readback_selector: None,
        point_readback: PointReadback::default(),
    };

    let request = group.occurrence.map(|occurrence| pass::Request {
        id: occurrence.placement,
        pass: if whole {
            None
        } else {
            NonZeroU64::new(u64::from(occurrence.pass))
        },
        make_unique,
    });
    let placement = group.occurrence.map(|o| (o.track, o.placement));
    let readback = if request.is_some() && !dry_run {
        let name = match (&definition.content, group.instrument_ordinal) {
            (oc_dsl::authored::ClipContent::Instrument(body), Some(index)) => Some(
                body.instruments
                    .get(index)
                    .ok_or_else(target)?
                    .name
                    .as_str(),
            ),
            _ => None,
        };
        Some(parsed.into_placement_readback(name))
    } else {
        None
    };
    Ok(Plan {
        readback,
        prepared,
        summary,
        request,
        placement,
    })
}

pub(crate) struct BatchTransform {
    pub placement: Option<(oc_dsl::authored::TrackId, PlacementId)>,
    pub patches: clip_scoped::BatchPatches,
}

/// The request may bypass the strict revision guard only when every batch
/// operation has a query witness. Staging verifies each witness and its scope.
pub(crate) fn has_query_base(args: &serde_json::Value) -> bool {
    if args["op"] == "batch" {
        return args["changes"].as_array().is_some_and(|ops| {
            !ops.is_empty()
                && ops
                    .iter()
                    .all(|op| op["event_base"].is_string() || op["declaration_base"].is_string())
        });
    }
    args["event_base"].is_string()
}

pub(crate) fn check_batch_base(
    changes: &[DeclarationChange],
    document: &ClipDocument,
    source: &str,
    stamp: (u64, u64, u64),
    stale: bool,
    mut check_declaration: impl FnMut(&str, (u64, u64, u64), &str, bool, bool) -> Result<(), Issue>,
) -> Result<(), Issue> {
    let witness = |change: &DeclarationChange| {
        change.event_witness().is_some() || change.declaration_witness().is_some()
    };
    if !stale && !changes.iter().any(witness) {
        return Ok(());
    }
    for change in changes {
        match (change.event_witness(), change.declaration_witness()) {
            (Some((selector, expected)), None) => {
                let resolved = Selector::parse(selector)?.resolve(document)?;
                if matches!(change, DeclarationChange::Replace { .. })
                    && !range_write::is_local(&resolved)
                {
                    return Err(Issue::refusal(
                        "clip.scope",
                        "Use declaration_base for a whole declaration.",
                    ));
                }
                check_event_base(
                    document,
                    source,
                    selector,
                    (expected, stamp),
                    &resolved.events()?,
                )?;
            }
            (None, Some((selector, expected, insert))) => {
                check_declaration(selector, stamp, expected, insert, stale)?;
            }
            _ => {
                return Err(Issue::refusal(
                    "clip.stale",
                    "Pass one matching query witness on each operation in a guarded batch.",
                ));
            }
        }
    }
    Ok(())
}

impl DeclarationChange {
    fn event_witness(&self) -> Option<(&str, &str)> {
        let (selector, base) = match self {
            Self::Replace {
                selector,
                event_base,
                ..
            }
            | Self::TransformNotes {
                selector,
                event_base,
                ..
            }
            | Self::TransformPoints {
                selector,
                event_base,
                ..
            } => (selector, event_base),
            _ => return None,
        };
        Some((selector, base.as_deref()?))
    }

    fn declaration_witness(&self) -> Option<(&str, &str, bool)> {
        match self {
            Self::Replace {
                selector,
                declaration_base,
                ..
            }
            | Self::Remove {
                selector,
                declaration_base,
            } => Some((selector, declaration_base.as_deref()?, false)),
            Self::Insert {
                after,
                declaration_base,
                ..
            } => {
                // A guard without an anchor must fail checked staging.
                Some((
                    after.as_deref().unwrap_or_default(),
                    declaration_base.as_deref()?,
                    true,
                ))
            }
            _ => None,
        }
    }

    pub(crate) fn transform(
        &self,
        document: &ClipDocument,
        source: &str,
        media: Option<&super::shared::ProjectMedia>,
    ) -> Result<BatchTransform, Issue> {
        let (selector, changes, unique) = match self {
            Self::CompTake {
                selector,
                take_group,
                take,
                trim_db,
                crossfade_ms,
            } => {
                return takes::prepare(
                    document,
                    source,
                    selector,
                    take_group,
                    *take,
                    *trim_db,
                    *crossfade_ms,
                );
            }
            Self::SampleSettings {
                selector,
                changes,
                make_unique,
                fit_placement,
            } => {
                return changes.batch(
                    document,
                    source,
                    selector,
                    *make_unique,
                    *fit_placement,
                    media,
                );
            }
            Self::TransformNotes {
                selector,
                changes,
                make_unique,
                ..
            } => (selector, Transform::Notes(changes.as_slice()), *make_unique),
            Self::TransformPoints {
                selector,
                changes,
                make_unique,
                ..
            } => (
                selector,
                Transform::Points(changes.as_slice()),
                *make_unique,
            ),
            Self::Replace {
                selector,
                dsl,
                make_unique,
                ..
            } => {
                return range_write::stage(document, source, selector, dsl, *make_unique);
            }
            _ => return Err(target()),
        };
        let Plan {
            prepared,
            summary,
            request,
            placement,
            ..
        } = prepare(document, source, selector, changes, unique, false, None)?;
        let patches = if summary.stats.changed() {
            clip_scoped::batch_patches(
                document.project.clone(),
                document.session.as_ref().ok_or_else(target)?,
                source,
                summary.original_clip,
                request,
                move |p, id, ids| prepared.apply(p, id, ids, None),
            )?
        } else {
            Default::default()
        };
        Ok(BatchTransform { placement, patches })
    }
}
