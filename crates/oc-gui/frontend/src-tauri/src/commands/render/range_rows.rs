//! Range tools address rows in the document. Select before lowering so that
//! shared samples, repeated placements and detector-only paths stay distinct.
use super::{RangeFilter, RangeRequest};
use crate::state::clip_document::ClipSession;
use oc_dsl::{
    ast::Project as Score,
    authored::{
        ClipContent, InstrumentId, OutputConfigurationId, PlacedContent, PlacementId, Project,
        lowering::{
            ScorePurpose,
            contributions::{ContributionMap, TapNode},
        },
        preview::{Plan, RootTarget},
        validation::Capabilities,
    },
};
use oc_engine::render_cache::RangeRenderOutput;
use std::{collections::BTreeMap, path::Path, sync::Arc};

mod clock;
mod stages;
use clock::RowClock;

pub(super) struct RangeRows {
    indices: Vec<usize>,
    projected: bool,
    cacheable: bool,
    // One entry per physical source, excluding detector-only inputs.
    owners: Vec<Option<usize>>,
    names: BTreeMap<usize, String>,
    clock: Option<RowClock>,
    pub(super) signal_taps: Vec<SignalTap>,
    pub(super) row_tap: Option<TapNode>,
    pub(super) coverage_contributions: Option<ContributionMap>,
}

/// The requested musical address and the physical graph node for this lowering.
pub(super) struct SignalTap {
    pub node: String,
    pub target: String,
    pub kind: crate::render_clock::RenderTap,
    pub owner: u64,
    pub muted: bool,
    pub stage: Option<stages::SelectedStage>,
}

/// The index belongs to this exact project snapshot. Eager preparation and
/// cold documents can lower a score without retaining an editor session.
pub(super) struct RangeSource<'a> {
    pub project: &'a Project,
    pub session: Option<&'a ClipSession>,
    pub stage_document: Option<&'a crate::state::clip_document::ClipDocument>,
    pub sampler_coverage: bool,
}

