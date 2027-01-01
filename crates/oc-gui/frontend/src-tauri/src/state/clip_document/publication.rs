//! Admission and installation of verified clip candidates from edits and history.
use super::{Candidate, ClipDocument, Issue, PlaybackGap, delta, history, source_edits};
use crate::{
    audio::idle_trim::Batch,
    commands::DocumentBase,
    state::{
        AppStateInner, ClipPublication, PreviousDocument, ProjectTransaction, SourceEdit, UndoEdit,
        UndoScope,
    },
};
use oc_dsl::{authored::lowering::ScoreDelta, source_map::SourceLimits};

#[derive(Default)]
pub(super) struct ClipInstallation {
    delta: Option<ScoreDelta>,
    ranges: Option<Vec<SourceEdit>>,
    restores_batch_base: bool,
    idle_trims: Batch,
}

impl ProjectTransaction {
    fn push_clip_step(&mut self, step: Vec<u8>, budget: usize) -> Result<(), String> {
        self.reserve_clip_step(step.len(), budget)?;
        self.clip_steps.push(step);
        Ok(())
    }

    fn reserve_clip_step(&mut self, len: usize, budget: usize) -> Result<(), String> {
        let bytes = self
            .clip_step_bytes
            .checked_add(len)
            .filter(|&bytes| bytes <= budget)
            .ok_or_else(|| "Finish this transaction before making more edits.".to_owned())?;
        // The first step shares the pending row until that row is replaced.
        if let Some(step) = self.clip_steps.last_mut()
            && step.is_empty()
            && let Some(entry) = &mut self.clip_entry
        {
            *step = std::mem::take(&mut entry.forward);
        }
        self.clip_step_bytes = bytes;
        Ok(())
    }

    fn undo_last_clip_step(&mut self) {
        if let Some(step) = self.clip_steps.pop() {
            let len = if step.is_empty() {
                self.clip_entry
                    .as_ref()
                    .map_or(0, |entry| entry.forward.len())
            } else {
                step.len()
            };
            self.clip_step_bytes -= len;
        } else {
            self.clip_undos += 1;
        }
    }
}

impl AppStateInner {
    /// Returning to the base cancels publication, but a previous preparation
    /// is still stale even though the source and revision match again.
    pub(crate) fn clip_batch_edited(&self) -> bool {
        self.transaction
            .as_ref()
            .is_some_and(|batch| batch.base_stamp.content_epoch != self.content_epoch)
    }

    /// Publish a structured action only when it introduces no playback gap.
    /// Source edits and recovery can keep unplayable text available for repair.
    pub(crate) fn commit_playable_clip(
        &mut self,
        next: Candidate,
        edit: UndoEdit,
        expected: u64,
        owner: Option<&str>,
        same_gap: impl FnOnce(&PlaybackGap, &PlaybackGap) -> bool,
    ) -> Result<Option<PreviousDocument>, Issue> {
        self.commit_clip_with_policy(next, edit, expected, owner, Some(same_gap))
    }

    fn check_clip_transposition(
        &self,
        next: &Candidate,
        delta: Option<&ScoreDelta>,
    ) -> Result<(), Issue> {
        use oc_engine::stretch::{
            check_transposition_changes, check_transposition_changes_for_tracks,
        };
        let Some(score) = &next.score else {
            return Ok(());
        };
        let transposition = if let Some(delta) = delta.filter(|delta| !delta.global) {
            let dirty: std::collections::HashSet<_> =
                delta.changed.iter().chain(&delta.added).collect();
            if dirty.is_empty() {
                Ok(())
            } else {
                check_transposition_changes_for_tracks(
                    &self.project,
                    score
                        .tracks
                        .iter()
                        .filter(|track| dirty.contains(&track.name)),
                    self.audio.sample_rate,
                )
            }
        } else {
            check_transposition_changes(&self.project, score, self.audio.sample_rate)
        };
        transposition.map_err(|message| Issue::refusal("clip.playback", message))
    }

    fn clip_score_delta(&self, next: &Candidate, idle_trims: &mut Batch) -> Option<ScoreDelta> {
        let current = self.authored.as_ref()?;
        (current.playback_gap.is_none()
            && next.document.playback_gap.is_none()
            && self.mixer_touch.is_none())
        .then(|| {
            next.score
                .as_ref()
                .map_or_else(ScoreDelta::default, |score| {
                    if self.audio.can_warm_idle_trims() {
                        ScoreDelta::between_with_preset_changes(
                            &self.project,
                            score,
                            |track, preset| {
                                idle_trims.consider(track, preset);
                            },
                        )
                    } else {
                        ScoreDelta::between(&self.project, score)
                    }
                })
        })
    }

