use super::{Cow, Path, PathBuf, Project, RenderState};
use oc_dsl::ast::RouteKind;
use std::sync::Arc;

/// An audition can omit a permanently muted instrument while retaining its
/// timing contribution from an already prepared copy of the same project.
pub(super) struct PreviewTiming {
    keep: Arc<[bool]>,
    source_latencies: Vec<u32>,
}

impl PreviewTiming {
    pub(super) fn keeps_source(&self, track: usize) -> bool {
        self.keep.get(track).copied().unwrap_or(false)
    }

    pub(super) fn omitted_source_latencies(&self) -> Vec<u32> {
        self.source_latencies.clone()
    }

    pub(super) fn track_mask(&self) -> Arc<[bool]> {
        Arc::clone(&self.keep)
    }
}

impl RenderState {
    pub(super) fn preview_keeps_lane(&self, lane: usize) -> bool {
        self.preview_timing
            .as_ref()
            .is_none_or(|preview| preview.keeps_source(self.source_tracks[lane]))
    }

    pub(super) fn load_track_preview(
        &mut self,
        project: Cow<'_, Project>,
        soundfont_path: PathBuf,
        root: Option<PathBuf>,
        start_frame: u64,
    ) -> Result<(), String> {
        let prepared = self.preview_source_timing(&project, &soundfont_path, root.as_deref());
        if let Some(timing) = &prepared
            && self.can_use_prepared_mix(timing.track_mask().iter().copied())
        {
            self.install_prepared_mix(project, prepared, start_frame);
            return Ok(());
        }
        let timing = prepared.unwrap_or_else(|| PreviewTiming {
            keep: source_selection_for(&project),
            source_latencies: vec![0; project.tracks.len()],
        });
        let previous_root = std::mem::replace(&mut self.root, root);
        let result = self.replace_project(
            project,
            soundfont_path,
            super::ClipLoad::Progressive(start_frame),
            Some(timing),
        );
        if result.is_err() {
            self.root = previous_root;
        }
        result
    }

    pub(super) fn can_restore_prepared_arrangement(
        &self,
        project: &Project,
        soundfont_path: &Path,
        root: Option<&Path>,
    ) -> bool {
        self.preview_timing.is_some()
            && self.can_use_prepared_mix(source_selection_for(project).iter().copied())
            && self.matches_prepared_mix(project, soundfont_path, root)
    }

    fn can_use_prepared_mix(&self, required: impl Iterator<Item = bool>) -> bool {
        self.dsp_pristine
            && self.dsp_cursor == 0
            && !self.playing
            && self.pending_sources.is_empty()
            && !self.processing_fault
            && self.deferred.is_none()
            && self.exact_seek.is_none()
            && self.loop_replay.is_none()
            && self.joining_lane.is_none()
            && required
                .enumerate()
                .all(|(index, needed)| !needed || self.source_tracks.contains(&index))
    }

    pub(super) fn install_prepared_mix(
        &mut self,
        project: Cow<'_, Project>,
        timing: Option<PreviewTiming>,
        cursor: u64,
    ) {
        if let Some(graph) = &mut self.graph {
            graph.apply_mixer_state_at_origin(&project);
        }
        self.clip_lanes
            .set_track_mask(timing.as_ref().map(PreviewTiming::track_mask), cursor);
        self.preview_timing = timing;
        self.project = Some(project.into_owned());
        self.source_epoch = self.source_epoch.wrapping_add(1);
        self.play_end_frame = None;
        self.seek_target = None;
        self.loop_chase = None;
        self.ring_prefilled = false;
        self.warm_fill = false;
    }

    fn matches_prepared_mix(
        &self,
        project: &Project,
        soundfont_path: &Path,
        root: Option<&Path>,
    ) -> bool {
        let Some(current) = &self.project else {
            return false;
        };
        if self.processing_failed()
            || self.root.as_deref() != root
            || self.soundfont_path != soundfont_path
            || current.tracks.len() != project.tracks.len()
            || !self.clip_lanes.prepared_media_is_current(current, root)
        {
            return false;
        }
        // Warm-up can load relative paths; the audition carries resolved paths.
        let Ok(mut current) = oc_engine::block_source::prepare_project(current, root) else {
            return false;
        };
        for (track, incoming) in current.tracks.iter_mut().zip(&project.tracks) {
            track.mix.mute = incoming.mix.mute;
            track.mix.solo = incoming.mix.solo;
        }
        &current == project
    }

