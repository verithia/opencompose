//! Revision-checked authored edits. A gesture is a list of final mutations
//! against one snapshot. Previews and cancellation leave history untouched.
use super::window::{Clock, WindowError};
use super::*;
use crate::{address::SidechainOwner, units::UnitError};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Weak},
};
mod definitions;
mod placement;
pub use placement::{
    ArrangementEdit, ArrangementPlan, ArrangementRange, PlacementClipboard, RangeTransfer,
    SelectionAction, SelectionPlan, TransferKind,
};
pub use placement::{IsolatedPlacement, PlacementIsolation, TakeRegion};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Linked,
    Single,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Definition {
    Clip(ClipId),
    Preset(PresetId),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Placement(PlacementId),
    Definition(Definition),
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Repeat {
    Once,
    Count(u32),
    Length(PlaybackLength),
}

#[derive(Debug, Clone)]
pub enum Boundary {
    Start(Position),
    End(Position),
}

#[derive(Debug, Clone)]
pub enum Edit {
    Move {
        id: PlacementId,
        to: TrackId,
        start: Position,
        scope: Scope,
    },
    Resize {
        id: PlacementId,
        end: Position,
        scope: Scope,
    },
    Trim {
        id: PlacementId,
        start: Position,
        scope: Scope,
    },
    TrimBoundary {
        id: PlacementId,
        boundary: Boundary,
    },
    Slip {
        id: PlacementId,
        offset: Option<ClipOffset>,
    },
    Repeat {
        id: PlacementId,
        total: Repeat,
    },
    Split {
        id: PlacementId,
        at: Position,
        right_name: Option<String>,
    },
    Duplicate {
        id: PlacementId,
        delta: Rational,
        scope: Scope,
    },
    MakeClipUnique {
        id: PlacementId,
        name: String,
    },
    MakePresetUnique {
        id: InstrumentId,
        name: String,
        copy_automation: bool,
    },
    Rename {
        target: Target,
        name: String,
    },
    Delete(Definition),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Dependency {
    Clip(ClipId),
    Placement(PlacementId),
    Group(GroupId),
    Instrument(InstrumentId),
    Automation(ClipId),
    Tune(ClipId),
    Source(String),
    Link {
        link: String,
        index: usize,
    },
    Sidechain {
        destination: RouteDestination,
        scope: RouteScope,
        name: Option<String>,
    },
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum EditError {
    #[error("gesture belongs to another editor")]
    ForeignEditor,
    #[error("stale edit at revision {expected}, current revision is {actual}")]
    Conflict { expected: u64, actual: u64 },
    #[error("missing or incompatible edit target")]
    Target,
    #[error("{0}")]
    Take(&'static str),
    #[error("invalid edit candidate")]
    Invalid,
    #[error(transparent)]
    Validation(Box<validation::Finding>),
    /// A source error located in the generated candidate text.
    #[error(transparent)]
    Source(Box<Diagnostic>),
    #[error("edit exceeds available identity, revision or document limits")]
    Limit,
    #[error("operation cannot preserve the selected loop window")]
    LoopWindow,
    #[error("{0}")]
    Arrangement(&'static str),
    #[error("make_unique: true is required to isolate this edit")]
    IsolationRequired,
    #[error("cannot preserve dependency {0:?}")]
    Dependency(Box<Dependency>),
    #[error(transparent)]
    Window(#[from] WindowError),
    #[error(transparent)]
    Units(#[from] UnitError),
    #[error(transparent)]
    Rename(#[from] RenameError),
}
type Result<T> = std::result::Result<T, EditError>;

#[derive(Debug)]
struct Snapshot {
    project: Project,
    selection: BTreeSet<PlacementId>,
    // Only immutable declarations can keep this admission across undo.
    bound_proof: Option<Weak<Project>>,
}

#[derive(Debug)]
pub struct Editor {
    owner: Arc<()>,
    capabilities: validation::Capabilities,
    active: Snapshot,
    undo: VecDeque<Snapshot>,
    redo: Vec<Snapshot>,
    history_capacity: usize,
    last_id: u64,
}

#[derive(Debug)]
pub struct Gesture {
    owner: Arc<()>,
    revision: u64,
    edits: Vec<Edit>,
}

/// The staged project and source checked together by the editor.
#[derive(Debug)]
pub struct CheckedPreview {
    project: Project,
    source: String,
}

impl CheckedPreview {
    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn into_parts(self) -> (Project, String) {
        (self.project, self.source)
    }
}

impl Editor {
    pub fn new(project: Project, history_capacity: usize) -> Result<Self> {
        Self::with_capabilities(
            project,
            history_capacity,
            validation::Capabilities::default(),
        )
    }

    /// Start from a project whose earlier identity walk may still cover it.
    pub fn with_proof(
        project: Project,
        history_capacity: usize,
        proof: Option<&SessionProof>,
    ) -> Result<Self> {
        let (last_id, bound_proof) = match proof.and_then(|proof| {
            let ids = proof.editor_base_ids(&project, None)?;
            Some((ids.max(project.identity_high_water), proof.base_handle()))
        }) {
            Some((last_id, bound_proof)) => (last_id, Some(bound_proof)),
            None => (
                project
                    .checked_last_id_with(proof)
                    .map_err(|_| EditError::Invalid)?,
                None,
            ),
        };
        Self::checked(
            project,
            history_capacity,
            validation::Capabilities::default(),
            last_id,
            bound_proof,
        )
    }

    /// The active document retains the source proof supplied at admission.
    pub fn has_bound_proof(&self) -> bool {
        self.active.bound_proof.is_some()
    }

    pub fn with_capabilities(
        project: Project,
        history_capacity: usize,
        capabilities: validation::Capabilities,
    ) -> Result<Self> {
        let last_id = project.checked_last_id().map_err(|_| EditError::Invalid)?;
        Self::checked(project, history_capacity, capabilities, last_id, None)
    }

    fn checked(
        project: Project,
        history_capacity: usize,
        capabilities: validation::Capabilities,
        last_id: u64,
        bound_proof: Option<Weak<Project>>,
    ) -> Result<Self> {
        if history_capacity == 0 {
            return Err(EditError::Limit);
        }
        Ok(Self {
            owner: Arc::new(()),
            capabilities,
            active: Snapshot {
                project,
                selection: BTreeSet::new(),
                bound_proof,
            },
            undo: VecDeque::new(),
            redo: Vec::new(),
            history_capacity,
            last_id,
        })
    }
    pub fn project(&self) -> &Project {
        &self.active.project
    }
    pub fn selection(&self) -> &BTreeSet<PlacementId> {
        &self.active.selection
    }
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }
    pub fn select(&mut self, id: PlacementId, scope: Scope) -> Result<()> {
        self.active.selection =
            placement::affected(self.project(), id, GroupOperation::Selection, scope)?;
        Ok(())
    }
    pub fn begin(&self) -> Gesture {
        Gesture {
            owner: self.owner.clone(),
            revision: self.project().revision,
            edits: Vec::new(),
        }
    }
    fn next(&self) -> Result<u64> {
        self.project()
            .revision
            .checked_add(1)
            .ok_or(EditError::Limit)
    }
    fn stage(&self, g: &Gesture) -> Result<(Candidate, String)> {
        let candidate = self.stage_typed(g)?;
        // Enforce size and spelling constraints before publication.
        let source = serialize_checked(&candidate.snapshot.project)
            .map_err(|e| EditError::Source(Box::new(e)))?;
        Ok((candidate, source))
    }

    fn stage_typed(&self, g: &Gesture) -> Result<Candidate> {
        self.stage_with_limit(
            g,
            crate::source_map::SourceLimits::default()
                .document
                .max_decoded_bytes,
        )
    }
    fn stage_with_limit(&self, g: &Gesture, bytes: usize) -> Result<Candidate> {
        let (candidate, _) = self.stage_session(g, bytes)?;
        self.check_semantics(&candidate.snapshot.project)?;
        Ok(candidate)
    }

    /// Apply a gesture and walk the result's session identities once.
    fn stage_session(&self, g: &Gesture, bytes: usize) -> Result<(Candidate, u64)> {
        let candidate = self.apply_gesture(g, bytes)?;
        let ids = candidate
            .snapshot
            .project
            .walk_ids()
            .map_err(|_| EditError::Invalid)?;
        Ok((candidate, ids))
    }

    fn apply_gesture(&self, g: &Gesture, bytes: usize) -> Result<Candidate> {
        let mut candidate = self.gesture_candidate(g, bytes)?;
        let actual = candidate.snapshot.project.revision;
        for edit in &g.edits {
            candidate.apply(edit)?;
            candidate.snapshot.project.revision = actual;
        }
        candidate.snapshot.project.identity_high_water = candidate.ids.last;
        Ok(candidate)
    }

    fn gesture_candidate(&self, g: &Gesture, bytes: usize) -> Result<Candidate> {
        if !Arc::ptr_eq(&self.owner, &g.owner) {
            return Err(EditError::ForeignEditor);
        }
        let actual = self.project().revision;
        if g.revision != actual {
            return Err(EditError::Conflict {
                expected: g.revision,
                actual,
            });
        }
        Ok(Candidate {
            snapshot: Snapshot {
                project: self.active.project.clone(),
                selection: self.active.selection.clone(),
                bound_proof: None,
            },
            ids: Ids {
                last: self.last_id,
                copies: CopyBudget(bytes),
            },
            clock: Clock::new(&self.project().properties())?,
        })
    }

    /// Stage a move, trim, split or single copy without reopening source.
    /// Only a split or copy can allocate one additional placement ID.
    /// The proof must cover the exact declarations in the active snapshot.
    /// Semantic validation remains required before publication.
    /// Check the caller's placement slot against the gesture ID before use.
    pub fn defer_placement(
        &self,
        gesture: &Gesture,
        proof: &SessionProof,
        row: usize,
        slot: usize,
    ) -> Result<Option<Deferred<'_>>> {
        let original = self.project();
        let Some(track) = original.tracks.get(row) else {
            return Ok(None);
        };
        let Some(edit) = gesture.single_edit() else {
            return Ok(None);
        };
        let id = match edit {
            Edit::Move {
                id,
                scope: Scope::Single,
                ..
            } => *id,
            Edit::TrimBoundary { id, .. }
            | Edit::Split { id, .. }
            | Edit::Duplicate {
                id,
                scope: Scope::Single,
                ..
            } => *id,
            _ => return Ok(None),
        };
        if track
            .placements
            .get(slot)
            .is_none_or(|placement| placement.id != id)
        {
            return Ok(None);
        }
        let Some(ids) = proof.editor_base_ids(original, self.active.bound_proof.as_ref()) else {
            return Ok(None);
        };
        let bytes = crate::source_map::SourceLimits::default()
            .document
            .max_decoded_bytes;
        let mut candidate = self.gesture_candidate(gesture, bytes)?;
        let mut high = ids;
        let destination = match edit {
            Edit::Move { to, start, .. } => {
                candidate.shift_single(row, slot, placement::Change::Move(*to), start)?
            }
            Edit::TrimBoundary { boundary, .. } => {
                candidate.trim_boundary_at(row, slot, boundary)?;
                (row, slot)
            }
            Edit::Split { at, right_name, .. } => {
                candidate.split_at(row, slot, at, right_name.clone())?;
                let placements = &candidate.snapshot.project.tracks[row].placements;
                session::check_placement_lengths(&placements[slot], &original.length_spellings)
                    .map_err(|_| EditError::Invalid)?;
                high = original.check_added_placement(&placements[slot + 1])?;
                (row, slot)
            }
            Edit::Duplicate { delta, .. } => {
                candidate.duplicate_at(row, slot, *delta)?;
                let copy = candidate.snapshot.project.tracks[row]
                    .placements
                    .last()
                    .ok_or(EditError::Invalid)?;
                high = original.check_added_placement(copy)?;
                (row, slot)
            }
            _ => unreachable!("gesture checked above"),
        };
        let mut project = candidate.snapshot.project;
        project.identity_high_water = candidate.ids.last;
        let eager = !self.capabilities.is_unknown();
        if eager {
            self.check_semantics(&project)?;
        }
        Ok(Some(Deferred {
            editor: self,
            checked: lowering::Checked::from_owner_walk(
                project,
                high,
                proof.placement_scope((row, slot), destination),
            ),
            validated: eager,
        }))
    }

    // Only the completed gesture is a publication candidate. Intermediate
    // positions may overlap, and valid controller data may lack a player.
    fn check_semantics(&self, project: &Project) -> Result<()> {
        if let Some(issue) = project
            .validate_with(&self.capabilities)
            .into_iter()
            .find(|f| f.severity() == validation::Severity::Error)
        {
            return Err(EditError::Validation(Box::new(issue)));
        }
        Ok(())
    }

    /// Stage a gesture for a source-preserving editor that validates a
    /// reopened copy of the canonical text itself. The editor's semantic
    /// validation runs only if that path fails, so a refusal keeps the code
    /// and precedence of [`Self::with_preview_document`]. Editors with caller
    /// capabilities validate eagerly, because the copy uses none.
    pub fn with_deferred_preview<T>(
        &self,
        gesture: &Gesture,
        read: impl FnOnce(&Project, Document<'_>) -> T,
    ) -> Result<(Deferred<'_>, T)> {
        self.with_deferred_readback(gesture, |project| {
            with_serialized_document(project, Default::default(), |document| {
                read(project, document)
            })
        })
    }

    /// As [`Self::with_deferred_preview`], retaining the declaration index
    /// so an editor can reuse the canonical readback for later edits.
    pub fn with_deferred_preview_session<T>(
        &self,
        gesture: &Gesture,
        read: impl FnOnce(&Project, EditSession<'_>) -> T,
    ) -> Result<(Deferred<'_>, T)> {
        self.with_deferred_readback(gesture, |project| {
            with_serialized_edit_session(project, Default::default(), |session| {
                read(project, session)
            })
        })
    }

    fn with_deferred_readback<T>(
        &self,
        gesture: &Gesture,
        read: impl FnOnce(&Project) -> std::result::Result<T, Diagnostic>,
    ) -> Result<(Deferred<'_>, T)> {
        let bytes = crate::source_map::SourceLimits::default()
            .document
            .max_decoded_bytes;
        let (candidate, ids) = self.stage_session(gesture, bytes)?;
        let project = candidate.snapshot.project;
        let eager = !self.capabilities.is_unknown();
        if eager {
            self.check_semantics(&project)?;
        }
        let deferred = Deferred {
            editor: self,
            checked: lowering::Checked::from_walk(project, ids),
            validated: eager,
        };
        let project = deferred.checked.project();
        match read(project) {
            Ok(result) => Ok((deferred, result)),
            Err(error) => {
                deferred.validate()?;
                Err(EditError::Source(Box::new(error)))
            }
        }
    }

    /// Give a source-preserving editor the exact checked syntax tree. Use
    /// session IDs from the first argument and byte ranges from the second.
    pub fn with_preview_document<T>(
        &self,
        gesture: &Gesture,
        read: impl FnOnce(&Project, Document<'_>) -> T,
    ) -> Result<(Project, T)> {
        let project = self.stage_typed(gesture)?.snapshot.project;
        let result = with_serialized_document(&project, Default::default(), |document| {
            read(&project, document)
        })
        .map_err(|e| EditError::Source(Box::new(e)))?;
        Ok((project, result))
    }
    pub fn preview(&self, g: &Gesture) -> Result<Project> {
        Ok(self.preview_with_source(g)?.project)
    }
    pub fn preview_with_source(&self, g: &Gesture) -> Result<CheckedPreview> {
        let (candidate, source) = self.stage(g)?;
        Ok(CheckedPreview {
            project: candidate.snapshot.project,
            source,
        })
    }
    pub fn commit(&mut self, g: Gesture) -> Result<u64> {
        let (mut c, source) = self.stage(&g)?;
        if c.snapshot.project == self.active.project && source == serialize(&self.active.project) {
            return Ok(self.project().revision);
        }
        let revision = self.next()?;
        c.snapshot.project.revision = revision;
        self.last_id = c.ids.last;
        if self.undo.len() == self.history_capacity {
            self.undo.pop_front();
        }
        self.undo
            .push_back(std::mem::replace(&mut self.active, c.snapshot));
        self.redo.clear();
        Ok(revision)
    }
    pub fn undo(&mut self) -> Result<u64> {
        let revision = self.next()?;
        let mut prior = self.undo.pop_back().ok_or(EditError::Target)?;
        prior.project.revision = revision;
        prior.project.identity_high_water = self.last_id;
        self.redo.push(std::mem::replace(&mut self.active, prior));
        Ok(revision)
    }
    pub fn redo(&mut self) -> Result<u64> {
        let revision = self.next()?;
        let mut next = self.redo.pop().ok_or(EditError::Target)?;
        next.project.revision = revision;
        next.project.identity_high_water = self.last_id;
        self.undo
            .push_back(std::mem::replace(&mut self.active, next));
        Ok(revision)
    }
}

/// A staged candidate whose identities are checked and whose semantic
/// validation is still owed to the caller.
#[derive(Debug)]
pub struct Deferred<'a> {
    editor: &'a Editor,
    checked: lowering::Checked,
    validated: bool,
}

impl Deferred<'_> {
    pub fn project(&self) -> &Project {
        self.checked.project()
    }

    /// Inspect the identity proof while the source is still being verified.
    pub fn checked(&self) -> &lowering::Checked {
        &self.checked
    }

    /// The original and new slots of a placement that moved between rows.
    /// Use the candidate's scope check before publishing any source change.
    pub fn transfer_slots(&self) -> Option<((usize, usize), (usize, usize))> {
        self.checked.transfer_slots()
    }

    /// Run the editor's own semantic validation. Call it before reporting
    /// any failure of the deferred path so the editor's refusal wins.
    pub fn validate(&self) -> Result<()> {
        if self.validated {
            return Ok(());
        }
        self.editor.check_semantics(self.checked.project())
    }

    /// Release the candidate after a reopened copy of its canonical text
    /// validated without error, ready to lower without another identity walk.
    pub fn into_validated(self) -> lowering::Checked {
        self.checked.validated()
    }
}

impl Gesture {
    /// The edit for a gesture that contains exactly one operation.
    pub fn single_edit(&self) -> Option<&Edit> {
        let [edit] = self.edits.as_slice() else {
            return None;
        };
        Some(edit)
    }

    pub fn push(&mut self, edit: Edit) -> Result<()> {
        if self.edits.len() >= crate::source_map::SourceLimits::default().max_index_entries {
            return Err(EditError::Limit);
        }
        self.edits.push(edit);
        Ok(())
    }
    pub fn cancel(self) {}
}

struct Candidate {
    snapshot: Snapshot,
    ids: Ids,
    clock: Clock,
}
// Measure copies in the session wire format without allocating a second
// serialized document. One allowance is shared by the entire gesture.
struct CopyBudget(usize);
impl std::io::Write for CopyBudget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| std::io::Error::other("edit copy limit"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
struct Ids {
    last: u64,
    copies: CopyBudget,
}
impl Ids {
    fn reserve(&mut self, item: &impl Serialize) -> Result<()> {
        serde_json::to_writer(&mut self.copies, item).map_err(|_| EditError::Limit)
    }
    fn next(&mut self) -> Result<u64> {
        self.last = self.last.checked_add(1).ok_or(EditError::Limit)?;
        Ok(self.last)
    }
}

impl Project {
    fn locate(&self, id: PlacementId) -> Result<(usize, usize)> {
        self.placement_slot(id).ok_or(EditError::Target)
    }
    fn placed(&self, id: PlacementId) -> Result<&Placement> {
        let (t, i) = self.locate(id)?;
        Ok(&self.tracks[t].placements[i])
    }
    fn placed_mut(&mut self, id: PlacementId) -> Result<&mut Placement> {
        let (t, i) = self.locate(id)?;
        Ok(&mut self.tracks[t].make_mut().placements[i])
    }
}

impl Candidate {
    fn apply(&mut self, edit: &Edit) -> Result<()> {
        let p = &mut self.snapshot.project;
        match edit {
            Edit::Move {
                id,
                to,
                start,
                scope,
            } => self.shift(*id, placement::Change::Move(*to), start, *scope)?,
            Edit::Resize { id, end, scope } => {
                self.shift(*id, placement::Change::Resize, end, *scope)?
            }
            Edit::Trim { id, start, scope } => {
                self.shift(*id, placement::Change::Trim, start, *scope)?
            }
            Edit::TrimBoundary { id, boundary } => self.trim_boundary(*id, boundary)?,
            Edit::Slip { id, offset } => p.placed_mut(*id)?.offset = *offset,
            Edit::Repeat { id, total } => self.repeat(*id, *total)?,
            Edit::Split { id, at, right_name } => self.split(*id, at, right_name.clone())?,
            Edit::Duplicate { id, delta, scope } => self.duplicate(*id, *delta, *scope)?,
            Edit::MakeClipUnique { id, name } => p.unique_clip(*id, name, &mut self.ids)?,
            Edit::MakePresetUnique {
                id,
                name,
                copy_automation,
            } => p.unique_preset(*id, name, *copy_automation, &mut self.ids)?,
            Edit::Rename { target, name } => match target {
                Target::Placement(id) => {
                    p.rename_placement_bounded(*id, name, &mut self.ids.copies.0)?
                }
                Target::Definition(Definition::Clip(id)) => {
                    p.rename_clip_bounded(*id, name, &mut self.ids.copies.0)?
                }
                Target::Definition(Definition::Preset(id)) => {
                    p.rename_preset(*id, name, &mut self.ids.copies.0)?
                }
            },
            Edit::Delete(target) => p.delete(*target)?,
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn placement_copy_allowance_counts_the_whole_gesture() {
    let p = parse("@clip audio | sample: \"a.wav\"\n\n@track row\n  clip: audio [0 - 1]").unwrap();
    let placement = &p.tracks[0].placements[0];
    let allowance = serde_json::to_vec(placement).unwrap().len();
    let id = placement.id;
    let editor = Editor::new(p, 2).unwrap();
    let mut g = editor.begin();
    let duplicate = Edit::Duplicate {
        id,
        delta: Rational::from_i128(2),
        scope: Scope::Single,
    };
    g.push(duplicate.clone()).unwrap();
    editor.stage_with_limit(&g, allowance).unwrap();
    g.push(duplicate).unwrap();
    assert!(matches!(
        editor.stage_with_limit(&g, allowance),
        Err(EditError::Limit)
    ));
    assert_eq!(editor.project().tracks[0].placements.len(), 1);
    assert_eq!(editor.undo_len(), 0);
}

#[cfg(test)]
#[test]
fn scoped_detector_renames_share_the_gesture_copy_allowance() {
    let p = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - compression: ratio=2:1
@clip song
  - x | preset: p
    @0 A4 q
@bus b | routes: [clip(song).x.out(main).fx1.sidechain1: {scope: placement(a)}]
@bus c | routes: [clip(song).x.out(main).fx1.sidechain1: {scope: placement(a)}]
@track t
  clip: song [0 - 1], name: a"#,
    )
    .unwrap();
    let clip_bytes = serde_json::to_vec(&p.clips[0]).unwrap().len();
    let name = "copy";
    let bytes = serde_json::to_vec(name).unwrap().len();
    let id = p.tracks[0].placements[0].id;
    let editor = Editor::new(p, 2).unwrap();
    let mut g = editor.begin();
    g.push(Edit::MakeClipUnique {
        id,
        name: name.into(),
    })
    .unwrap();
    editor.stage_with_limit(&g, clip_bytes + 2 * bytes).unwrap();
    assert!(matches!(
        editor.stage_with_limit(&g, clip_bytes + bytes),
        Err(EditError::Limit)
    ));
    assert_eq!(editor.project().clips.len(), 1);
    assert_eq!(editor.undo_len(), 0);
}

#[test]
fn renames_charge_references_before_modifying_the_candidate() {
    let project = parse(
        r#"@preset p | source: builtin
@clip c
  - d | preset: p
    @0 C4 q
@track t
  clip: c [0 - 1], name: a
@bus b | routes: [bus(dst).fx1.sidechain1: {scope: placement(a)}]
@bus dst
  effects:
    - compression: ratio=2:1"#,
    )
    .unwrap();
    let targets = [
        Target::Placement(project.tracks[0].placements[0].id),
        Target::Definition(Definition::Clip(project.clips[0].id)),
        Target::Definition(Definition::Preset(project.presets[0].id)),
    ];
    let editor = Editor::new(project.clone(), 2).unwrap();
    for target in targets {
        let mut g = editor.begin();
        g.push(Edit::Rename {
            target,
            name: "four".into(),
        })
        .unwrap();
        assert!(matches!(
            editor.stage_with_limit(&g, 7),
            Err(EditError::Rename(RenameError::Limit))
        ));
        editor.stage_with_limit(&g, 8).unwrap();
        assert_eq!(editor.project(), &project);
        assert_eq!(editor.undo_len(), 0);
    }
}

#[test]
fn one_placement_stages_at_its_slot_without_changing_linked_rows() {
    use crate::probe::{self, Stage};

    let project = parse(
        r#"@preset p | source: builtin
@clip c
  - d | preset: p
    @0 C4 q
@track a
  clip: c [0 - 4], name: first
@track b
  clip: c [8 - 12], name: second
  clip: c [16 - 20], name: third
@group g | members: [first, third], link: [move, range]"#,
    )
    .unwrap();
    let proof = SessionProof::new(&project).unwrap();
    let work = probe::scope();
    let editor = Editor::with_proof(project, 1, Some(&proof)).unwrap();
    let original = editor.project();
    let track = &original.tracks[1];
    let id = track.placements[1].id;
    let at = |q| Position::from_quarters(Rational::from_i128(q));
    let movement = |scope| Edit::Move {
        id,
        to: track.id,
        start: at(17),
        scope,
    };
    for edit in [
        movement(Scope::Single),
        Edit::TrimBoundary {
            id,
            boundary: Boundary::Start(at(17)),
        },
    ] {
        let mut gesture = editor.begin();
        gesture.push(edit).unwrap();
        assert!(
            editor
                .defer_placement(&gesture, &proof, 0, 0)
                .unwrap()
                .is_none()
        );
        assert!(
            editor
                .defer_placement(&gesture, &proof, 1, 0)
                .unwrap()
                .is_none()
        );
        let local = editor
            .defer_placement(&gesture, &proof, 1, 1)
            .unwrap()
            .unwrap();
        let full = editor.stage_typed(&gesture).unwrap().snapshot.project;
        assert_eq!(local.project(), &full);
        assert_eq!(local.project().tracks[1].placements[1].pass.start, at(17));
        assert_eq!(local.project().tracks[1].placements[0], track.placements[0]);
        assert!(Shared::ptr_eq(
            &local.project().tracks[0],
            &original.tracks[0]
        ));
        assert_eq!(local.project().placement_groups, original.placement_groups);
        assert_eq!(local.transfer_slots(), None);
        assert!(
            local
                .into_validated()
                .covers_subtree(&proof, EditOwner::Track(1))
        );
    }
    for edit in [
        Edit::Split {
            id,
            at: at(18),
            right_name: Some("fourth".into()),
        },
        Edit::Duplicate {
            id,
            delta: Rational::from_i128(4),
            scope: Scope::Single,
        },
    ] {
        let mut gesture = editor.begin();
        gesture.push(edit).unwrap();
        let local = editor
            .defer_placement(&gesture, &proof, 1, 1)
            .unwrap()
            .unwrap();
        let full = editor.stage_typed(&gesture).unwrap().snapshot.project;
        assert_eq!(local.project(), &full);
        assert_eq!(
            local.project().identity_high_water,
            full.identity_high_water
        );
        assert_eq!(local.project().tracks[1].placements.len(), 3);
        assert!(Shared::ptr_eq(
            &local.project().clips[0],
            &original.clips[0]
        ));
        assert!(
            local
                .into_validated()
                .covers_subtree(&proof, EditOwner::Track(1))
        );
    }
    let mut gesture = editor.begin();
    gesture.push(movement(Scope::Linked)).unwrap();
    assert!(
        editor
            .defer_placement(&gesture, &proof, 1, 1)
            .unwrap()
            .is_none()
    );
    let linked = editor.stage_typed(&gesture).unwrap().snapshot.project;
    assert_eq!(linked.tracks[0].placements[0].pass.start, at(1));
    assert_eq!(linked.tracks[1].placements[1].pass.start, at(17));
    assert_eq!(linked.placement_groups, original.placement_groups);
    assert_eq!(work.work(Stage::SessionBase), usize::from(probe::ENABLED));
    assert_eq!(work.work(Stage::RetainedOwners), 0);
}

#[test]
fn deferred_track_transfer_keeps_the_verified_slots_and_rejects_a_changed_base() {
    use crate::probe::{self, Stage};

    let project = parse("@preset p | source: builtin\n@clip c\n  - d | preset: p\n    @0 C4 q\n@track a\n  clip: c [0 - 1]\n@track b\n  clip: c [2 - 3]\n@track spare\n")
    .unwrap();
    let proof = SessionProof::new(&project).unwrap();
    let mut changed = project.clone();
    changed.tracks[2].make_mut().muted = true;
    let stale = SessionProof::new(&changed).unwrap();
    let editor = Editor::with_proof(project, 1, Some(&proof)).unwrap();
    let before = editor.project();
    let mut gesture = editor.begin();
    gesture
        .push(Edit::Move {
            id: before.tracks[1].placements[0].id,
            to: before.tracks[0].id,
            start: Position::from_quarters(Rational::from_i128(4)),
            scope: Scope::Single,
        })
        .unwrap();
    assert!(
        editor
            .defer_placement(&gesture, &stale, 1, 0)
            .unwrap()
            .is_none()
    );

    let work = probe::scope();
    let staged = editor
        .defer_placement(&gesture, &proof, 1, 0)
        .unwrap()
        .unwrap();
    let slots = Some(((1, 0), (0, 1)));
    let owner = EditOwner::Tracks(0, 1);
    assert_eq!(staged.transfer_slots(), slots);
    let mut checked = staged.into_validated();
    assert_eq!(checked.track_move_slots(&proof, 0, 1), slots);
    assert!(checked.covers_subtree(&proof, owner));
    assert!(!checked.covers_subtree(&stale, owner));
    assert_eq!(checked.track_move_slots(&stale, 0, 1), None);
    assert_eq!(work.work(Stage::SessionBase), 0);
    assert_eq!(work.work(Stage::RetainedOwners), 0);
    assert_eq!(work.counts().identity_walks, 0);
    drop(work);

    let full = editor.stage_typed(&gesture).unwrap().snapshot.project;
    assert_eq!(serialize(checked.project()), serialize(&full));
    assert_eq!(checked.project(), &full);
    let unbound = lowering::Checked::new(full).unwrap();
    let work = probe::scope();
    assert!(unbound.covers_subtree(&proof, owner));
    assert!(!unbound.covers_subtree(&stale, owner));
    assert_eq!(
        work.work(Stage::RetainedOwners),
        2 * usize::from(probe::ENABLED)
    );
}

#[test]
fn deferred_placement_requires_proof_for_the_active_snapshot() {
    use crate::probe::{self, Stage};

    let base = parse("@project Song | swing: 0%\n@preset p | source: builtin\n@clip c\n  - d | preset: p\n    @0 C4 q\n@track a\n  clip: c [0 - 1]\n")
    .unwrap();
    let proof = SessionProof::new(&base).unwrap();
    let mut changed_clock = base.clone();
    changed_clock.clock.swing = Some(-0.0);
    let mut changed_ids = base.clone();
    changed_ids.tracks[0].make_mut().id = TrackId(1000);
    let mut copied_row = base.clone();
    copied_row.tracks[0] = base.tracks[0].as_ref().clone().into();
    let mut editor = Editor::with_proof(base, 1, Some(&proof)).unwrap();
    let movement = |editor: &Editor| {
        let row = &editor.project().tracks[0];
        let mut gesture = editor.begin();
        gesture
            .push(Edit::Move {
                id: row.placements[0].id,
                to: row.id,
                start: Position::from_quarters(Rational::from_i128(2)),
                scope: Scope::Single,
            })
            .unwrap();
        gesture
    };
    let can_defer = |editor: &Editor, proof: &SessionProof| {
        editor
            .defer_placement(&movement(editor), proof, 0, 0)
            .unwrap()
            .is_some()
    };

    for other in [changed_clock, changed_ids, copied_row] {
        let other_editor = Editor::with_proof(other, 1, Some(&proof)).unwrap();
        let other_proof = SessionProof::new(other_editor.project()).unwrap();
        assert!(!can_defer(&editor, &other_proof));
        assert!(!can_defer(&other_editor, &proof));
        assert!(can_defer(&other_editor, &other_proof));
    }

    editor.commit(movement(&editor)).unwrap();
    assert!(!can_defer(&editor, &proof));
    let current = SessionProof::new(editor.project()).unwrap();
    assert!(can_defer(&editor, &current));

    editor.undo().unwrap();
    let work = probe::scope();
    assert!(can_defer(&editor, &proof));
    assert_eq!(work.work(Stage::SessionBase), 0);
    drop(work);

    editor.redo().unwrap();
    assert!(!can_defer(&editor, &proof));
}
