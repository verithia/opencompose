//! Map selected sample windows to audio clips. Source processing with no
//! faithful score representation fails before a partial track is published.
use super::*;
use crate::ast::{AudioClip, AudioFadeCurves, ParamValue, TimeRange};
use contributions::{PassId, Performance, Source};

pub(super) fn samples<'a: 'mix, 'mix>(
    plan: &mut Schedule<'a>,
    output: &mut score::Project,
    clock: &Clock,
    mut contributions: Option<&mut ContributionMap>,
    preview: Option<&'mix projection::Scope<'_>>,
) -> Result<BTreeMap<String, &'mix OutputMix>> {
    // File sharing belongs to the media cache. A physical tap can group
    // passes only while they belong to the same row and have identical preview routing.
    let mut tracks = BTreeMap::new();
    let mut mixes = BTreeMap::new();
    let mut order = 0;
    let mut vocals = vocal::Windows::new(plan);
    for occurrence in &plan.occurrences {
        let ClipContent::Sample(s) = &occurrence.clip.content else {
            continue;
        };
        let p = occurrence.placement;
        let w = occurrence.window;
        let (group, mix) = match preview {
            Some(scope) => scope.sample_mix(p.id)?,
            None => (0, &s.mix),
        };
        let (index, extra_bytes) = *tracks
            .entry((occurrence.clip.id, occurrence.row, group))
            .or_insert_with(|| {
                let mut key = instance_key(&occurrence.clip.name, "sample");
                // Preserve the existing score name for the first output. The
                // extra unescaped dot cannot occur inside an instance component.
                let base_len = key.len();
                if mixes.contains_key(&key) {
                    key.push_str(&format!(".{}", p.id.0));
                }
                let index = output.tracks.len();
                let mut track = score_adapter::source_track(&key);
                track.instrument = score::InstrumentPath::new("audio", "clip");
                track.preset = None;
                track.mix.stereo_balance = s.stereo_balance;
                if let Some(map) = contributions.as_deref_mut() {
                    map.sources.push(Source {
                        row: occurrence.row,
                        detector_only: false,
                        clip: occurrence.clip.id,
                        performance: Performance::Sample { clips: Vec::new() },
                        main: Some(mix.into()),
                    });
                }
                output.tracks.push(track);
                let suffix = key.len() - base_len;
                mixes.insert(key, mix);
                (index, 2 * suffix)
            });
        // Both the audio name and its track reference contain the suffix.
        plan.budget.payload(extra_bytes)?;
        let track = &mut output.tracks[index];
        if !s.bypass_processing.unwrap_or_default() {
            plan.budget.charge(s.gain_envelope.len() + s.warp.len())?;
        }
        let clip = sample_pass(
            clock,
            p,
            w,
            s,
            &occurrence.clip.name,
            format!("{}.{}.{}", track.name, p.id.0, occurrence.index),
            track.name.clone(),
        )?;
        if let Some(map) = contributions.as_deref_mut() {
            let Performance::Sample { clips } = &mut map.sources[index].performance else {
                return Err(LowerError::InvalidProject);
            };
            clips.push(PassId {
                placement: p.id,
                pass: occurrence.index,
            });
        }
        vocals.record(occurrence, s, &clip.name, &mut plan.budget)?;
        track.clips.push_audio_at(order, clip);
        order += 1;
    }
    vocals.project(&mut plan.budget, output)?;
    Ok(mixes)
}

impl PreparedClock {
    /// Project a single sample pass through the playback mapper without
    /// scheduling the rest of the document. Media bounds remain engine-owned.
    pub fn sample_pass_audio(
        &self,
        placement: &Placement,
        window: PlacementPass,
        sample: &SampleClip,
        clip_name: &str,
    ) -> Result<AudioClip> {
        sample_pass(
            &self.0,
            placement,
            window,
            sample,
            clip_name,
            clip_name.to_owned(),
            instance_key(clip_name, "sample"),
        )
    }
}

