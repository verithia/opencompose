//! A desktop edit can reuse unchanged array slots in the exact snapshot it edited.
//! Only the desktop wire adapter thins a document. Replacements stay self-contained.
use super::shared::{DocumentBase, ProjectSnapshot};
use crate::state::clip_document::{Issue, same_clip, same_placement};
use oc_dsl::{ast::AudioClip, authored::Shared};
use serde::Serialize;
use std::{collections::HashMap, hash::Hash};

mod baseline;
mod borrowed;
mod children;
mod coordinates;
mod headers;
pub(super) mod source;
mod transport;
pub(crate) use baseline::{PublicationBase, ScopedClipEdit};
pub(super) use transport::decode_source_edits;

fn automation_clip_change(
    a: &Shared<oc_dsl::authored::ClipDefinition>,
    b: &Shared<oc_dsl::authored::ClipDefinition>,
) -> Option<Option<children::Change>> {
    children::automation::clip(a, b).or_else(|| children::serialized(a, b))
}

fn same_clip_wire(
    a: &Shared<oc_dsl::authored::ClipDefinition>,
    b: &Shared<oc_dsl::authored::ClipDefinition>,
) -> bool {
    use oc_dsl::authored::ClipContent::Automation;
    Shared::ptr_eq(a, b)
        || if matches!((&a.content, &b.content), (Automation(_), Automation(_))) {
            children::automation::same_clip(a, b)
        } else {
            same_clip(a, b)
        }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Patch {
    base: DocumentBase,
    authored: Option<Columns>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    reuse_dormant: bool,
    // Patches are indexed by the destination track, before its outer slots are thinned.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    placements: Vec<(usize, Slots)>,
    score: Columns,
    audio: Slots,
    audio_clips: Vec<AudioClip>,
    // JS slices strings by UTF-16 code unit. Rust slices the new source by byte.
    // Multiple nonadjacent changes use (retained units, removed units, inserted text).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    text_edits: Vec<(usize, usize, String)>,
    prefix: usize,
    suffix: usize,
    #[serde(skip)]
    pub(super) source: std::ops::Range<usize>,
}

#[derive(Debug, Clone, Serialize)]
struct Columns {
    #[serde(skip_serializing_if = "headers::Headers::is_empty")]
    headers: headers::Headers,
    tracks: Slots,
    presets: Slots,
    buses: Slots,
    definitions: Slots,
}

#[derive(Debug, Clone, Serialize)]
struct Slots {
    length: usize,
    changed: Vec<usize>,
    /// Contiguous runs (old start, new start, count) displaced by inserts or removals.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    shifted: Vec<(usize, usize, usize)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    edits: Vec<children::Edit>,
}

impl Slots {
    fn unchanged(length: usize) -> Self {
        Self {
            length,
            changed: vec![],
            shifted: vec![],
            edits: vec![],
        }
    }

    fn between<'a, T: PartialEq, K: Eq + Hash>(
        old: &'a [T],
        new: &'a [T],
        key: impl Fn(&'a T) -> K,
        same_wire: impl Fn(&T, &T) -> bool,
    ) -> Self {
        Self::classify(old, new, key, same_wire, |_, _, _| false)
    }

    fn classify<'a, T: PartialEq, K: Eq + Hash>(
        old: &'a [T],
        new: &'a [T],
        key: impl Fn(&'a T) -> K,
        same_wire: impl Fn(&T, &T) -> bool,
        refine: impl Fn(&mut Self, Option<usize>, usize) -> bool,
    ) -> Self {
        let mut slots = Self::unchanged(new.len());
        // Metadata-only replies borrow both sides from one publication.
        if std::ptr::eq(old, new) {
            return slots;
        }
        let mut positions = None;
        for (to, value) in new.iter().enumerate() {
            let matches = |before: &T| before == value && same_wire(before, value);
            if old.get(to).is_some_and(matches) {
                continue;
            }
            let from = Self::source(old, value, to, &key, &mut positions);
            // A key locates a candidate. Reusing its payload still requires
            // comparing the value and its spelling.
            if let Some(from) = from.filter(|&i| i != to && matches(&old[i])) {
                slots.shift(from, to);
            } else if !refine(&mut slots, from, to) {
                slots.changed.push(to);
            }
        }
        slots
    }

    fn source<'a, T, K: Eq + Hash>(
        old: &'a [T],
        value: &'a T,
        to: usize,
        key: impl Fn(&'a T) -> K,
        positions: &mut Option<HashMap<K, usize>>,
    ) -> Option<usize> {
        let identity = key(value);
        if old.get(to).is_some_and(|before| key(before) == identity) {
            return Some(to);
        }
        positions
            .get_or_insert_with(|| {
                old.iter()
                    .enumerate()
                    .map(|(i, row)| (key(row), i))
                    .collect()
            })
            .get(&identity)
            .copied()
    }

    fn shift(&mut self, from: usize, to: usize) {
        if from == to {
            return;
        }
        match self.shifted.last_mut() {
            Some((src, dst, n)) if *src + *n == from && *dst + *n == to => *n += 1,
            _ => self.shifted.push((from, to, 1)),
        }
    }

    fn take<T>(&self, rows: &mut Vec<T>) {
        let mut changes = self.changed.iter().copied().peekable();
        let mut index = 0;
        rows.retain(|_| {
            let keep = changes.next_if_eq(&index).is_some();
            index += 1;
            keep
        });
    }
}

#[derive(Clone, Copy)]
struct View<'a> {
    authored: Option<&'a crate::state::clip_document::ClipDocument>,
    score: &'a oc_dsl::ast::Project,
    source: &'a str,
}

