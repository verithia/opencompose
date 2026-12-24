//! Translate source replacements to the UTF-16 offsets used on the wire.
use super::{DocumentBase, View};
use crate::state::{AppStateInner, PreviousDocument, SourceEdit, clip_document::source_edits};
use oc_dsl::authored::EditOwner;
use std::ops::Range;

pub(super) struct PublishedEdits<'a> {
    before: &'a str,
    after: &'a str,
    ranges: &'a [SourceEdit],
}

pub(super) struct BoundEdits<'a> {
    ranges: &'a [SourceEdit],
    pub(super) owner: Option<EditOwner>,
}

impl<'a> PublishedEdits<'a> {
    pub(super) fn unchanged(source: &'a str) -> Self {
        Self {
            before: source,
            after: source,
            ranges: &[],
        }
    }

    pub(super) fn capture(
        base: DocumentBase,
        before: &'a PreviousDocument,
        after: &'a AppStateInner,
    ) -> Option<Self> {
        Self::capture_for_source(base, before, after, &after.dsl_source)
    }

    pub(super) fn capture_for_source(
        base: DocumentBase,
        before: &'a PreviousDocument,
        after: &AppStateInner,
        source: &'a str,
    ) -> Option<Self> {
        if !std::ptr::eq(source, after.dsl_source.as_str()) {
            return None;
        }
        Some(Self {
            before: &before.source,
            after: source,
            ranges: before.source_edits_for(base, after)?,
        })
    }

    pub(super) fn bind(self, before: &View<'_>, after: &View<'_>) -> Option<BoundEdits<'a>> {
        // The state receipt covers these exact source buffers. Caller-owned
        // snapshots may contain different bytes even at the same revision.
        if !std::ptr::eq(self.before, before.source) || !std::ptr::eq(self.after, after.source) {
            return None;
        }
        let owner = before.authored.zip(after.authored).and_then(|(old, new)| {
            if let Some((owner, ranges)) = new.local_edit_from(old) {
                return (ranges == self.ranges).then_some(owner);
            }
            // Returning to a batch base restores the original reader.
            let (owner, inverse) = old.local_edit_from(new)?;
            inverse
                .iter()
                .map(|(old, new)| (new, old))
                .eq(self.ranges.iter().map(|(old, new)| (old, new)))
                .then_some(owner)
        });
        Some(BoundEdits {
            ranges: self.ranges,
            owner,
        })
    }
}

pub(in crate::commands) struct TextPatch {
    pub(super) edits: Vec<(usize, usize, String)>,
    pub(super) prefix: usize,
    pub(super) suffix: usize,
    pub(super) source: Range<usize>,
}

impl TextPatch {
    pub(in crate::commands) fn score(
        project: &oc_dsl::ast::Project,
        before: &str,
        after: &str,
    ) -> Self {
        Self::between(
            &View {
                authored: None,
                score: project,
                source: before,
            },
            &View {
                authored: None,
                score: project,
                source: after,
            },
            None,
        )
    }

    pub(in crate::commands) fn score_fragments(edits: Vec<(usize, usize, String)>) -> Self {
        Self {
            edits,
            prefix: 0,
            suffix: 0,
            source: 0..0,
        }
    }
    pub(super) fn between(
        before: &View<'_>,
        after: &View<'_>,
        published: Option<BoundEdits<'_>>,
    ) -> Self {
        if let Some(BoundEdits { ranges, owner }) = published {
            // Only a verified local owner ties these reader indices to the
            // published ranges. An unchanged source can also reuse its index.
            if (owner.is_some() || ranges.is_empty() && std::ptr::eq(before.source, after.source))
                && let Some(indexed) = Self::encode(
                    before,
                    after,
                    ranges,
                    indexed_units,
                    matches!(owner, Some(EditOwner::Tracks(..))),
                )
            {
                return indexed;
            }
            if let Some(scanned) = Self::encode(before, after, ranges, scanned_units, false) {
                return scanned;
            }
        }
        let ranges = source_edits(before.source, after.source);
        Self::encode(before, after, &ranges, scanned_units, false)
            .expect("UTF-8 source edit boundaries")
    }

