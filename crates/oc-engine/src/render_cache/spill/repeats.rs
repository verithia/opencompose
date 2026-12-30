//! Reuse immutable dry PCM for identical, independently started instruments.
//! The spool owns the samples. Only frame addresses are copied, before any
//! route, fader, pan, send or bus processing. No state survives the request.
use super::*;
use oc_synth::synth::{OpenSynth, load_project_patch};

pub(super) struct Repeats {
    /// A compact dry source can begin later than the timeline origin.
    pub(super) windows: Option<Vec<Option<DryWindow>>>,
    pub(super) borrowed: Vec<bool>,
    pub(super) copies: Vec<Vec<(usize, usize)>>,
}

/// Translate a repeat into the owner's clock. Separate windows stay
/// independent when sharing one buffer would synthesize the gap. Once the
/// final note has ended, a second render of its release would have to replay
/// its attack. In that case keep advancing the existing voices.
fn share_window(
    owner: &mut Range<usize>,
    copy: &Range<usize>,
    shift: usize,
    last_note_end: Option<usize>,
) -> bool {
    let copy = copy.start.saturating_sub(shift)..copy.end.saturating_sub(shift);
    if !copy.is_empty() {
        if owner.start >= owner.end {
            *owner = copy;
        } else if let Some(end) = last_note_end
            && (copy.start > owner.end || copy.end < owner.start)
            && owner.end.min(copy.end) < end
        {
            return false;
        } else {
            owner.start = owner.start.min(copy.start);
            owner.end = owner.end.max(copy.end);
        }
    }
    true
}

struct Candidate<'a> {
    track: usize,
    lane: usize,
    setup: &'a [MidiEvent],
    notes: &'a [MidiEvent],
    params: Vec<(String, ParamValue)>,
    shiftable: Option<bool>,
}

