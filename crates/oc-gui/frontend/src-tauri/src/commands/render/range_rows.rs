//! Range tools address rows in the document. Select before lowering so that
//! shared samples, repeated placements and detector-only paths stay distinct.
use super::{RangeFilter, RangeRequest};
use oc_dsl::{
    ast::Project as Score,
    authored::{
        ClipContent, InstrumentId, OutputConfigurationId, PlacedContent, PlacementId, Project,
        lowering::{
            ScorePurpose,
            contributions::{ContributionMap, Performance},
        },
        preview::RootTarget,
        validation::Capabilities,
    },
};
use oc_engine::render_cache::RangeRenderOutput;
use std::{collections::BTreeMap, path::Path, sync::Arc};

mod clock;
use clock::RowClock;

pub(super) struct RangeRows {
    indices: Vec<usize>,
    projected: bool,
    cacheable: bool,
    // One entry per physical source, excluding detector-only inputs.
    owners: Vec<Option<usize>>,
    names: BTreeMap<usize, String>,
    clock: Option<RowClock>,
}

/// Collect placements matching a targeted clip/placement/instrument/output
/// selector within the allowed tracks, along with their owning track indices.
fn matching_target_placements(
    project: &Project,
    allowed_tracks: &[usize],
    clip_id: Option<u64>,
    placement_id: Option<u64>,
    instrument_id: Option<u64>,
    output_id: Option<u64>,
) -> Result<(Vec<PlacementId>, Vec<usize>), String> {
    let mut placements = Vec::new();
    let mut track_indices = Vec::new();
    for &track_index in allowed_tracks {
        let row = &project.tracks[track_index];
        let mut row_matched = false;
        for placement in &row.placements {
            let p_clip_id = match &placement.content {
                PlacedContent::Inline(c) => Some(c.id.0),
                PlacedContent::Shared(r) => r.id.map(|id| id.0),
            };
            let clip_def = match &placement.content {
                PlacedContent::Inline(c) => Some(c.as_ref()),
                PlacedContent::Shared(r) => {
                    r.id.and_then(|cid| project.clips.iter().find(|c| c.id == cid))
                        .map(|c| c.as_ref())
                }
            };
            if clip_def.is_some_and(|c| matches!(c.content, ClipContent::Automation(_))) {
                continue;
            }
            let matches_placement = placement_id.is_none_or(|id| placement.id.0 == id);
            let matches_clip = clip_id.is_none_or(|id| p_clip_id == Some(id));
            let matches_inst = instrument_id.is_none_or(|id| {
                clip_def.is_some_and(|c| match &c.content {
                    ClipContent::Instrument(body) => {
                        body.instruments.iter().any(|inst| inst.id.0 == id)
                    }
                    _ => false,
                })
            });
            let matches_output = output_id.is_none_or(|id| {
                clip_def.is_some_and(|c| match &c.content {
                    ClipContent::Instrument(body) => body.outputs.iter().any(|out| out.id.0 == id),
                    _ => false,
                })
            });
            if matches_placement && matches_clip && matches_inst && matches_output {
                placements.push(placement.id);
                row_matched = true;
            }
        }
        if row_matched {
            track_indices.push(track_index);
        }
    }
    if placements.is_empty() {
        return Err("No matching clip, placement, instrument, or output found to isolate".into());
    }
    Ok((placements, track_indices))
}

impl RangeRows {
    fn new(indices: Vec<usize>, projected: bool, cacheable: bool) -> Self {
        Self {
            indices,
            projected,
            cacheable,
            owners: Vec::new(),
            names: BTreeMap::new(),
            clock: None,
        }
    }

    pub(super) fn master(track_count: usize) -> Self {
        Self::new((0..track_count).collect(), false, true)
    }

