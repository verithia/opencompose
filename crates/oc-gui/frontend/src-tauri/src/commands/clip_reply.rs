//! A desktop edit can reuse unchanged array slots in the exact snapshot it edited.
//! Full snapshots remain the contract for history, sessions and document replacement.
use super::shared::{DocumentBase, ProjectSnapshot};
use crate::state::{AppStateInner, clip_document::Candidate};
use oc_dsl::{ast::AudioClip, position::Position};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub(super) struct Patch {
    base: DocumentBase,
    authored: Columns,
    score: Columns,
    audio: Slots,
    audio_clips: Vec<AudioClip>,
    // JS slices strings by UTF-16 code unit. Rust slices the new source by byte.
    prefix: usize,
    suffix: usize,
    #[serde(skip)]
    source: std::ops::Range<usize>,
}

#[derive(Debug, Clone, Serialize)]
struct Columns {
    tracks: Slots,
    presets: Slots,
    buses: Slots,
    definitions: Slots,
}

#[derive(Debug, Clone, Serialize)]
struct Slots {
    length: usize,
    changed: Vec<usize>,
}

impl Slots {
    fn between<T: PartialEq>(old: &[T], new: &[T], same_wire: impl Fn(&T, &T) -> bool) -> Self {
        let changed = new
            .iter()
            .enumerate()
            .filter_map(|(i, value)| {
                old.get(i)
                    .is_none_or(|before| before != value || !same_wire(before, value))
                    .then_some(i)
            })
            .collect();
        Self {
            length: new.len(),
            changed,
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

fn common(a: &str, b: &str) -> usize {
    let mut len = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    while !a.is_char_boundary(len) {
        len -= 1;
    }
    len
}

// Musical equivalence can hide a changed spelling or an anchored position
// in a different meter. The editor must see the actual coordinates.
fn same_position(a: &Position, b: &Position) -> bool {
    a.bar == b.bar
        && a.beat == b.beat
        && a.subdivision == b.subdivision
        && a.exact == b.exact
        && a.authored == b.authored
}

impl Patch {
    pub(super) fn capture(inner: &AppStateInner, next: &Candidate) -> Option<Box<Self>> {
        let old = &inner.authored.as_ref()?.project;
        if next.source == inner.dsl_source || inner.transaction.is_some() {
            return None;
        }
        let new = &next.document.project;
        let authored = Columns {
            tracks: Slots::between(&old.tracks, &new.tracks, |a, b| {
                a.placements.iter().zip(&b.placements).all(|(a, b)| {
                    same_position(&a.pass.start, &b.pass.start)
                        && same_position(&a.pass.end, &b.pass.end)
                })
            }),
            presets: Slots::between(&old.presets, &new.presets, |_, _| true),
            buses: Slots::between(&old.buses, &new.buses, |_, _| true),
            definitions: Slots::between(&old.clips, &new.clips, |_, _| true),
        };
        let (a, b) = (&inner.project, &next.score);
        // ProjectWire collects audio globally, independently of track order.
        let audio_after = b.audio_clips();
        let audio = Slots::between(&a.audio_clips(), &audio_after, |a, b| {
            same_position(&a.time_range.start, &b.time_range.start)
                && same_position(&a.time_range.end, &b.time_range.end)
        });
        let audio_clips = audio
            .changed
            .iter()
            .map(|&i| audio_after[i].clone())
            .collect();
        let score = Columns {
            tracks: Slots::between(&a.tracks, &b.tracks, |_, _| true),
            presets: Slots::between(&a.presets, &b.presets, |_, _| true),
            buses: Slots::between(&a.buses, &b.buses, |a, b| {
                a.routes_explicit == b.routes_explicit
            }),
            definitions: Slots::between(&a.patterns, &b.patterns, |_, _| true),
        };
        let (a, b) = (inner.dsl_source.as_str(), next.source.as_str());
        let start = common(a, b);
        let mut tail = a[start..]
            .bytes()
            .rev()
            .zip(b[start..].bytes().rev())
            .take_while(|(x, y)| x == y)
            .count();
        while !b.is_char_boundary(b.len() - tail) || !a.is_char_boundary(a.len() - tail) {
            tail -= 1;
        }
        let end = b.len() - tail;
        Some(Box::new(Self {
            base: DocumentBase::capture(inner),
            authored,
            score,
            audio,
            audio_clips,
            prefix: b[..start].encode_utf16().count(),
            suffix: b[end..].encode_utf16().count(),
            source: start..end,
        }))
    }
}

#[derive(Debug, Serialize)]
pub struct EditReply {
    #[serde(flatten)]
    snapshot: ProjectSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    edit_patch: Option<Box<Patch>>,
}

impl From<ProjectSnapshot> for EditReply {
    fn from(mut snapshot: ProjectSnapshot) -> Self {
        let patch = snapshot.edit_patch.take();
        if let (Some(p), Some(document)) = (&patch, &mut snapshot.authored) {
            let authored = &mut document.project;
            p.authored.tracks.take(&mut authored.tracks);
            p.authored.presets.take(&mut authored.presets);
            p.authored.buses.take(&mut authored.buses);
            p.authored.definitions.take(&mut authored.clips);
            let score = &mut snapshot.project;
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
        }
    }
}