pub(super) fn plan(
    program: &Program<'_>,
    project: &Project,
    graph: &AudioGraph,
    frames: usize,
    demand: Option<&[Range<u64>]>,
    cancel: Option<&render_cancel::CancelToken>,
) -> Result<Repeats, String> {
    let count = project.tracks.len();
    let mut result = Repeats {
        windows: demand.map(|_| vec![None; program.targets.len()]),
        borrowed: vec![false; count],
        copies: vec![Vec::new(); count],
    };
    if !project.properties.tempo_map.is_empty() {
        return Ok(result);
    }
    // Keep one candidate per effective patch. This bounds comparisons by
    // the number of events even for many placements of unrelated phrases.
    let routed_audio = clips_by_track(project);
    let mut first = HashMap::new();
    let mut presets = HashMap::new();
    for preset in &program.project.presets {
        presets.entry(&preset.name).or_insert(preset);
    }
    for (index, track) in project.tracks.iter().enumerate() {
        if render_cancel::stopped(cancel) {
            return Err(render_cancel::cancelled());
        }
        let Some(lane) = program.single_lane(index) else {
            continue;
        };
        let source = &program.project.tracks[lane];
        let preset = source
            .preset
            .as_ref()
            .and_then(|name| presets.get(name))
            .copied();
        // A spillable track can have a transport-driven gain envelope after
        // its dry source. Such a lane can be cropped but its post-gain PCM
        // cannot stand in for another placement.
        let has_gain = !track.gain_automation.is_empty();
        if !track.effects.is_empty()
            || (!has_gain && !graph.track_chains[index].effects.is_empty())
            || !track.clips.is_empty()
            || routed_audio.contains_key(track.name.as_str())
            || track.instrument.is_midi_only()
            || !program.is_unprocessed(lane)
            || !source.effects.is_empty()
            || !source.input_routes.is_empty()
            || preset.is_some_and(|preset| !preset.effects.is_empty())
        {
            continue;
        }
        let events = program.lane(lane);
        if program.eager_work_budget.is_some()
            && let Some(windows) = &mut result.windows
            && preset.is_none_or(|preset| {
                matches!(preset.source.as_deref(), None | Some("soundfont"))
                    || matches!(
                        preset.plugin.as_deref(),
                        Some(oc_synth::synth::PLUGIN_ID | "builtin.test_tone")
                    )
            })
            && !events
                .iter()
                .take_while(|event| event.time_samples < frames as u64)
                .any(instrument_event)
        {
            // The source pass will never open this instrument. Keep its
            // graph slot while charging the empty PCM it actually uses.
            windows[lane] = Some(DryWindow {
                range: 0..0,
                history: DryHistory::Sequential,
            });
            continue;
        }
        // Use the same direct-lane, insert and media proof for both kinds
        // of compact source. No additional track or preset lookup pass.
        if let (Some(needs), Some(windows)) = (demand, &mut result.windows)
            && preset.is_none_or(|p| {
                p.plugin.is_none() && matches!(p.source.as_deref(), None | Some("soundfont"))
            })
            && let Some(first) = events.iter().find(
                |event| matches!(event.event, MidiMessage::NoteOn {velocity, ..} if velocity != 0),
            )
            && first.time_samples < frames as u64
        {
            let end = needs[index].end.min(frames as u64);
            // Keep the original gain-processing origin and block boundaries.
            let start = if has_gain {
                needs[index].start
            } else {
                needs[index].start.max(first.time_samples)
            }
            .min(end);
            windows[lane] = Some(DryWindow {
                range: start as usize..end as usize,
                history: DryHistory::SoundFont(OnceLock::new()),
            });
            continue;
        }
        let Some(preset) = preset else {
            continue;
        };
        let reusable = crate::loudness::can_prepare_in_parallel(preset);
        let bounded_native = program.eager_work_budget.is_some()
            && preset.source.as_deref() == Some("builtin")
            && preset.plugin.as_deref() == Some(oc_synth::synth::PLUGIN_ID)
            && preset.file.is_none()
            && preset.patch.is_none();
        // A pinned trim skips calibration. It can still use a bounded dry
        // replay, while repeat sharing keeps its existing calibration proof.
        if !reusable && !bounded_native {
            continue;
        }
        let Some(notes) = OpenSynth::shiftable_note_program(events) else {
            continue;
        };
        let Some(start) = notes.first().map(|e| e.time_samples) else {
            continue;
        };
        if start >= frames as u64 {
            continue;
        }
        let params = program.proofs.parameters(lane).cloned().unwrap_or_else(|| {
            crate::preset::builtin_track_params_untrimmed(program.project, Some(preset), source)
        });
        // No reading files or measuring calibration in this planning pass.
        // The normalization key indexes candidates. Compare the effective
        // source parameters, including overrides, before sharing any PCM.
        if params.iter().any(|(_, v)| match v {
            ParamValue::String(_) => true,
            ParamValue::Array(values) => values.iter().copied().any(not_canonical),
            _ => v.as_f64().is_some_and(not_canonical),
        }) {
            continue;
        }
        let patch = demand.and_then(|_| load_project_patch(&params, None).ok());
        if let (Some(input), Some(windows), Some(patch)) = (demand, &mut result.windows, &patch) {
            let need = &input[index];
            let bounds = patch.note_program_bounds(events, graph.sample_rate);
            let history = match &bounds {
                Some(b) if patch.can_shift_fresh_notes() => {
                    if patch.monophonic {
                        DryHistory::MonoPhrase
                    } else {
                        DryHistory::Independent {
                            release_frames: b.release_frames,
                        }
                    }
                }
                _ if program.eager_work_budget.is_some() => {
                    DryHistory::SequentialNotes { first_note: start }
                }
                _ => DryHistory::Sequential,
            };
            let span = bounds
                .map(|bound| bound.span)
                .or_else(|| {
                    program.eager_work_budget.as_ref()?;
                    patch.note_program_replay_span(events, graph.sample_rate)
                })
                .unwrap_or(0..frames as u64);
            let overlap = need.start.max(span.start)..need.end.min(span.end);
            let range = if overlap.is_empty() {
                0..0
            } else {
                overlap.start as usize..overlap.end as usize
            };
            windows[lane] = Some(DryWindow { range, history });
        }
        // Each source must observe its own media for synchronized evidence.
        if has_gain || !reusable || program.prove_dependencies {
            continue;
        }
        let setup = &events[..events.len() - notes.len()];
        let key = crate::loudness::normalization_identity(preset);
        let entry = first.entry(key);
        let candidate = match entry {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(Candidate {
                    track: index,
                    lane,
                    setup,
                    notes,
                    params,
                    shiftable: patch.as_ref().map(|p| p.can_shift_fresh_notes()),
                });
                continue;
            }
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        };
        let Some(delta) = start.checked_sub(candidate.notes[0].time_samples) else {
            continue;
        };
        if candidate.params != params
            || !candidate
                .setup
                .iter()
                .map(|e| &e.event)
                .eq(setup.iter().map(|e| &e.event))
            || !matches_shift(candidate.notes, notes, delta, frames as u64)
            || !*candidate.shiftable.get_or_insert_with(|| {
                load_project_patch(&params, None).is_ok_and(|p| p.can_shift_fresh_notes())
            })
        {
            continue;
        }
        if let Some(windows) = &mut result.windows {
            let Some(copy) = windows[lane].clone() else {
                continue;
            };
            let Some(owner) = windows[candidate.lane].as_mut() else {
                continue;
            };
            let independent = owner.recoverable() && copy.recoverable();
            let last_note_end =
                independent.then(|| candidate.notes.last().unwrap().time_samples as usize);
            if !share_window(&mut owner.range, &copy.range, delta as usize, last_note_end) {
                continue;
            }
        }
        result.borrowed[index] = true;
        result.copies[candidate.track].push((index, delta as usize));
    }
    Ok(result)
}

