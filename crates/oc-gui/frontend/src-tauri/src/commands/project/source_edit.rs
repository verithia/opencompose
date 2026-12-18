//! Source changes relative to the exact document publication held by the editor.

use super::{AppStateInner, DocumentBase};
use crate::project_ownership::project_source_limit;
use serde::Deserialize;

use crate::state::clip_document::MAX_TEXT_EDITS;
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

pub(super) fn resolve(
    inner: &AppStateInner,
    source: Option<String>,
    patch: Option<SourcePatch>,
) -> Result<String, String> {
    match (source, patch) {
        (Some(source), None) => Ok(source),
        (None, Some(patch)) => {
            inner.refuse_in_transaction()?;
            inner.refuse_in_preview()?;
            if !patch.base.matches(inner) {
                return Err(STALE.into());
            }
            patch.apply(&inner.dsl_source)
        }
        _ => Err(INVALID.into()),
    }
}

impl SourcePatch {
    fn apply(self, before: &str) -> Result<String, String> {
        if self.edits.len() > MAX_TEXT_EDITS {
            return Err(INVALID.into());
        }
        let limit = project_source_limit();
        let mut cursor = 0;
        let mut units = 0;
        let mut original = before.chars();
        let mut advance = |target: usize| -> Result<usize, String> {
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
        if end + original.map(char::len_utf16).sum::<usize>() != self.source_units || length > limit
        {
            return Err(INVALID.into());
        }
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
        let opening = "// 🎹 Open\r\n@project \"Demo\"\n  tempo: 120\n";
        let finished = opening.replace("Open", "Review").replace("120", "132");
        super::super::update_dsl_inner(opening.into(), &mut inner).unwrap();
        let base = DocumentBase::capture(&inner);
        let patch = || SourcePatch {
            base,
            source_units: opening.encode_utf16().count(),
            edits: vec![
                ("// 🎹 ".encode_utf16().count(), 4, "Review".into()),
                ("\r\n@project \"Demo\"\n  tempo: ".len(), 3, "132".into()),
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