impl<'a> From<&'a ProjectSnapshot> for View<'a> {
    fn from(snapshot: &'a ProjectSnapshot) -> Self {
        Self {
            authored: snapshot.authored.as_ref(),
            score: &snapshot.project,
            source: &snapshot.dsl_source,
        }
    }
}

impl Patch {
    pub(super) fn unchanged_score(
        base: DocumentBase,
        project: &oc_dsl::ast::Project,
        audio_count: usize,
        source_units: usize,
    ) -> Box<Self> {
        Box::new(Self {
            base,
            authored: None,
            reuse_dormant: false,
            placements: Vec::new(),
            score: Columns {
                headers: headers::Headers::score(project, project),
                tracks: Slots::unchanged(project.tracks.len()),
                presets: Slots::unchanged(project.presets.len()),
                buses: Slots::unchanged(project.buses.len()),
                definitions: Slots::unchanged(project.patterns.len()),
            },
            audio: Slots::unchanged(audio_count),
            audio_clips: Vec::new(),
            prefix: source_units,
            suffix: 0,
            source: 0..0,
            text_edits: Vec::new(),
        })
    }

    pub(super) fn score_automation(
        base: DocumentBase,
        project: &oc_dsl::ast::Project,
        edit: ScoreAutomationPatch,
    ) -> Box<Self> {
        let ScoreAutomationPatch {
            track,
            lane,
            previous_lanes,
            value,
            preset,
            audio_count,
            text,
        } = edit;
        let mut patch = Self::unchanged_score(base, project, audio_count, text.prefix);
        if let Some(index) = preset {
            patch.score.presets.changed.push(index);
        }
        let lane_edit = if lane == previous_lanes {
            children::Change::Splice {
                len: previous_lanes,
                start: lane,
                remove: 0,
                insert: vec![value],
            }
        } else {
            children::Change::Items {
                len: previous_lanes,
                put: vec![(lane, children::Change::Set(value))],
            }
        };
        patch.score.tracks.edits.push(children::Edit::at(
            track,
            children::Change::Fields {
                remove: Vec::new(),
                put: vec![("automation".into(), lane_edit)],
            },
        ));
        patch.suffix = text.suffix;
        patch.source = text.source;
        patch.text_edits = text.edits;
        patch
    }

    pub(super) fn score(
        base: DocumentBase,
        old: &oc_dsl::ast::Project,
        old_source: &str,
        new: &oc_dsl::ast::Project,
        new_source: &str,
    ) -> Option<Box<Self>> {
        Some(Self::diff(
            base,
            View {
                authored: None,
                score: old,
                source: old_source,
            },
            View {
                authored: None,
                score: new,
                source: new_source,
            },
            None,
        ))
    }

    pub(super) fn between(
        base: DocumentBase,
        before: &ProjectSnapshot,
        after: &ProjectSnapshot,
    ) -> Option<Box<Self>> {
        if base != DocumentBase::from_snapshot(before)
            || before.document_start != after.document_start
            || before.workspace_epoch != after.workspace_epoch
            || before.authored.is_some() != after.authored.is_some()
        {
            return None;
        }
        Some(Self::diff(base, before.into(), after.into(), None))
    }

