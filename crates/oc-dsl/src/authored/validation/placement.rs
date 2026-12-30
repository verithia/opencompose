//! Reuse diagnostics for edits with unchanged semantic dependencies.
use super::*;
use crate::authored::session::same_bus_dependencies;
use std::{fmt, ops::Range, sync::Arc};

mod isolation;

#[derive(Default)]
pub(super) struct Dependencies {
    pub clock: Option<window::Clock>,
    /// Definitions that charge for checks using each placement's pass clock.
    pub timing: HashSet<ClipId>,
    /// Definitions that contribute to at least one resolved automation stream.
    pub writers: HashSet<ClipId>,
    /// Definitions whose active presence affects an automation or control receiver.
    pub active: HashSet<ClipId>,
    pub isolation_blocked: bool,
}

/// Semantic evidence to keep alongside the exact editor snapshot it describes.
/// All proofs use source capabilities, just like [`diagnostics`].
#[derive(Clone)]
pub struct PlacementValidation {
    dependencies: Arc<Dependencies>,
    // Keep findings before combining counts with precision hints. A later
    // spelling can restore a semantic warning omitted from the display.
    findings: Vec<Finding>,
    finding_budget: usize,
}

/// A reader refresh whose sole changed owner matches the checked candidate's
/// canonical text. The old and new owner bytes are written once here.
pub struct ScopedCanonicalEdit<'a> {
    previous: &'a OwnedEditSession,
    next: &'a OwnedEditSession,
    checked: &'a lowering::Checked,
    base: &'a SessionProof,
    owner: EditOwner,
    previous_len: usize,
    next_len: usize,
    equivalent: bool,
}

impl<'a> ScopedCanonicalEdit<'a> {
    pub fn verify(
        previous: &'a OwnedEditSession,
        next: &'a OwnedEditSession,
        checked: &'a lowering::Checked,
        base: &'a SessionProof,
        owner: EditOwner,
    ) -> Option<Self> {
        if !next.refreshed_from(previous, owner) || !checked.covers_subtree(base, owner) {
            return None;
        }
        let aligned = match owner {
            EditOwner::Clip(index) => super::super::write::canonical_automation_splice(
                previous.project(),
                next.project(),
                checked.project(),
                index,
            ),
            _ => None,
        };
        let (previous_len, next_len, equivalent) = match aligned {
            Some(proof) => proof,
            None => {
                let after = canonical_owner(next.project(), owner)?;
                if after != canonical_owner(checked.project(), owner)? {
                    return None;
                }
                let before = canonical_owner(previous.project(), owner)?;
                (before.len(), after.len(), before == after)
            }
        };
        Some(Self {
            previous,
            next,
            checked,
            base,
            owner,
            previous_len,
            next_len,
            equivalent,
        })
    }

    pub fn canonical_len(&self, previous_total: usize) -> Option<usize> {
        previous_total
            .checked_sub(self.previous_len)?
            .checked_add(self.next_len)
    }

    pub fn equivalent(&self) -> bool {
        self.equivalent
    }

    /// After scoped validation and an indexed check for zero placement uses,
    /// compare the exact typed headers against the successfully lowered base.
    /// Dormant detector receivers still read headers and mixes.
    pub fn retains_unplaced_instrument_playback(&self) -> bool {
        let EditOwner::Clip(index) = self.owner else {
            return false;
        };
        self.base.playable
            && self
                .base
                .checked_project()
                .clips
                .get(index)
                .zip(self.checked.project().clips.get(index))
                .is_some_and(|(old, new)| only_instrument_events_changed(old, new))
    }

    /// The editor can retain the installed typed owner only if the target
    /// has the same identities and needs no additional allocation watermark.
    pub fn retains_owner(&self, installed: &Project) -> bool {
        self.equivalent
            && self.checked.last_id() <= installed.identity_high_water
            && same_typed_owner(installed, self.checked.project(), self.owner)
    }
}

fn only_instrument_events_changed(old: &ClipDefinition, new: &ClipDefinition) -> bool {
    if !old.same_header(new) {
        return false;
    }
    let (ClipContent::Instrument(old), ClipContent::Instrument(new)) = (&old.content, &new.content)
    else {
        return false;
    };
    let InstrumentClip {
        step,
        instruments,
        outputs,
    } = old;
    *step == new.step
        && instruments.len() == new.instruments.len()
        && instruments
            .iter()
            .zip(&new.instruments)
            .all(|(a, b)| a.same_header(b))
        && outputs.len() == new.outputs.len()
        && outputs
            .iter()
            .zip(&new.outputs)
            .all(|(a, b)| a.same_spelling(b))
}

fn canonical_owner(project: &Project, owner: EditOwner) -> Option<String> {
    match owner {
        EditOwner::Clip(slot) => serialize_clip(project, slot),
        EditOwner::Track(slot) => serialize_track(project, slot),
        EditOwner::Bus(slot) => serialize_bus(project, slot),
        EditOwner::Tracks(a, b) => {
            let mut rows = serialize_track(project, a).ok()?;
            rows.push_str(&serialize_track(project, b).ok()?);
            return Some(rows);
        }
    }
    .ok()
}