    pub(super) fn lower(
        project: &Project,
        request: &RangeRequest,
        filter: Option<&RangeFilter>,
        sample_rate: u32,
        root: Option<&Path>,
        synchronized: bool,
        full_facts: impl FnOnce() -> Result<Arc<Capabilities>, String>,
    ) -> Result<(Score, Self), String> {
        let exclude_tracks = filter.and_then(|f| f.exclude_tracks.as_ref());
        let dry = filter.is_some_and(|f| f.dry);
        if request.tracks.is_some() && exclude_tracks.is_some() {
            return Err("provide tracks or exclude_tracks, not both".into());
        }
        let mut indices = match (&request.tracks, exclude_tracks) {
            (Some(rows), _) if rows.is_empty() => {
                return Err("track subset must not be empty".into());
            }
            (Some(rows), _) => rows.clone(),
            (None, Some(excluded)) => {
                if let Some(index) = excluded.iter().find(|&&i| i >= project.tracks.len()) {
                    return Err(format!("track {index} out of range"));
                }
                let kept: Vec<usize> = (0..project.tracks.len())
                    .filter(|i| !excluded.contains(i))
                    .collect();
                if kept.is_empty() {
                    return Err("exclude_tracks removed every track".into());
                }
                kept
            }
            (None, None) => (0..project.tracks.len()).collect(),
        };
        indices.sort_unstable();
        indices.dedup();
        if let Some(index) = indices.last().filter(|&&i| i >= project.tracks.len()) {
            return Err(format!("track {index} out of range"));
        }
        let target_filter = filter.filter(|f| f.is_targeted());
        let targeted_selection = if let Some(filter) = target_filter {
            let (placements, owning_tracks) = matching_target_placements(
                project,
                &indices,
                filter.clip_id,
                filter.placement_id,
                filter.instrument_id,
                filter.output_id,
            )?;
            indices = owning_tracks;
            Some((
                placements,
                RootTarget {
                    instrument: filter.instrument_id.map(InstrumentId),
                    output: filter.output_id.map(OutputConfigurationId),
                },
            ))
        } else {
            None
        };
        let projected = targeted_selection.is_some() || indices.len() != project.tracks.len();
        let mut rows = Self::new(indices, projected, targeted_selection.is_none() && !dry);
        let mut score = if let Some((placements, target)) = targeted_selection {
            let selection = oc_engine::authored_routes::selection_preview(
                project,
                &[],
                &placements,
                target,
                sample_rate,
                root,
            )?;
            let score = if request.stems {
                let (_, export) = selection
                    .lower_with_contributions()
                    .map_err(|e| e.to_string())?;
                if let Some(export) = export {
                    rows.index_sources(project, &export.contributions)?;
                    Some(export.score)
                } else {
                    None
                }
            } else {
                selection.lower().map_err(|e| e.to_string())?.1
            };
            // A muted or disconnected selection owns the project clock with no audio sources.
            score.unwrap_or_else(|| Score {
                properties: project.properties(),
                ..crate::state::default_project()
            })
        } else if rows.projected {
            let ids: Vec<_> = rows.indices.iter().map(|&i| project.tracks[i].id).collect();
            let selection =
                oc_engine::authored_routes::row_preview(project, &ids, sample_rate, root)?;
            let score = if request.stems {
                let (_, export) = selection
                    .lower_with_contributions()
                    .map_err(|e| e.to_string())?;
                if let Some(export) = export {
                    rows.index_sources(project, &export.contributions)?;
                    Some(export.score)
                } else {
                    None
                }
            } else {
                selection.lower().map_err(|e| e.to_string())?.1
            };
            // A muted selection owns the project clock but no audio sources.
            score.unwrap_or_else(|| Score {
                properties: project.properties(),
                ..crate::state::default_project()
            })
        } else if request.stems {
            let export = project
                .lower_with_contributions_and_capabilities(full_facts()?.as_ref())
                .map_err(|error| error.to_string())?;
            rows.index_sources(project, &export.contributions)?;
            if synchronized {
                rows.clock = Some(RowClock::new(project, &export.contributions, &rows.owners)?);
            }
            export.score
        } else {
            project
                .lower_with_capabilities(ScorePurpose::Playback, full_facts()?.as_ref())
                .map_err(|error| error.to_string())?
        };
        if dry {
            for track in &mut score.tracks {
                track.effects.clear();
            }
            for bus in &mut score.buses {
                bus.effects.clear();
            }
            if let Some(master) = &mut score.master {
                master.effects.clear();
            }
        }
        Ok((score, rows))
    }

    pub(super) fn cache_key(&self) -> Option<&[usize]> {
        (self.cacheable && self.projected).then_some(&self.indices)
    }