fn sample_pass(
    clock: &Clock,
    p: &Placement,
    w: Window,
    s: &SampleClip,
    clip_name: &str,
    name: String,
    track: String,
) -> Result<AudioClip> {
    let unsupported = || gap(clip_name, PlaybackGap::ClipSource);
    let start = clock.seconds(w.start)?;
    let end = clock.seconds(w.end)?;
    let fades = &p.fades;
    let (head, _, total) = clock.span(p)?;
    let tail = head.checked_add(total)?;
    let fade = |length: Option<ClipOffset>, entrance: bool| -> Result<f64> {
        if (entrance && w.start != head) || (!entrance && w.end != tail) {
            return Ok(0.0);
        }
        let seconds = match length {
            None => 0.0,
            Some(ClipOffset::Seconds(t)) => t.to_f64(),
            Some(ClipOffset::Quarters(q)) if entrance => {
                clock.seconds(w.start.checked_add(q)?)? - start
            }
            Some(ClipOffset::Quarters(q)) => end - clock.seconds(w.end.checked_sub(q)?)?,
        };
        if seconds > end - start + f64::EPSILON {
            return Err(unsupported());
        }
        Ok(seconds)
    };
    if fades.crossfade.is_some() {
        return Err(unsupported());
    }
    let fade_in = fade(fades.fade_in, true)?;
    let fade_out = fade(fades.fade_out, false)?;
    let bypass = s.bypass_processing.unwrap_or_default();
    let reverse = !bypass && s.reverse.unwrap_or_default();
    let pitch = s
        .pitch
        .map_or(0.0, |t| t.semitones + t.cents.unwrap_or_default() / 100.0);
    let linked = s.keep_pitch == Some(false);
    // The rate belongs to the entire source, never to the visible or
    // final partial pass. Tempo following needs an explicit source clock.
    let mut stretch = s.stretch.unwrap_or(1.0) / s.speed.unwrap_or(1.0);
    let mut warp_markers = Vec::new();
    let mut gain_envelope = Vec::new();
    if !bypass {
        let source_gap =
            |detail: &str| gap(format!("{} ({detail})", clip_name), PlaybackGap::ClipSource);
        if s.tempo_follow == Some(true) {
            let source = s
                .source_tempo
                .ok_or_else(|| source_gap("tempo_follow requires source_tempo"))?;
            if clock
                .0
                .has_tempo_change_between(w.origin.to_f64().max(0.0), w.end.to_f64())
            {
                return Err(source_gap("tempo_follow across a tempo change"));
            }
            let bpm = clock
                .0
                .tempo_at_quarter(w.start.to_f64())
                .map_err(WindowError::Clock)?;
            stretch *= source / bpm;
        }
        // Musical pitch compensation uses the rounded resampler rate,
        // which is only known when the engine prepares the clip.
        let bounds = score::AUDIO_CLIP_STRETCH_RATIO;
        if (linked || pitch == 0.0) && !bounds.contains(&stretch) {
            return Err(source_gap(&format!(
                "stretch ratio {stretch:.4} is outside {}..={}",
                bounds.start(),
                bounds.end()
            )));
        }
        for anchor in &s.warp {
            let source_seconds = anchor.source.to_f64();
            let target_seconds = anchor.destination.to_f64() * stretch;
            if source_seconds == 0.0 && target_seconds == 0.0 {
                continue;
            }
            warp_markers.push(score::AudioWarpMarker {
                source_seconds,
                target_seconds,
            });
        }
        for point in &s.gain_envelope {
            gain_envelope.push(score::GainEnvelopePoint {
                position: point.at.to_f64(),
                gain_db: mixer::db(Some(point.level))?,
                authored_position: None,
            });
        }
    }
    let mut gain_db = mixer::db(s.gain.filter(|_| !bypass))? + mixer::db(p.trim)?;
    // A single held point is a constant gain in the playback score.
    if let [point] = gain_envelope.as_slice() {
        gain_db += point.gain_db;
        gain_envelope.clear();
    }
    Ok(AudioClip {
        source_slice: (s.source_range.is_some() || reverse).then_some(score::AudioSourceSlice {
            range: s.source_range,
            reverse,
        }),
        name,
        track,
        file: s.sample.clone(),
        playlist_lane: None,
        time_range: TimeRange {
            start: Position::from_quarters(w.start),
            end: Position::from_quarters(w.end),
        },
        placement: Default::default(),
        offset_seconds: start - clock.seconds(w.origin)?,
        stereo_offset_seconds: p.stereo_offset.map_or(0.0, ExactDecimal::to_f64),
        gain_db,
        fade_in_seconds: fade_in,
        fade_out_seconds: fade_out,
        fade_curves: AudioFadeCurves {
            fade_in: fades.fade_in_curve.filter(|_| fade_in > 0.0).map(|b| b.0),
            fade_out: fades.fade_out_curve.filter(|_| fade_out > 0.0).map(|b| b.0),
        },
        invert: !bypass && s.invert.unwrap_or_default(),
        reverse: false,
        crossfade_seconds: 0.0,
        stretch,
        stretch_mode: if linked {
            score::StretchMode::Varispeed
        } else {
            Default::default()
        },
        bypass_processing: bypass,
        tempo_follow: false,
        pitch,
        formant: s.formant.unwrap_or_default(),
        preserve_formants: s.preserve_formants.unwrap_or_default(),
        warp_markers,
        loop_seconds: 0.0,
        take_group: p.take_group.clone(),
        take: p.take,
        muted: false,
        gain_envelope,
        gain_envelope_interpolation: Default::default(),
    })
}