    fn diff(
        base: DocumentBase,
        before: View<'_>,
        after: View<'_>,
        known_source_edits: Option<source::PublishedEdits<'_>>,
    ) -> Box<Self> {
        let source_edits = known_source_edits.and_then(|receipt| receipt.bind(&before, &after));
        let documents = before.authored.zip(after.authored);
        let reuse_dormant = documents.is_some_and(|(old, new)| {
            !old.dormant_hosted_automation.is_empty()
                && old.dormant_hosted_automation == new.dormant_hosted_automation
        });
        let (authored, placements) = if let Some((old, new)) = documents {
            let (old, new) = (&old.project, &new.project);
            let authored = if let Some(owner) = source_edits.as_ref().and_then(|edit| edit.owner) {
                use oc_dsl::authored::EditOwner;
                let mut columns = Columns {
                    headers: headers::Headers::authored(old, new),
                    tracks: Slots::unchanged(new.tracks.len()),
                    presets: Slots::unchanged(new.presets.len()),
                    buses: Slots::unchanged(new.buses.len()),
                    definitions: Slots::unchanged(new.clips.len()),
                };
                match owner {
                    EditOwner::Track(i) => columns.tracks.changed.push(i),
                    EditOwner::Bus(i) => columns.buses.changed.push(i),
                    EditOwner::Tracks(a, b) => columns.tracks.changed.extend([a, b]),
                    EditOwner::Clip(i) => {
                        columns.definitions.changed.push(i);
                        columns.definitions.descend(
                            &old.clips,
                            &new.clips,
                            |c| c.id,
                            automation_clip_change,
                        );
                    }
                }
                columns
            } else {
                Columns {
                    headers: headers::Headers::authored(old, new),
                    tracks: Slots::between(
                        &old.tracks,
                        &new.tracks,
                        |x| x.id,
                        |a, b| {
                            Shared::ptr_eq(a, b)
                                || a.placements
                                    .iter()
                                    .zip(&b.placements)
                                    .all(|(a, b)| same_placement(a, b))
                        },
                    ),
                    presets: Slots::nested(&old.presets, &new.presets, |x| x.id, |_, _| true),
                    buses: Slots::nested(
                        &old.buses,
                        &new.buses,
                        |x| x.id,
                        |a, b| Shared::ptr_eq(a, b) || a.mix.same_spelling(&b.mix),
                    ),
                    definitions: Slots::nested_refining(
                        &old.clips,
                        &new.clips,
                        |x| x.id,
                        same_clip_wire,
                        automation_clip_change,
                    ),
                }
            };
            let mut track_index = None;
            let placements = authored
                .tracks
                .changed
                .iter()
                .filter_map(|&i| {
                    let after = &new.tracks[i];
                    let before = old.tracks.get(i).filter(|t| t.id == after.id).or_else(|| {
                        track_index
                            .get_or_insert_with(|| {
                                old.tracks
                                    .iter()
                                    .map(|t| (t.id, t))
                                    .collect::<HashMap<_, _>>()
                            })
                            .get(&after.id)
                            .copied()
                    })?;
                    if before.placements.is_empty() {
                        return None;
                    }
                    let slots = Slots::nested(
                        &before.placements,
                        &after.placements,
                        |p| p.id,
                        same_placement,
                    );
                    (slots.changed.len() < slots.length).then_some((i, slots))
                })
                .collect();
            (Some(authored), placements)
        } else {
            (None, Vec::new())
        };
        let (a, b) = (before.score, after.score);
        // ProjectWire collects audio globally, independently of track order.
        let (audio, audio_clips) = if std::ptr::eq(a, b) {
            (Slots::unchanged(b.audio_clip_count()), Vec::new())
        } else {
            let audio_after = b.audio_clips();
            let audio = Slots::nested(
                &a.audio_clips(),
                &audio_after,
                |x| x.name.as_str(),
                |a, b| coordinates::audio(a, b),
            );
            let audio_clips = audio
                .changed
                .iter()
                .map(|&i| audio_after[i].clone())
                .collect();
            (audio, audio_clips)
        };
        let score = Columns {
            headers: headers::Headers::score(a, b),
            tracks: Slots::nested(
                &a.tracks,
                &b.tracks,
                |x| x.name.as_str(),
                coordinates::track,
            ),
            presets: Slots::nested(&a.presets, &b.presets, |x| x.name.as_str(), |_, _| true),
            buses: Slots::nested(&a.buses, &b.buses, |x| x.name.as_str(), coordinates::bus),
            definitions: Slots::nested(
                &a.patterns,
                &b.patterns,
                |x| x.name.as_str(),
                coordinates::pattern,
            ),
        };
        let text = source::TextPatch::between(&before, &after, source_edits);
        Box::new(Self {
            base,
            authored,
            reuse_dormant,
            placements,
            score,
            audio,
            audio_clips,
            prefix: text.prefix,
            suffix: text.suffix,
            source: text.source,
            text_edits: text.edits,
        })
    }
}

pub(super) struct ScoreAutomationPatch {
    pub track: usize,
    pub lane: usize,
    pub previous_lanes: usize,
    pub value: serde_json::Value,
    pub preset: Option<usize>,
    pub audio_count: usize,
    pub text: source::TextPatch,
}

#[derive(Debug, Clone)]
pub struct EditReply {
    snapshot: ProjectSnapshot,
    edit_patch: Option<Box<Patch>>,
    warnings: Vec<Issue>,
}

