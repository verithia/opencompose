//! Keep the document visible to an agent-backed desktop publication.
use super::{DocumentBase, EditReply, Patch, ProjectSnapshot, View, source::PublishedEdits};
use crate::{
    commands::shared::{SnapshotMetadata, published_score, snapshot_projection},
    state::{AppStateInner, PreviousDocument, TransactionPublication, clip_document::ClipDocument},
};
use oc_dsl::{ast, authored};

/// The exact baseline of a desktop notification, without its wire projection.
pub(crate) struct PublicationBase {
    pub(crate) stamp: DocumentBase,
    transaction_id: Option<u64>,
    dirty: bool,
    authored: Option<ClipDocument>,
    score: ast::Project,
    source: authored::Shared<String>,
}

pub(crate) struct PreparedPublication<'a> {
    metadata: SnapshotMetadata,
    before: Option<(DocumentBase, View<'a>)>,
    after: View<'a>,
    edits: Option<PublishedEdits<'a>>,
}

impl PreparedPublication<'_> {
    pub(crate) fn finish(self) -> EditReply {
        EditReply::project_views(self.metadata, self.before, self.after, self.edits)
    }
}

impl PublicationBase {
    pub(crate) fn capture(inner: &AppStateInner) -> Self {
        Self {
            stamp: DocumentBase::capture(inner),
            transaction_id: inner.transaction.as_ref().map(|transaction| transaction.id),
            dirty: inner.dirty,
            authored: inner.authored.clone(),
            score: published_score(inner, &inner.project).clone(),
            source: inner.dsl_source.clone(),
        }
    }

    pub(crate) fn from_snapshot(snapshot: ProjectSnapshot) -> Self {
        Self {
            stamp: DocumentBase::from_snapshot(&snapshot),
            transaction_id: snapshot.transaction_id,
            dirty: snapshot.dirty,
            authored: snapshot.authored,
            score: snapshot.project,
            source: snapshot.dsl_source.into(),
        }
    }

    pub(crate) fn is_current(&self, inner: &AppStateInner) -> bool {
        self.stamp == DocumentBase::capture(inner)
            && self.transaction_id == inner.transaction.as_ref().map(|batch| batch.id)
            && self.dirty == inner.dirty
    }

    fn view(&self) -> View<'_> {
        View {
            authored: self.authored.as_ref(),
            score: &self.score,
            source: &self.source,
        }
    }

    pub(crate) fn prepare<'a>(
        &'a self,
        inner: &AppStateInner,
        before: Option<&'a Self>,
        edit: Option<&'a ScopedClipEdit>,
    ) -> PreparedPublication<'a> {
        Self::prepare_view(inner, self.view(), before, edit)
    }

    fn prepare_view<'a>(
        inner: &AppStateInner,
        after: View<'a>,
        before: Option<&'a Self>,
        edit: Option<&'a ScopedClipEdit>,
    ) -> PreparedPublication<'a> {
        let current = DocumentBase::capture(inner);
        let before = before.filter(|base| {
            base.stamp.same_document(current) && base.authored.is_some() == inner.authored.is_some()
        });
        let exact = before.zip(edit).and_then(|(before, edit)| {
            (edit.base == before.stamp
                && authored::Shared::ptr_eq(&before.source, &edit.previous.source))
            .then_some(edit)?;
            let edits =
                PublishedEdits::capture_for_source(edit.base, &edit.previous, inner, after.source)?;
            Some((edit, edits))
        });
        let (before, edits, duration) = if let Some((edit, edits)) = exact {
            (
                Some((edit.base, edit.previous_view())),
                Some(edits),
                edit.previous.duration_for(edit.base, inner),
            )
        } else {
            let edits = before
                .filter(|before| std::ptr::eq(before.source.as_str(), after.source))
                .map(|_| PublishedEdits::unchanged(after.source));
            (
                before.map(|before| (before.stamp, before.view())),
                edits,
                None,
            )
        };
        PreparedPublication {
            metadata: SnapshotMetadata::capture(
                inner,
                published_score(inner, &inner.project),
                inner.authored.as_ref(),
                duration,
            ),
            before,
            after,
            edits,
        }
    }

    pub(crate) fn prepare_close(
        &self,
        inner: &AppStateInner,
        close: TransactionPublication,
    ) -> Option<PreparedPublication<'_>> {
        if self.stamp != close.before
            || self.transaction_id != Some(close.batch)
            || close.after != DocumentBase::capture(inner)
            || inner.transaction.is_some()
            || self.authored.is_none()
            || inner.authored.is_none()
            || inner.mixer_touch.is_some()
            || !authored::Shared::ptr_eq(&self.source, &inner.dsl_source)
        {
            return None;
        }
        Some(PreparedPublication {
            metadata: SnapshotMetadata::capture(
                inner,
                &inner.project,
                inner.authored.as_ref(),
                None,
            ),
            before: Some((self.stamp, self.view())),
            after: self.view(),
            edits: Some(PublishedEdits::unchanged(&self.source)),
        })
    }

    pub(crate) fn finish_close(&mut self, close: TransactionPublication, dirty: bool) {
        self.stamp = close.after;
        self.transaction_id = None;
        self.dirty = dirty;
        if let Some(doc) = &mut self.authored {
            doc.project.revision = close.after.revision;
        }
    }

    pub(crate) fn reply(
        inner: &AppStateInner,
        before: Option<&Self>,
        edit: Option<&ScopedClipEdit>,
    ) -> EditReply {
        Self::prepare_view(
            inner,
            View {
                authored: inner.authored.as_ref(),
                score: published_score(inner, &inner.project),
                source: &inner.dsl_source,
            },
            before,
            edit,
        )
        .finish()
    }
}

