//! Revision-checked authored edits. A gesture is a list of final mutations
//! against one snapshot. Previews and cancellation leave history untouched.
use super::window::{Clock, WindowError};
use super::*;
use crate::{address::SidechainOwner, units::UnitError};
use std::collections::{BTreeMap, VecDeque};
mod definitions;
mod placement;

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
    Share(PlacementId),
    Inline(PlacementId),
    MakeClipUnique {
        id: PlacementId,
        name: String,
    },
    MakePresetUnique {
        id: InstrumentId,
        name: String,
    },
    Rename {
        target: Target,
        name: String,
    },
    Delete(Definition),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Dependency {
    Placement(PlacementId),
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
    #[error("stale edit at revision {expected}, current revision is {actual}")]
    Conflict { expected: u64, actual: u64 },
    #[error("missing or incompatible edit target")]
    Target,
    #[error("invalid edit candidate")]
    Invalid,
    #[error("edit exceeds available identity, revision or document limits")]
    Limit,
    #[error("operation cannot preserve the selected loop window")]
    LoopWindow,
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

#[derive(Debug, Clone)]
struct Snapshot {
    project: Project,
    selection: BTreeSet<PlacementId>,
}

#[derive(Debug)]
pub struct Editor {
    active: Snapshot,
    undo: VecDeque<Snapshot>,
    redo: Vec<Snapshot>,
    history_capacity: usize,
    last_id: u64,
}

#[derive(Debug)]
pub struct Gesture {
    revision: u64,
    edits: Vec<Edit>,
}

impl Editor {
    pub fn new(project: Project, history_capacity: usize) -> Result<Self> {
        let last_id = project.checked_last_id().map_err(|_| EditError::Invalid)?;
        if history_capacity == 0 {
            return Err(EditError::Limit);
        }
        Ok(Self {
            active: Snapshot {
                project,
                selection: BTreeSet::new(),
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
    fn stage(&self, g: &Gesture) -> Result<Candidate> {
        let actual = self.project().revision;
        if g.revision != actual {
            return Err(EditError::Conflict {
                expected: g.revision,
                actual,
            });
        }
        let mut candidate = Candidate {
            snapshot: self.active.clone(),
            ids: Ids(self.last_id),
            clock: Clock::new(&self.project().properties())?,
        };
        for edit in &g.edits {
            candidate.apply(edit)?;
            candidate.snapshot.project.revision = actual;
        }
        let p = &candidate.snapshot.project;
        p.check_session().map_err(|_| EditError::Invalid)?;
        // The strict reader enforces text-only size and spelling constraints
        // before a newly generated name or position enters history.
        parse(&serialize(p)).map_err(|_| EditError::Invalid)?;
        Ok(candidate)
    }
    pub fn preview(&self, g: &Gesture) -> Result<Project> {
        Ok(self.stage(g)?.snapshot.project)
    }
    pub fn commit(&mut self, g: Gesture) -> Result<u64> {
        let mut c = self.stage(&g)?;
        if c.snapshot.project == self.active.project
            && serialize(&c.snapshot.project) == serialize(&self.active.project)
        {
            return Ok(self.project().revision);
        }
        let revision = self.next()?;
        c.snapshot.project.revision = revision;
        self.last_id = c.ids.0;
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
        self.redo.push(std::mem::replace(&mut self.active, prior));
        Ok(revision)
    }
    pub fn redo(&mut self) -> Result<u64> {
        let revision = self.next()?;
        let mut next = self.redo.pop().ok_or(EditError::Target)?;
        next.project.revision = revision;
        self.undo
            .push_back(std::mem::replace(&mut self.active, next));
        Ok(revision)
    }
}

impl Gesture {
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
struct Ids(u64);
impl Ids {
    fn next(&mut self) -> Result<u64> {
        self.0 = self.0.checked_add(1).ok_or(EditError::Limit)?;
        Ok(self.0)
    }
}

impl Project {
    fn locate(&self, id: PlacementId) -> Result<(usize, usize)> {
        self.tracks
            .iter()
            .enumerate()
            .find_map(|(t, r)| r.placements.iter().position(|p| p.id == id).map(|i| (t, i)))
            .ok_or(EditError::Target)
    }
    fn placed(&self, id: PlacementId) -> Result<&Placement> {
        let (t, i) = self.locate(id)?;
        Ok(&self.tracks[t].placements[i])
    }
    fn placed_mut(&mut self, id: PlacementId) -> Result<&mut Placement> {
        let (t, i) = self.locate(id)?;
        Ok(&mut self.tracks[t].placements[i])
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
            Edit::Slip { id, offset } => p.placed_mut(*id)?.offset = *offset,
            Edit::Repeat { id, total } => self.repeat(*id, *total)?,
            Edit::Split { id, at, right_name } => self.split(*id, at, right_name.clone())?,
            Edit::Duplicate { id, delta, scope } => self.duplicate(*id, *delta, *scope)?,
            Edit::Share(id) => p.share(*id)?,
            Edit::Inline(id) => p.inline(*id)?,
            Edit::MakeClipUnique { id, name } => p.unique_clip(*id, name, &mut self.ids)?,
            Edit::MakePresetUnique { id, name } => p.unique_preset(*id, name, &mut self.ids)?,
            Edit::Rename { target, name } => match target {
                Target::Placement(id) => p.rename_placement(*id, name)?,
                Target::Definition(Definition::Clip(id)) => p.rename_clip(*id, name)?,
                Target::Definition(Definition::Preset(id)) => p.rename_preset(*id, name)?,
            },
            Edit::Delete(target) => p.delete(*target)?,
        }
        Ok(())
    }
}
