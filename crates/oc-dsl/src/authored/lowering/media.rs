//! Map selected sample windows to audio clips. Source processing with no
//! faithful score representation fails before a partial track is published.
use super::*;
use crate::ast::{AudioClip, AudioFadeCurves, ParamValue, TimeRange};
use contributions::{PassId, Performance, Source};

pub(super) fn samples<'a>(
    plan: &Schedule<'a>,
    output: &mut score::Project,
    mut contributions: Option<&mut ContributionMap>,
) -> Result<BTreeMap<String, &'a OutputMix>> {
    let clock = Clock::new(&output.properties)?;
    let mut tracks = BTreeMap::<ClipId, usize>::new();
    let mut mixes = BTreeMap::new();
    let mut order = 0;
    for occurrence in &plan.occurrences {
        let ClipContent::Sample(s) = &occurrence.clip.content else {
            continue;
        };
        let unsupported = || gap(&occurrence.clip.name, PlaybackGap::ClipSource);
        if !s.gain_envelope.is_empty()
            || !s.warp.is_empty()
            || s.tempo_follow == Some(true)
            || s.source_tempo.is_some()
            || s.tune.is_some()
            || !s.harmonies.is_empty()
        {
            return Err(unsupported());
        }
        let p = occurrence.placement;
        let w = occurrence.window;
        let index = *tracks.entry(occurrence.clip.id).or_insert_with(|| {
            let key = instance_key(&occurrence.clip.name, "sample");
            let index = output.tracks.len();
            let mut track = score_adapter::source_track(&key);
            track.instrument = score::InstrumentPath::new("audio", "clip");
            track.preset = None;
            if let Some(map) = contributions.as_deref_mut() {
                map.sources.push(Source {
                    clip: occurrence.clip.id,
                    performance: Performance::Sample { clips: Vec::new() },
                    main: Some((&s.mix).into()),
                });
            }
            output.tracks.push(track);
            mixes.insert(key, &s.mix);
            index
        });
        let track = &mut output.tracks[index];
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
        let clip = AudioClip {
            source_slice: (s.source_range.is_some() || reverse).then_some(
                score::AudioSourceSlice {
                    range: s.source_range,
                    reverse,
                },
            ),
            name: format!("{}.{}.{}", track.name, p.id.0, occurrence.index),
            track: track.name.clone(),
            file: s.sample.clone(),
            playlist_lane: None,
            time_range: TimeRange {
                start: Position::from_quarters(w.start),
                end: Position::from_quarters(w.end),
            },
            placement: Default::default(),
            offset_seconds: start - clock.seconds(w.origin)?,
            stereo_offset_seconds: p.stereo_offset.map_or(0.0, ExactDecimal::to_f64),
            gain_db: mixer::db(s.gain.filter(|_| !bypass))? + mixer::db(p.trim)?,
            fade_in_seconds: fade_in,
            fade_out_seconds: fade_out,
            fade_curves: AudioFadeCurves {
                fade_in: fades.fade_in_curve.filter(|_| fade_in > 0.0).map(|b| b.0),
                fade_out: fades.fade_out_curve.filter(|_| fade_out > 0.0).map(|b| b.0),
            },
            invert: !bypass && s.invert.unwrap_or_default(),
            reverse: false,
            crossfade_seconds: 0.0,
            stretch: s.stretch.unwrap_or(1.0) / s.speed.unwrap_or(1.0),
            stretch_mode: if s.keep_pitch == Some(false) {
                score::StretchMode::Varispeed
            } else {
                Default::default()
            },
            bypass_processing: bypass,
            tempo_follow: false,
            pitch: s
                .pitch
                .map_or(0.0, |t| t.semitones + t.cents.unwrap_or_default() / 100.0),
            formant: s.formant.unwrap_or_default(),
            preserve_formants: s.preserve_formants.unwrap_or_default(),
            warp_markers: vec![],
            loop_seconds: 0.0,
            take_group: p.take_group.clone(),
            take: p.take,
            muted: false,
            gain_envelope: vec![],
            gain_envelope_interpolation: Default::default(),
        };
        if let Some(map) = contributions.as_deref_mut() {
            let Performance::Sample { clips } = &mut map.sources[index].performance else {
                return Err(LowerError::InvalidProject);
            };
            clips.push(PassId {
                placement: p.id,
                pass: occurrence.index,
            });
        }
        track.clips.push_audio_at(order, clip);
        order += 1;
    }
    Ok(mixes)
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