/// An ordinary edit whose one authored owner and byte ranges were verified
/// against the document displaced at publication.
pub(crate) struct ScopedClipEdit {
    base: DocumentBase,
    batch: Option<u64>,
    previous: PreviousDocument,
}

pub(crate) struct CommittingClipReply {
    patch: Box<Patch>,
    before_commit: DocumentBase,
    batch: u64,
    source: authored::Shared<String>,
    duration: Option<f64>,
}

impl ScopedClipEdit {
    fn previous_view(&self) -> View<'_> {
        View {
            authored: self.previous.authored.as_ref(),
            score: &self.previous.project,
            source: &self.previous.source,
        }
    }

    pub(crate) fn capture(
        base: DocumentBase,
        previous: PreviousDocument,
        inner: &AppStateInner,
    ) -> Option<Box<Self>> {
        let (owner, ranges) = inner
            .authored
            .as_ref()?
            .local_edit_from(previous.authored.as_ref()?)?;
        if matches!(owner, authored::EditOwner::Tracks(..))
            || previous.source_edits_for(base, inner)? != ranges
        {
            return None;
        }
        Some(Box::new(Self {
            base,
            batch: inner.transaction.as_ref().map(|batch| batch.id),
            previous,
        }))
    }

    /// Build the wire patch while the source receipt still names the
    /// provisional publication. The terminal writer excludes other edits
    /// until its transaction closes.
    pub(crate) fn stage_commit(
        &self,
        base: DocumentBase,
        inner: &AppStateInner,
    ) -> Option<CommittingClipReply> {
        let batch = inner.transaction.as_ref()?;
        let after = base.after_provisional_edit();
        if self.base != base
            || after != DocumentBase::capture(inner)
            || self.batch != Some(batch.id)
            || !batch.changed
            || inner.mixer_touch.is_some()
        {
            return None;
        }
        let ranges = PublishedEdits::capture(base, &self.previous, inner)?;
        let patch = Patch::diff(
            base,
            self.previous_view(),
            View {
                authored: inner.authored.as_ref(),
                score: &inner.project,
                source: &inner.dsl_source,
            },
            Some(ranges),
        );
        Some(CommittingClipReply {
            patch,
            before_commit: after,
            batch: batch.id,
            source: inner.dsl_source.clone(),
            duration: self.previous.duration_for(base, inner),
        })
    }
}

impl CommittingClipReply {
    pub(crate) fn finish(
        self,
        inner: &AppStateInner,
        publication: TransactionPublication,
    ) -> Option<EditReply> {
        if self.before_commit != publication.before
            || self.batch != publication.batch
            || publication.after != DocumentBase::capture(inner)
            || inner.transaction.is_some()
            || inner.mixer_touch.is_some()
            || !authored::Shared::ptr_eq(&self.source, &inner.dsl_source)
        {
            return None;
        }
        Some(EditReply {
            snapshot: snapshot_projection(
                inner,
                &inner.project,
                inner.authored.as_ref(),
                &inner.dsl_source,
                Some(&self.patch),
                self.duration,
            ),
            edit_patch: Some(self.patch),
        })
    }
}

#[cfg(test)]
mod tests;