fn same_typed_owner(a: &Project, b: &Project, owner: EditOwner) -> bool {
    fn same<T: PartialEq>(a: &[T], b: &[T], slot: usize) -> bool {
        a.get(slot).zip(b.get(slot)).is_some_and(|(a, b)| a == b)
    }
    match owner {
        EditOwner::Clip(slot) => same(&a.clips, &b.clips, slot),
        EditOwner::Track(slot) => same(&a.tracks, &b.tracks, slot),
        EditOwner::Bus(slot) => same(&a.buses, &b.buses, slot),
        EditOwner::Tracks(first, second) => {
            same(&a.tracks, &b.tracks, first) && same(&a.tracks, &b.tracks, second)
        }
    }
}

impl fmt::Debug for PlacementValidation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlacementValidation")
            .field("findings", &self.findings.len())
            .finish_non_exhaustive()
    }
}

/// Produce the usual diagnostics and retain evidence for independent timeline
/// edits when every semantic check completed without error.
pub fn diagnostics_for_placement_edits<'a>(
    document: &'a Document<'_>,
) -> (Diagnostics<'a>, Option<PlacementValidation>) {
    let caps = Capabilities::default();
    let mut report = Report::new(Some(document), &caps);
    report.placements = Some(Dependencies::default());
    let result = check_document(&document.project, &caps, Some(document), &mut report);
    let finding_budget = report.finding_budget();
    let dependencies = report.placements.take().expect("collecting dependencies");
    let findings = report.finish(result.map(|_| ()));
    let proof = if findings.iter().all(|f| f.severity() == Severity::Warning) {
        Some(PlacementValidation {
            dependencies: Arc::new(dependencies),
            findings: findings.clone(),
            finding_budget,
        })
    } else {
        None
    };
    (combine_diagnostics(&document.warnings, findings), proof)
}

