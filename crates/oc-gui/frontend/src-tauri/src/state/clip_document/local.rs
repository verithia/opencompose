//! A local edit keeps session IDs from the typed tree and source locations
//! from the reader. The caller proves the operation owns just one declaration.
//! Any uncertainty sends the operation back through complete verification.
use super::{Candidate, Checked, Issue, SessionProof, SourceLimits, authored};
use std::{
    ops::Deref,
    sync::{Arc, Weak},
};

#[derive(Clone, Debug)]
pub(crate) struct ClipSession {
    proof: SessionProof,
    snapshot: Option<Arc<Snapshot>>,
    // Never retain the previous project's syntax or a chain of undo snapshots.
    changed_from: Weak<Snapshot>,
}

#[derive(Debug)]
pub(super) struct Snapshot {
    reader: authored::OwnedEditSession,
    canonical_bytes: usize,
}

impl Snapshot {
    pub(super) fn new(reader: authored::OwnedEditSession, canonical_bytes: usize) -> Self {
        Self {
            reader,
            canonical_bytes,
        }
    }
}

impl From<SessionProof> for ClipSession {
    fn from(proof: SessionProof) -> Self {
        Self {
            proof,
            snapshot: None,
            changed_from: Weak::new(),
        }
    }
}

impl Deref for ClipSession {
    type Target = SessionProof;
    fn deref(&self) -> &Self::Target {
        &self.proof
    }
}

impl ClipSession {
    pub(crate) fn readback(&self, text: &str) -> Option<&authored::OwnedEditSession> {
        let reader = &self.snapshot.as_ref()?.reader;
        (reader.text() == text).then_some(reader)
    }

    /// A formatting-only edit keeps the live IDs but replaces the byte map.
    pub(super) fn rebind(&mut self, fresh: Option<Self>) {
        self.snapshot = fresh.and_then(|s| s.snapshot);
        self.changed_from = Weak::new();
    }

    pub(super) fn changed_from(&self, previous: &Self) -> bool {
        previous
            .snapshot
            .as_ref()
            .is_some_and(|p| Weak::ptr_eq(&self.changed_from, &Arc::downgrade(p)))
    }
}

use authored::EditOwner as Owner;
trait LocalOwner {
    fn write(self, p: &authored::Project) -> Option<String>;
    fn refreshed(self, old: &authored::Project, new: &authored::Project) -> Option<bool>;
}
impl LocalOwner for Owner {
    fn write(self, p: &authored::Project) -> Option<String> {
        match self {
            Self::Clip(i) => authored::serialize_clip(p, i),
            Self::Track(i) => authored::serialize_track(p, i),
        }
        .ok()
    }

    fn refreshed(self, old: &authored::Project, new: &authored::Project) -> Option<bool> {
        use authored::Shared;
        Some(match self {
            Self::Clip(i) => !Shared::ptr_eq(old.clips.get(i)?, new.clips.get(i)?),
            Self::Track(i) => !Shared::ptr_eq(old.tracks.get(i)?, new.tracks.get(i)?),
        })
    }
}

impl Candidate {
    pub(super) fn open_snapshot(text: &str) -> Result<authored::OwnedEditSession, Issue> {
        authored::OwnedEditSession::open(text, Default::default())
            .map_err(|e| Issue::from(e).located(text))
    }

    pub(super) fn retain_snapshot(&mut self, snapshot: Option<Snapshot>) {
        if let Some(session) = &mut self.document.session {
            session.snapshot = snapshot.map(Arc::new);
        }
    }

    pub(crate) fn from_local_clip(
        project: &authored::Project,
        previous: &ClipSession,
        source: String,
        index: usize,
    ) -> Option<Self> {
        Self::from_local(
            Checked::new(project.clone()).ok()?,
            previous,
            source,
            Owner::Clip(index),
        )
    }

    pub(crate) fn from_local_track(
        project: &authored::Project,
        previous: &ClipSession,
        source: String,
        index: usize,
    ) -> Option<Self> {
        Self::from_local(
            Checked::new(project.clone()).ok()?,
            previous,
            source,
            Owner::Track(index),
        )
    }

    pub(crate) fn from_local_deferred(
        staged: authored::ops::Deferred<'_>,
        previous: &ClipSession,
        source: String,
        index: usize,
    ) -> Option<Self> {
        Self::from_local(
            staged.into_validated(),
            previous,
            source,
            Owner::Track(index),
        )
    }

    pub(super) fn replay_local(
        current: &super::ClipDocument,
        text: &str,
        project: &authored::Project,
        source: &str,
    ) -> Option<Self> {
        let session = current.session.as_ref()?;
        session.readback(text)?;
        let old = &current.project;
        let owner = old
            .clips
            .iter()
            .zip(&project.clips)
            .position(|(a, b)| !authored::Shared::ptr_eq(a, b))
            .map(Owner::Clip)
            .or_else(|| {
                old.tracks
                    .iter()
                    .zip(&project.tracks)
                    .position(|(a, b)| !authored::Shared::ptr_eq(a, b))
                    .map(Owner::Track)
            })?;
        let checked = Checked::new(project.clone()).ok()?;
        super::delta::check_watermark(checked.last_id()).ok()?;
        Self::from_local(checked, session, source.to_owned(), owner)
    }

    fn from_local(
        checked: Checked,
        previous: &ClipSession,
        source: String,
        owner: Owner,
    ) -> Option<Self> {
        if !previous.covers_local_edit(checked.project(), owner) {
            return None;
        }
        let old = previous.snapshot.as_ref()?;
        let reader = old.reader.refresh(&source)?;
        // Refresh replaces exactly one declaration. Prove it was this one,
        // then compare the canonical owner, including signed zeros.
        if !owner.refreshed(old.reader.project(), reader.project())? {
            return None;
        }
        let after = owner.write(reader.project())?;
        if after != owner.write(checked.project())? {
            return None;
        }
        let before = owner.write(old.reader.project())?;
        let bytes = old
            .canonical_bytes
            .checked_sub(before.len())?
            .checked_add(after.len())?;
        if bytes > SourceLimits::default().max_source_bytes() {
            return None;
        }
        let (reader, warnings) = reader.with_document(Self::warnings_for);
        let warnings = warnings.ok()?;
        let mut next = Self::prepare_checked(
            Ok(checked.validated().reusing(Some(previous))),
            source,
            warnings,
        );
        next.retain_snapshot(Some(Snapshot::new(reader, bytes)));
        if before != after {
            next.document.session.as_mut()?.changed_from = Arc::downgrade(old);
        }
        Some(next)
    }
}