    fn restore_clip_batch_base(&self, next: &mut Candidate) -> bool {
        let Some(batch) = &self.transaction else {
            return false;
        };
        let Some(base) = &batch.authored else {
            return false;
        };
        if !next
            .document
            .same_source(&next.source, Some(base), &batch.dsl_source)
        {
            return false;
        }
        // History and playback must see the same original identities and score
        // when an edit within a batch returns to its starting text.
        let high_water = next.document.project.identity_high_water;
        next.document = base.clone();
        next.document.project.identity_high_water =
            next.document.project.identity_high_water.max(high_water);
        next.source = batch.dsl_source.clone();
        next.score = Some(batch.project.clone());
        true
    }

    pub(crate) fn commit_clip(
        &mut self,
        next: Candidate,
        edit: UndoEdit,
        expected: u64,
        owner: Option<&str>,
    ) -> Result<Option<PreviousDocument>, String> {
        self.commit_clip_with_policy(
            next,
            edit,
            expected,
            owner,
            None::<fn(&PlaybackGap, &PlaybackGap) -> bool>,
        )
        .map_err(|issue| issue.message)
    }

    fn commit_clip_with_policy(
        &mut self,
        mut next: Candidate,
        edit: UndoEdit,
        expected: u64,
        owner: Option<&str>,
        same_gap: Option<impl FnOnce(&PlaybackGap, &PlaybackGap) -> bool>,
    ) -> Result<Option<PreviousDocument>, Issue> {
        let publication = |message| Issue::refusal("clip.publication", message);
        self.refuse_in_preview().map_err(publication)?;
        let current = self
            .authored
            .as_ref()
            .ok_or_else(|| publication("Expected a clip document".into()))?;
        if expected != self.revision {
            return Err(publication("Document revision changed".into()));
        }
        if let Some(batch) = &self.transaction
            && Some(batch.owner.as_str()) != owner
        {
            return Err(publication(
                "Another editor owns the active transaction".into(),
            ));
        }
        oc_dsl::version::check_edit(
            current.project.version.as_deref(),
            next.document.project.version.as_deref(),
        )
        .map_err(|error| Issue::refusal("project.version", error.to_string()))?;
        let retains_score = next
            .check_retained_score(current)
            .map_err(|message| publication(message.into()))?;
        let local = next
            .document
            .local_edit_from(current)
            .map(|(owner, ranges)| (owner, ranges.to_vec()));
        let isolated = next
            .document
            .isolation_edit_from(current)
            .map(|(shape, ranges)| (shape, ranges.to_vec()));
        let unchanged_source =
            local.is_none() && isolated.is_none() && self.dsl_source == next.source;
        let restores_batch_base = !unchanged_source && self.restore_clip_batch_base(&mut next);
        let structured = same_gap.is_some();
        if let Some(same_gap) = same_gap
            && let Some(gap) = &next.document.playback_gap
            && !current.playback_gap.as_ref().is_some_and(|old| {
                // Editing an earlier declaration may shift a diagnostic's byte range.
                // Placement identity and the unsupported fields govern all structured edits.
                if old.placements.is_empty() && gap.placements.is_empty() {
                    same_gap(old, gap)
                } else {
                    old.same_cause(gap)
                }
            })
        {
            return Err(Issue::refusal("clip.playback", gap.message.clone()));
        }
        if unchanged_source {
            return Ok(None);
        }
        let formatting_only =
            !restores_batch_base && !retains_score && current.same_content(&next.document);
        if formatting_only {
            // Comments and formatting never replace the established identities.
            let fresh = next.document.session.take();
            next.document = current.clone();
            if let Some(session) = &mut next.document.session {
                session.rebind(fresh, &next.document.project);
            }
            next.refresh_placement_fields();
            next.score = None;
        }
        let mut idle_trims = Batch::default();
        let delta = (!restores_batch_base
            && (structured || local.is_some() || retains_score || formatting_only))
            .then(|| self.clip_score_delta(&next, &mut idle_trims))
            .flatten();
        if structured {
            self.check_clip_transposition(&next, delta.as_ref())?;
        }
        next.document.project.identity_high_water = next
            .document
            .project
            .identity_high_water
            .max(current.project.identity_high_water);
        let batch = self.transaction.as_ref();
        let before = match batch {
            Some(batch) => (
                batch
                    .authored
                    .as_ref()
                    .ok_or_else(|| publication("Workspace changed".into()))?,
                batch.dsl_source.as_str(),
            ),
            None => (current, self.dsl_source.as_str()),
        };
        let owner = local.as_ref().map(|(owner, _)| *owner);
        let exact_ranges = next.structural_ranges.take().and_then(|(base, ranges)| {
            let live = current.session.as_ref()?.readback(&self.dsl_source)?;
            live.same_snapshot(&base).then_some(ranges)
        });
        let ranges = local
            .map(|(_, ranges)| ranges)
            .or_else(|| isolated.as_ref().map(|(_, ranges)| ranges.clone()))
            .or(exact_ranges)
            .unwrap_or_else(|| source_edits(&self.dsl_source, &next.source));
        // An unchanged epoch means the pending row is also the immediate
        // reversal. Retain a single copy until a second step replaces it.
        let shared_step =
            batch.is_some_and(|batch| batch.base_stamp.content_epoch == self.content_epoch);
        let batch_ranges = if batch.is_some()
            && !shared_step
            && !current.same_source(&self.dsl_source, Some(before.0), before.1)
        {
            Some(
                owner
                    .and_then(|owner| {
                        next.document
                            .local_ranges_since(before.0, before.1, &next.source, owner)
                    })
                    .unwrap_or_else(|| source_edits(before.1, &next.source)),
            )
        } else {
            None
        };
        let entry = self
            .undo
            .prepare_clip_entry(
                history::ClipTransition {
                    before,
                    after: (&next.document, &next.source),
                    ranges: batch_ranges.as_deref().unwrap_or(&ranges),
                    owner,
                },
                edit,
            )
            .map_err(publication)?;
        if let Some(batch) = &mut self.transaction {
            let budget = SourceLimits::default().document.max_decoded_bytes;
            if shared_step {
                batch
                    .reserve_clip_step(entry.forward.len(), budget)
                    .map_err(publication)?;
                batch.clip_steps.push(Vec::new());
            } else {
                let tip = (&next.document.project, next.source.as_str());
                let prior = (&current.project, self.dsl_source.as_str());
                let step = owner
                    .and_then(|owner| {
                        delta::local_edit(
                            prior,
                            tip,
                            &ranges,
                            owner,
                            (current.integrity()?, next.document.integrity()?),
                        )
                    })
                    .or_else(|| {
                        let (shape, _) = isolated?;
                        delta::isolation_edit(
                            prior,
                            tip,
                            &ranges,
                            shape,
                            (current.integrity()?, next.document.integrity()?),
                        )
                    })
                    .unwrap_or_else(|| {
                        let readers = current
                            .integrity()
                            .and_then(delta::Proof::reader)
                            .zip(next.document.integrity().and_then(delta::Proof::reader));
                        delta::edit_with_ranges(prior, tip, &ranges, readers)
                    })
                    .map_err(publication)?;
                batch
                    .push_clip_step(step.bytes, budget)
                    .map_err(publication)?;
            }
            batch.clip_entry = Some(entry);
        } else {
            self.undo.push_clip_entry(entry);
        }
        Ok(Some(self.install_clip(
            next,
            ClipInstallation {
                delta,
                ranges: Some(ranges),
                restores_batch_base,
                idle_trims,
            },
        )))
    }
    pub(in crate::state) fn undo_clip_step(
        &mut self,
    ) -> Result<(String, PreviousDocument), String> {
        let batch = self.transaction.as_ref().ok_or("no active transaction")?;
        let previous = batch.clip_steps.last().and_then(|step| {
            if step.is_empty() {
                Some(batch.clip_entry.as_ref()?.forward.as_slice())
            } else {
                Some(step.as_slice())
            }
        });
        let index = self.undo.undo.len().checked_sub(batch.clip_undos + 1);
        let base = index.and_then(|index| self.undo.undo.get(index));
        let bytes = previous
            .or_else(|| base.map(|entry| history::reverse_patch(&entry.forward, &entry.inverse)))
            .ok_or("Nothing to undo")?;
        let current = self.authored.as_ref().ok_or("Workspace changed")?;
        let (candidate, owner) = history::apply_step(
            bytes,
            history::Direction::Reverse,
            current,
            &self.dsl_source,
        )?;
        candidate.check_retained_score(current)?;
        let entry = self.undo.clip_entry_for_owner(
            (
                batch.authored.as_ref().ok_or("Workspace changed")?,
                &batch.dsl_source,
            ),
            (&candidate.document, &candidate.source),
            UndoEdit::new(batch.label.clone(), UndoScope::Project)
                .by(crate::edit_history::Author::from_caller(&batch.owner)),
            owner,
        )?;
        let batch = self
            .transaction
            .as_mut()
            .expect("the batch stays open under the document lock");
        batch.undo_last_clip_step();
        batch.clip_entry = Some(entry);
        let label = batch.label.clone();
        let previous = self.install_history_step(candidate);
        Ok((label, previous))
    }

