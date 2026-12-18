//! Reuse diagnostics for edits with unchanged semantic dependencies.
use super::*;
use std::{fmt, ops::Range, sync::Arc};

#[derive(Default)]
pub(super) struct Dependencies {
    pub clock: Option<window::Clock>,
    /// Definitions that charge for checks using each placement's pass clock.
    pub timing: HashSet<ClipId>,
    /// Definitions that contribute to at least one resolved automation stream.
    pub writers: HashSet<ClipId>,
    /// Definitions whose active presence affects an automation or control receiver.
    pub active: HashSet<ClipId>,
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
    /// Reuse this report after editing one placement's timing or mute flag, or
    /// a track header's mute flag (`slot` is `None`). `previous` must be the
    /// snapshot supplying the document for this proof. `next` is its direct
    /// single-declaration refresh. A failed check requires full diagnostics.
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
            || old_row.placements.len() != new_row.placements.len()
        {
            return None;
        }
        let header = |reader: &OwnedEditSession| match slot {
            Some(slot) => reader.placement_header(row, slot).map(|line| line.span),
            None => reader.track_header(row).map(|line| line.span),
        };
        let old_span = header(previous)?;
        let new_span = header(next)?;
        if !contains(old_span, &removed) || !contains(new_span, &inserted) {
            return None;
        }

        match slot {
            Some(slot) => {
                if old_row.muted != new_row.muted {
                    return None;
                }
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
        if old.id != new.id || old.name != new.name || old.authored_length != new.authored_length {
            return None;
        }
        match (&old.content, &new.content) {
            (ClipContent::Sample(a), ClipContent::Sample(b)) => {
                // Scalar playback controls have no semantic consumers outside
                // this declaration. Routing and point ordering are checked by
                // the report, so require their inputs to be identical.
                if a.sample != b.sample
                    || a.mix != b.mix
                    || a.gain_envelope != b.gain_envelope
                    || a.warp != b.warp
                {
                    return None;
                }
            }
            (ClipContent::Instrument(a), ClipContent::Instrument(b)) => {
                if a.step != b.step
                    || a.outputs != b.outputs
                    || a.instruments.len() != b.instruments.len()
                    || self.dependencies.timing.contains(&old.id)
                    || !a
                        .instruments
                        .iter()
                        .zip(&b.instruments)
                        .all(|(a, b)| independent_events(a, b))
                {
                    return None;
                }
                // Re-evaluate note offsets, Follow durations and length hints
                // on this clip. Placement-dependent clocks need all passes.
                for clip in [old, new] {
                    let Extent::Musical(q) = clip.content_extent().ok()? else {
                        return None;
                    };
                    if !q.is_positive() || clip.authored_length.is_some_and(|length| length < q) {
                        return None;
                    }
                }
            }
            _ => return None,
        }
        self.shift_report(next, None)
    }

    fn shift_report<'a>(
        &self,
        next: &'a OwnedEditSession,
        header: Option<(ByteSpan, ByteSpan)>,
    ) -> Option<(Diagnostics<'a>, Self)> {
        let hints = next.warnings();
        if hints.len() > MAX_DIAGNOSTICS {
            return None;
        }
        let (removed, inserted) = next.refreshed_range()?;
        let change = SpanChange {
            text: next.text(),
            removed,
            inserted,
            header,
        };
        let mut findings = self.findings.clone();
        let mut bytes = self.finding_budget;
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
            finding_budget: self.finding_budget,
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
        let timing_changed = !before.pass.start.same_spelling(&after.pass.start)
            || !before.pass.end.same_spelling(&after.pass.end)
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

// Only note events can change here. Unchanged event kinds preserve mixed
// event and drum-map checks. The regular validator owns the pitch bounds.
fn independent_events(old: &InstrumentDefinition, new: &InstrumentDefinition) -> bool {
    let InstrumentDefinition {
        id,
        name,
        preset,
        midi_channel,
        transpose,
        main_mix,
        events,
    } = old;
    if *id != new.id
        || *name != new.name
        || *preset != new.preset
        || *midi_channel != new.midi_channel
        || *transpose != new.transpose
        || *main_mix != new.main_mix
        || events.len() != new.events.len()
    {
        return false;
    }
    let (invalid, outside) = check::pitch_bounds(new);
    !invalid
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
    removed: Range<usize>,
    inserted: Range<usize>,
    header: Option<(ByteSpan, ByteSpan)>,
}

impl SpanChange<'_> {
    fn translate(&self, span: ByteSpan) -> Option<ByteSpan> {
        if let Some((old, new)) = self.header
            && span == old
        {
            return Some(new);
        }
        if span.end() <= self.removed.start {
            return Some(span);
        }
        if span.start() < self.removed.end {
            return None;
        }
        let shift = |at: usize| {
            self.inserted
                .end
                .checked_add(at.checked_sub(self.removed.end)?)
        };
        ByteSpan::checked(self.text, shift(span.start())?, shift(span.end())?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTES: &str = "@preset p | source: builtin\n@clip c\n  - d | preset: p\n    C4 q\n";
    const ROW: &str = "@track t\n  clip: c [0 - 1]\n";
    const WARNING: &str = "@clip advisory | length: q\n  - d | preset: p\n    C4 2q\n";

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
    fn local_clip_checks_preserve_other_warnings_and_refuse_changed_dependencies() {
        let text = format!("{NOTES}{ROW}{WARNING}");
        let reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let prior = proof(&reader);
        for replacement in ["F#5 h", "@1 E4 q", "[C4 E4 G4] h"] {
            let next = replace(&reader, "C4 q", replacement);
            let (report, _) = prior.after_clip_edit(&reader, &next, 0).unwrap();
            assert_report(report, &next);
        }
        for (from, to) in [
            ("preset: p", "preset: unknown"),
            ("C4 q", "rest q"),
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