impl RangeSource<'_> {
    fn matching_target_placements(
        &self,
        allowed_tracks: &[usize],
        filter: &RangeFilter,
    ) -> Result<(Vec<PlacementId>, Vec<usize>), String> {
        let missing =
            || "No matching clip, placement, instrument, or output found to isolate".to_string();
        let matches = |clip: &oc_dsl::authored::ClipDefinition| {
            if filter.clip_id.is_some_and(|id| id != clip.id.0) {
                return false;
            }
            match &clip.content {
                ClipContent::Automation(_) => false,
                ClipContent::Sample(_) => {
                    filter.instrument_id.is_none() && filter.output_id.is_none()
                }
                ClipContent::Instrument(body) => {
                    filter
                        .instrument_id
                        .is_none_or(|id| body.instruments.iter().any(|inst| inst.id.0 == id))
                        && filter
                            .output_id
                            .is_none_or(|id| body.outputs.iter().any(|out| out.id.0 == id))
                }
            }
        };
        if let Some(id) = filter.placement_id {
            let id = PlacementId(id);
            let (row, slot) =
                ClipSession::placement_slot(self.session, self.project, id).ok_or_else(missing)?;
            if allowed_tracks.binary_search(&row).is_err()
                || !ClipSession::placed_clip_slot(self.session, self.project, row, slot)
                    .and_then(|slot| slot.get(self.project))
                    .is_some_and(|clip| matches(clip))
            {
                return Err(missing());
            }
            return Ok((vec![id], vec![row]));
        }

        // Evaluate instrument and output constraints once per definition.
        // Repeated placements must not multiply a linear definition lookup.
        let eligible: std::collections::HashSet<_> = self
            .project
            .clips
            .iter()
            .filter(|clip| matches(clip))
            .map(|clip| clip.id)
            .collect();
        let mut placements = Vec::new();
        let mut tracks = Vec::new();
        for &index in allowed_tracks {
            let before = placements.len();
            for placement in &self.project.tracks[index].placements {
                let selected = match &placement.content {
                    PlacedContent::Inline(clip) => matches(clip),
                    PlacedContent::Shared(reference) => {
                        reference.id.is_some_and(|id| eligible.contains(&id))
                    }
                };
                if selected {
                    placements.push(placement.id);
                }
            }
            if before != placements.len() {
                tracks.push(index);
            }
        }
        if placements.is_empty() {
            return Err(missing());
        }
        Ok((placements, tracks))
    }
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
            signal_taps: Vec::new(),
            row_tap: None,
            coverage_contributions: None,
        }
    }

    pub(super) fn master(track_count: usize) -> Self {
        Self::new((0..track_count).collect(), false, true)
    }

    pub(super) fn lower(
        source: RangeSource<'_>,
        request: &RangeRequest,
        filter: Option<&RangeFilter>,
        sample_rate: u32,
        root: Option<&Path>,
        synchronized: bool,
        full_facts: impl FnOnce() -> Result<Arc<Capabilities>, String>,
    ) -> Result<(Score, Self, Option<Plan>), String> {
        let project = source.project;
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
            let (placements, owning_tracks) =
                source.matching_target_placements(&indices, filter)?;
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
        let tap = filter.and_then(|f| f.tap.as_ref());
        let row_tap = tap.filter(|_| request.capture_buses.is_empty());
        let projected = targeted_selection.is_some()
            || indices.len() != project.tracks.len()
            || row_tap.is_some();
        let mut rows = Self::new(indices, projected, targeted_selection.is_none() && !dry);
        let mut plan = None;
        let mut score = if rows.projected {
            let selection = if let Some((placements, target)) = targeted_selection {
                oc_engine::authored_routes::selection_preview(
                    project,
                    &[],
                    &placements,
                    oc_engine::authored_routes::PreviewTarget {
                        root: target,
                        named_port: matches!(
                            row_tap.and_then(|t| t.port.as_ref()),
                            Some(oc_dsl::address::OutputSelector::Port(_))
                        ),
                    },
                    sample_rate,
                    root,
                )?
            } else {
                let ids: Vec<_> = rows.indices.iter().map(|&i| project.tracks[i].id).collect();
                oc_engine::authored_routes::row_preview(project, &ids, sample_rate, root)?
            };
            let (scope, score) = if request.stems || row_tap.is_some() || source.sampler_coverage {
                let (scope, export) = selection
                    .lower_with_contributions()
                    .map_err(|e| e.to_string())?;
                let mut export = export;
                if let Some(tap) = row_tap {
                    let [row] = rows.indices.as_slice() else {
                        return Err("A signal tap requires one track or placement.".into());
                    };
                    rows.row_tap = Some(
                        export
                            .as_mut()
                            .ok_or("No active source for this tap.")?
                            .row_tap(project.tracks[*row].id, tap)
                            .map_err(|e| e.to_string())?,
                    );
                } else if request.stems
                    && let Some(export) = &export
                {
                    rows.index_sources(project, &export.contributions)?;
                }
                (
                    scope,
                    export.map(|export| {
                        if source.sampler_coverage {
                            rows.coverage_contributions = Some(export.contributions);
                        }
                        export.score
                    }),
                )
            } else {
                selection.lower().map_err(|e| e.to_string())?
            };
            plan = Some(scope);
            // Muted or disconnected selections still own the project clock.
            score.unwrap_or_else(|| Score {
                properties: project.properties(),
                ..crate::state::default_project()
            })
        } else if request.stems || request.tap_count() > 0 {
            let mut export = project
                .lower_with_contributions_and_capabilities(full_facts()?.as_ref())
                .map_err(|error| error.to_string())?;
            if request.stems {
                rows.index_sources(project, &export.contributions)?;
            }
            for name in &request.capture_buses {
                let bus = project
                    .buses
                    .iter()
                    .find(|bus| bus.name == *name)
                    .ok_or_else(|| format!("no bus named '{name}' in this project"))?;
                let slot = match tap {
                    Some(tap) => export.bus_tap(bus, tap.point).map_err(|e| e.to_string())?,
                    None => export
                        .contributions
                        .bus_output(bus.id)
                        .ok_or("Missing lowered bus output")?,
                };
                let node = export
                    .score
                    .buses
                    .get(slot)
                    .ok_or("Missing lowered bus output")?;
                rows.signal_taps.push(SignalTap {
                    owner: bus.id.0,
                    target: name.clone(),
                    kind: crate::render_clock::RenderTap::BusOutput,
                    node: node.name.clone(),
                    muted: bus.muted,
                    stage: None,
                });
            }
            for address in &request.capture_detectors {
                let target = oc_dsl::address::parse_route_destination(address).map_err(
                    |_| "Expected a sidechain destination such as bus(room).fx1.sidechain1",
                )?;
                let (slot, effect) = export
                    .contributions
                    .detector_input(&target)
                    .ok_or("The sidechain must resolve to one active detector input")?;
                let node = export
                    .score
                    .buses
                    .get(slot)
                    .ok_or("Missing lowered detector input")?;
                if rows.signal_taps.iter().any(|tap| tap.node == node.name) {
                    return Err("A detector input was requested twice".into());
                }
                rows.signal_taps.push(SignalTap {
                    owner: effect.0,
                    target: target.canonical_text(),
                    kind: crate::render_clock::RenderTap::DetectorInput,
                    node: node.name.clone(),
                    muted: node.mute,
                    stage: None,
                });
            }
            if !request.capture_stages.is_empty() {
                let document = source
                    .stage_document
                    .ok_or("Stage captures require an authored clip project")?;
                for address in &request.capture_stages {
                    let tap = stages::resolve(document, &export, address)?;
                    if rows.signal_taps.iter().any(|existing| {
                        existing
                            .stage
                            .as_ref()
                            .zip(tap.stage.as_ref())
                            .is_some_and(|(a, b)| a.graph == b.graph)
                    }) {
                        return Err("A physical stage was requested twice".into());
                    }
                    rows.signal_taps.push(tap);
                }
            }
            if synchronized {
                rows.clock = Some(RowClock::new(project, &export.contributions, &rows.owners)?);
            }
            if source.sampler_coverage {
                rows.coverage_contributions = Some(export.contributions);
            }
            export.score
        } else if source.sampler_coverage {
            let export = project
                .lower_playback_with_contributions(full_facts()?.as_ref())
                .map_err(|error| error.to_string())?;
            rows.coverage_contributions = Some(export.contributions);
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
        Ok((score, rows, plan))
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
        for source in map.sources() {
            let Some(row) = source.tap_row() else {
                self.owners.push(None);
                continue;
            };
            let index = *rows
                .get(&row)
                .ok_or("Missing track for a rendered source")?;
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

    pub(super) fn clock_dependencies(
        &self,
        tracks: &[oc_engine::render_cache::TapDependencies],
    ) -> Option<Vec<oc_engine::render_cache::TapDependencies>> {
        self.clock.as_ref().map(|clock| clock.dependencies(tracks))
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

    #[test]
    fn placement_scope_respects_row_and_definition_and_uses_the_whole_loop_clock() {
        use crate::state::clip_document::Candidate;
        let candidate = Candidate::parse(
            r#"@project
  tempo: 120
@clip first | sample: "hit.wav"
@clip second | sample: "other.wav"
@track first_row
  clip: first [0 - 1]
@track second_row
  clip: second [0 - 2]
  clip: first [2 - 4], x3
"#
            .into(),
        )
        .unwrap();
        let document = &candidate.document;
        let project = &document.project;
        let id = project.tracks[1].placements[1].id;
        let mut filter = RangeFilter {
            placement_id: Some(id.0),
            clip_id: Some(project.clips[0].id.0),
            ..Default::default()
        };
        let clock = |filter: &RangeFilter| {
            super::super::range_seconds(
                candidate.prepared_score(),
                Some(document),
                &RangeRequest::default(),
                Some(filter),
            )
        };
        assert_eq!(clock(&filter).unwrap(), (1.0, 4.0));
        for session in [document.session.as_ref(), None] {
            let source = RangeSource {
                project,
                session,
                stage_document: None,
                sampler_coverage: false,
            };
            let select =
                |rows: &[usize], f: &RangeFilter| source.matching_target_placements(rows, f);
            assert_eq!(select(&[0, 1], &filter).unwrap(), (vec![id], vec![1]));
            assert!(select(&[0], &filter).is_err());
            let mut related = filter.clone();
            related.placement_id = None;
            assert_eq!(
                select(&[0, 1], &related).unwrap(),
                (vec![project.tracks[0].placements[0].id, id], vec![0, 1])
            );
            related.instrument_id = Some(42);
            assert!(select(&[0, 1], &related).is_err());
            related = filter.clone();
            related.clip_id = Some(project.clips[1].id.0);
            assert!(select(&[0, 1], &related).is_err());
        }
        filter.placement_id = Some(u64::MAX);
        assert!(clock(&filter).unwrap_err().contains("not found"));
    }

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
            capture_buses: Vec::new(),
            capture_detectors: Vec::new(),
            capture_stages: Vec::new(),
            pre_roll: None,
            float_wav: true,
        };
        let (score, _rows, _) = RangeRows::lower(
            RangeSource {
                project,
                session: None,
                stage_document: None,
                sampler_coverage: false,
            },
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
@clip lead
  - x | preset: p, routes: [sum]
    @0 A4 w

@clip key
  - kick | preset: p, routes: [bus(sum).fx(duck).sidechain1: 100%]
    @0 D3 q
    @1 rest h
    @3 D3 q

@track selected
  clip: lead [0 - 4]
@track control
  clip: key [0 - 4]
"#;
        let project = oc_dsl::authored::parse(base_source).expect("parse sidechain case");
        let placement_id = project.tracks[0].placements[0].id.0;
        let lead_clip = &project.clips[0];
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
        let a_clip = &audible_project.clips[0];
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