#[derive(Serialize)]
struct PlainEditReply<'a> {
    #[serde(flatten)]
    snapshot: &'a ProjectSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    edit_patch: Option<&'a Patch>,
    #[serde(skip_serializing_if = "<[Issue]>::is_empty")]
    warnings: &'a [Issue],
}

impl Serialize for EditReply {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(patch) = self.edit_patch.as_deref()
            && let Some(packed) = transport::pack(&self.snapshot, patch, &self.warnings)
        {
            return packed.serialize(serializer);
        }
        PlainEditReply {
            snapshot: &self.snapshot,
            edit_patch: self.edit_patch.as_deref(),
            warnings: &self.warnings,
        }
        .serialize(serializer)
    }
}

impl EditReply {
    pub(super) fn with_warnings(mut self, warnings: Vec<Issue>) -> Self {
        self.warnings = warnings;
        self
    }

    pub(super) fn projected_score(
        inner: &crate::state::AppStateInner,
        patch: Box<Patch>,
        duration: Option<f64>,
    ) -> Self {
        let snapshot = super::shared::snapshot_projection(
            inner,
            &inner.project,
            None,
            &inner.dsl_source,
            Some(&patch),
            duration,
        );
        Self {
            snapshot,
            edit_patch: Some(patch),
            warnings: Vec::new(),
        }
    }
}

#[cfg(test)]
impl EditReply {
    pub(crate) fn between(
        base: DocumentBase,
        before: &ProjectSnapshot,
        mut after: ProjectSnapshot,
    ) -> Self {
        after.edit_patch = Patch::between(base, before, &after);
        after.into()
    }
}

impl From<ProjectSnapshot> for EditReply {
    fn from(mut snapshot: ProjectSnapshot) -> Self {
        let patch = snapshot.edit_patch.take();
        if let Some(p) = &patch {
            if let (Some(columns), Some(document)) = (&p.authored, &mut snapshot.authored) {
                document.canonical_digest = None;
                if p.reuse_dormant {
                    document.dormant_hosted_automation.clear();
                }
                let authored = &mut document.project;
                for (row, slots) in &p.placements {
                    slots.take(&mut authored.tracks[*row].make_mut().placements);
                }
                columns.headers.omit_authored(authored);
                columns.tracks.take(&mut authored.tracks);
                columns.presets.take(&mut authored.presets);
                columns.buses.take(&mut authored.buses);
                columns.definitions.take(&mut authored.clips);
            }
            let score = &mut snapshot.project;
            p.score.headers.omit_score(score);
            p.score.tracks.take(&mut score.tracks);
            score.clear_audio_clips();
            p.score.presets.take(&mut score.presets);
            p.score.buses.take(&mut score.buses);
            p.score.definitions.take(&mut score.patterns);
            snapshot.dsl_source = snapshot.dsl_source[p.source.clone()].into();
        }
        Self {
            snapshot,
            edit_patch: patch,
            warnings: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_runs_move_without_resending_payloads() {
        let old = [(1, 7), (2, 8), (3, 9), (4, 10), (5, 11)];
        let new = [(2, 8), (3, 9), (4, 12), (5, 11), (1, 7)];
        let slots = Slots::between(&old, &new, |x| x.0, |_, _| true);
        assert_eq!(slots.shifted, [(1, 0, 2), (4, 3, 1), (0, 4, 1)]);
        let mut payloads = new.to_vec();
        slots.take(&mut payloads);
        assert_eq!(payloads, [(4, 12)]);
    }

    #[test]
    fn displaced_rows_reuse_the_wire_value_even_if_their_private_pool_moves() {
        #[derive(PartialEq, Serialize)]
        struct Row {
            id: u32,
            #[serde(skip)]
            pool: usize,
        }
        let old = [
            Row { id: 1, pool: 0 },
            Row { id: 2, pool: 1 },
            Row { id: 3, pool: 2 },
        ];
        let new = [Row { id: 2, pool: 0 }, Row { id: 3, pool: 2 }];
        let slots = Slots::nested(&old, &new, |row| row.id, |_, _| true);
        assert_eq!(slots.shifted, [(1, 0, 2)]);
        assert!(slots.changed.is_empty() && slots.edits.is_empty());
    }

    #[test]
    fn a_key_match_alone_never_substitutes_for_a_wire_comparison() {
        let old = [(0, 0), (1, 2), (1, 3), (3, 3)];
        let new = [(1, 2), (3, 3)];
        let slots = Slots::between(&old, &new, |x| x.0, |_, b| b.0 != 3);
        assert_eq!(slots.changed, [0, 1]);
        assert!(slots.shifted.is_empty());
    }
}