    fn install_history_step(&mut self, mut candidate: Candidate) -> PreviousDocument {
        let ranges = self
            .authored
            .as_ref()
            .and_then(|doc| candidate.document.local_edit_from(doc))
            .map(|(_, ranges)| ranges.to_vec());
        let restores_batch_base = self.restore_clip_batch_base(&mut candidate);
        let mut idle_trims = Batch::default();
        let delta = ((candidate.score.is_none() || ranges.is_some()) && !restores_batch_base)
            .then(|| self.clip_score_delta(&candidate, &mut idle_trims))
            .flatten();
        self.install_clip(
            candidate,
            ClipInstallation {
                delta,
                ranges,
                restores_batch_base,
                idle_trims,
            },
        )
    }

    pub(super) fn install_clip(
        &mut self,
        next: Candidate,
        installation: ClipInstallation,
    ) -> PreviousDocument {
        let ClipInstallation {
            delta,
            ranges,
            restores_batch_base,
            mut idle_trims,
        } = installation;
        let Candidate {
            mut document,
            score,
            source,
            ..
        } = next;
        let before = DocumentBase::capture(self);
        document.project.identity_high_water = self
            .authored
            .as_ref()
            .map_or(0, |previous| previous.project.identity_high_water)
            .max(document.project.identity_high_water);
        if let Some(batch) = &mut self.transaction
            && restores_batch_base
        {
            batch.clip_entry = None;
        }
        let mut previous = self.replace_document(Some(document), score, source);
        let duration_seconds =
            self.resync_after_document_edit(delta.as_ref().map(|delta| (&previous, delta)));
        if let Some(batch) = &mut self.transaction
            && batch.clip_entry.is_none()
        {
            batch.changed = false;
            self.dirty = batch.dirty;
        }
        previous.publication = Some(ClipPublication {
            before,
            after: DocumentBase::capture(self),
            ranges,
            duration_seconds,
        });
        // A removed lane or unscoped publication can make queued presets obsolete.
        if delta.as_ref().is_none_or(|delta| !delta.removed.is_empty()) {
            idle_trims.invalidate();
        }
        self.audio.warm_idle_trims(idle_trims);
        previous
    }
    pub(in crate::state) fn restore_clip_level(
        &mut self,
        level: usize,
    ) -> Result<PreviousDocument, String> {
        if self.transaction.is_some() {
            return Err("Finish the clip transaction before moving history".into());
        }
        let candidate = self.undo.clip_level(
            level,
            self.authored.as_ref().ok_or("Workspace changed")?,
            &self.dsl_source,
        )?;
        let previous = self.install_history_step(candidate);
        // Only committed history restores may clear the edit's dirty flag.
        // Transactions, recovery and discard have their own policy.
        self.dirty = !self.saved_clip.matches(
            self.file_path.as_deref(),
            &self.dsl_source,
            self.authored.as_ref().and_then(ClipDocument::source_key),
        );
        Ok(previous)
    }
}

