use super::*;

pub(super) fn sample<'s>(
    sample: String,
    f: &mut Fields<'s>,
    rows: Vec<&Line<'s>>,
) -> Read<'s, SampleClip> {
    let mut gain_envelope = vec![];
    let mut harmonies = vec![];
    let mut tune = None;
    let mut warp = vec![];
    for row in rows {
        let (head, props) = header(row.text)?;
        match head {
            "gain_envelope:"
                if props.is_none() && gain_envelope.is_empty() && !row.children.is_empty() =>
            {
                for point in &row.children {
                    let [pos, gain] = split(leaf(point)?, ' ')
                        .try_into()
                        .map_err(|_| expected(point.text, "a gain point"))?;
                    gain_envelope.push(GainPoint {
                        at: source_time(pos)?,
                        level: level(gain)?,
                    });
                }
            }
            "tune:" if tune.is_none() => {
                let mut f = Fields::new(props)?;
                let mut notes = vec![];
                for child in &row.children {
                    if child.text.starts_with('@') {
                        notes.push(note(leaf(child)?)?)
                    } else {
                        f.add(leaf(child)?)?
                    }
                }
                tune = Some(Tune {
                    scale: f.get("scale", |s| {
                        if s == "inherit" {
                            Ok(Scale::Inherit)
                        } else {
                            key(s).map(Scale::Key)
                        }
                    })?,
                    snap: f.get("snap", |v| match v {
                        "auto" => Ok(VocalSnapPolicy::Auto),
                        "scale" => Ok(VocalSnapPolicy::Scale),
                        "reference" => Ok(VocalSnapPolicy::Reference),
                        "off" => Ok(VocalSnapPolicy::Off),
                        _ => Err(reject(v)),
                    })?,
                    reference: f.get("reference", name)?,
                    cap: f.get("cap", cents)?,
                    window: f.get("window", cents)?,
                    max_move: f.get("max_move", seconds)?,
                    settings: settings(&mut f)?,
                    notes,
                });
                f.finish()?;
            }
            "harmony:" => {
                let mut f = Fields::new(props)?;
                for child in &row.children {
                    f.add(leaf(child)?)?
                }
                harmonies.push(Harmony {
                    interval: integer(f.required("interval", head)?)?,
                    vol: f.aliases(&["vol", "level", "volume"], level)?,
                    pan: f.get("pan", pan)?,
                });
                f.finish()?;
            }
            s if s.starts_with("warp:") && props.is_none() => {
                leaf(row)?;
                let (a, b) = s[5..]
                    .split_once("->")
                    .ok_or_else(|| expected(s, "a warp point"))?;
                warp.push(WarpPoint {
                    source: seconds(a.trim())?,
                    destination: seconds(b.trim())?,
                });
            }
            _ => return Err(reject(head)),
        }
    }
    Ok(SampleClip {
        sample,
        mix: mixer::mix(f)?,
        source_range: f.get("source_range", source_range)?,
        gain: f.get("gain", level)?,
        gain_envelope,
        speed: f.get("speed", positive)?,
        stretch: f.get("stretch", positive)?,
        reverse: f.get("reverse", boolean)?,
        invert: f.get("invert", boolean)?,
        warp,
        pitch: f.get("pitch", interval)?,
        keep_pitch: f.get("keep_pitch", boolean)?,
        tempo_follow: f.get("tempo_follow", boolean)?,
        source_tempo: f.get("source_tempo", positive)?,
        formant: f.get("formant", number)?,
        preserve_formants: f.get("preserve_formants", boolean)?,
        bypass_processing: f.get("bypass_processing", boolean)?,
        tune,
        harmonies,
    })
}

fn source_time(s: &str) -> Read<'_, ExactDecimal> {
    seconds(
        s.strip_prefix('@')
            .ok_or_else(|| expected(s, "@source time"))?,
    )
}
fn source_range(s: &str) -> Read<'_, SourceRange> {
    let (a, b) = wrapped(s, '[', ']')?
        .split_once(" - ")
        .ok_or_else(|| expected(s, "a source range"))?;
    let range = SourceRange {
        start: seconds(a)?,
        end: seconds(b)?,
    };
    if range
        .end
        .checked_sub(range.start)
        .is_ok_and(|t| !t.is_negative() && !t.is_zero())
    {
        Ok(range)
    } else {
        Err(expected(s, "a positive source range"))
    }
}
fn cents(s: &str) -> Read<'_, f64> {
    unit(s, "ct")
}
fn settings<'s>(f: &mut Fields<'s>) -> Read<'s, TuneSettings> {
    Ok(TuneSettings {
        amount: f.get("amount", percent)?,
        retune: f.get("retune", seconds)?,
        formant: f.get("formant", cents)?,
        vibrato: f.get("vibrato", |v| match v {
            "preserve" => Ok(VocalVibratoMode::Preserve),
            "flatten" => Ok(VocalVibratoMode::Flatten),
            "scale" => Ok(VocalVibratoMode::Scale),
            _ => Err(reject(v)),
        })?,
    })
}
fn note(s: &str) -> Read<'_, TuneNote> {
    let tokens = split(s, ' ');
    let at = source_time(tokens[0])?;
    let mut parts = &tokens[1..];
    let target = if let [first, rest @ ..] = parts
        && !first.contains('=')
    {
        parts = rest;
        Some(
            if first.ends_with("st") || first.ends_with("ct") || first.contains('@') {
                crate::parser::parse_vocal_target(first)
                    .map_err(|_| expected(first, "a tune target"))?
            } else {
                VocalTarget::Pitch(pitch(first)?.to_midi())
            },
        )
    } else {
        None
    };
    let mut f = Fields::attributes(parts)?;
    let note = TuneNote {
        at,
        target,
        settings: settings(&mut f)?,
        start: f.get("start", signed_time)?,
        length: f.get("length", positive)?,
        bypass: f.get("bypass", boolean)?,
    };
    f.finish()?;
    Ok(note)
}