    fn index_sources(&mut self, project: &Project, map: &ContributionMap) -> Result<(), String> {
        let rows: BTreeMap<_, _> = project
            .tracks
            .iter()
            .enumerate()
            .map(|(index, row)| (row.id, index))
            .collect();
        let owner = |id| {
            map.placements()
                .get(&id)
                .and_then(|p| rows.get(&p.row))
                .copied()
                .ok_or("Missing track for a rendered placement")
        };
        for source in map.sources() {
            let index = match &source.performance {
                Performance::Instrument { placement, .. } => owner(*placement)?,
                Performance::Sample { clips } => {
                    let mut occurrences = clips.iter().map(|clip| owner(clip.placement));
                    let row = occurrences.next().ok_or("Missing sample placement")??;
                    for next in occurrences {
                        if next? != row {
                            return Err("This sample is shared across rows. Try selecting a single row, or disable stems if its detector uses the same sample.".into());
                        }
                    }
                    row
                }
            };
            let selected = self.indices.binary_search(&index).is_ok();
            self.owners.push(selected.then_some(index));
            if selected {
                self.names
                    .entry(index)
                    .or_insert_with(|| project.tracks[index].name.clone());
            }
        }
        Ok(())
    }

    pub(super) fn clock_sources(
        &self,
        timing: &[oc_engine::render_cache::RangeTrackTiming],
    ) -> Option<Vec<crate::render_clock::RenderSource>> {
        self.clock.as_ref().map(|clock| clock.sources(timing))
    }

    pub(super) fn publish(self, output: &mut RangeRenderOutput) -> Result<(), String> {
        output.tracks = self.indices;
        let mut grouped = BTreeMap::<usize, Vec<f32>>::new();
        for (slot, _, samples) in output.stems.drain(..) {
            let Some(&Some(index)) = self.owners.get(slot) else {
                if slot >= self.owners.len() {
                    return Err("Missing source for a rendered stem".into());
                }
                continue;
            };
            if self
                .clock
                .as_ref()
                .is_some_and(|clock| !clock.captures(slot))
            {
                continue;
            }
            match grouped.entry(index) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(samples);
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    if entry.get().len() != samples.len() {
                        return Err("Mismatched frame counts in row stems".into());
                    }
                    for (out, value) in entry.get_mut().iter_mut().zip(samples) {
                        *out += value;
                    }
                }
            }
        }
        output.stems = grouped
            .into_iter()
            .map(|(index, samples)| (index, self.names[&index].clone(), samples))
            .collect();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_engine::render_cache::{RangeRenderRequest, RenderCache};
    use std::collections::HashMap;

    fn render_selector(
        project: &Project,
        tracks: Option<Vec<usize>>,
        filter: Option<RangeFilter>,
    ) -> Vec<f32> {
        let rate = 8_000;
        let request = RangeRequest {
            start_s: Some(0.0),
            end_s: Some(2.0),
            start_bar: None,
            end_bar: None,
            tracks,
            stems: false,
            pre_roll: None,
            float_wav: true,
        };
        let (score, _rows) = RangeRows::lower(
            project,
            &request,
            filter.as_ref(),
            rate,
            None,
            false,
            || Ok(Arc::new(Capabilities::default())),
        )
        .expect("range rows lowering should succeed");
        let mut cache = RenderCache::new();
        cache
            .render_range(
                &score,
                Path::new("unused.sf2"),
                rate,
                &mut HashMap::new(),
                RangeRenderRequest {
                    start_sample: 0,
                    end_sample: rate as u64 * 2,
                    tracks: None,
                    stems: false,
                },
            )
            .expect("render_range should succeed")
            .audio
    }

    fn rms_db(audio: &[f32], rate: usize, start_s: f64, end_s: f64) -> f64 {
        let lo = (start_s * rate as f64) as usize * 2;
        let hi = ((end_s * rate as f64) as usize * 2).min(audio.len());
        let slice = &audio[lo..hi];
        let mean_sq = slice
            .iter()
            .map(|&s| f64::from(s) * f64::from(s))
            .sum::<f64>()
            / slice.len().max(1) as f64;
        10.0 * mean_sq.max(1e-20).log10()
    }

    #[test]
    fn isolating_by_any_authored_selector_preserves_sidechain_and_excludes_key_audible_send() {
        let base_source = r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s, filter.cutoff: 6000Hz, output.loudness_trim_db: 0}
@bus sum
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=100ms, knee=0dB, makeup=0dB, mix=100%
@track selected
  @clip lead [0 - 4]
    - x | preset: p, routes: [sum]
      A4 w
@track control
  @clip key [0 - 4]
    - kick | preset: p, routes: [bus(sum).fx(duck).sidechain1: 100%]
      D3 q
      rest h
      D3 q