#[test]
fn provisional_undo_budget_accounts_for_only_retained_steps() {
    let state = crate::state::AppState::new();
    let mut inner = state.lock_inner();
    inner
        .begin_transaction("turn".into(), "agent".into())
        .unwrap();
    let batch = inner.transaction.as_mut().unwrap();
    batch.push_clip_step(vec![1, 2], 4).unwrap();
    batch.push_clip_step(vec![3, 4], 4).unwrap();
    assert!(batch.push_clip_step(vec![5], 4).is_err());
    assert_eq!(batch.clip_step_bytes, 4);
    assert_eq!(batch.clip_steps, [vec![1, 2], vec![3, 4]]);
    assert_eq!(batch.clip_undos, 0);
    batch.undo_last_clip_step();
    batch.push_clip_step(vec![5], 4).unwrap();
    assert_eq!(batch.clip_step_bytes, 3);
    assert_eq!(batch.clip_steps, [vec![1, 2], vec![5]]);
}

#[test]
fn scoped_source_and_history_invalidate_only_the_edited_track_render() {
    use crate::{
        commands::{DocumentBase, install_clip_project},
        state::{AppState, AppStateInner, UndoScope, clip_document::SourcePatch},
    };
    use oc_dsl::authored;
    use oc_engine::render_cache::RenderCache;
    use std::path::Path;

    let song = r#"@project Song
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip melody | length: w
  - voice | preset: p
    @0 C4 w
@clip backing | length: w
  - voice | preset: p
    @0 G4 w
@track lead
  clip: melody [0 - 4]
@track bass
  clip: backing [0 - 4]
"#;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    install_clip_project(
        &mut inner,
        dir.path().join("History.ocp"),
        Candidate::parse(song.into()).unwrap(),
        true,
    )
    .unwrap();
    let base_level = inner.undo.applied_level();

    let cache_backing = |inner: &mut AppStateInner| {
        let mut cache = RenderCache::new();
        cache
            .render_full(
                &inner.project,
                Path::new("unused.sf2"),
                8_000,
                &mut Default::default(),
            )
            .unwrap();
        assert!(cache.get_track_buffer(0).is_some());
        let backing = cache.get_track_buffer(1).unwrap().as_ptr();
        inner.audio.render_cache = Some(cache);
        backing
    };
    let check_invalidation = |inner: &AppStateInner, backing| {
        let cache = inner.audio.render_cache.as_ref().unwrap();
        assert!(cache.is_dirty());
        assert!(cache.get_track_buffer(0).is_none());
        assert_eq!(cache.get_track_buffer(1).unwrap().as_ptr(), backing);
    };

    for (old, new) in [("C4", "D4"), ("D4", "E4")] {
        let backing = cache_backing(&mut inner);
        let current = inner.authored.as_ref().unwrap();
        let start = inner.dsl_source.find(old).unwrap();
        let patch = SourcePatch::new(
            &inner.dsl_source,
            vec![(start..start + old.len(), new.into())],
        )
        .unwrap();
        let candidate = Candidate::parse_edit_in_session(
            patch,
            current,
            &inner.dsl_source,
            |reader, owner| {
                let authored::EditOwner::Clip(slot) = owner else {
                    return None;
                };
                Some((
                    authored::IdentityAnchor::Clip(
                        current.project.clips.get(slot)?.id,
                        reader.project().clips.get(slot)?.id,
                    ),
                    None,
                ))
            },
            |_| Ok(None),
        )
        .unwrap();
        assert!(candidate.document.local_edit_from(current).is_some());
        let base = DocumentBase::capture(&inner);
        let previous = inner
            .commit_clip(
                candidate,
                UndoEdit::new("Edit note", UndoScope::Project),
                base.revision,
                None,
            )
            .unwrap()
            .unwrap();
        assert!(previous.source_edits_for(base, &inner).is_some());
        check_invalidation(&inner, backing);
    }

    let mut last_cold = None;
    for (step, pitch) in ["D4", "E4", "C4"].into_iter().enumerate() {
        let backing = cache_backing(&mut inner);
        let base = DocumentBase::capture(&inner);
        let previous = match step {
            0 => inner.undo_with_previous().unwrap().1,
            1 => inner.redo_with_previous().unwrap().1,
            _ => inner.restore_with_previous(base_level).unwrap().unwrap(),
        };
        assert!(previous.source_edits_for(base, &inner).is_some());
        check_invalidation(&inner, backing);
        let source = song.replace("C4", pitch);
        assert_eq!(inner.dsl_source, source.as_str());
        let cold = Candidate::parse(source).unwrap();
        assert_eq!(&inner.project, cold.prepared_score());
        last_cold = Some(cold);
    }

    // The source path can also prove the installed score is unchanged when
    // only comments change, even without a declaration-scoped candidate.
    let backing = cache_backing(&mut inner);
    let current = inner.authored.as_ref().unwrap();
    let formatted = Candidate::parse_edit(format!("// review\n{song}"), &current.project).unwrap();
    assert!(formatted.document.local_edit_from(current).is_none());
    let revision = inner.revision;
    inner
        .commit_clip(
            formatted,
            UndoEdit::new("Comment", UndoScope::Project),
            revision,
            None,
        )
        .unwrap()
        .unwrap();
    let cache = inner.audio.render_cache.as_ref().unwrap();
    assert!(!cache.is_dirty());
    assert_eq!(cache.get_track_buffer(1).unwrap().as_ptr(), backing);

    // A detached history candidate still invalidates the whole graph.
    let base = DocumentBase::capture(&inner);
    let previous = inner.install_history_step(last_cold.unwrap());
    assert!(previous.source_edits_for(base, &inner).is_none());
    let cache = inner.audio.render_cache.as_ref().unwrap();
    assert!(cache.get_track_buffer(1).is_none());
}

