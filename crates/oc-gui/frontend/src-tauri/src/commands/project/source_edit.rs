//! Source changes relative to the exact document publication held by the editor.

use super::{AppStateInner, DocumentBase};
use crate::project_ownership::project_source_limit;
use serde::Deserialize;

use crate::state::clip_document::{
    Candidate, ClipDocument, ClipSession, EditSource, MAX_TEXT_EDITS, SourcePatch as BytePatch,
};
use oc_dsl::authored::{EditOwner, IdentityAnchor};
const INVALID: &str = "Invalid source edit";
pub(super) const STALE: &str = "The document changed. Reload before applying.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcePatch {
    base: DocumentBase,
    source_units: usize,
    // Retained and removed lengths count UTF-16 code units from the last edit.
    #[serde(deserialize_with = "crate::commands::clip_reply::decode_source_edits")]
    edits: Vec<(usize, usize, String)>,
}

pub(super) enum ClipInput {
    Whole(String),
    Relative(EditSource, SourcePatch),
}

impl ClipInput {
    pub(super) fn capture(
        inner: &AppStateInner,
        source: Option<String>,
        patch: Option<SourcePatch>,
    ) -> Result<Self, String> {
        if let Some(patch) = patch {
            if source.is_some() {
                return Err(INVALID.into());
            }
            patch.check(inner)?;
            return Ok(Self::Relative(EditSource::capture(inner), patch));
        }
        source.map(Self::Whole).ok_or_else(|| INVALID.into())
    }

    pub(super) fn prepare(self, previous: &ClipDocument) -> Result<Option<Candidate>, String> {
        let (source, patch) = match self {
            Self::Relative(source, patch) => (source, patch),
            Self::Whole(text) => {
                return Candidate::parse_edit(text, &previous.project)
                    .map(Some)
                    .map_err(|e| e.message);
            }
        };
        let session = previous
            .session
            .as_ref()
            .filter(|s| s.readback(&source).is_some());
        let (changes, _) = patch.ranges(&source, session)?;
        // Check the publication and every supplied coordinate even for an empty edit.
        if session.is_some()
            && changes
                .iter()
                .all(|(range, insert)| source.get(range.clone()) == Some(insert.as_str()))
        {
            return Ok(None);
        }
        if changes.is_empty() {
            return Candidate::parse_edit(source.to_string(), &previous.project)
                .map(Some)
                .map_err(|e| e.message);
        }
        let patch = BytePatch::new(&source, changes).ok_or(INVALID)?;
        Candidate::parse_edit_in_session(
            patch,
            previous,
            &source,
            |reader, owner| {
                // Free typing has no explicit identity anchor. Use the same
                // name pairing as full reconciliation, never force a rename.
                let old = &previous.project;
                let new = reader.project();
                let anchor = match owner {
                    EditOwner::Tracks(..) => return None,
                    EditOwner::Bus(i) => {
                        let (a, b) = (old.buses.get(i)?, new.buses.get(i)?);
                        (a.name == b.name).then_some(IdentityAnchor::Bus(a.id, b.id))
                    }
                    EditOwner::Track(i) => {
                        let (a, b) = (old.tracks.get(i)?, new.tracks.get(i)?);
                        (a.name == b.name).then_some(IdentityAnchor::Track(a.id, b.id))
                    }
                    EditOwner::Clip(i) => {
                        let (a, b) = (old.clips.get(i)?, new.clips.get(i)?);
                        (a.name == b.name).then_some(IdentityAnchor::Clip(a.id, b.id))
                    }
                }?;
                Some((anchor, None))
            },
            |_| Ok(None),
        )
        .map(Some)
        .map_err(|e| e.message)
    }
}

type ByteChanges = Vec<(std::ops::Range<usize>, String)>;

pub(super) fn resolve(
    inner: &AppStateInner,
    source: Option<String>,
    patch: Option<SourcePatch>,
) -> Result<String, String> {
    match (source, patch) {
        (Some(source), None) => Ok(source),
        (None, Some(patch)) => {
            patch.check(inner)?;
            patch.apply(&inner.dsl_source)
        }
        _ => Err(INVALID.into()),
    }
}