impl PlacementValidation {
    /// Reproduce the diagnostics of the same, unmodified reader. This
    /// includes precision hints and respects the combined warning limit.
    pub fn diagnostics<'a>(&self, reader: &'a OwnedEditSession) -> Diagnostics<'a> {
        combine_diagnostics(reader.warnings(), self.findings.clone())
    }

    /// Keep the report for the preceding reader after the scoped writer has proved
    /// that the declaration's canonical text is unchanged. Refresh parser
    /// hints and fall back if an existing finding intersects the rewritten bytes.
    pub fn after_equivalent_source<'a>(
        &self,
        edit: &ScopedCanonicalEdit<'a>,
    ) -> Option<(Diagnostics<'a>, Self)> {
        if !edit.equivalent
            || !same_typed_owner(edit.previous.project(), edit.next.project(), edit.owner)
        {
            return None;
        }
        self.shift_report(edit.next, None)
    }

    /// Reuse this report after an independent edit to a placement header or
    /// inline instrument, or a track header's mute flag (`slot` is `None`).
    /// `previous` must supply the document for this proof and `next` must be
    /// its direct single-declaration refresh.
    pub fn after_placement_edit<'a>(
        &self,
        previous: &OwnedEditSession,
        next: &'a OwnedEditSession,
        row: usize,
        slot: Option<usize>,
    ) -> Option<(Diagnostics<'a>, Self)> {
        if !next.refreshed_from(previous, EditOwner::Track(row)) {
            return None;
        }
        let (removed, inserted) = next.refreshed_range()?;
        let old_row = previous.project().tracks.get(row)?;
        let new_row = next.project().tracks.get(row)?;
        if old_row.id != new_row.id
            || old_row.name != new_row.name
            || old_row.color != new_row.color
        {
            return None;
        }
        if slot.is_none()
            && ((old_row.muted != new_row.muted && next.sample_row(row))
                || old_row.placements.len() != new_row.placements.len()
                || !contains(previous.track_header(row)?.span, &removed)
                || !contains(next.track_header(row)?.span, &inserted))
        {
            return self.after_sample_row(previous, next, row);
        }
        if old_row.placements.len() != new_row.placements.len() {
            return None;
        }
        let header = |reader: &OwnedEditSession| match slot {
            Some(slot) => reader.placement_header(row, slot).map(|line| line.span),
            None => reader.track_header(row).map(|line| line.span),
        };
        let old_span = header(previous)?;
        let new_span = header(next)?;
        if slot.is_some() && old_row.muted != new_row.muted {
            return None;
        }
        if !contains(old_span, &removed) || !contains(new_span, &inserted) {
            let slot = slot?;
            let before = old_row.placements.get(slot)?;
            let after = new_row.placements.get(slot)?;
            // Both spans must be inside the same inline body. In particular,
            // a splice that changes indentation must stay in the placement
            // after parsing, too. The retained header still owns the pass.
            let in_body = |reader: &OwnedEditSession, span: ByteSpan, change: &Range<usize>| {
                reader
                    .subtree_range(before.id.0)
                    .is_some_and(|body| span.end() < change.start && change.end <= body.end)
            };
            if before.id != after.id
                || old_span.text(previous.text())? != new_span.text(next.text())?
                || !in_body(previous, old_span, &removed)
                || !in_body(next, new_span, &inserted)
            {
                return None;
            }
            let (PlacedContent::Inline(old), PlacedContent::Inline(new)) =
                (&before.content, &after.content)
            else {
                return None;
            };
            if !matches!(old.content, ClipContent::Instrument(_)) {
                return None;
            }
            self.check_clip(old, new)?;
            return self.shift_report(next, None);
        }

        match slot {
            Some(slot) => {
                // An inline definition's properties share the placement
                // header. Keep their spelling as well as their semantics.
                if inline_properties(old_span.text(previous.text())?)
                    != inline_properties(new_span.text(next.text())?)
                {
                    return None;
                }
                self.check_placement(old_row, new_row, slot)?;
            }
            None => {
                if old_row.muted != new_row.muted {
                    for p in old_row.placements.iter().filter(|p| !p.muted) {
                        self.check_mute(clip_id(p)?)?;
                    }
                }
            }
        }

        self.shift_report(next, Some((old_span, new_span)))
    }

    // A cut can create or remove overlap warnings. Replace those for this
    // row only, keeping other findings and the original diagnostic budget.
    fn after_sample_row<'a>(
        &self,
        previous: &OwnedEditSession,
        next: &'a OwnedEditSession,
        row: usize,
    ) -> Option<(Diagnostics<'a>, Self)> {
        if !previous.sample_row(row) || !next.sample_row(row) || !next.unique_track_names() {
            return None;
        }
        let clock = self.dependencies.clock.as_ref()?;
        let track = next.project().tracks.get(row)?;
        let mut windows = Vec::new();
        for p in &track.placements {
            self.check_mute(clip_id(p)?)?;
            let (start, end) = timing::placement_window(clock, p, None)?;
            if !track.muted && !p.muted {
                windows.push((start, end, p.id));
            }
        }
        for p in &previous.project().tracks.get(row)?.placements {
            self.check_mute(clip_id(p)?)?;
        }
        let mut report = Report::new(None, &Capabilities::default());
        check::check_overlaps(&mut windows, &track.name, &mut report, |_, id| {
            next.line_span(id)
        })
        .ok()?;
        let mut retained = self.clone();
        retained.findings.retain(
            |f| !matches!(&f.kind, FindingKind::PlacementOverlap{track: t,..} if t == &track.name),
        );
        let (_, mut proof) = retained.shift_report(next, None)?;
        proof.findings.extend(report.finish(Ok(())));
        if proof.findings.len() > MAX_DIAGNOSTICS {
            return None;
        }
        proof.findings.sort_by_key(|f| f.span.map(ByteSpan::start));
        let mut remaining = proof.finding_budget;
        for finding in &proof.findings {
            report::charge_finding(&mut remaining, finding).ok()?;
        }
        Some((proof.diagnostics(next), proof))
    }

    /// Retain diagnostics when a shared clip moves between two track rows
    /// and its placement has no clock or automation dependencies.
    pub fn after_track_move<'a>(
        &self,
        previous: &OwnedEditSession,
        next: &'a OwnedEditSession,
        first: usize,
        second: usize,
    ) -> Option<(Diagnostics<'a>, Self)> {
        let ((from, from_slot), (to, to_slot)) =
            next.transfer_slots_from(previous, first, second)?;
        let destination = next.project().tracks.get(to)?.placements.get(to_slot)?;
        let PlacedContent::Shared(reference) = &destination.content else {
            return None;
        };
        let id = reference.id?;
        if self.dependencies.timing.contains(&id) {
            return None;
        }
        self.check_mute(id)?;
        timing::placement_window(self.dependencies.clock.as_ref()?, destination, None)?;

        let old_span = previous.placement_header(from, from_slot)?.span;
        let new_span = next.placement_header(to, to_slot)?.span;
        let changes = [next.track_change(first)?, next.track_change(second)?];
        let removed = &changes[usize::from(from == second)].0;
        let inserted = &changes[usize::from(to == second)].1;
        if !(removed.start <= old_span.start()
            && old_span.end() <= removed.end
            && inserted.start <= new_span.start()
            && new_span.end() <= inserted.end)
        {
            return None;
        }
        self.shift_report_through(next, &changes, None, 0)
    }

    /// The parser rechecked the declaration's syntax, limits and local IDs.
    /// Reuse a successful report when its routes, automation receivers and
    /// timing obligations are intact. New or removed warnings require a fresh
    /// report, as do edits that intersect an existing diagnostic.
    pub fn after_clip_edit<'a>(
        &self,
        previous: &OwnedEditSession,
        next: &'a OwnedEditSession,
        index: usize,
    ) -> Option<(Diagnostics<'a>, Self)> {
        if !next.refreshed_from(previous, EditOwner::Clip(index)) {
            return None;
        }
        let old = previous.project().clips.get(index)?;
        let new = next.project().clips.get(index)?;
        self.check_clip(old, new)?;
        self.shift_report(next, None)
    }

    fn check_clip(&self, old: &ClipDefinition, new: &ClipDefinition) -> Option<()> {
        if old.id != new.id || old.name != new.name || old.authored_length != new.authored_length {
            return None;
        }
        match (&old.content, &new.content) {
            (ClipContent::Sample(a), ClipContent::Sample(b)) => {
                // Scalar playback controls have no semantic consumers outside
                // this declaration. Routing and point ordering are checked by
                // the report, so require their inputs to be identical.
                if a.sample != b.sample
                    || !a.mix.same_dependencies(&b.mix)
                    || a.gain_envelope != b.gain_envelope
                    || a.warp != b.warp
                {
                    return None;
                }
            }
            (ClipContent::Instrument(a), ClipContent::Instrument(b)) => {
                if a.step != b.step
                    || a.outputs.len() != b.outputs.len()
                    || !a.outputs.iter().zip(&b.outputs).all(|(a, b)| {
                        a.id == b.id
                            && a.instrument == b.instrument
                            && a.selector == b.selector
                            && a.mix.same_dependencies(&b.mix)
                    })
                    || a.instruments.len() != b.instruments.len()
                    || self.dependencies.timing.contains(&old.id)
                    || !a
                        .instruments
                        .iter()
                        .zip(&b.instruments)
                        .all(|(a, b)| independent_events(a, b, true))
                {
                    return None;
                }
                // Re-evaluate note offsets, Follow durations and length hints
                // on this clip. Placement-dependent clocks need all passes.
                musical_extent(old)?;
                musical_extent(new)?;
            }
            _ => return None,
        }
        Some(())
    }

    /// Reuse the report when one bus changes only scalar mix settings and
    /// leaves its routes, insert chain and all receiver bindings intact.
    pub fn after_bus_edit<'a>(
        &self,
        previous: &OwnedEditSession,
        next: &'a OwnedEditSession,
        index: usize,
    ) -> Option<(Diagnostics<'a>, Self)> {
        if !next.refreshed_from(previous, EditOwner::Bus(index))
            || !same_bus_dependencies(
                previous.project().buses.get(index)?,
                next.project().buses.get(index)?,
            )
        {
            return None;
        }
        self.shift_report(next, None)
    }

    fn shift_report<'a>(
        &self,
        next: &'a OwnedEditSession,
        header: Option<(ByteSpan, ByteSpan)>,
    ) -> Option<(Diagnostics<'a>, Self)> {
        let change = next.refreshed_range()?;
        self.shift_report_through(next, &[change], header, 0)
    }

    fn shift_report_through<'a>(
        &self,
        next: &'a OwnedEditSession,
        changes: &[(Range<usize>, Range<usize>)],
        header: Option<(ByteSpan, ByteSpan)>,
        extra_bytes: usize,
    ) -> Option<(Diagnostics<'a>, Self)> {
        let hints = next.warnings();
        if hints.len() > MAX_DIAGNOSTICS {
            return None;
        }
        let change = SpanChange {
            text: next.text(),
            changes,
            header,
        };
        let mut findings = self.findings.clone();
        let finding_budget = self.finding_budget.checked_sub(extra_bytes)?;
        let mut bytes = finding_budget;
        for finding in &mut findings {
            if let Some(span) = &mut finding.span {
                *span = change.translate(*span)?;
            }
            for span in &mut finding.related {
                *span = change.translate(*span)?;
            }
            // Source offsets can gain decimal digits in the retained report.
            report::charge_finding(&mut bytes, finding).ok()?;
        }
        let proof = Self {
            dependencies: Arc::clone(&self.dependencies),
            findings: findings.clone(),
            finding_budget,
        };
        Some((combine_diagnostics(hints, findings), proof))
    }

    fn check_placement(&self, old: &TrackRow, new: &TrackRow, slot: usize) -> Option<()> {
        let before = old.placements.get(slot)?;
        let after = new.placements.get(slot)?;
        let mut normalized = before.clone();
        normalized.pass = after.pass.clone();
        normalized.offset = after.offset;
        normalized.loop_length = after.loop_length;
        normalized.muted = after.muted;
        if normalized != *after {
            return None;
        }
        let id = clip_id(before)?;
        if !old.muted && before.muted != after.muted {
            self.check_mute(id)?;
        }
        let timing_changed = !before.pass.same_spelling(&after.pass)
            || before.offset != after.offset
            || before.loop_length != after.loop_length;
        if timing_changed {
            if self.dependencies.timing.contains(&id)
                || (!new.muted && !after.muted && self.dependencies.writers.contains(&id))
            {
                return None;
            }
            timing::placement_window(self.dependencies.clock.as_ref()?, after, None)?;
        }
        Some(())
    }

    fn check_mute(&self, id: ClipId) -> Option<()> {
        (!self.dependencies.writers.contains(&id) && !self.dependencies.active.contains(&id))
            .then_some(())
    }
}