#[test]
fn unplaced_note_edits_and_history_retain_the_installed_playback_score() {
    use crate::{
        agent_tools::clips::{ClipInput, CommitMode},
        commands::install_clip_project,
        state::AppState,
    };
    use oc_dsl::{authored, probe};

    let song = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - compression: ratio=4:1
@clip spare
  - voice | preset: p
    @0 C4 q
@clip playing
  - voice | preset: p
    @0 G4 q
@bus key | routes: [clip(spare).voice.out(main).fx1.sidechain1]
@track lead
  clip: playing [0 - 1]
"#;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    install_clip_project(
        &mut inner,
        dir.path().join("History.ocp"),
        Candidate::parse(song.into()).unwrap(),
        true,
    )
    .unwrap();
    assert!(!inner.project.buses.is_empty());
    let tracks = inner.project.tracks.as_ptr();
    let target = |inner: &AppStateInner, slot: usize| {
        format!(
            "clip:{}",
            inner.authored.as_ref().unwrap().project.clips[slot].id.0
        )
    };
    let path = target(&inner, 0);
    let input = ClipInput::capture(&inner).unwrap();
    let edited_clip = "@clip spare\n  - voice | preset: p\n    @0 D4 q";
    // The agent write expands the implicit first onset in the edited definition only.
    let edited_source = song.replace("    @0 C4 q", "    @0 D4 q");
    let reference = Candidate::parse(edited_source.clone()).unwrap();

    let work = probe::scope();
    let candidate = input.stage_replacement(&path, edited_clip).unwrap();
    assert!(candidate.score.is_none());
    let previous = input
        .commit(&mut inner, candidate, "agent", CommitMode::Source)
        .unwrap()
        .unwrap();
    assert!(previous.displaced_score().is_none());
    assert_eq!(work.take().lowerings, 0);
    assert_eq!(&inner.project, reference.prepared_score());
    assert!(
        !previous
            .authored
            .as_ref()
            .unwrap()
            .same_content(inner.authored.as_ref().unwrap())
    );

    for (undo, expected) in [(true, song), (false, edited_source.as_str())] {
        let previous = if undo {
            inner.undo_with_previous().unwrap().1
        } else {
            inner.redo_with_previous().unwrap().1
        };
        assert!(previous.displaced_score().is_none());
        assert_eq!(work.take().lowerings, 0);
        assert_eq!(inner.project.tracks.as_ptr(), tracks);
        assert_eq!(inner.dsl_source, expected);
    }

    let current = inner.authored.as_ref().unwrap();
    let offset = inner.dsl_source.find("D4 q").unwrap();
    let patch = super::SourcePatch::new(&inner.dsl_source, vec![(offset..offset + 2, "F4".into())])
        .unwrap();
    let desktop = Candidate::parse_edit_in_session(
        patch,
        current,
        &inner.dsl_source,
        |reader, owner| {
            (owner == authored::EditOwner::Clip(0)).then_some((
                authored::IdentityAnchor::Clip(
                    current.project.clips[0].id,
                    reader.project().clips[0].id,
                ),
                None,
            ))
        },
        |_| Ok(None),
    )
    .unwrap();
    assert!(desktop.score.is_none());
    assert_eq!(work.take().lowerings, 0);

    let input = ClipInput::capture(&inner).unwrap();
    for (path, replacement) in [
        (
            target(&inner, 1),
            "@clip playing\n  - voice | preset: p\n    @0 A4 q",
        ),
        (
            target(&inner, 0),
            "@clip spare\n  - voice | preset: p, vol: -6dB\n    @0 D4 q",
        ),
        (
            target(&inner, 0),
            "@clip spare\n  - voice | preset: p\n    @0 D4 q\n    @1 cc64 127",
        ),
    ] {
        let candidate = input.stage_replacement(&path, replacement).unwrap();
        assert!(candidate.score.is_some(), "{replacement}");
    }
    assert!(
        input
            .stage_replacement(&path, "@clip spare\n  - voice | preset: p\n    @0 C999 q")
            .is_err()
    );
}