    fn encode(
        before: &View<'_>,
        after: &View<'_>,
        ranges: &[SourceEdit],
        units: impl Fn(&View<'_>, Range<usize>) -> Option<usize>,
        separate_blocks: bool,
    ) -> Option<Self> {
        let mut edits = Vec::new();
        let source = match ranges {
            [] => after.source.len()..after.source.len(),
            [(_, added)] => {
                after.source.get(added.clone())?;
                added.clone()
            }
            _ => {
                let mut prev = 0;
                for (index, (old, new)) in ranges.iter().enumerate() {
                    // A transfer can cross arbitrarily many unrelated declarations.
                    // Within one declaration, count the short gaps once in order.
                    let retained = if index == 0 || separate_blocks {
                        units(before, prev..old.start)?
                    } else {
                        scanned_units(before, prev..old.start)?
                    };
                    edits.push((
                        retained,
                        scanned_units(before, old.clone())?,
                        after.source.get(new.clone())?.to_owned(),
                    ));
                    prev = old.end;
                }
                return Some(Self {
                    edits,
                    prefix: 0,
                    suffix: 0,
                    source: 0..0,
                });
            }
        };
        Some(Self {
            edits,
            prefix: units(after, 0..source.start)?,
            suffix: units(after, source.end..after.source.len())?,
            source,
        })
    }
}

fn scanned_units(view: &View<'_>, range: Range<usize>) -> Option<usize> {
    Some(view.source.get(range)?.encode_utf16().count())
}

fn indexed_units(view: &View<'_>, range: Range<usize>) -> Option<usize> {
    let session = view.authored?.session.as_ref()?;
    let start = session.utf16_at(view.source, range.start)?;
    let end = session.utf16_at(view.source, range.end)?;
    end.checked_sub(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::clip_reply::EditReply;
    use crate::state::{
        AppState, UndoEdit, UndoScope,
        clip_document::{Candidate, SourcePatch},
    };

    const SONG: &str = concat!(
        "// Before 🎼\r\n",
        "@preset keys | source: builtin, plugin: \"builtin.open_synth\"\r\n",
        "@clip line\r\n  - voice | preset: keys\r\n    C4 q\r\n",
        "@track row\r\n",
        "  clip: line [0 - 1], name: first, mute // first 🎺\r\n",
        "  clip: line [1 - 2], name: second // second 🎸\r\n",
        "@marker Chorus @2:1 // After 🎹\r\n",
    );

    fn apply(patch: &TextPatch, previous: &str, current: &str) -> String {
        let previous: Vec<_> = previous.encode_utf16().collect();
        let mut next = Vec::new();
        if patch.edits.is_empty() {
            next.extend_from_slice(&previous[..patch.prefix]);
            next.extend(current[patch.source.clone()].encode_utf16());
            next.extend_from_slice(&previous[previous.len() - patch.suffix..]);
        } else {
            let mut pos = 0;
            for (keep, remove, insert) in &patch.edits {
                next.extend_from_slice(&previous[pos..pos + keep]);
                next.extend(insert.encode_utf16());
                pos += keep + remove;
            }
            next.extend_from_slice(&previous[pos..]);
        }
        String::from_utf16(&next).unwrap()
    }

    #[test]
    fn published_local_source_edits_index_utf16_and_unbound_views_fall_back() {
        for disjoint in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let state = AppState::new();
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            crate::commands::install_clip_project(
                &mut inner,
                dir.path().join("Source.ocp"),
                Candidate::parse(SONG.into()).unwrap(),
                true,
            )
            .unwrap();
            let base = DocumentBase::capture(&inner);
            let unchanged = EditReply::published(base, None, &inner);
            let wire = unchanged.edit_patch.unwrap();
            assert_eq!(wire.prefix, SONG.encode_utf16().count());
            assert!(wire.source.is_empty() && wire.text_edits.is_empty());
            let current = inner.authored.as_ref().unwrap();
            let mut project = current.project.clone();
            let row = project.tracks[0].make_mut();
            row.placements[0].muted = false;
            let at = SONG.find(", mute").unwrap();
            let mut changes = vec![(at..at + ", mute".len(), String::new())];
            if disjoint {
                row.placements[1].muted = true;
                let at = SONG.find("name: second").unwrap() + "name: second".len();
                changes.push((at..at, ", mute".into()));
            }
            let patch = SourcePatch::new(SONG, changes).unwrap();
            let next = Candidate::from_subtree(
                &project,
                current.session.as_ref().unwrap(),
                &patch,
                oc_dsl::authored::EditOwner::Track(0),
                (!disjoint).then_some(0),
            )
            .unwrap()
            .unwrap();
            let previous = inner
                .commit_clip(
                    next,
                    UndoEdit::new("Source edit", UndoScope::Project),
                    base.revision,
                    None,
                )
                .unwrap()
                .unwrap();
            let before = View {
                authored: previous.authored.as_ref(),
                score: previous.score_for(base, &inner).unwrap(),
                source: &previous.source,
            };
            let after = View {
                authored: inner.authored.as_ref(),
                score: &inner.project,
                source: &inner.dsl_source,
            };
            let receipt = || PublishedEdits::capture(base, &previous, &inner).unwrap();
            let bound = receipt().bind(&before, &after).unwrap();
            assert_eq!(bound.owner, Some(EditOwner::Track(0)));
            assert_eq!(bound.ranges.len(), if disjoint { 2 } else { 1 });
            let indexed =
                TextPatch::encode(&before, &after, bound.ranges, indexed_units, false).unwrap();
            assert_eq!(apply(&indexed, before.source, after.source), after.source);
            let reply = EditReply::published(base, Some(&previous), &inner);
            let wire = reply.edit_patch.as_ref().unwrap();
            assert_eq!(wire.prefix, indexed.prefix);
            assert_eq!(wire.suffix, indexed.suffix);
            assert_eq!(wire.source, indexed.source);
            assert_eq!(wire.text_edits, indexed.edits);

            let other = before.source.replacen('🎼', "abcd", 1);
            assert_eq!(other.len(), before.source.len());
            let detached = View {
                source: &other,
                ..before
            };
            let unbound = receipt().bind(&detached, &after);
            assert!(unbound.is_none());
            let cold = TextPatch::between(&detached, &after, unbound);
            assert_eq!(apply(&cold, detached.source, after.source), after.source);

            // The source buffers alone cannot prove that these are the
            // reader's ranges, even when the reader proves the owner.
            let forged = PublishedEdits {
                ranges: &[(0..0, 0..usize::MAX)],
                ..receipt()
            }
            .bind(&before, &after)
            .unwrap();
            assert!(forged.owner.is_none());
            let cold = TextPatch::between(&before, &after, Some(forged));
            assert_eq!(apply(&cold, before.source, after.source), after.source);
        }
    }
}