// A deleted note can become a rest to retain timing. Keep the mixed-event
// and drum-map checks whenever a pad or controller enters the edit.
fn musical_extent(clip: &ClipDefinition) -> Option<()> {
    let Extent::Musical(q) = clip.content_extent().ok()? else {
        return None;
    };
    (q.is_positive() && clip.authored_length.is_none_or(|length| length >= q)).then_some(())
}

fn independent_events(
    old: &InstrumentDefinition,
    new: &InstrumentDefinition,
    same_identity: bool,
) -> bool {
    let InstrumentDefinition {
        id,
        name,
        preset,
        midi_channel,
        transpose,
        main_mix,
        events,
    } = old;
    if (same_identity && *id != new.id)
        || *name != new.name
        || *preset != new.preset
        || *midi_channel != new.midi_channel
        || *transpose != new.transpose
    {
        return false;
    }
    // Presence of an explicit main mix can enable a main output alongside
    // separately configured outputs.
    match (main_mix, &new.main_mix) {
        (Some(a), Some(b)) if a.same_dependencies(b) => (),
        (None, None) => (),
        _ => return false,
    }
    let (invalid, outside) = check::pitch_bounds(new);
    if invalid {
        return false;
    }
    if events
        .iter()
        .all(|e| matches!(e.kind, EventKind::Notes { .. } | EventKind::Rest { .. }))
    {
        return new.events.iter().all(|e| match &e.kind {
            EventKind::Notes { pitches, .. } => !pitches.iter().any(&outside),
            EventKind::Rest { .. } => true,
            _ => false,
        });
    }
    same_identity
        && events.len() == new.events.len()
        && events.iter().zip(&new.events).all(|(a, b)| {
            a.id == b.id
                && match (&a.kind, &b.kind) {
                    (EventKind::Notes { .. }, EventKind::Notes { pitches, .. }) => {
                        !pitches.iter().any(&outside)
                    }
                    _ => a == b,
                }
        })
}