impl SourcePatch {
    fn check(&self, inner: &AppStateInner) -> Result<(), String> {
        inner.refuse_in_transaction()?;
        inner.refuse_in_preview()?;
        if !self.base.matches(inner) {
            return Err(STALE.into());
        }
        Ok(())
    }
    fn ranges(
        self,
        before: &str,
        session: Option<&ClipSession>,
    ) -> Result<(ByteChanges, usize), String> {
        if self.edits.len() > MAX_TEXT_EDITS {
            return Err(INVALID.into());
        }
        let limit = project_source_limit();
        let mut cursor = 0;
        let mut units = 0;
        let mut original = before.chars();
        let mut advance = |target: usize| -> Result<usize, String> {
            if let Some((prior, byte)) = session.and_then(|s| s.utf16_cursor(target))
                && prior > units
            {
                units = prior;
                cursor = byte;
                original = before.get(cursor..).ok_or(INVALID)?.chars();
            }
            while units < target {
                let ch = original.next().ok_or(INVALID)?;
                units += ch.len_utf16();
                cursor += ch.len_utf8();
            }
            if units != target {
                return Err(INVALID.into());
            }
            Ok(cursor)
        };
        let mut scans = Vec::with_capacity(self.edits.len());
        let mut end: usize = 0;
        let mut length = before.len();
        for (retain, remove, insert) in self.edits {
            let start = end.checked_add(retain).ok_or(INVALID)?;
            end = start.checked_add(remove).ok_or(INVALID)?;
            let bytes = advance(start)?..advance(end)?;
            length = length
                .checked_sub(bytes.len())
                .and_then(|remaining| remaining.checked_add(insert.len()))
                .ok_or(INVALID)?;
            scans.push((bytes, insert));
        }
        let total = session
            .and_then(|s| s.utf16_at(before, before.len()))
            .unwrap_or_else(|| end + original.map(char::len_utf16).sum::<usize>());
        if total != self.source_units || length > limit {
            return Err(INVALID.into());
        }
        Ok((scans, length))
    }