"#;
        let project = oc_dsl::authored::parse(base_source).expect("parse sidechain case");
        let placement_id = project.tracks[0].placements[0].id.0;
        let PlacedContent::Inline(lead_clip) = &project.tracks[0].placements[0].content else {
            panic!("expected inline lead clip");
        };
        let clip_id = lead_clip.id.0;
        let ClipContent::Instrument(body) = &lead_clip.content else {
            panic!("expected instrument clip");
        };
        let instrument_id = body.instruments[0].id.0;

        let full = render_selector(&project, None, None);
        // Verify the detector actually ducks the lead on beats 1 and 4 and releases in between.
        let key_on_1 = rms_db(&full, 8_000, 0.15, 0.39);
        let key_off = rms_db(&full, 8_000, 1.15, 1.39);
        let key_on_2 = rms_db(&full, 8_000, 1.65, 1.89);
        assert!(
            key_off - key_on_1 > 10.0 && key_off - key_on_2 > 10.0,
            "expected >10 dB ducking: on1={key_on_1:.2}, off={key_off:.2}, on2={key_on_2:.2}"
        );

        type SelectorCase<'a> = (&'a str, Option<Vec<usize>>, Option<RangeFilter>);
        let selectors: [SelectorCase<'_>; 4] = [
            ("tracks [0]", Some(vec![0]), None),
            (
                "clip_id",
                None,
                Some(RangeFilter {
                    clip_id: Some(clip_id),
                    ..Default::default()
                }),
            ),
            (
                "placement_id",
                None,
                Some(RangeFilter {
                    placement_id: Some(placement_id),
                    ..Default::default()
                }),
            ),
            (
                "instrument_id",
                None,
                Some(RangeFilter {
                    instrument_id: Some(instrument_id),
                    ..Default::default()
                }),
            ),
        ];
        for (label, tracks, filter) in selectors {
            let rendered = render_selector(&project, tracks, filter);
            assert_eq!(
                rendered, full,
                "wet isolated render for {label} must match full mix sample-for-sample"
            );
        }

        // Dry mode strips bus effects, leaving the lead uncompressed throughout.
        let dry = render_selector(
            &project,
            None,
            Some(RangeFilter {
                instrument_id: Some(instrument_id),
                dry: true,
                ..Default::default()
            }),
        );
        let dry_on_1 = rms_db(&dry, 8_000, 0.15, 0.39);
        assert!(
            dry_on_1 - key_on_1 > 10.0,
            "dry render should remove ducking: dry={dry_on_1:.2}, wet={key_on_1:.2}"
        );

        // Now add an audible send on the key alongside the sidechain send.
        // The full mix changes (key is audible), while every isolated selector
        // of `lead` must keep the key's audible send out and still match the
        // detector-only full mix sample-for-sample.
        let audible_key_source = base_source.replace(
            "routes: [bus(sum).fx(duck).sidechain1: 100%]",
            "routes: [master, bus(sum).fx(duck).sidechain1: 100%]",
        );
        let audible_project =
            oc_dsl::authored::parse(&audible_key_source).expect("parse audible key case");
        let a_placement_id = audible_project.tracks[0].placements[0].id.0;
        let PlacedContent::Inline(a_clip) = &audible_project.tracks[0].placements[0].content else {
            panic!("expected inline lead clip");
        };
        let a_clip_id = a_clip.id.0;
        let ClipContent::Instrument(a_body) = &a_clip.content else {
            panic!("expected instrument clip");
        };
        let a_instrument_id = a_body.instruments[0].id.0;

        let full_with_audible_key = render_selector(&audible_project, None, None);
        assert_ne!(
            full_with_audible_key, full,
            "adding master route on key should make key audible in full mix"
        );

        let audible_selectors: [SelectorCase<'_>; 4] = [
            ("tracks [0]", Some(vec![0]), None),
            (
                "clip_id",
                None,
                Some(RangeFilter {
                    clip_id: Some(a_clip_id),
                    ..Default::default()
                }),
            ),
            (
                "placement_id",
                None,
                Some(RangeFilter {
                    placement_id: Some(a_placement_id),
                    ..Default::default()
                }),
            ),
            (
                "instrument_id",
                None,
                Some(RangeFilter {
                    instrument_id: Some(a_instrument_id),
                    ..Default::default()
                }),
            ),
        ];
        for (label, tracks, filter) in audible_selectors {
            let rendered = render_selector(&audible_project, tracks, filter);
            assert_eq!(
                rendered, full,
                "isolated {label} must keep sidechain ducking and exclude key's audible send"
            );
        }
    }
}