fn clip_id(placement: &Placement) -> Option<ClipId> {
    match &placement.content {
        PlacedContent::Shared(reference) => reference.id,
        PlacedContent::Inline(clip) => Some(clip.id),
    }
}

fn inline_properties(header: &str) -> Option<&str> {
    syntax::split(header, '|').get(1).copied()
}

fn contains(span: ByteSpan, range: &Range<usize>) -> bool {
    span.start() <= range.start && range.end <= span.end()
}

struct SpanChange<'a> {
    text: &'a str,
    changes: &'a [(Range<usize>, Range<usize>)],
    header: Option<(ByteSpan, ByteSpan)>,
}

impl SpanChange<'_> {
    fn translate(&self, span: ByteSpan) -> Option<ByteSpan> {
        if let Some((old, new)) = self.header
            && span == old
        {
            return Some(new);
        }
        let mut preceding = None;
        for (removed, inserted) in self.changes {
            if span.end() <= removed.start {
                break;
            }
            if span.start() < removed.end {
                return None;
            }
            preceding = Some((removed.end, inserted.end));
        }
        let Some((old_end, new_end)) = preceding else {
            return Some(span);
        };
        let shift = |at: usize| new_end.checked_add(at.checked_sub(old_end)?);
        ByteSpan::checked(self.text, shift(span.start())?, shift(span.end())?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTES: &str = "@preset p | source: builtin\n@clip c\n  - d | preset: p\n    @0 C4 q\n";
    const ROW: &str = "@track t\n  clip: c [0 - 1]\n";
    const WARNING: &str = "@clip advisory | length: q\n  - d | preset: p\n    @0 C4 2q\n";

    fn proof(reader: &OwnedEditSession) -> PlacementValidation {
        let document = reader.document(reader.text()).unwrap();
        let (report, proof) = diagnostics_for_placement_edits(&document);
        proof.unwrap_or_else(|| panic!("{:?}", report.findings))
    }

    fn replace(reader: &OwnedEditSession, from: &str, to: &str) -> OwnedEditSession {
        let start = reader.text().find(from).unwrap();
        reader
            .refresh_splice(start..start + from.len(), to)
            .unwrap()
    }

    fn assert_report(report: Diagnostics<'_>, reader: &OwnedEditSession) {
        let reference = parse_document(reader.text()).unwrap();
        let expected = diagnostics(&reference);
        assert_eq!(report.findings, expected.findings);
        assert_eq!(report.hints, expected.hints);
        assert_eq!(report.mixed_summary, expected.mixed_summary);
    }

    #[test]
    fn a_scoped_semantic_change_cannot_rebase_the_report_as_formatting() {
        let text = format!("{NOTES}{ROW}{WARNING}");
        let previous = OwnedEditSession::open(&text, Default::default()).unwrap();
        let base = lowering::Checked::new(previous.project().clone())
            .unwrap()
            .proof();
        let report = proof(&previous);
        for (replacement, equivalent) in [("C4  q", true), ("D4 q", false)] {
            let next = replace(&previous, "C4 q", replacement);
            let checked = lowering::Checked::new(next.project().clone()).unwrap();
            let edit =
                ScopedCanonicalEdit::verify(&previous, &next, &checked, &base, EditOwner::Clip(0))
                    .unwrap();
            assert_eq!(edit.equivalent(), equivalent);
            let updated = report.after_equivalent_source(&edit);
            assert_eq!(updated.is_some(), equivalent);
            if let Some((updated, _)) = updated {
                assert_report(updated, &next);
            }
        }
    }

    #[test]
    fn scoped_point_replacement_verifies_with_one_complete_owner_render() {
        let mut text =
            String::from("@master | vol: -1dB\n@clip gain | automation: master.vol, length: 8q\n");
        text.push_str(&"  @1/256q -3dB\n".repeat(256));
        text.push_str("  @2q -6dB curve=smooth\n@track lead\n  clip: gain [0 - 8]\n");
        let previous = OwnedEditSession::open(&text, Default::default()).unwrap();
        let base = lowering::Checked::new(previous.project().clone())
            .unwrap()
            .proof();
        let original_len = serialize(previous.project()).len();
        let owner = EditOwner::Clip(0);
        for (replacement, is_equivalent) in [("  -6dB", true), ("-12.25dB", false)] {
            let next = replace(&previous, "-6dB", replacement);
            let checked =
                lowering::Checked::from_subtree(next.project().clone(), &base, owner).unwrap();
            let next_len = serialize(next.project()).len();
            let work = crate::probe::Scope::new();
            let result =
                ScopedCanonicalEdit::verify(&previous, &next, &checked, &base, owner).unwrap();
            assert_eq!(
                work.work(crate::probe::Stage::CanonicalClip),
                usize::from(crate::probe::ENABLED)
            );
            assert_eq!(result.canonical_len(original_len), Some(next_len));
            assert_eq!(result.equivalent(), is_equivalent);
        }

        let header_edit = replace(&previous, "length: 8q", "length: 16q");
        let checked =
            lowering::Checked::from_subtree(header_edit.project().clone(), &base, owner).unwrap();
        let expected_len = serialize(header_edit.project()).len();
        {
            let work = crate::probe::Scope::new();
            let result =
                ScopedCanonicalEdit::verify(&previous, &header_edit, &checked, &base, owner)
                    .unwrap();
            assert_eq!(
                work.work(crate::probe::Stage::CanonicalClip),
                3 * usize::from(crate::probe::ENABLED)
            );
            assert_eq!(result.canonical_len(original_len), Some(expected_len));
            assert!(!result.equivalent());
        }

        // A semantic equality alias cannot cause the canonical check to
        // accept the wrong value from a checked typed candidate.
        let next = replace(&previous, "-6dB", "0dB");
        let wrong = replace(&previous, "-6dB", "-0dB");
        let checked =
            lowering::Checked::from_subtree(wrong.project().clone(), &base, owner).unwrap();
        assert!(ScopedCanonicalEdit::verify(&previous, &next, &checked, &base, owner).is_none());
    }

    #[test]
    fn local_clip_checks_preserve_other_warnings_and_refuse_changed_dependencies() {
        let text = format!("{NOTES}{ROW}{WARNING}");
        let reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let prior = proof(&reader);
        for replacement in [
            "@0 F#5 h",
            "@1 E4 q",
            "@0 [C4 E4 G4] h",
            "@0 C4 q\n    @1 D4 q",
            "@0 rest q",
        ] {
            let next = replace(&reader, "@0 C4 q", replacement);
            let (report, _) = prior.after_clip_edit(&reader, &next, 0).unwrap();
            assert_report(report, &next);
        }
        for (from, to) in [
            ("preset: p", "preset: unknown"),
            ("C4 q", "kick q"),
            ("@clip c", "@clip c | length: 8th"),
        ] {
            let next = replace(&reader, from, to);
            assert!(prior.after_clip_edit(&reader, &next, 0).is_none());
        }
        let text = NOTES.replace("preset: p", "preset: p, transpose: 12st");
        let reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let next = replace(&reader, "C4", "C9");
        assert!(proof(&reader).after_clip_edit(&reader, &next, 0).is_none());
    }

    #[test]
    fn shared_instrument_checks_reuse_the_report_only_inside_the_selected_body() {
        let text = format!(
            r#"@preset p | source: builtin
@clip take
  - v | preset: p, transpose: 12st
    @0 C4 q

@clip other
  - v | preset: p
    @0 G4 q

@track t
  clip: take [0 - 1]
  clip: other [1 - 2]
{}"#,
            WARNING
        );
        let previous = OwnedEditSession::open(&text, Default::default()).unwrap();
        let proof = proof(&previous);
        let next = replace(&previous, "C4 q", "[D4 F4] q");
        let counted = crate::probe::scope();
        let (report, _) = proof.after_clip_edit(&previous, &next, 0).unwrap();
        assert_eq!(counted.counts().validations, 0);
        assert_report(report, &next);
        assert!(
            proof
                .after_placement_edit(&previous, &next, 0, None)
                .is_none()
        );
        assert!(proof.after_clip_edit(&previous, &next, 1).is_none());
        let independent = OwnedEditSession::open(&text, Default::default()).unwrap();
        assert!(proof.after_clip_edit(&independent, &next, 0).is_none());

        for (from, to) in [
            ("C4 q", "C9 q"),
            ("preset: p, transpose", "preset: missing, transpose"),
        ] {
            let next = replace(&previous, from, to);
            assert!(proof.after_clip_edit(&previous, &next, 0).is_none());
            let cold = parse_document(next.text()).unwrap();
            assert!(
                diagnostics(&cold)
                    .findings
                    .iter()
                    .any(|finding| finding.severity() == Severity::Error)
            );
        }
    }

    #[test]
    fn independent_output_levels_reuse_validation_until_a_route_changes() {
        let text = NOTES.replace(
            "preset: p",
            "preset: p, vol: -6dB, routes: [bus(room): {level: -12dB, pan: 0.1}]",
        );
        let text = format!("{text}@bus room\n@bus other\n{WARNING}");
        let mut reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let mut proof = proof(&reader);
        for (from, to) in [
            ("vol: -6dB", "vol: -4dB"),
            ("-12dB", "-7dB"),
            ("0.1", "0.25"),
        ] {
            let next = replace(&reader, from, to);
            let counted = crate::probe::scope();
            let (report, updated) = proof.after_clip_edit(&reader, &next, 0).unwrap();
            assert_eq!(counted.counts().validations, 0);
            assert_report(report, &next);
            reader = next;
            proof = updated;
        }
        let next = replace(&reader, "bus(room)", "bus(other)");
        assert!(proof.after_clip_edit(&reader, &next, 0).is_none());
    }

    #[test]
    fn independent_bus_levels_reuse_reader_and_proofs_until_a_route_changes() {
        let text = format!(
            "{NOTES}@bus utility | vol: -6dB, routes: [bus(room): -12dB]\n\
             @bus room\n@bus other\n{WARNING}"
        );
        let mut reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let mut proof = proof(&reader);
        for (from, to) in [("vol: -6dB", "vol: -2dB"), ("-12dB", "-7dB")] {
            let next = replace(&reader, from, to);
            let Some(EditOwner::Bus(0)) = next.refreshed_owner() else {
                panic!("expected a bus refresh");
            };
            assert!(next.bus_block(0).unwrap().text.starts_with("@bus utility"));
            let fragment = serialize_bus(next.project(), 0).unwrap();
            assert_eq!(
                serialize_bus(&parse(&fragment).unwrap(), 0).unwrap(),
                fragment
            );
            let session = SessionProof::new(reader.project()).unwrap();
            let counted = crate::probe::scope();
            let checked = lowering::Checked::from_bus_edit(next.project().clone(), &session, 0)
                .expect("the bus keeps its identities");
            let (report, updated) = proof.after_bus_edit(&reader, &next, 0).unwrap();
            assert_eq!(counted.counts().identity_walks, 0);
            assert_eq!(counted.counts().validations, 0);
            assert_eq!(
                checked.last_id(),
                session.last_id_for(reader.project()).unwrap()
            );
            assert_report(report, &next);
            reader = next;
            proof = updated;
        }
        let changed = replace(&reader, "bus(room)", "bus(other)");
        let session = SessionProof::new(reader.project()).unwrap();
        assert!(lowering::Checked::from_bus_edit(changed.project().clone(), &session, 0).is_err());
        assert!(proof.after_bus_edit(&reader, &changed, 0).is_none());
        let at = reader.text().find("@bus utility").unwrap();
        assert!(
            reader
                .refresh_splice(at..at + "@bus utility".len(), "@bus renamed")
                .is_none()
        );
    }

    #[test]
    fn sample_row_refresh_recomputes_only_its_overlaps_and_keeps_line_spans() {
        let one = "  clip: a [0 - 4], name: keep";
        let cut = "  clip: a [0 - 2], name: keep\n  clip: a [1 - 4]";
        let source = format!(
            "{NOTES}@clip a | sample: \"a.wav\"\n@track t\n{one}\n@track u\n  clip: a [0 - 2]\n  clip: a [1 - 3]\n{WARNING}"
        );
        let mut reader = OwnedEditSession::open(&source, Default::default()).unwrap();
        let mut validation = proof(&reader);
        for (before, after, overlaps) in [
            (one, cut, 2),
            ("@track t", "@track t | mute", 1),
            ("@track t | mute", "@track t", 2),
            (cut, one, 1),
        ] {
            let next = replace(&reader, before, after);
            let work = crate::probe::scope();
            let (report, updated) = validation
                .after_placement_edit(&reader, &next, 0, None)
                .unwrap();
            assert_eq!(work.counts().validations, 0);
            drop(work);
            // A cold parser assigns different ordinals after a split. Compare
            // against full diagnostics on this reader's sparse identity table.
            let doc = next.document(next.text()).unwrap();
            let full = diagnostics(&doc);
            assert_eq!(report.findings, full.findings);
            assert_eq!(
                report
                    .findings
                    .iter()
                    .filter(|f| matches!(f.kind, FindingKind::PlacementOverlap { .. }))
                    .count(),
                overlaps
            );
            validation = updated;
            reader = next;
        }
        let start = reader.text().find(one).unwrap();
        assert!(
            reader
                .refresh_splice(start..start + one.len(), &cut.replace("keep", "changed"))
                .is_none()
        );
    }

    #[test]
    fn independent_placement_edits_reuse_warnings_and_validation() {
        let text = format!("// 🎼\n{NOTES}{ROW}{WARNING}@marker m @1.23456").replace('\n', "\r\n");
        let mut reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let mut proof = proof(&reader);
        assert_eq!(proof.findings[0].kind, FindingKind::ShortLength);
        assert!(!reader.warnings().is_empty());

        for (from, to, slot) in [
            ("[0 - 1]", "[12 - 13]", Some(0)),
            ("[12 - 13]", "[12 - 15]", Some(0)),
            ("[12 - 15]", "[12 - 15], mute", Some(0)),
            ("@track t", "@track t | mute", None),
            (", mute", "", Some(0)),
            ("@track t | mute", "@track t", None),
        ] {
            let next = replace(&reader, from, to);
            let counted = crate::probe::scope();
            let (report, updated) = proof.after_placement_edit(&reader, &next, 0, slot).unwrap();
            assert_eq!(counted.counts().validations, 0);
            assert_report(report, &next);
            reader = next;
            proof = updated;
        }
    }

    #[test]
    fn independent_track_moves_translate_warnings_across_both_splices() {
        let first = "  clip: c [0 - 1], name: moving\n";
        let moved = "  clip: c [24 - 28], name: moving\n";
        let left = "  clip: c [1 - 2], name: left_behind\n";
        let last = "  clip: c [2 - 3], name: left_tail\n";
        let right = "  clip: c [2 - 3], name: right_behind\n";
        let between = WARNING.replace("advisory", "between");
        let after = WARNING.replace("advisory", "after");
        let text = format!(
            "{NOTES}{WARNING}@track origin\n{left}{first}{last}{between}@track target | mute\n{right}{after}"
        );
        let mut reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let mut proof = proof(&reader);
        assert_eq!(proof.findings.len(), 3);
        for (from, to, removed, inserted, before) in [
            ((0, 1), (1, 0), first, moved, right),
            ((1, 0), (0, 1), moved, first, last),
        ] {
            let remove_at = reader.text().find(removed).unwrap();
            let insert_at = reader.text().find(before).unwrap();
            let next = reader
                .refresh_track_move(
                    from,
                    to,
                    [
                        (remove_at..remove_at + removed.len(), ""),
                        (insert_at..insert_at, inserted),
                    ],
                )
                .unwrap();
            let independent = OwnedEditSession::open(reader.text(), Default::default()).unwrap();
            assert!(proof.after_track_move(&independent, &next, 0, 1).is_none());
            assert!(proof.after_track_move(&reader, &next, 1, 0).is_none());
            assert!(
                proof
                    .after_placement_edit(&reader, &next, to.0, Some(to.1))
                    .is_none()
            );
            assert_eq!(next.transfer_slots_from(&reader, 0, 1), Some((from, to)));
            let counted = crate::probe::scope();
            let (report, updated) = proof.after_track_move(&reader, &next, 0, 1).unwrap();
            assert_eq!(counted.counts().validations, 0);
            assert_report(report, &next);
            reader = next;
            proof = updated;
        }
        assert_eq!(reader.text(), text);
    }

    #[test]
    fn moving_an_automation_writer_uses_full_diagnostics() {
        let moved = "  clip: lane [0 - 1]\n";
        let before = "  clip: c [1 - 2]\n";
        let text = format!(
            "{NOTES}@clip lane | automation: master.vol\n  @1 30%\n@track origin\n{moved}@track target\n{before}"
        );
        let reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let proof = proof(&reader);
        let remove_at = text.find(moved).unwrap();
        let insert_at = text.find(before).unwrap();
        let next = reader
            .refresh_track_move(
                (0, 0),
                (1, 0),
                [
                    (remove_at..remove_at + moved.len(), ""),
                    (insert_at..insert_at, moved),
                ],
            )
            .unwrap();
        assert!(proof.after_track_move(&reader, &next, 0, 1).is_none());
    }

    #[test]
    fn validation_only_retains_windows_for_active_automation_placements() {
        let project = parse(&format!(
            "{NOTES}@clip lane | automation: master.vol\n  @1 30%\n\
             @track playing\n  clip: c [0 - 1]\n  clip: lane [1 - 2]\n  clip: lane [2 - 3], mute\n\
             @track quiet | mute\n  clip: lane [3 - 4]"
        ))
        .unwrap();
        let caps = Capabilities::default();
        let mut report = Report::new(None, &caps);
        let mut context = Context::new(&project, &caps);
        context.check(&mut report).unwrap();
        assert_eq!(context.automation_lanes.len(), 1);
        assert_eq!(context.automation_placements.len(), 1);
        assert_eq!(
            context.automation_placements[0].placement.id,
            project.tracks[0].placements[1].id
        );
        assert!(context.active.contains(&project.clips[0].id));
        context.automation(&mut report).unwrap();
        assert!(report.finish(Ok(())).is_empty());
    }

    #[test]
    fn placement_changes_that_affect_other_checks_use_full_diagnostics() {
        let writers = "@clip a | automation: master.vol\n  @1 30%\n@clip b | automation: master.vol\n  @1 40%\n@track t\n  clip: a [0 - 1]\n  clip: b [2 - 3]";
        let receiver = format!(
            "{NOTES}@clip a | automation: clip(c).d.mix.vol\n  @1 30%\n@clip b | automation: clip(c).d.mix.vol\n  @1 40%\n@track t\n  clip: c [0 - 1], mute\n  clip: a [0 - 1]\n  clip: b [0 - 1]"
        );
        let elapsed = "@project\n  tempo: 60\n    @2 120\n@clip a | automation: master.vol\n  @1s 10%\n  @1.5q 20%\n@track t\n  clip: a [0 - 4], mute";
        for (source, from, to, slot, code) in [
            (
                writers,
                "[2 - 3]",
                "[0 - 1]",
                1,
                "authored.automation_overlap",
            ),
            (&receiver, ", mute", "", 0, "authored.automation_overlap"),
            (elapsed, "[0 - 4]", "[4 - 8]", 0, "authored.local_position"),
        ] {
            let reader = OwnedEditSession::open(source, Default::default()).unwrap();
            let proof = proof(&reader);
            let next = replace(&reader, from, to);
            assert!(
                proof
                    .after_placement_edit(&reader, &next, 0, Some(slot))
                    .is_none()
            );
            let document = parse_document(next.text()).unwrap();
            assert!(
                diagnostics(&document)
                    .findings
                    .iter()
                    .any(|f| f.code() == code)
            );
        }
    }

    #[test]
    fn shifted_warning_offsets_are_charged_to_the_retained_budget() {
        let text = format!("{NOTES}{ROW}// \n{WARNING}");
        let reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let start = proof(&reader).findings[0].span.unwrap().start();
        let padding = "x".repeat(995 - start);
        let text = format!("{NOTES}{ROW}// {padding}\n{WARNING}");
        let reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let mut proof = proof(&reader);
        assert_eq!(proof.findings[0].span.unwrap().start(), 995);
        proof.finding_budget = serde_json::to_vec(&proof.findings[0]).unwrap().len();
        let next = replace(&reader, "[0 - 1]", "[0 - 1], mute");
        assert!(
            proof
                .after_placement_edit(&reader, &next, 0, Some(0))
                .is_none()
        );
    }
}