    fn preview_source_timing(
        &self,
        project: &Project,
        soundfont_path: &Path,
        root: Option<&Path>,
    ) -> Option<PreviewTiming> {
        let graph = self.graph.as_ref()?;
        if !self.matches_prepared_mix(project, soundfont_path, root) {
            return None;
        }

        // A track tap is pre-mute. Sends and auxiliary outputs into busses
        // share the track mute gate, so a bus key makes no additional muted
        // instrument audible. The prepared graph owns the key dependencies.
        let keep: Arc<[bool]> = project
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| !track.mix.mute || graph.is_key_source(index))
            .collect();
        let source_latencies = graph
            .source_latencies()
            .iter()
            .zip(keep.iter())
            .map(|(&latency, &kept)| if kept { 0 } else { latency })
            .collect();
        Some(PreviewTiming {
            keep,
            source_latencies,
        })
    }
}

/// While the graph is cold, keep declared pre-mute keys and control feeds.
pub(super) fn source_selection_for(project: &Project) -> Arc<[bool]> {
    let legacy_keys = project
        .tracks
        .iter()
        .flat_map(|track| &track.effects)
        .chain(project.buses.iter().flat_map(|bus| &bus.effects))
        .chain(project.master.iter().flat_map(|master| &master.effects))
        .filter_map(|effect| effect.sidechain_source.as_deref());
    let authored_keys = project
        .tracks
        .iter()
        .flat_map(|track| &track.input_routes)
        .chain(project.buses.iter().flat_map(|bus| &bus.input_routes))
        .chain(
            project
                .master
                .iter()
                .flat_map(|master| &master.input_routes),
        )
        .filter(|route| route.kind == RouteKind::Audio)
        .map(|route| route.source.as_str());
    let keys: super::HashSet<_> = legacy_keys.chain(authored_keys).collect();
    let names: super::HashSet<_> = project
        .tracks
        .iter()
        .map(|track| track.name.as_str())
        .collect();
    // A bus key may have arbitrary upstream track and bus routing.
    let bus_key = keys.iter().any(|key| !names.contains(key));
    let control_feeds: super::HashSet<_> = project
        .properties
        .control_sources
        .iter()
        .map(|control| control.source_track.as_str())
        .collect();
    project
        .tracks
        .iter()
        .map(|track| {
            bus_key
                || !track.mix.mute
                || keys.contains(track.name.as_str())
                || control_feeds.contains(track.name.as_str())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::solo_preview_project;
    use std::sync::atomic::Ordering;

    fn keyed_project() -> Project {
        oc_dsl::parse(
            r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 250, amplitude: 0.2}
@preset delayed
  source: builtin
  plugin: "builtin.test_tone"
  effects:
    - compression: lookahead=10ms
@track selected | preset: tone, instrument: synth/lead
  mix: | output: wet
  @phrase part [1:1 - 2:1]
    C4 w mf
@track key | preset: tone, instrument: synth/lead
  @phrase part [1:1 - 2:1]
    C3 w mf
@track other | preset: delayed, instrument: synth/lead
  mix: | output: detector
  @phrase part [1:1 - 2:1]
    E4 w mf
@bus detector
  routes: [master]
@bus wet
  routes: [master]
  effects:
    - compression: threshold=-32dB, sidechain=detector
    - compression: threshold=-32dB
  route: audio key -> fx2
"#,
        )
        .unwrap()
    }

    #[test]
    fn pristine_arrangement_can_switch_mix_and_play_before_any_dsp_reuse_is_unsafe() {
        let project = keyed_project();
        let solo = solo_preview_project(&project, 0).unwrap();
        let mut active = RenderState::new(8_000);
        active.load_project(&project, PathBuf::new()).unwrap();
        let builds = active.instrument_instantiations.load(Ordering::Relaxed);

        active
            .load_track_preview(Cow::Borrowed(&solo), PathBuf::new(), None, 0)
            .unwrap();
        assert_eq!(
            active.instrument_instantiations.load(Ordering::Relaxed),
            builds
        );
        assert_eq!(active.source_tracks, [0, 1, 2]);
        assert!(active.preview_keeps_lane(1));
        assert!(!active.preview_keeps_lane(2));
        // Cancelling before rendering can reopen the same fully prepared mix.
        active
            .load_project_from(Cow::Borrowed(&project), PathBuf::new(), None, 0)
            .unwrap();
        assert_eq!(
            active.instrument_instantiations.load(Ordering::Relaxed),
            builds
        );
        assert!(active.preview_timing.is_none());

        let mut full = RenderState::new(8_000);
        full.load_project(&project, PathBuf::new()).unwrap();
        let mut expected_preview = RenderState::new(8_000);
        expected_preview
            .load_project(&solo, PathBuf::new())
            .unwrap();
        active
            .load_track_preview(Cow::Borrowed(&solo), PathBuf::new(), None, 0)
            .unwrap();
        let pcm = active.render_chunk(512);
        assert_eq!(pcm, expected_preview.render_chunk(512));
        assert!(pcm.iter().any(|sample| sample.abs() > 1e-5));
        assert_eq!(active.track_event_cursors[2], 0);
        active.seek_to(0).unwrap();
        assert!(!active.can_restore_prepared_arrangement(&project, Path::new(""), None));
        active
            .load_project_from(Cow::Borrowed(&project), PathBuf::new(), None, 0)
            .unwrap();
        assert_eq!(active.render_chunk(512), full.render_chunk(512));
        assert!(active.track_event_cursors[2] > 0);
    }

    #[test]
    fn rewinding_a_hosted_preview_does_not_mark_its_state_pristine() {
        let project = hosted_keyed_project();
        let mut active = RenderState::new(8_000);
        active.load_project(&project, PathBuf::new()).unwrap();
        let solo = solo_preview_project(&project, 0).unwrap();
        active
            .load_track_preview(Cow::Borrowed(&solo), PathBuf::new(), None, 0)
            .unwrap();
        assert!(!active.render_chunk(512).is_empty());
        active.seek_to(0).unwrap();
        assert_eq!(active.dsp_cursor, 0);
        let builds = active.instrument_instantiations.load(Ordering::Relaxed);

        active
            .load_project_from(Cow::Borrowed(&project), PathBuf::new(), None, 0)
            .unwrap();
        assert_eq!(
            active.instrument_instantiations.load(Ordering::Relaxed) - builds,
            2
        );
        assert!(active.dsp_pristine);
        let mut fresh = RenderState::new(8_000);
        fresh.load_project(&project, PathBuf::new()).unwrap();
        assert_eq!(active.render_chunk(512), fresh.render_chunk(512));
    }

    fn hosted_keyed_project() -> Project {
        let mut project = keyed_project();
        for preset in &mut project.presets {
            preset.source = Some("vst3".into());
            preset.plugin = Some("test.fake.two_bus".into());
            preset.params.clear();
        }
        project
    }

    #[test]
    fn failed_full_mix_build_returns_the_untouched_sources_to_the_preview() {
        let root = tempfile::tempdir().unwrap();
        let directory = Some(root.path().to_path_buf());
        let tape = oc_dsl::parse(
            "@project\n@track other | instrument: audio/clip\n@audio_clip absent [1:1 - 2:1] | track: other\n  file: \"absent.wav\"\n",
        ).unwrap();
        let mut project = hosted_keyed_project();
        project
            .set_audio_clips([tape.audio_clip(0).unwrap().clone()])
            .unwrap();
        let mut active = RenderState::new(8_000);
        active
            .load_project_from(
                Cow::Borrowed(&project),
                PathBuf::new(),
                directory.clone(),
                0,
            )
            .unwrap();
        let project =
            oc_engine::block_source::prepare_project(&project, Some(root.path())).unwrap();
        let solo = solo_preview_project(&project, 0).unwrap();
        active
            .load_track_preview(Cow::Borrowed(&solo), PathBuf::new(), directory, 0)
            .unwrap();
        assert!(!active.render_chunk(512).is_empty());
        let ports = active.renderers[2].output_ports();
        let builds = active.instrument_instantiations.load(Ordering::Relaxed);

        let error = active.load_project(&project, PathBuf::new()).unwrap_err();
        assert!(error.contains("absent.wav"), "{error}");
        assert_eq!(
            active.instrument_instantiations.load(Ordering::Relaxed) - builds,
            2
        );
        assert_eq!(active.renderers[2].output_ports(), ports);
        assert_eq!(active.project.as_ref().unwrap(), &solo);
        assert!(!active.render_chunk(512).is_empty());
    }

    #[test]
    fn warm_track_preview_keeps_pre_mute_keys_and_the_full_graph_delay() {
        use oc_dsl::ast::{Send, SendSource};

        let mut project = keyed_project();
        let mut aux = project.presets[0].clone();
        aux.name = "aux".into();
        aux.source = Some("vst3".into());
        aux.plugin = Some("test.fake.two_bus".into());
        aux.params.clear();
        project.tracks[0].preset = Some(aux.name.clone());
        project.presets.push(aux);
        project.tracks[0].mix.latency_offset = 32;
        project.tracks[0].mix.sends.push(Send {
            target: "wet".into(),
            amount: 0.5,
            source: Some(SendSource {
                owner: "selected".into(),
                output: 2,
            }),
            pre_fader: false,
            pan: 0.0,
            destination: None,
            tap: Default::default(),
            layout: None,
            scope: Default::default(),
            name: None,
        });
        project.tracks[2].mix.sends.push(Send {
            target: "wet".into(),
            amount: 0.5,
            source: None,
            pre_fader: false,
            pan: 0.0,
            destination: None,
            tap: Default::default(),
            layout: None,
            scope: Default::default(),
            name: None,
        });
        let mut active = RenderState::new(8_000);
        active.load_project(&project, PathBuf::new()).unwrap();
        assert_eq!(active.source_tracks, [0, 1, 2]);
        assert!(active.graph.as_ref().unwrap().source_latencies()[2] > 0);
        assert!(active.graph.as_ref().unwrap().is_key_source(1));
        let _ = active.render_chunk(512);

        let solo = solo_preview_project(&project, 0).unwrap();
        let mut reference = RenderState::new(8_000);
        reference.load_project(&solo, PathBuf::new()).unwrap();
        let before = active.instrument_instantiations.load(Ordering::Relaxed);
        active
            .load_track_preview(Cow::Borrowed(&solo), PathBuf::new(), None, 0)
            .unwrap();
        assert_eq!(active.source_tracks, [0, 1]);
        assert_eq!(
            active.instrument_instantiations.load(Ordering::Relaxed) - before,
            2
        );
        assert_eq!(
            active.graph.as_ref().unwrap().source_latencies(),
            reference.graph.as_ref().unwrap().source_latencies()
        );
        assert_eq!(
            active.chain_latency_frames.load(Ordering::Relaxed),
            reference.chain_latency_frames.load(Ordering::Relaxed)
        );
        let graph = active.graph.as_ref().unwrap();
        assert_eq!(
            graph
                .latency_readout_for("selected")
                .unwrap()
                .applied_offset_samples,
            32
        );
        for _ in 0..4 {
            let expected = reference.render_chunk(512);
            assert!(expected.iter().any(|sample| sample.abs() > 1e-5));
            assert_eq!(active.render_chunk(512), expected);
        }
        assert!(
            active.aux_buffers[&(0, 1)]
                .iter()
                .any(|sample| sample.abs() > 1e-5)
        );

        // Once the project stamp changes, the old source delay is inadmissible.
        let mut edited = solo;
        edited.presets[1].effects.clear();
        active
            .load_track_preview(Cow::Borrowed(&edited), PathBuf::new(), None, 0)
            .unwrap();
        assert_eq!(active.source_tracks, [0, 1, 2]);
        assert_eq!(active.graph.as_ref().unwrap().source_latencies()[2], 0);
    }

    #[test]
    fn cold_track_preview_keeps_the_pre_mute_audio_input_route() {
        let mut project = keyed_project();
        project.buses[1].effects[0].sidechain_source = None;
        let solo = solo_preview_project(&project, 0).unwrap();
        let mut preview = RenderState::new(8_000);
        preview
            .load_track_preview(Cow::Borrowed(&solo), PathBuf::new(), None, 0)
            .unwrap();
        assert_eq!(preview.source_tracks, [0, 1]);

        let mut no_key = solo;
        no_key.buses[1].input_routes.clear();
        let mut reference = RenderState::new(8_000);
        reference
            .load_track_preview(Cow::Borrowed(&no_key), PathBuf::new(), None, 0)
            .unwrap();
        assert_eq!(reference.source_tracks, [0]);
        let keyed = preview.render_chunk(4096);
        let unkeyed = reference.render_chunk(4096);
        let energy = |pcm: &[f32]| pcm.iter().map(|sample| sample * sample).sum::<f32>();
        assert!(energy(&unkeyed) > 0.0);
        assert!(energy(&keyed) < energy(&unkeyed) * 0.9);
    }
}