// Numeric equality treats both zeros alike. Decline non-canonical inputs
// rather than borrowing dry samples with different signed-zero bits.
fn not_canonical(value: f64) -> bool {
    !value.is_finite() || value.to_bits() == (-0.0_f64).to_bits()
}

// A bounded render can omit events beyond the last requested frame.
fn matches_shift(original: &[MidiEvent], copy: &[MidiEvent], delta: u64, end: u64) -> bool {
    let until = end - delta;
    original
        .iter()
        .take_while(|e| e.time_samples < until)
        .map(|e| (e.time_samples + delta, &e.event))
        .eq(copy
            .iter()
            .take_while(|e| e.time_samples < end)
            .map(|e| (e.time_samples, &e.event)))
}

impl TrackPcm {
    pub(super) fn shifted(&self, frames: usize, offset: usize, stereo_at: Option<usize>) -> Self {
        let end = frames.saturating_sub(offset);
        let count = self.spans.partition_point(|span| span.timeline.start < end);
        if count == 0 {
            return Self::empty();
        }
        let timeline =
            self.timeline.start + offset..self.spans[count - 1].timeline.end.min(end) + offset;
        let width = if stereo_at.is_some_and(|frame| frame < end) {
            SourceWidth::Stereo
        } else {
            SourceWidth::Mono
        };
        Self {
            spans: Arc::clone(&self.spans),
            offset,
            timeline,
            width,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(params: &str) -> Project {
        oc_dsl::authored::parse(&format!(
            r#"@project
  tempo: 120
@preset keys | source: builtin, plugin: "builtin.open_synth"
  params: {{amp.release: 0.15s, {params}}}
@clip line
  - keys | preset: keys, ch: 1, routes: [master]
    @0q C4 q
    @1q E4 q
@track keys
  clip: line [0q - 2q]
  clip: line [2q - 4q]
  clip: line [4q - 6q]
@master
  effects:
    - reverb: decay=0.8s, mix=28%
"#
        ))
        .unwrap()
        .lower()
        .unwrap()
    }

    #[test]
    fn repeat_windows_share_continuous_spans_and_release_tails() {
        let mut owner = 0..0;
        assert!(share_window(&mut owner, &(28..31), 20, Some(10)));
        assert_eq!(owner, 8..11);
        assert!(!share_window(&mut owner, &(40..44), 40, Some(10)));
        assert_eq!(owner, 8..11);
        assert!(share_window(&mut owner, &(44..48), 40, Some(10)));
        assert_eq!(owner, 4..11);
        assert!(share_window(&mut owner, &(63..66), 60, Some(10)));
        assert_eq!(owner, 3..11);
        // A source without independent attack recovery has to run through
        // the gap anyway. Keep a single voice history in that case.
        assert!(share_window(&mut owner, &(70..71), 70, None));
        assert_eq!(owner, 0..11);
        assert!(share_window(&mut owner, &(72..74), 60, Some(10)));
        assert_eq!(owner, 0..14);
    }

    #[test]
    fn compact_reservation_keeps_aux_and_sequential_replay_budgets() {
        let score = oc_dsl::parse("@project\n@track keys | instrument: keys/piano\n").unwrap();
        let mut prepared = program::Fixture::new(&score, 8_000);
        let mut program = prepared.program();
        assert_eq!(program.retained_frames(0, 1_000, 2_000), 2_000);
        let lane = program.single_lane(0).unwrap();
        let mut windows = vec![None; program.targets.len()];
        windows[lane] = Some(DryWindow {
            range: 800..960,
            history: DryHistory::SoundFont(OnceLock::new()),
        });
        program.source_windows = Some(windows);
        assert_eq!(program.retained_frames(0, 1_000, 2_000), 320);
        assert_eq!(program.retained_frames(0, 1_000, 3_000), 3_000);
        assert_eq!(program.retained_frames(0, 1_000, 0), 0);
        for (history, expected) in [
            (DryHistory::Independent { release_frames: 0 }, 320),
            (DryHistory::MonoPhrase, 320),
            (DryHistory::Sequential, 1920),
        ] {
            program.source_windows.as_mut().unwrap()[lane]
                .as_mut()
                .unwrap()
                .history = history;
            assert_eq!(program.retained_frames(0, 1_000, 2_000), expected);
            assert_eq!(program.retained_frames(0, 1_000, 3_000), 3_000);
        }
    }

    #[test]
    fn polyphonic_cuts_share_the_admitted_release_bound() {
        let score = fixture("amp.damping: 0.0");
        let mut prepared = program::Fixture::new(&score, 8000);
        let program = prepared.program();
        let graph = RenderCache::new().graph_for(&score, 8000, None).unwrap();
        let demand = [0..10_000, 0..0, 0..0];
        let planned = plan(&program, &score, &graph, 21003, Some(&demand), None).unwrap();
        let windows = planned.windows.unwrap();
        let lane = program.single_lane(0).unwrap();
        let dry = windows[lane].as_ref().unwrap();
        let DryHistory::Independent { release_frames } = dry.history else {
            panic!("expected independently recoverable voices");
        };
        assert_eq!(release_frames, 1_201);
        assert_eq!(dry.range.end as u64, 8_000 + release_frames);
    }

    #[test]
    fn mono_repeat_across_a_seek_keeps_disjoint_dry_windows() {
        let score = fixture("voice.mono: true, voice.legato: true, voice.glide: 0.06s");
        let mut prepared = program::Fixture::new(&score, 8000);
        let program = prepared.program();
        let cache = RenderCache::new();
        let graph = cache.graph_for(&score, 8000, None).unwrap();
        let demand = [7600..8400, 7600..8400, 7600..8400];
        let repeats = plan(&program, &score, &graph, 21003, Some(&demand), None).unwrap();
        let windows = repeats.windows.unwrap();
        for (track, expected) in [(0, 7600..8400), (1, 8000..8400)] {
            assert!(!repeats.borrowed[track]);
            let lane = program.single_lane(track).unwrap();
            let window = windows[lane].as_ref().unwrap();
            assert!(matches!(window.history, DryHistory::MonoPhrase));
            assert_eq!(window.range, expected);
        }
    }

    #[test]
    fn automated_sources_charge_only_demand_and_render_at_the_absolute_clock() {
        let score = oc_dsl::authored::parse(
            r#"@project
  tempo: 120
@preset bass | source: builtin, plugin: "builtin.open_synth"
  params: {voice.mono: true, voice.glide: 0.07s, voice.legato: true, amp.release: 0.3s}
@preset piano | source: soundfont
  program: 0
@clip line
  - low | preset: bass, ch: 1
    @0q C3 q
    @1q G3 q
    @2q C3 q
    @3q D3 q
  - high | preset: piano, ch: 2
    @0q C4 q
    @3q G4 q
@clip fade | automation: clip(line).high.mix.vol
  @0q 20%
  @8q 80%
@track keys
  clip: line [0q - 4q]
  clip: line [4q - 8q]
  clip: fade [0q - 8q]
"#,
        )
        .unwrap()
        .lower()
        .unwrap();
        let rate = 8_000;
        let font = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal-test.sf2");
        let full = RenderCache::new()
            .render_full(&score, &font, rate, &mut HashMap::new())
            .unwrap();
        let mut cache = RenderCache::new();
        let graph = cache.graph_for(&score, rate, None).unwrap();
        let mut fixture = program::Fixture::new(&score, rate);
        let mut program = fixture.program();
        let range = 15_881..16_963;
        let demand = vec![range.clone(); score.tracks.len()];
        let frames = range.end as usize;
        let repeats = plan(&program, &score, &graph, frames, Some(&demand), None).unwrap();
        program.source_windows = repeats.windows;
        let mut budget =
            PcmBudget::with_limit(2 * (range.end - range.start) as usize * size_of::<[f32; 2]>());
        assert!(budget.stereo(frames, 1).is_err());
        let automated = score
            .tracks
            .iter()
            .position(|track| !track.gain_automation.is_empty())
            .unwrap();
        assert!(matches!(
            program
                .window(program.single_lane(automated).unwrap())
                .unwrap()
                .history,
            DryHistory::SoundFont(_)
        ));
        for track in 0..score.tracks.len() {
            let mut lane_budget = budget;
            lane_budget
                .stereo(program.retained_frames(track, frames, 2 * frames), 1)
                .unwrap();
        }
        let result = cache
            .render_audition_range(
                &score,
                &font,
                rate,
                &mut HashMap::new(),
                crate::render_cache::RangeRenderRequest {
                    start_sample: range.start,
                    end_sample: range.end,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert_eq!(result.audition_start, Some(range.start));
        let reference = &full[range.start as usize * 2..frames * 2];
        assert!(reference.iter().any(|sample| sample.abs() > 0.001));
        assert_eq!(result.audio.len(), reference.len());
        assert!(
            result
                .audio
                .iter()
                .zip(reference)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }

    #[test]
    fn independent_repeats_share_only_the_dry_spans_across_batches() {
        let score = fixture("noise.level: 0.05, unison.voices: 3");
        assert_eq!(score.tracks.len(), 3);
        let rate = 8000;
        let font = Path::new("unused.sf2");
        let mut reference = RenderCache::new();
        let full = reference
            .render_full(&score, font, rate, &mut HashMap::new())
            .unwrap();
        let mut cache = RenderCache::new();
        cache.sample_rate = rate;
        cache.set_pattern_previews(false);
        cache.track_source_tails = vec![0; 3];
        let mut prepared = program::Fixture::new(&score, rate);
        let program = prepared.program();
        let frames = 21_003;
        let graph = cache.graph_for(&score, rate, None).unwrap();
        let repeats = plan(&program, &score, &graph, frames, None, None).unwrap();
        assert_eq!(repeats.copies[0], [(1, 8000), (2, 16000)]);
        assert_eq!(repeats.borrowed, [false, true, true]);
        cache.spill_retain_window = Some(0..frames);
        let actual = cache
            .render_spilled_mix(
                &score,
                &score,
                font,
                Plan {
                    mix: None,
                    program,
                    frames: frames as u64,
                    batches: vec![vec![2], vec![0], vec![1]],
                    plugins: &mut HashMap::new(),
                    workers: Default::default(),
                },
            )
            .unwrap();
        assert!(actual[32000..].iter().any(|s| s.abs() > 1e-4));
        assert_eq!(actual.len(), frames * 2);
        assert!(
            actual
                .iter()
                .zip(&full)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }

    #[test]
    fn a_moving_patch_or_lane_override_is_not_a_repeated_source() {
        let rate = 8000;
        let mut cache = RenderCache::new();
        cache.sample_rate = rate;
        let score = fixture("lfo.pitch: 12ct");
        let graph = cache.graph_for(&score, rate, None).unwrap();
        let mut prepared = program::Fixture::new(&score, rate);
        let moving = plan(&prepared.program(), &score, &graph, 24_000, None, None).unwrap();
        assert!(!moving.borrowed.iter().any(|&x| x));

        let mut score = fixture("noise.level: 0.02");
        score.tracks[1].engine_params = Some(vec![("noise.level".into(), ParamValue::Number(0.4))]);
        let mut prepared = program::Fixture::new(&score, rate);
        let overridden = plan(&prepared.program(), &score, &graph, 24_000, None, None).unwrap();
        assert_eq!(overridden.borrowed, [false, false, true]);
    }

    #[test]
    fn routed_media_and_cancelled_plans_never_borrow_a_lane() {
        let mut score = fixture("noise.level: 0.01");
        let media = oc_dsl::authored::parse(
            "@project\n@clip hit | sample: \"hit.wav\"\n\n@track bed\n  clip: hit [0q - 1q]\n",
        )
        .unwrap()
        .lower()
        .unwrap();
        score.tracks[2].clips = media.tracks[0].clips.clone();
        let destination = score.tracks[1].name.clone();
        score.audio_clips_mut().next().unwrap().track = destination;
        let mut prepared = program::Fixture::new(&score, 8000);
        let program = prepared.program();
        let graph = AudioGraph::from_project(&score, 8000);
        let repeats = plan(&program, &score, &graph, 24_000, None, None).unwrap();
        assert!(!repeats.borrowed.iter().any(|&x| x));
        let cancel = render_cancel::CancelToken::new();
        cancel.cancel();
        assert!(plan(&program, &score, &graph, 24_000, None, Some(&cancel)).is_err());
    }

    #[test]
    fn clipping_a_repeat_preserves_file_offsets_and_can_change_pan_law() {
        let original = TrackPcm::from_parts(
            vec![
                StoredSpan {
                    file_frame: 9,
                    timeline: 1..3,
                },
                StoredSpan {
                    file_frame: 11,
                    timeline: 4..5,
                },
            ],
            SourceWidth::Stereo,
        );
        let pcm = [0., 0., 1., 1., 2., 2., 0., 0., 1., -1.];
        let copy = original.shifted(pcm.len() / 2, 3, SourceWidth::first_difference(&pcm));
        assert_eq!(copy.timeline, 4..5);
        assert_eq!(copy.width, SourceWidth::Mono);
        assert!(Arc::ptr_eq(&original.spans, &copy.spans));
        assert_eq!(copy.spans[0].file_frame, 9);
    }
}