    fn apply(self, before: &str) -> Result<String, String> {
        let (scans, length) = self.ranges(before, None)?;
        let mut source = String::with_capacity(length);
        let mut cursor = 0;
        for (bytes, insert) in scans {
            source.push_str(&before[cursor..bytes.start]);
            source.push_str(&insert);
            cursor = bytes.end;
        }
        source.push_str(&before[cursor..]);
        Ok(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;

    #[test]
    fn indexed_source_patch_uses_utf16_boundaries_and_the_existing_clip() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let before = format!(
            "// {}\r\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\r\n@clip c\r\n  - voice | preset: p\r\n    @0 C4 q\r\n    @1 D4 q\r\n@track Keys\r\n  clip: c [0 - 1]\r\n",
            "🎼".repeat(4096)
        );
        crate::commands::install_clip_project(
            &mut inner,
            directory.path().join("Input.ocp"),
            Candidate::parse(before.clone()).unwrap(),
            true,
        )
        .unwrap();
        let make = |edits| SourcePatch {
            base: DocumentBase::capture(&inner),
            source_units: before.encode_utf16().count(),
            edits,
        };
        let first = before.find("C4").unwrap();
        let next = first + "C4 ".len();
        let start = before[..first].encode_utf16().count();
        let input = ClipInput::capture(
            &inner,
            None,
            Some(make(vec![
                (start, 1, "E".into()),
                (next - first - 1, 1, "h".into()),
            ])),
        )
        .unwrap();
        let doc = inner.authored.as_ref().unwrap();
        let work = oc_dsl::probe::scope();
        for changes in [vec![], vec![(start, 1, "C".into())]] {
            let noop = ClipInput::capture(&inner, None, Some(make(changes))).unwrap();
            assert!(noop.prepare(doc).unwrap().is_none());
        }
        let mut invalid = make(Vec::new());
        invalid.source_units -= 1;
        let bad = ClipInput::capture(&inner, None, Some(invalid)).unwrap();
        assert!(bad.prepare(doc).is_err());
        assert_eq!(work.parsed_bytes(), 0);
        let new = input.prepare(doc).unwrap().unwrap();
        assert_eq!(new.document.local_edit_from(doc).unwrap().1.len(), 2);
        assert!(work.parsed_bytes() < 256);
        let expected = before.replace("C4 q", "E4 h");
        let cold = Candidate::parse_edit(expected.clone(), &doc.project).unwrap();
        assert_eq!(new.source, expected);
        assert_eq!(new.document.project, cold.document.project);
        assert_eq!(new.prepared_score(), cold.prepared_score());
        // Two adjacent unreferenced note edits allocate fresh event identities
        // cleanly on both the cold reader and the indexed path.
        let both_notes = before.replace("C4", "E4").replace("D4", "F4");
        let cold_both = Candidate::parse_edit(both_notes.clone(), &doc.project).unwrap();
        let second = before.find("D4").unwrap();
        let edit = make(vec![
            (start, 1, "E".into()),
            (second - first - 1, 1, "F".into()),
        ]);
        let indexed_both = ClipInput::capture(&inner, None, Some(edit))
            .unwrap()
            .prepare(doc)
            .unwrap()
            .unwrap();
        assert_eq!(indexed_both.source, both_notes);
        assert_eq!(indexed_both.document.project, cold_both.document.project);
        assert_eq!(indexed_both.prepared_score(), cold_both.prepared_score());
        for invalid in [4, usize::MAX] {
            let bad = ClipInput::capture(&inner, None, Some(make(vec![(invalid, 1, "E".into())])))
                .unwrap();
            assert!(bad.prepare(doc).is_err());
        }
        let mut wrong = make(vec![(start, 1, "E".into())]);
        wrong.source_units += 1;
        assert!(
            ClipInput::capture(&inner, None, Some(wrong))
                .unwrap()
                .prepare(doc)
                .is_err()
        );
        // Duplicate unnamed effects remain ambiguous addressable owners: the
        // indexed path must reject the same edit as the cold reader.
        let fx_before = format!(
            "// {}\r\n@bus b\r\n  effects:\r\n    - compression: ratio=2:1\r\n    - compression: ratio=2:1\r\n",
            "🎼".repeat(64)
        );
        crate::commands::install_clip_project(
            &mut inner,
            directory.path().join("Effects.ocp"),
            Candidate::parse(fx_before.clone()).unwrap(),
            true,
        )
        .unwrap();
        let fx_doc = inner.authored.as_ref().unwrap();
        let second_ratio = fx_before.rfind("2:1").unwrap();
        let mut fx_ambiguous = fx_before.clone();
        fx_ambiguous.replace_range(second_ratio..second_ratio + 3, "4:1");
        let cold_error = Candidate::parse_edit(fx_ambiguous, &fx_doc.project)
            .err()
            .unwrap();
        let fx_start = fx_before[..second_ratio].encode_utf16().count();
        let fx_edit = SourcePatch {
            base: DocumentBase::capture(&inner),
            source_units: fx_before.encode_utf16().count(),
            edits: vec![(fx_start, 3, "4:1".into())],
        };
        let fx_indexed = ClipInput::capture(&inner, None, Some(fx_edit)).unwrap();
        assert_eq!(
            fx_indexed.prepare(fx_doc).err().unwrap(),
            cold_error.message
        );
    }

    #[test]
    fn source_patch_applies_disjoint_utf16_splices_and_rejects_invalid_splits() {
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.dsl_source = "🎹0123456\r\n".into();
        let make_patch = |edits| SourcePatch {
            base: DocumentBase::capture(&inner),
            source_units: inner.dsl_source.encode_utf16().count(),
            edits,
        };
        let edit = make_patch(vec![(2, 1, "ê".into()), (3, 1, "🎻".into())]);
        assert_eq!(resolve(&inner, None, Some(edit)).unwrap(), "🎹ê123🎻56\r\n");
        for edit in [
            (1, 1, String::new()),
            (0, 1, String::new()),
            (3, usize::MAX, String::new()),
            (99, 1, String::new()),
        ] {
            assert!(resolve(&inner, None, Some(make_patch(vec![edit]))).is_err());
        }
    }

    #[test]
    fn score_source_patch_preserves_input_and_rejects_the_old_publication() {
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let opening = "// 🎹 Open\r\n@ocp \"0.1.0\"\n@project \"Demo\"\n  tempo: 120\n";
        let finished = opening.replace("Open", "Review").replace("120", "132");
        super::super::update_dsl_inner(opening.into(), &mut inner).unwrap();
        let base = DocumentBase::capture(&inner);
        let patch = || SourcePatch {
            base,
            source_units: opening.encode_utf16().count(),
            edits: vec![
                ("// 🎹 ".encode_utf16().count(), 4, "Review".into()),
                (
                    "\r\n@ocp \"0.1.0\"\n@project \"Demo\"\n  tempo: ".len(),
                    3,
                    "132".into(),
                ),
            ],
        };
        inner.content_epoch += 1;
        assert_eq!(inner.revision, base.revision);
        assert_eq!(resolve(&inner, None, Some(patch())).unwrap_err(), STALE);
        assert_eq!(inner.dsl_source, opening);
        inner.content_epoch -= 1;

        let text = resolve(&inner, None, Some(patch())).unwrap();
        let (snapshot, _) = super::super::update_dsl_inner(text, &mut inner).unwrap();
        assert_eq!(snapshot.dsl_source, finished);
        assert_eq!(resolve(&inner, None, Some(patch())).unwrap_err(), STALE);
        inner.undo_step().unwrap();
        assert_eq!(inner.project.properties.tempo, 120.0);
    }

    #[test]
    fn a_source_patch_cannot_enter_an_agent_transaction() {
        let state = AppState::new();
        let mut inner = state.lock_inner();
        let patch = SourcePatch {
            base: DocumentBase::capture(&inner),
            source_units: inner.dsl_source.encode_utf16().count(),
            edits: Vec::new(),
        };
        inner
            .begin_transaction("Agent edit".into(), "agent".into())
            .unwrap();
        assert!(patch.base.matches(&inner));
        assert!(resolve(&inner, None, Some(patch)).is_err());
        assert_eq!(
            resolve(&inner, Some("explicit source".into()), None).unwrap(),
            "explicit source"
        );
    }
}