pub(super) fn kit(
    key: &str,
    p: &PresetDefinition,
    budget: &mut Budget,
) -> Result<score::PresetDef> {
    let PresetSource::Kit {
        pads,
        layers,
        max_voices,
    } = &p.source
    else {
        return Err(LowerError::InvalidProject);
    };
    budget.charge(pads.len() + layers.len())?;
    let mut params = score_adapter::params(&p.params, budget)?;
    if let Some(voices) = max_voices {
        params.push((
            "kit.max_voices".into(),
            ParamValue::Number(f64::from(*voices)),
        ))
    }
    let mut indices = BTreeMap::new();
    for pad in pads {
        budget.payload(5 * pad.name.len())?;
        if pad.name.contains('.') || indices.insert(&pad.name, 0).is_some() {
            return Err(gap(&pad.name, PlaybackGap::ClipSource));
        }
        let Some(note) = pad.note.checked_to_midi() else {
            return Err(gap(&pad.name, PlaybackGap::ClipSource));
        };
        let mut push = |k: &str, v| params.push((format!("pad.{}.{k}", pad.name), v));
        push("note", ParamValue::Number(f64::from(note)));
        if pad.gain.is_some() {
            push("gain", ParamValue::Db(mixer::db(pad.gain)?))
        }
        if let Some(t) = pad.decay {
            push("decay", ParamValue::Time(t.to_f64()))
        }
        if let Some(b) = pad.one_shot {
            push("one_shot", ParamValue::Bool(b))
        }
        if let Some(id) = pad.choke {
            push("choke", ParamValue::Number(f64::from(id)))
        }
    }
    for layer in layers {
        budget.payload(3 * layer.pad.len() + layer.sample.len())?;
        let index = indices
            .get_mut(&layer.pad)
            .ok_or_else(|| gap(&layer.pad, PlaybackGap::ClipSource))?;
        let mut push = |k: &str, v| params.push((format!("layer.{}.{index}.{k}", layer.pad), v));
        push("sample", ParamValue::String(layer.sample.clone()));
        push("low", ParamValue::Number(f64::from(layer.low)));
        push("high", ParamValue::Number(f64::from(layer.high)));
        *index += 1;
    }
    Ok(score::PresetDef {
        name: key.into(),
        source: Some(DeviceKind::Builtin.token().into()),
        plugin: Some(crate::DRUMKIT_PLUGIN_ID.into()),
        program: None,
        patch: None,
        file: None,
        root_note: None,
        params,
        effects: vec![],
        extends: None,
        create_from: p.create_from.clone(),
        state: p.state.clone(),
        bend_range: p.bend_range,
    })
}
